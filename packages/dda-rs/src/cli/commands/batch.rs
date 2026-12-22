use super::open;
use super::run::{analyze, analyze_open, Job};
use crate::cli::args::BatchArgs;
use crate::cli::{execution_error, exit_codes, input_error, output, Failure};
use crate::io::discover_bids_recordings;
use crate::quality::{evaluate_reader_quality, QualityConfig};
use crate::DDARequest;
use serde::Serialize;
use serde_json::json;
use serde_json::value::RawValue;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// A finished recording: its warnings, sampling rate, output file under --output-dir, and result or counts.
type Done = (Vec<String>, f64, Option<String>, Box<RawValue>);

/// One recording's line of the manifest. Fields in alphabetical order of their names, as the manifest has always
/// been written and as the web app writes it (its batch export is compared with this text).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    input_path: String,
    output_path: Option<String>,
    resolved_dataset_path: String,
    /// The result document, or its row and window counts when it went to --output-dir.
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Box<RawValue>>,
    status: &'static str,
    warnings: Vec<String>,
}

/// What `batch` prints, fields in alphabetical order (see `Entry`).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    failed: usize,
    matched_files: usize,
    processed_files: usize,
    results: Vec<Entry>,
    succeeded: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
    with_warnings: usize,
}

pub fn execute(args: BatchArgs) -> Result<(), Failure> {
    // The request and reference every recording shares, checked before a dry run lists the files.
    let shared = args.dda.request("").map_err(input_error)?;
    let timing = args.dda.physical_timing();
    let reference = args.dda.reference.parse().map_err(input_error)?;
    let files = resolve_files(&args).map_err(input_error)?;
    if files.is_empty() {
        return Err(input_error("No matching files found"));
    }

    // Dry-run mode: print file list and exit
    if args.dry_run {
        for f in &files {
            println!("{}", f);
        }
        if !args.quiet {
            eprintln!("Found {} file(s)", files.len());
        }
        return Ok(());
    }

    if let Some(dir) = &args.output_dir {
        std::fs::create_dir_all(dir).map_err(|e| {
            execution_error(format!("Failed to create output directory '{dir}': {e}"))
        })?;
        if args.bids_derivatives {
            let desc_path = Path::new(dir).join("dataset_description.json");
            let desc = json!({
                "Name": "DDALAB Derivatives",
                "BIDSVersion": "1.9.0",
                "DatasetType": "derivative",
                "GeneratedBy": [{
                    "Name": "DDALAB",
                    "Version": env!("CARGO_PKG_VERSION"),
                }],
            });
            output::write_json(&desc, false, desc_path.to_str()).map_err(execution_error)?;
        }
    }

    // Recording paths in the manifest start with the BIDS directory's own name, as `ds003029/sub-01/...`.
    let root = args.bids_dir.as_deref().map(Path::new);
    let dataset_name = root.and_then(|root| {
        let resolved = std::fs::canonicalize(root).ok()?;
        resolved.file_name().map(PathBuf::from)
    });
    let in_dataset = |path: &str| match (
        &dataset_name,
        root.and_then(|root| Path::new(path).strip_prefix(root).ok()),
    ) {
        (Some(name), Some(rest)) => name.join(rest).display().to_string(),
        _ => path.to_string(),
    };
    let total = files.len();
    let mut results: Vec<Entry> = Vec::new();
    let mut observed_rates: Vec<f64> = Vec::new();
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let start_time = Instant::now();

    for (i, file_path) in files.iter().enumerate() {
        if !args.quiet {
            eprintln!("[{}/{}] {}...", i + 1, total, file_path);
        }

        let outcome = (|| -> Result<Done, String> {
            let mut extra_warnings = Vec::new();
            let mut req = DDARequest {
                file_path: file_path.clone(),
                ..shared.clone()
            };
            let analysis = if args.exclude_noisy {
                let (file_set, reader) = open(file_path, req.sampling_rate, reference.as_ref())?;
                let info = reader.info();
                let analysis_ch = info.analysis_channels();
                let mut selected: Vec<usize> = match req.channels.as_ref().filter(|c| !c.is_empty()) {
                    Some(ch) => ch.clone(),
                    None => (0..analysis_ch.len())
                        .filter(|&i| !info.channels[analysis_ch[i]].is_bad())
                        .collect(),
                };
                if !selected.is_empty() {
                    let qcfg = QualityConfig {
                        line_freq_hz: args.line_freq,
                        line_band_half_width_hz: 2.0,
                        broadband_low_hz: 0.5,
                        broadband_high_hz: 200.0,
                        max_line_power_ratio: 0.10,
                        min_window_std_ratio: 0.01,
                        max_window_std_ratio: 10.0,
                        window_length: req.window_parameters.window_length as usize,
                        window_step: req.window_parameters.window_step as usize,
                        start_sample: 0,
                        end_sample: None,
                        channels: Some(selected.clone()),
                    };
                    if let Ok(report) = evaluate_reader_quality(&*reader, &qcfg) {
                        if !report.excluded_channels.is_empty() {
                            let drop_set: std::collections::HashSet<usize> =
                                report.excluded_channels.iter().copied().collect();
                            let dropped_labels: Vec<String> = report
                                .channels
                                .iter()
                                .filter(|c| drop_set.contains(&c.channel_index))
                                .map(|c| c.label.clone())
                                .collect();
                            selected.retain(|c| !drop_set.contains(c));
                            extra_warnings.push(format!(
                                "Excluded {} line-noise channel(s): {}",
                                dropped_labels.len(),
                                dropped_labels.join(", ")
                            ));
                            if selected.is_empty() {
                                return Err(format!(
                                    "{file_path}: all selected channels were excluded by line-noise quality rules"
                                ));
                            }
                        }
                    }
                    req.channels = Some(selected);
                }
                analyze_open(
                    Job {
                        request: req,
                        timing: timing.clone(),
                        range: Default::default(),
                        reference: reference.clone(),
                        device: args.device,
                        block_mb: args.block_mb,
                        bundle: None,
                        progress: false,
                    },
                    &file_set,
                    &*reader,
                )
                .map_err(|(_, message)| message)?
            } else {
                analyze(Job {
                    request: req,
                    timing: timing.clone(),
                    range: Default::default(),
                    reference: reference.clone(),
                    device: args.device,
                    block_mb: args.block_mb,
                    bundle: None,
                    progress: false,
                })
                .map_err(|(_, message)| message)?
            };
            let mut all_warnings = analysis.warnings;
            all_warnings.extend(extra_warnings);
            if !args.quiet {
                eprintln!("  Backend: pure-rust ({})", args.device);
            }

            // With --output-dir the document is in its file and the manifest keeps the row and window counts.
            let document = &analysis.document;
            let Some(dir) = &args.output_dir else {
                // Kept as JSON text until the manifest prints: a parsed tree costs some 32 bytes per number.
                let inline =
                    serde_json::value::to_raw_value(document).map_err(|e| e.to_string())?;
                return Ok((all_warnings, analysis.sample_rate_hz, None, inline));
            };
            let path = if args.bids_derivatives {
                let rel = bids_derivative_rel_path(file_path, root, &document.variants);
                let full = Path::new(dir).join(rel);
                if let Some(parent) = full.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        format!("Failed to create derivative directory '{}': {e}", parent.display())
                    })?;
                }
                full
            } else {
                Path::new(dir).join(output_name(file_path))
            };
            output::write_json(document, args.compact, path.to_str())
                .map_err(|error| format!("Error writing output: {}", error))?;
            let rows: serde_json::Map<String, serde_json::Value> = document
                .variants
                .iter()
                .map(|v| (v.id.clone(), json!(v.row_labels.len())))
                .collect();
            let counts = serde_json::value::to_raw_value(
                &json!({"rows": rows, "windows": document.window_centers_seconds.len()}),
            )
            .map_err(|e| e.to_string())?;
            Ok((
                all_warnings,
                analysis.sample_rate_hz,
                Some(path.to_string_lossy().into_owned()),
                counts,
            ))
        })();

        let input_path = in_dataset(file_path);
        let resolved = match root {
            Some(_) => input_path.clone(),
            None => canonical(file_path),
        };
        match outcome {
            Ok((warnings, sample_rate_hz, output_path, result)) => {
                succeeded += 1;
                if sample_rate_hz.is_finite() && sample_rate_hz > 0.0 {
                    observed_rates.push(sample_rate_hz);
                }
                results.push(Entry {
                    input_path,
                    resolved_dataset_path: resolved,
                    status: "ok",
                    warnings,
                    error: None,
                    output_path,
                    result: Some(result),
                });
            }
            Err(error) => {
                eprintln!("  {}", error);
                failed += 1;
                results.push(Entry {
                    input_path,
                    resolved_dataset_path: resolved,
                    status: "error",
                    warnings: Vec::new(),
                    error: Some(error),
                    output_path: None,
                    result: None,
                });
                if !args.continue_on_error {
                    break;
                }
            }
        }
    }

    let batch_warnings = mixed_rate_warnings(&observed_rates, &shared, &timing);
    for warning in &batch_warnings {
        if !args.quiet {
            eprintln!("Warning: {warning}");
        }
    }

    let elapsed = start_time.elapsed();

    if !args.quiet {
        eprintln!(
            "Batch complete: {}/{} succeeded, {}/{} failed, {:.1}s",
            succeeded,
            total,
            failed,
            total,
            elapsed.as_secs_f64()
        );
    }

    let manifest = Manifest {
        matched_files: total,
        processed_files: results.len(),
        succeeded,
        failed,
        warnings: batch_warnings,
        with_warnings: results.iter().filter(|r| !r.warnings.is_empty()).count(),
        results,
    };
    output::write_json(&manifest, args.compact, None).map_err(execution_error)?;
    // Each failure is in the manifest and was printed as it happened.
    match (failed, succeeded) {
        (0, _) => Ok(()),
        (_, 0) => Err((exit_codes::EXECUTION_ERROR, String::new())),
        _ => Err((exit_codes::PARTIAL_FAILURE, String::new())),
    }
}

/// Warns when a batch mixes sampling rates while using sample-based delays or window sizes,
/// since identical sample delays span different physical timescales across rates.
fn mixed_rate_warnings(
    rates: &[f64],
    shared: &DDARequest,
    timing: &crate::cli::dda_params::PhysicalTiming,
) -> Vec<String> {
    let mut min_rate = f64::INFINITY;
    let mut max_rate = 0.0f64;
    for &r in rates {
        if r.is_finite() && r > 0.0 {
            min_rate = min_rate.min(r);
            max_rate = max_rate.max(r);
        }
    }
    // Treat sampling rates within 0.1% as identical (floating-point rounding in headers).
    if !min_rate.is_finite() || (max_rate - min_rate) <= 1e-3 * max_rate {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    if timing.delays_ms.is_none() {
        let delays = &shared.delay_parameters.delays;
        let fmt_ms = |rate: f64| -> String {
            delays
                .iter()
                .map(|&d| format!("{:.1}", (d as f64) * 1000.0 / rate))
                .collect::<Vec<_>>()
                .join(", ")
        };
        warnings.push(format!(
            "Batch recordings span different sampling rates ({min_rate} Hz to {max_rate} Hz) while using sample-based delays {delays:?} ([{}] ms at {min_rate} Hz vs [{}] ms at {max_rate} Hz). Pass --delays-ms to hold physical delay timescales constant across recordings.",
            fmt_ms(min_rate),
            fmt_ms(max_rate),
        ));
    }
    if timing.wl_s.is_none() {
        let wl = shared.window_parameters.window_length;
        warnings.push(format!(
            "Batch recordings span different sampling rates ({min_rate} Hz to {max_rate} Hz) while using a sample-based window length ({wl} samples: {:.2} s at {min_rate} Hz vs {:.2} s at {max_rate} Hz). Pass --wl-s / --ws-s to hold physical window duration constant.",
            wl as f64 / min_rate,
            wl as f64 / max_rate,
        ));
    }
    warnings
}

/// The absolute path with links resolved, as Python's `Path.resolve()`; `path` itself when it cannot be resolved.
fn canonical(path: &str) -> String {
    std::fs::canonicalize(path).map_or_else(
        |_| path.to_string(),
        |resolved| resolved.to_string_lossy().into_owned(),
    )
}

/// BIDS-Derivatives relative output path: preserves `sub-<id>/[ses-<id>/]<modality>/` under `root`
/// and writes `<prefix>_desc-dda<VAR>_dda.json` (stripping trailing modality suffix such as `_eeg`).
fn bids_derivative_rel_path(
    file: &str,
    bids_root: Option<&Path>,
    variants: &[crate::document::VariantDocument],
) -> PathBuf {
    let p = Path::new(file);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dataset".to_string());
    let base = strip_bids_modality_suffix(&stem);
    let desc = match variants {
        [single] => format!("dda{}", single.id),
        _ => "dda".to_string(),
    };
    let filename = format!("{base}_desc-{desc}_dda.json");
    if let Some(root) = bids_root {
        if let Ok(rel) = p.strip_prefix(root) {
            if let Some(parent) = rel.parent() {
                if !parent.as_os_str().is_empty() {
                    return parent.join(filename);
                }
            }
        }
    }
    PathBuf::from(filename)
}

fn strip_bids_modality_suffix(stem: &str) -> &str {
    for suffix in ["_eeg", "_ieeg", "_meg", "_emg", "_ecg", "_nirs", "_fnirs"] {
        if let Some(prefix) = stem.strip_suffix(suffix) {
            if !prefix.is_empty() {
                return prefix;
            }
        }
    }
    stem
}

/// `<stem>.<sha8>.dda.json` as the Python batch names a result: the stem of `file` with every character
/// other than letters, digits, `-`, `_` and `.` replaced by `_` and `.` and `_` trimmed from its ends ("dataset" when
/// nothing is left), and the first 8 hex digits of the SHA-1 of the file's resolved path.
fn output_name(file: &str) -> String {
    let stem = Path::new(file)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let safe: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = safe.trim_matches(['.', '_']);
    let safe = if safe.is_empty() { "dataset" } else { safe };
    format!(
        "{safe}.{}.dda.json",
        sha1_prefix(canonical(file).as_bytes())
    )
}

/// The first 8 hex digits of the SHA-1 of `data` (the `sha2` crate has no SHA-1; the digest only names files).
fn sha1_prefix(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend((data.len() as u64 * 8).to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..80 {
            w[i] = match i {
                0..=15 => u32::from_be_bytes(chunk[4 * i..4 * i + 4].try_into().unwrap()),
                _ => (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1),
            };
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.into_iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
        }
        for (word, more) in h.iter_mut().zip([a, b, c, d, e]) {
            *word = word.wrapping_add(more);
        }
    }
    format!("{:08x}", h[0])
}

fn resolve_files(args: &BatchArgs) -> Result<Vec<String>, String> {
    if let Some(ref pattern) = args.glob {
        resolve_glob(pattern)
    } else if let Some(ref files) = args.files {
        Ok(files.clone())
    } else if let Some(ref dir) = args.bids_dir {
        resolve_bids_dir(dir)
    } else {
        Err("One of --glob, --files, or --bids-dir must be specified".to_string())
    }
}

fn resolve_glob(pattern: &str) -> Result<Vec<String>, String> {
    let paths =
        glob::glob(pattern).map_err(|e| format!("Invalid glob pattern '{}': {}", pattern, e))?;

    let mut files: Vec<String> = Vec::new();
    for entry in paths {
        match entry {
            Ok(path) => {
                if path.is_file() {
                    if let Some(s) = path.to_str() {
                        files.push(s.to_string());
                    }
                }
            }
            Err(e) => {
                eprintln!("Warning: glob error: {}", e);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn resolve_bids_dir(dir: &str) -> Result<Vec<String>, String> {
    let root = Path::new(dir);
    if !root.is_dir() {
        return Err(format!("BIDS directory not found: {}", dir));
    }
    let recordings = discover_bids_recordings(root)
        .map_err(|error| format!("Cannot read BIDS directory {}: {}", dir, error))?;
    Ok(recordings
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_batch_args() -> BatchArgs {
        use crate::cli::args::{Cli, Command};
        use clap::Parser;
        match Cli::try_parse_from(["ddalab", "batch"]).unwrap().command {
            Command::Batch(args) => args,
            _ => unreachable!(),
        }
    }

    #[test]
    fn test_resolve_files_no_input() {
        let args = make_batch_args();
        let result = resolve_files(&args);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("must be specified"));
    }

    #[test]
    fn test_resolve_files_explicit_list() {
        let mut args = make_batch_args();
        args.files = Some(vec!["/tmp/a.edf".to_string(), "/tmp/b.edf".to_string()]);
        let result = resolve_files(&args).unwrap();
        assert_eq!(result, vec!["/tmp/a.edf", "/tmp/b.edf"]);
    }

    #[test]
    fn test_resolve_glob_no_matches() {
        let result = resolve_glob("/nonexistent_dir_12345/*.edf").unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_resolve_bids_dir_nonexistent() {
        let result = resolve_bids_dir("/nonexistent_dir_12345");
        assert!(result.is_err());
    }

    #[test]
    fn test_resolve_bids_dir_with_files() {
        let tmp = tempfile::tempdir().unwrap();
        let sub_dir = tmp.path().join("sub-01").join("eeg");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(sub_dir.join("sub-01_task-x_eeg.edf"), "").unwrap();
        fs::write(sub_dir.join("sub-01_task-x_eeg.vhdr"), "").unwrap();
        fs::write(sub_dir.join("sub-01_task-x_eeg.csv"), "").unwrap(); // not a BIDS recording
        fs::write(sub_dir.join("sub-01_task-x_eeg.xyz"), "").unwrap(); // unsupported

        let result = resolve_bids_dir(tmp.path().to_str().unwrap()).unwrap();
        assert_eq!(result.len(), 2);
        assert!(result[0].ends_with("sub-01_task-x_eeg.edf"));
        assert!(result[1].ends_with("sub-01_task-x_eeg.vhdr"));
    }

    #[test]
    fn test_resolve_bids_dir_skips_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        let hidden_dir = tmp.path().join(".hidden");
        fs::create_dir_all(&hidden_dir).unwrap();
        fs::write(hidden_dir.join("sub-01_task-x_eeg.edf"), "").unwrap();

        let result = resolve_bids_dir(tmp.path().to_str().unwrap()).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_sha1_prefix_matches_python_hashlib() {
        // hashlib.sha1(data).hexdigest()[:8]; the lengths straddle the padding boundaries of 56 and 64 bytes.
        for (len, want) in [
            (0, "da39a3ee"),
            (55, "c1c8bbdc"),
            (56, "c2db330f"),
            (64, "0098ba82"),
            (119, "ee971065"),
            (120, "f34c1488"),
        ] {
            assert_eq!(sha1_prefix(&vec![b'a'; len]), want, "{len} bytes");
        }
        assert_eq!(sha1_prefix(b"abc"), "a9993e36");
    }

    #[test]
    fn test_output_name_sanitizes_the_stem_and_hashes_the_resolved_path() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("_sub 01.task+x_ieeg.vhdr");
        fs::write(&file, "").unwrap();
        let resolved = fs::canonicalize(&file).unwrap();
        let name = output_name(file.to_str().unwrap());
        assert_eq!(
            name,
            format!(
                "sub_01.task_x_ieeg.{}.dda.json",
                sha1_prefix(resolved.to_str().unwrap().as_bytes())
            )
        );
        assert_eq!(
            output_name("/nonexistent/_.edf"),
            format!("dataset.{}.dda.json", sha1_prefix(b"/nonexistent/_.edf"))
        );
    }

    #[test]
    fn test_resolve_glob_with_temp_files() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.edf"), "").unwrap();
        fs::write(tmp.path().join("b.edf"), "").unwrap();
        fs::write(tmp.path().join("c.txt"), "").unwrap();

        let pattern = format!("{}/*.edf", tmp.path().to_str().unwrap());
        let result = resolve_glob(&pattern).unwrap();
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn test_mixed_rate_warnings_triggered_for_sample_delays() {
        let args = make_batch_args();
        let req = args.dda.request("").unwrap();
        let timing = args.dda.physical_timing();
        assert!(mixed_rate_warnings(&[256.0, 256.0], &req, &timing).is_empty());
        let warnings = mixed_rate_warnings(&[250.0, 1000.0], &req, &timing);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("--delays-ms"));
        assert!(warnings[1].contains("--wl-s"));
    }

    #[test]
    fn test_mixed_rate_warnings_silent_with_physical_timing() {
        let mut args = make_batch_args();
        args.dda.wl_s = Some(1.0);
        args.dda.delays_ms = Some(vec![14.0, 20.0]);
        let req = args.dda.request("").unwrap();
        let timing = args.dda.physical_timing();
        assert!(mixed_rate_warnings(&[250.0, 1000.0], &req, &timing).is_empty());
    }

    #[test]
    fn test_bids_derivative_rel_path_preserves_hierarchy() {
        let root = Path::new("/data/ds001");
        let file = "/data/ds001/sub-01/ses-02/ieeg/sub-01_ses-02_task-rest_ieeg.edf";
        let single_st = vec![crate::document::VariantDocument {
            id: "ST".into(),
            label: "Single Timeseries".into(),
            row_labels: vec![],
            matrix: vec![],
            min_value: None,
            max_value: None,
            row_mean_absolute: None,
            row_peak_absolute: None,
            coefficient_matrices: None,
            fit_error_matrix: None,
            arrays: None,
        }];
        let rel = bids_derivative_rel_path(file, Some(root), &single_st);
        assert_eq!(
            rel,
            PathBuf::from("sub-01/ses-02/ieeg/sub-01_ses-02_task-rest_desc-ddaST_dda.json")
        );
    }
}
