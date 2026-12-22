//! Strictly causal regime-shift and seizure-onset localization on DDA trajectories.
//!
//! Uses only trailing baseline windows `[w - baseline_windows .. w)` (zero future leakage) to compute
//! robust median/MAD z-scores of ST DDA `a1` and fit error `rho` per channel, aggregates sparse top-k
//! channel ignition scores, and ranks contacts and electrode shafts by onset latency.

use crate::blocks::{merge_blocks, plan_blocks, run_block};
use crate::error::{DDAError, Result};
use crate::io::Reader;
use crate::quality::{evaluate_reader_quality, QualityConfig};
use crate::types::{
    AlgorithmSelection, DDARequest, DelayParameters, ModelParameters, PreprocessingOptions,
    TimeRange, WindowParameters,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectConfig {
    /// Analysis channel indices (`None` = all non-bad analysis channels).
    #[serde(default)]
    pub channels: Option<Vec<usize>>,
    #[serde(default)]
    pub start_sample: u64,
    #[serde(default)]
    pub end_sample: Option<u64>,
    #[serde(default = "default_wl")]
    pub window_length: u32,
    #[serde(default = "default_ws")]
    pub window_step: u32,
    #[serde(default = "default_delays")]
    pub delays: Vec<i32>,
    #[serde(default = "default_terms")]
    pub model_terms: Vec<i32>,
    #[serde(default)]
    pub preprocessing_options: PreprocessingOptions,
    /// Trailing causal baseline duration in seconds (default 30 s).
    #[serde(default = "default_baseline_s")]
    pub baseline_s: f64,
    /// Sparse top-k channels averaged for global ignition score (default 3).
    #[serde(default = "default_top_k")]
    pub top_k: usize,
    /// MAD z-score threshold for transition onset (default 4.0).
    #[serde(default = "default_z_threshold")]
    pub z_threshold: f64,
    /// Minimum consecutive windows above threshold to trigger an event (default 2).
    #[serde(default = "default_min_consecutive")]
    pub min_consecutive: usize,
    /// Merge detections closer than this many seconds (default 10 s).
    #[serde(default = "default_merge_gap_s")]
    pub merge_gap_s: f64,
    /// Apply raw-signal quality masks (flatline, clipping, impulse artifacts) before scoring.
    #[serde(default = "default_mask_artifacts")]
    pub mask_artifacts: bool,
}

fn default_wl() -> u32 {
    crate::DEFAULT_WINDOW_LENGTH
}
fn default_ws() -> u32 {
    crate::DEFAULT_WINDOW_STEP
}
fn default_delays() -> Vec<i32> {
    crate::DEFAULT_DELAYS.to_vec()
}
fn default_terms() -> Vec<i32> {
    crate::DEFAULT_MODEL_TERMS.to_vec()
}
fn default_baseline_s() -> f64 {
    30.0
}
fn default_top_k() -> usize {
    3
}
fn default_z_threshold() -> f64 {
    4.0
}
fn default_min_consecutive() -> usize {
    2
}
fn default_merge_gap_s() -> f64 {
    10.0
}
fn default_mask_artifacts() -> bool {
    true
}

impl Default for DetectConfig {
    fn default() -> Self {
        Self {
            channels: None,
            start_sample: 0,
            end_sample: None,
            window_length: default_wl(),
            window_step: default_ws(),
            delays: default_delays(),
            model_terms: default_terms(),
            preprocessing_options: PreprocessingOptions::default(),
            baseline_s: default_baseline_s(),
            top_k: default_top_k(),
            z_threshold: default_z_threshold(),
            min_consecutive: default_min_consecutive(),
            merge_gap_s: default_merge_gap_s(),
            mask_artifacts: default_mask_artifacts(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelOnsetRank {
    pub channel_index: usize,
    pub label: String,
    pub shaft: String,
    /// Earliest causal crossing time relative to transition onset (seconds).
    pub latency_s: f64,
    pub onset_s: f64,
    pub peak_z: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShaftOnsetRank {
    pub shaft: String,
    pub earliest_latency_s: f64,
    pub lead_channel: String,
    pub active_contacts: usize,
    pub max_peak_z: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedTransition {
    pub onset_s: f64,
    pub end_s: f64,
    pub peak_s: f64,
    pub peak_z: f64,
    pub lead_channel: String,
    pub lead_shaft: String,
    pub channel_ranking: Vec<ChannelOnsetRank>,
    pub shaft_ranking: Vec<ShaftOnsetRank>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectReport {
    pub sample_rate_hz: f64,
    pub windows: usize,
    pub baseline_windows: usize,
    pub z_threshold: f64,
    pub transitions: Vec<DetectedTransition>,
}

/// Extracts shaft/grid prefix from a contact label (e.g. `LA1` -> `LA`, `G12` -> `G`).
pub fn shaft_of(label: &str) -> String {
    let trimmed = label.trim();
    let base = trimmed.split(['-', ' ']).next().unwrap_or(trimmed);
    let prefix = base.trim_end_matches(|c: char| c.is_ascii_digit());
    if prefix.is_empty() {
        base.to_string()
    } else {
        prefix.to_string()
    }
}

fn median_and_mad(values: &[f64]) -> Option<(f64, f64)> {
    let mut finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.len() < 4 {
        return None;
    }
    finite.sort_by(|a, b| a.total_cmp(b));
    let med = finite[finite.len() / 2];
    let mut devs: Vec<f64> = finite.iter().map(|v| (v - med).abs()).collect();
    devs.sort_by(|a, b| a.total_cmp(b));
    let mad = devs[devs.len() / 2];
    let scale = if mad > 1e-12 {
        1.4826 * mad
    } else {
        let q75 = finite[(finite.len() * 3) / 4];
        let q25 = finite[finite.len() / 4];
        ((q75 - q25) * 0.7413).max(1e-9)
    };
    Some((med, scale))
}

/// Runs strictly causal regime-shift detection on `reader`.
pub fn detect_reader_transitions(reader: &dyn Reader, cfg: &DetectConfig) -> Result<DetectReport> {
    let info = reader.info();
    let analysis = info.analysis_channels();
    let channels: Vec<usize> = match &cfg.channels {
        Some(list) if !list.is_empty() => list.clone(),
        _ => (0..analysis.len())
            .filter(|&i| !info.channels[analysis[i]].is_bad())
            .collect(),
    };
    if channels.is_empty() {
        return Err(DDAError::InvalidParameter(
            "detect needs at least one analysis channel".to_string(),
        ));
    }
    let start = cfg.start_sample.min(info.sample_count);
    let end = cfg
        .end_sample
        .unwrap_or(info.sample_count)
        .min(info.sample_count);
    if end <= start + cfg.window_length as u64 {
        return Err(DDAError::InvalidParameter(
            "detect range is too short for one window".to_string(),
        ));
    }
    let rate = info.sample_rate_hz;
    let request = DDARequest {
        file_path: info.input_files.first().cloned().unwrap_or_default(),
        channels: Some(channels.clone()),
        time_range: TimeRange {
            start: start as f64,
            end: end.saturating_sub(1) as f64,
        },
        preprocessing_options: cfg.preprocessing_options.clone(),
        algorithm_selection: AlgorithmSelection {
            enabled_variants: vec!["ST".to_string()],
            select_mask: None,
        },
        window_parameters: WindowParameters {
            window_length: cfg.window_length,
            window_step: cfg.window_step,
            ct_window_length: None,
            ct_window_step: None,
        },
        delay_parameters: DelayParameters {
            delays: cfg.delays.clone(),
        },
        ct_channel_pairs: None,
        cd_channel_pairs: None,
        model_parameters: Some(ModelParameters {
            dm: crate::DEFAULT_MODEL_DIMENSION,
            order: crate::DEFAULT_POLYNOMIAL_ORDER,
            nr_tau: cfg.delays.len() as u32,
        }),
        model_terms: Some(cfg.model_terms.clone()),
        variant_configs: None,
        sampling_rate: Some(rate),
    };

    let blocks = plan_blocks(&request, info, 64 << 20)?;
    let mut parts = Vec::with_capacity(blocks.len());
    for block in &blocks {
        parts.push(run_block(reader, &request, block, None)?);
    }
    let merged = merge_blocks(parts)?;
    let st = merged
        .variant_results
        .as_ref()
        .and_then(|vs| vs.iter().find(|v| v.variant_id == "ST"))
        .ok_or_else(|| DDAError::ExecutionFailed("ST variant missing in detect run".into()))?;
    let n_rows = st.q_matrix.len();
    let n_win = st.q_matrix.first().map_or(0, Vec::len);
    let centers: Vec<f64> = st
        .error_values
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|&row| (row - (cfg.window_length as f64) * 0.5).max(0.0) / rate)
        .collect();
    let labels: Vec<String> = channels
        .iter()
        .map(|&i| info.channels[analysis[i]].label.clone())
        .collect();

    let artifact_mask = if cfg.mask_artifacts {
        let qcfg = QualityConfig {
            line_freq_hz: 60.0,
            line_band_half_width_hz: 2.0,
            broadband_low_hz: 0.5,
            broadband_high_hz: 200.0,
            max_line_power_ratio: 0.10,
            min_window_std_ratio: 0.01,
            max_window_std_ratio: 10.0,
            window_length: cfg.window_length as usize,
            window_step: cfg.window_step as usize,
            start_sample: start,
            end_sample: Some(end),
            channels: Some(channels.clone()),
        };
        evaluate_reader_quality(reader, &qcfg)
            .ok()
            .map(|r| r.window_mask)
    } else {
        None
    };

    let step_s = (cfg.window_step as f64 / rate).max(1e-6);
    let baseline_windows = ((cfg.baseline_s / step_s).round() as usize).clamp(6, n_win.max(6));
    let min_base = (baseline_windows / 2).max(5);
    let fit_err = st.fit_error_matrix.as_deref();

    // Strictly causal rolling MAD z-score per channel: baseline is [w - baseline_windows .. w).
    let mut z_mat = vec![vec![f64::NAN; n_win]; n_rows];
    for c in 0..n_rows {
        let q_row = &st.q_matrix[c];
        let e_row = fit_err.and_then(|m| m.get(c));
        let mask_row = artifact_mask.as_ref().and_then(|m| m.get(c));
        for w in min_base..n_win {
            if mask_row.and_then(|m| m.get(w)).copied().unwrap_or(false) {
                continue;
            }
            let b0 = w.saturating_sub(baseline_windows);
            let mut base_q = Vec::with_capacity(w - b0);
            let mut base_e = Vec::with_capacity(w - b0);
            for k in b0..w {
                if mask_row.and_then(|m| m.get(k)).copied().unwrap_or(false) {
                    continue;
                }
                if q_row[k].is_finite() {
                    base_q.push(q_row[k]);
                }
                if let Some(er) = e_row {
                    if er[k].is_finite() {
                        base_e.push(er[k]);
                    }
                }
            }
            let z_q = median_and_mad(&base_q)
                .filter(|_| q_row[w].is_finite())
                .map(|(m, s)| (q_row[w] - m).abs() / s)
                .unwrap_or(0.0);
            let z_e = e_row
                .and_then(|er| {
                    median_and_mad(&base_e)
                        .filter(|_| er[w].is_finite())
                        .map(|(m, s)| (er[w] - m).abs() / s)
                })
                .unwrap_or(0.0);
            z_mat[c][w] = z_q.max(z_e);
        }
    }

    // Sparse top-k channel ignition score per window.
    let k = cfg.top_k.max(1).min(n_rows.max(1));
    let mut global_z = vec![0.0_f64; n_win];
    for w in 0..n_win {
        let mut vals: Vec<f64> = (0..n_rows)
            .map(|c| z_mat[c][w])
            .filter(|v| v.is_finite())
            .collect();
        if vals.is_empty() {
            continue;
        }
        vals.sort_by(|a, b| b.total_cmp(a));
        let take = vals.len().min(k);
        global_z[w] = vals[..take].iter().sum::<f64>() / take as f64;
    }

    // Extract contiguous excursions >= z_threshold lasting >= min_consecutive windows.
    let mut raw_spans: Vec<(usize, usize)> = Vec::new();
    let mut w = 0;
    while w < n_win {
        if global_z[w] >= cfg.z_threshold {
            let s = w;
            while w < n_win && global_z[w] >= cfg.z_threshold {
                w += 1;
            }
            if w - s >= cfg.min_consecutive.max(1) {
                raw_spans.push((s, w - 1));
            }
        } else {
            w += 1;
        }
    }

    // Merge spans separated by less than merge_gap_s.
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (s, e) in raw_spans {
        if let Some(last) = spans.last_mut() {
            let gap = centers.get(s).copied().unwrap_or(0.0)
                - centers.get(last.1).copied().unwrap_or(0.0);
            if gap <= cfg.merge_gap_s {
                last.1 = e;
                continue;
            }
        }
        spans.push((s, e));
    }

    let look_w = ((5.0 / step_s).round() as usize).max(2);
    let mut transitions = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        let onset_s = centers.get(s).copied().unwrap_or(s as f64 * step_s);
        let end_s = centers.get(e).copied().unwrap_or(e as f64 * step_s);
        let (peak_w, peak_z) = (s..=e)
            .map(|idx| (idx, global_z[idx]))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((s, global_z[s]));
        let peak_s = centers.get(peak_w).copied().unwrap_or(onset_s);

        let w_lo = s.saturating_sub(look_w);
        let w_hi = (e + look_w).min(n_win.saturating_sub(1));
        let ch_thresh = (cfg.z_threshold * 0.85).max(2.5);
        let mut ch_ranks = Vec::new();
        for c in 0..n_rows {
            let mut first_w: Option<usize> = None;
            let mut ch_peak = 0.0_f64;
            for idx in w_lo..=w_hi {
                let zv = z_mat[c][idx];
                if zv.is_finite() {
                    if zv > ch_peak {
                        ch_peak = zv;
                    }
                    if first_w.is_none() && zv >= ch_thresh {
                        first_w = Some(idx);
                    }
                }
            }
            if let Some(fw) = first_w {
                let ch_onset = centers.get(fw).copied().unwrap_or(fw as f64 * step_s);
                let label = labels[c].clone();
                ch_ranks.push(ChannelOnsetRank {
                    channel_index: channels[c],
                    shaft: shaft_of(&label),
                    label,
                    latency_s: ch_onset - onset_s,
                    onset_s: ch_onset,
                    peak_z: ch_peak,
                });
            }
        }
        ch_ranks.sort_by(|a, b| {
            a.latency_s
                .total_cmp(&b.latency_s)
                .then_with(|| b.peak_z.total_cmp(&a.peak_z))
        });

        let mut by_shaft: BTreeMap<String, ShaftOnsetRank> = BTreeMap::new();
        for ch in &ch_ranks {
            by_shaft
                .entry(ch.shaft.clone())
                .and_modify(|entry| {
                    entry.active_contacts += 1;
                    if ch.latency_s < entry.earliest_latency_s {
                        entry.earliest_latency_s = ch.latency_s;
                        entry.lead_channel = ch.label.clone();
                    }
                    if ch.peak_z > entry.max_peak_z {
                        entry.max_peak_z = ch.peak_z;
                    }
                })
                .or_insert_with(|| ShaftOnsetRank {
                    shaft: ch.shaft.clone(),
                    earliest_latency_s: ch.latency_s,
                    lead_channel: ch.label.clone(),
                    active_contacts: 1,
                    max_peak_z: ch.peak_z,
                });
        }
        let mut shaft_ranking: Vec<ShaftOnsetRank> = by_shaft.into_values().collect();
        shaft_ranking.sort_by(|a, b| {
            a.earliest_latency_s
                .total_cmp(&b.earliest_latency_s)
                .then_with(|| b.max_peak_z.total_cmp(&a.max_peak_z))
        });

        let lead_channel = ch_ranks
            .first()
            .map(|c| c.label.clone())
            .unwrap_or_else(|| labels[0].clone());
        let lead_shaft = shaft_ranking
            .first()
            .map(|s| s.shaft.clone())
            .unwrap_or_else(|| shaft_of(&lead_channel));

        transitions.push(DetectedTransition {
            onset_s,
            end_s,
            peak_s,
            peak_z,
            lead_channel,
            lead_shaft,
            channel_ranking: ch_ranks,
            shaft_ranking,
        });
    }

    Ok(DetectReport {
        sample_rate_hz: rate,
        windows: n_win,
        baseline_windows,
        z_threshold: cfg.z_threshold,
        transitions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::open_matrix;
    use std::f64::consts::PI;

    #[test]
    fn causal_detector_finds_planted_transition_and_ranks_lead_shaft_first() {
        let fs = 200.0;
        let n = 8000; // 40 seconds
        let mut data = Vec::with_capacity(n * 4);
        for i in 0..n {
            let t = i as f64 / fs;
            // Baseline: 4 Hz slow rhythm on all 4 channels.
            // At t >= 25 s: LA1, LA2 jump to high-freq 28 Hz oscillation.
            // At t >= 29 s: G1, G2 join with a 4 s lag.
            let la_shift = if t >= 25.0 { 28.0 } else { 4.0 };
            let g_shift = if t >= 29.0 { 28.0 } else { 4.0 };
            let base = (2.0 * PI * 4.0 * t).sin();
            let la1 = (2.0 * PI * la_shift * t).sin() + 0.1 * base;
            let la2 = (2.0 * PI * la_shift * t + 0.3).sin() + 0.1 * base;
            let g1 = (2.0 * PI * g_shift * t).cos() + 0.1 * base;
            let g2 = (2.0 * PI * g_shift * t + 0.4).cos() + 0.1 * base;
            data.extend_from_slice(&[la1, la2, g1, g2]);
        }
        let reader = open_matrix(
            vec!["LA1".into(), "LA2".into(), "G1".into(), "G2".into()],
            fs,
            data,
        )
        .unwrap();
        let cfg = DetectConfig {
            window_length: 200,
            window_step: 100,
            baseline_s: 15.0,
            top_k: 2,
            z_threshold: 4.0,
            min_consecutive: 2,
            merge_gap_s: 5.0,
            mask_artifacts: false,
            ..Default::default()
        };
        let report = detect_reader_transitions(&*reader, &cfg).unwrap();
        assert!(!report.transitions.is_empty(), "expected transition");
        let first = &report.transitions[0];
        assert!(
            (first.onset_s - 25.0).abs() <= 2.5,
            "expected onset near 25s, got {}",
            first.onset_s
        );
        assert_eq!(first.lead_shaft, "LA");
    }
}
