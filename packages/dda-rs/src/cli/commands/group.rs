use crate::cli::args::GroupArgs;
use crate::cli::{execution_error, input_error, output, Failure};
use crate::group::{
    compute_group_report, parse_participants_tsv, subject_from_path, subject_rows_to_csv,
    GroupConfig, GroupReport, GroupResultDoc, RoiMap,
};
use serde_json::Value;
use std::path::Path;

pub fn load_entries(args: &GroupArgs) -> Result<Vec<(String, GroupResultDoc)>, String> {
    let mut entries: Vec<(String, GroupResultDoc)> = Vec::new();
    if let Some(manifest_path) = &args.manifest {
        let raw = std::fs::read_to_string(manifest_path)
            .map_err(|e| format!("failed to read manifest '{manifest_path}': {e}"))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid manifest JSON '{manifest_path}': {e}"))?;
        let arr = val
            .get("results")
            .and_then(|v| v.as_array())
            .ok_or_else(|| format!("manifest '{manifest_path}' has no 'results' array"))?;
        let base_dir = Path::new(manifest_path).parent().unwrap_or(Path::new("."));
        for item in arr {
            if item.get("status").and_then(|s| s.as_str()) != Some("ok") {
                continue;
            }
            let input_path = item
                .get("inputPath")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let subject = subject_from_path(input_path);
            let doc: GroupResultDoc = if let Some(out_p) =
                item.get("outputPath").and_then(|v| v.as_str())
            {
                let p = if Path::new(out_p).is_absolute() {
                    Path::new(out_p).to_path_buf()
                } else {
                    let cand = Path::new(out_p);
                    if cand.exists() {
                        cand.to_path_buf()
                    } else {
                        base_dir.join(out_p)
                    }
                };
                let doc_raw = std::fs::read_to_string(&p)
                    .map_err(|e| format!("failed to read result '{}': {e}", p.display()))?;
                serde_json::from_str(&doc_raw)
                    .map_err(|e| format!("invalid result JSON '{}': {e}", p.display()))?
            } else if let Some(inline) = item.get("result") {
                serde_json::from_value(inline.clone()).map_err(|e| {
                    format!("invalid inline result document for '{input_path}': {e}")
                })?
            } else {
                continue;
            };
            entries.push((subject, doc));
        }
    }
    if let Some(files) = &args.results {
        for path in files {
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("failed to read result '{path}': {e}"))?;
            let doc: GroupResultDoc = serde_json::from_str(&raw)
                .map_err(|e| format!("invalid result JSON '{path}': {e}"))?;
            let sub = if doc.file_name.contains("sub-") {
                subject_from_path(&doc.file_name)
            } else {
                subject_from_path(path)
            };
            entries.push((sub, doc));
        }
    }
    Ok(entries)
}

pub fn compute(args: &GroupArgs) -> Result<GroupReport, Failure> {
    let entries = load_entries(args).map_err(input_error)?;
    let participants = match (&args.participants, &args.group_col) {
        (Some(path), Some(col)) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| input_error(format!("failed to read '{path}': {e}")))?;
            Some(parse_participants_tsv(&text, col).map_err(input_error)?)
        }
        (Some(_), None) => {
            return Err(input_error(
                "--group-col is required when --participants is given",
            ))
        }
        _ => None,
    };
    let roi_map = match &args.roi_map {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| input_error(format!("failed to read ROI map '{path}': {e}")))?;
            Some(RoiMap::parse_tsv(&text).map_err(input_error)?)
        }
        None => None,
    };
    let cfg = GroupConfig {
        variant: args.variant.clone(),
        metric: args.metric.clone(),
        group_column: args.group_col.clone(),
        event_label: args.event.clone(),
        event_pre_s: args.event_pre_s,
        event_post_s: args.event_post_s,
        permutations: args.permutations,
        seed: args.seed,
    };
    compute_group_report(&entries, participants.as_ref(), roi_map.as_ref(), &cfg)
        .map_err(execution_error)
}

pub fn execute(args: GroupArgs) -> Result<(), Failure> {
    let report = compute(&args)?;
    if let Some(csv_path) = &args.csv {
        let csv = subject_rows_to_csv(&report);
        std::fs::write(csv_path, csv)
            .map_err(|e| execution_error(format!("failed to write CSV '{csv_path}': {e}")))?;
    }
    output::write_json(&report, args.compact, args.output.as_deref()).map_err(execution_error)
}
