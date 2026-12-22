//! Multi-subject group statistics joining DDALAB result documents (`ddalab.result/2`)
//! with BIDS `participants.tsv`, optional contact-to-ROI tables, and event annotations.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Deserializable subset of a `ddalab.result/2` JSON document (allowing `null` for NaN/masked values).
#[derive(Debug, Clone, Deserialize)]
pub struct GroupResultDoc {
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub window_centers_seconds: Vec<f64>,
    #[serde(default)]
    pub variants: Vec<GroupVariantDoc>,
    #[serde(default)]
    pub annotations: Vec<crate::io::Annotation>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GroupVariantDoc {
    pub id: String,
    #[serde(default)]
    pub row_labels: Vec<String>,
    #[serde(default)]
    pub matrix: Vec<Vec<Option<f64>>>,
    #[serde(default)]
    pub fit_error_matrix: Option<Vec<Vec<Option<f64>>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupConfig {
    /// Variant ID to aggregate (default `"ST"`).
    #[serde(default = "default_variant")]
    pub variant: String,
    /// Metric to aggregate: `"q"` (default) or `"fit_error"`.
    #[serde(default = "default_metric")]
    pub metric: String,
    /// Optional column name in `participants.tsv` to stratify subjects by.
    #[serde(default)]
    pub group_column: Option<String>,
    /// Optional annotation substring to restrict windows to event spans.
    #[serde(default)]
    pub event_label: Option<String>,
    /// Optional seconds before event onset when filtering by `event_label`.
    #[serde(default)]
    pub event_pre_s: f64,
    /// Optional seconds after event onset (used when annotation duration is 0).
    #[serde(default = "default_event_post")]
    pub event_post_s: f64,
    /// Number of subject-level permutations for two-group p-values (default 1000).
    #[serde(default = "default_permutations")]
    pub permutations: usize,
    /// Deterministic PRNG seed for permutation tests.
    #[serde(default = "default_seed")]
    pub seed: u64,
}

fn default_variant() -> String {
    "ST".to_string()
}
fn default_metric() -> String {
    "q".to_string()
}
fn default_event_post() -> f64 {
    2.0
}
fn default_permutations() -> usize {
    1000
}
fn default_seed() -> u64 {
    0xDD41_AB01
}

impl Default for GroupConfig {
    fn default() -> Self {
        Self {
            variant: default_variant(),
            metric: default_metric(),
            group_column: None,
            event_label: None,
            event_pre_s: 0.0,
            event_post_s: default_event_post(),
            permutations: default_permutations(),
            seed: default_seed(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubjectSummaryRow {
    pub subject: String,
    pub group: String,
    pub feature: String,
    pub value: f64,
    pub n_channels: usize,
    pub n_windows: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupBucketStats {
    pub group: String,
    pub n_subjects: usize,
    pub mean: f64,
    pub std: f64,
    pub median: f64,
    pub iqr: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureGroupResult {
    pub feature: String,
    pub groups: Vec<GroupBucketStats>,
    /// Difference in group means (`group[1].mean - group[0].mean`) when exactly 2 groups have >= 2 subjects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p_value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub q_value: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupReport {
    pub variant: String,
    pub metric: String,
    pub group_column: Option<String>,
    pub event_label: Option<String>,
    pub subjects_total: usize,
    pub groups: Vec<String>,
    pub features: Vec<FeatureGroupResult>,
    pub subject_rows: Vec<SubjectSummaryRow>,
}

/// Maps `(optional_subject, channel_label)` -> ROI name.
#[derive(Debug, Clone, Default)]
pub struct RoiMap {
    per_subject: BTreeMap<(String, String), String>,
    global: BTreeMap<String, String>,
}

impl RoiMap {
    pub fn parse_tsv(text: &str) -> Result<Self, String> {
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header = lines
            .next()
            .ok_or_else(|| "ROI map TSV is empty".to_string())?;
        let cols: Vec<String> = header
            .split('\t')
            .map(|c| c.trim().to_ascii_lowercase())
            .collect();
        let ch_idx = cols
            .iter()
            .position(|c| matches!(c.as_str(), "channel" | "contact" | "name" | "label"))
            .ok_or_else(|| {
                "ROI map TSV must include a 'channel' (or 'contact'/'name') column".to_string()
            })?;
        let roi_idx = cols
            .iter()
            .position(|c| matches!(c.as_str(), "roi" | "region" | "area" | "anatomical_region"))
            .ok_or_else(|| "ROI map TSV must include an 'roi' (or 'region') column".to_string())?;
        let sub_idx = cols
            .iter()
            .position(|c| matches!(c.as_str(), "subject" | "participant_id" | "sub"));

        let mut map = Self::default();
        for line in lines {
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() <= ch_idx.max(roi_idx) {
                continue;
            }
            let ch = fields[ch_idx].trim().to_ascii_lowercase();
            let roi = fields[roi_idx].trim().to_string();
            if ch.is_empty() || roi.is_empty() || roi.eq_ignore_ascii_case("n/a") {
                continue;
            }
            if let Some(si) = sub_idx {
                if let Some(sub) = fields.get(si).map(|s| s.trim()) {
                    if !sub.is_empty() && !sub.eq_ignore_ascii_case("n/a") {
                        map.per_subject.insert((sub.to_ascii_lowercase(), ch), roi);
                        continue;
                    }
                }
            }
            map.global.insert(ch, roi);
        }
        Ok(map)
    }

    pub fn lookup(&self, subject: &str, channel: &str) -> Option<&str> {
        let ch = channel.trim().to_ascii_lowercase();
        self.per_subject
            .get(&(subject.trim().to_ascii_lowercase(), ch.clone()))
            .or_else(|| self.global.get(&ch))
            .map(String::as_str)
    }
}

/// Parses a BIDS `participants.tsv` and returns `participant_id -> group_value` for `group_col`.
pub fn parse_participants_tsv(
    text: &str,
    group_col: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines
        .next()
        .ok_or_else(|| "participants.tsv is empty".to_string())?;
    let cols: Vec<&str> = header.split('\t').map(str::trim).collect();
    let id_idx = cols
        .iter()
        .position(|c| c.eq_ignore_ascii_case("participant_id"))
        .ok_or_else(|| "participants.tsv must have a 'participant_id' column".to_string())?;
    let grp_idx = cols
        .iter()
        .position(|c| c.eq_ignore_ascii_case(group_col))
        .ok_or_else(|| {
            format!(
                "column '{group_col}' not found in participants.tsv (available: {})",
                cols.join(", ")
            )
        })?;
    let mut out = BTreeMap::new();
    for line in lines {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() <= id_idx.max(grp_idx) {
            continue;
        }
        let pid = fields[id_idx].trim();
        let val = fields[grp_idx].trim();
        if !pid.is_empty() && !val.is_empty() && !val.eq_ignore_ascii_case("n/a") {
            out.insert(pid.to_string(), val.to_string());
        }
    }
    Ok(out)
}

/// Extracts `sub-<id>` from a path or falls back to the file stem.
pub fn subject_from_path(path: &str) -> String {
    for part in Path::new(path).components() {
        let s = part.as_os_str().to_string_lossy();
        if let Some(sub) = extract_sub_token(&s) {
            return sub;
        }
    }
    if let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) {
        if let Some(sub) = extract_sub_token(stem) {
            return sub;
        }
        return stem.to_string();
    }
    path.to_string()
}

fn extract_sub_token(text: &str) -> Option<String> {
    let idx = text.find("sub-")?;
    let rest = &text[idx..];
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .unwrap_or(rest.len());
    let token = &rest[..end];
    if token.len() > 4 {
        Some(token.to_string())
    } else {
        None
    }
}

/// Aggregates a list of `(subject_id, GroupResultDoc)` pairs into group-level statistics.
pub fn compute_group_report(
    entries: &[(String, GroupResultDoc)],
    participants: Option<&BTreeMap<String, String>>,
    roi_map: Option<&RoiMap>,
    cfg: &GroupConfig,
) -> Result<GroupReport, String> {
    if entries.is_empty() {
        return Err("no result documents supplied for group analysis".to_string());
    }

    let mut per_subject: BTreeMap<String, BTreeMap<String, (f64, usize, BTreeSet<String>)>> =
        BTreeMap::new();
    let mut subject_groups: BTreeMap<String, String> = BTreeMap::new();

    for (subject, doc) in entries {
        let group = match participants {
            Some(map) => match map.get(subject) {
                Some(g) => g.clone(),
                None => continue,
            },
            None => "all".to_string(),
        };
        subject_groups.insert(subject.clone(), group);

        let variant = doc
            .variants
            .iter()
            .find(|v| v.id.eq_ignore_ascii_case(&cfg.variant))
            .ok_or_else(|| {
                format!(
                    "subject '{subject}' result does not contain variant '{}'",
                    cfg.variant
                )
            })?;

        let matrix: &[Vec<Option<f64>>] = match cfg.metric.as_str() {
            "q" => &variant.matrix,
            "fit_error" => variant.fit_error_matrix.as_deref().ok_or_else(|| {
                format!(
                    "subject '{subject}' variant '{}' has no fit_error_matrix array",
                    cfg.variant
                )
            })?,
            other => {
                return Err(format!(
                    "unknown metric '{other}' (expected 'q' or 'fit_error')"
                ))
            }
        };

        let win_mask: Option<Vec<bool>> = cfg.event_label.as_ref().map(|needle| {
            let low = needle.to_ascii_lowercase();
            let spans: Vec<(f64, f64)> = doc
                .annotations
                .iter()
                .filter(|a| a.label.to_ascii_lowercase().contains(&low))
                .map(|a| {
                    let dur = if a.duration_s > 0.0 {
                        a.duration_s
                    } else {
                        cfg.event_post_s
                    };
                    (a.onset_s - cfg.event_pre_s, a.onset_s + dur)
                })
                .collect();
            doc.window_centers_seconds
                .iter()
                .map(|&t| spans.iter().any(|&(s, e)| t >= s && t <= e))
                .collect()
        });

        let sub_entry = per_subject.entry(subject.clone()).or_default();
        for (row_idx, row_vals) in matrix.iter().enumerate() {
            let label = variant
                .row_labels
                .get(row_idx)
                .map(String::as_str)
                .unwrap_or("ch");
            let feature = match roi_map {
                Some(map) => match map.lookup(subject, label) {
                    Some(roi) => roi.to_string(),
                    None => continue,
                },
                None => label.to_string(),
            };
            let mut sum = 0.0;
            let mut cnt = 0usize;
            for (w_idx, cell) in row_vals.iter().enumerate() {
                if let Some(mask) = &win_mask {
                    if !mask.get(w_idx).copied().unwrap_or(false) {
                        continue;
                    }
                }
                if let Some(v) = *cell {
                    if v.is_finite() {
                        sum += v;
                        cnt += 1;
                    }
                }
            }
            if cnt > 0 {
                let acc = sub_entry
                    .entry(feature)
                    .or_insert_with(|| (0.0, 0, BTreeSet::new()));
                acc.0 += sum;
                acc.1 += cnt;
                acc.2.insert(label.to_string());
            }
        }
    }

    let mut subject_rows = Vec::new();
    let mut by_feature: BTreeMap<String, BTreeMap<String, Vec<f64>>> = BTreeMap::new();
    let mut all_groups: BTreeSet<String> = BTreeSet::new();

    for (subject, feats) in &per_subject {
        let group = subject_groups
            .get(subject)
            .cloned()
            .unwrap_or_else(|| "all".to_string());
        all_groups.insert(group.clone());
        for (feature, (sum, n_win, chs)) in feats {
            if *n_win == 0 {
                continue;
            }
            let value = *sum / *n_win as f64;
            subject_rows.push(SubjectSummaryRow {
                subject: subject.clone(),
                group: group.clone(),
                feature: feature.clone(),
                value,
                n_channels: chs.len(),
                n_windows: *n_win,
            });
            by_feature
                .entry(feature.clone())
                .or_default()
                .entry(group.clone())
                .or_default()
                .push(value);
        }
    }

    let group_list: Vec<String> = all_groups.into_iter().collect();
    let mut features = Vec::with_capacity(by_feature.len());
    let mut raw_p_indices = Vec::new();
    let mut raw_p_values = Vec::new();
    let mut rng = SplitMix64::new(cfg.seed);

    for (feature, buckets) in by_feature {
        let mut group_stats = Vec::new();
        for g in &group_list {
            if let Some(vals) = buckets.get(g) {
                if !vals.is_empty() {
                    group_stats.push(summarize_bucket(g, vals));
                }
            }
        }
        let (diff, p_value) = if group_list.len() == 2 {
            let a = buckets.get(&group_list[0]).map(Vec::as_slice).unwrap_or(&[]);
            let b = buckets.get(&group_list[1]).map(Vec::as_slice).unwrap_or(&[]);
            if a.len() >= 2 && b.len() >= 2 {
                let d = mean(b) - mean(a);
                let p = two_sample_permutation_p(a, b, cfg.permutations, &mut rng);
                raw_p_indices.push(features.len());
                raw_p_values.push(p);
                (Some(d), Some(p))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        features.push(FeatureGroupResult {
            feature,
            groups: group_stats,
            diff,
            p_value,
            q_value: None,
        });
    }

    if !raw_p_values.is_empty() {
        let q_vals = benjamini_hochberg(&raw_p_values);
        for (idx, q) in raw_p_indices.into_iter().zip(q_vals) {
            features[idx].q_value = Some(q);
        }
    }

    Ok(GroupReport {
        variant: cfg.variant.clone(),
        metric: cfg.metric.clone(),
        group_column: cfg.group_column.clone(),
        event_label: cfg.event_label.clone(),
        subjects_total: subject_groups.len(),
        groups: group_list,
        features,
        subject_rows,
    })
}

/// Renders the per-subject summary rows as a tidy RFC-4180 CSV table.
pub fn subject_rows_to_csv(report: &GroupReport) -> String {
    let mut out = String::from("subject,group,feature,value,n_channels,n_windows\n");
    for row in &report.subject_rows {
        out.push_str(&format!(
            "{},{},{},{:.8},{},{}\n",
            csv_cell(&row.subject),
            csv_cell(&row.group),
            csv_cell(&row.feature),
            row.value,
            row.n_channels,
            row.n_windows,
        ));
    }
    out
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn mean(vals: &[f64]) -> f64 {
    vals.iter().sum::<f64>() / vals.len().max(1) as f64
}

fn summarize_bucket(group: &str, vals: &[f64]) -> GroupBucketStats {
    let n = vals.len();
    let m = mean(vals);
    let std = if n > 1 {
        let var: f64 = vals.iter().map(|&x| (x - m) * (x - m)).sum::<f64>() / (n - 1) as f64;
        var.sqrt()
    } else {
        0.0
    };
    let mut sorted = vals.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let med = percentile_sorted(&sorted, 0.5);
    let iqr = percentile_sorted(&sorted, 0.75) - percentile_sorted(&sorted, 0.25);
    GroupBucketStats {
        group: group.to_string(),
        n_subjects: n,
        mean: m,
        std,
        median: med,
        iqr,
    }
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let idx = p * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f64;
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

fn two_sample_permutation_p(a: &[f64], b: &[f64], perms: usize, rng: &mut SplitMix64) -> f64 {
    let obs = (mean(b) - mean(a)).abs();
    let mut pooled = Vec::with_capacity(a.len() + b.len());
    pooled.extend_from_slice(a);
    pooled.extend_from_slice(b);
    let na = a.len();
    let nb = b.len();
    let total_sum: f64 = pooled.iter().sum();
    let mut extreme = 0usize;
    let mut idx: Vec<usize> = (0..pooled.len()).collect();
    for _ in 0..perms {
        for i in 0..na {
            let j = i + (rng.next_u64() as usize % (pooled.len() - i));
            idx.swap(i, j);
        }
        let sum_a: f64 = idx[..na].iter().map(|&k| pooled[k]).sum();
        let sum_b = total_sum - sum_a;
        let diff = (sum_b / nb as f64 - sum_a / na as f64).abs();
        if diff >= obs - 1e-12 {
            extreme += 1;
        }
    }
    (extreme as f64 + 1.0) / (perms as f64 + 1.0)
}

pub fn benjamini_hochberg(p_values: &[f64]) -> Vec<f64> {
    let m = p_values.len();
    if m == 0 {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..m).collect();
    order.sort_by(|&i, &j| p_values[i].total_cmp(&p_values[j]));
    let mut q = vec![1.0_f64; m];
    let mut running = 1.0_f64;
    for (rev_rank, &orig_idx) in order.iter().enumerate().rev() {
        let rank = rev_rank + 1;
        let cand = (p_values[orig_idx] * m as f64 / rank as f64).min(1.0);
        running = running.min(cand);
        q[orig_idx] = running;
    }
    q
}

struct SplitMix64(u64);
impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_doc(labels: &[&str], vals: &[f64]) -> GroupResultDoc {
        let matrix: Vec<Vec<Option<f64>>> = vals
            .iter()
            .map(|&v| vec![Some(v), Some(v + 0.02), None, Some(v - 0.02)])
            .collect();
        GroupResultDoc {
            file_name: "test.edf".into(),
            window_centers_seconds: vec![0.5, 1.0, 1.5, 2.0],
            annotations: vec![],
            variants: vec![GroupVariantDoc {
                id: "ST".into(),
                row_labels: labels.iter().map(|s| s.to_string()).collect(),
                matrix,
                fit_error_matrix: None,
            }],
        }
    }

    #[test]
    fn aggregates_heterogeneous_patient_shafts_by_roi_with_group_fdr() {
        let participants_tsv = "participant_id\toutcome\n\
            sub-01\tgood\n\
            sub-02\tgood\n\
            sub-03\tgood\n\
            sub-04\tgood\n\
            sub-05\tgood\n\
            sub-06\tpoor\n\
            sub-07\tpoor\n\
            sub-08\tpoor\n\
            sub-09\tpoor\n\
            sub-10\tpoor\n";
        let participants = parse_participants_tsv(participants_tsv, "outcome").unwrap();

        let roi_tsv = "subject\tchannel\troi\n\
            sub-01\tLA1\thippocampus\n\
            sub-01\tLC1\tcortex\n\
            sub-02\tLH1\thippocampus\n\
            sub-02\tLT1\tcortex\n\
            sub-03\tRA1\thippocampus\n\
            sub-03\tRC1\tcortex\n\
            sub-04\tRH1\thippocampus\n\
            sub-04\tRT1\tcortex\n\
            sub-05\tLA2\thippocampus\n\
            sub-05\tLC2\tcortex\n\
            sub-06\tLA1\thippocampus\n\
            sub-06\tLC1\tcortex\n\
            sub-07\tLH1\thippocampus\n\
            sub-07\tLT1\tcortex\n\
            sub-08\tRA1\thippocampus\n\
            sub-08\tRC1\tcortex\n\
            sub-09\tRH1\thippocampus\n\
            sub-09\tRT1\tcortex\n\
            sub-10\tLA2\thippocampus\n\
            sub-10\tLC2\tcortex\n";
        let roi_map = RoiMap::parse_tsv(roi_tsv).unwrap();

        let entries = vec![
            ("sub-01".into(), fake_doc(&["LA1", "LC1"], &[0.10, 0.50])),
            ("sub-02".into(), fake_doc(&["LH1", "LT1"], &[0.12, 0.52])),
            ("sub-03".into(), fake_doc(&["RA1", "RC1"], &[0.09, 0.48])),
            ("sub-04".into(), fake_doc(&["RH1", "RT1"], &[0.11, 0.51])),
            ("sub-05".into(), fake_doc(&["LA2", "LC2"], &[0.13, 0.49])),
            ("sub-06".into(), fake_doc(&["LA1", "LC1"], &[0.92, 0.49])),
            ("sub-07".into(), fake_doc(&["LH1", "LT1"], &[0.89, 0.51])),
            ("sub-08".into(), fake_doc(&["RA1", "RC1"], &[0.95, 0.50])),
            ("sub-09".into(), fake_doc(&["RH1", "RT1"], &[0.91, 0.52])),
            ("sub-10".into(), fake_doc(&["LA2", "LC2"], &[0.94, 0.48])),
        ];

        let cfg = GroupConfig {
            group_column: Some("outcome".into()),
            permutations: 2000,
            ..Default::default()
        };
        let report =
            compute_group_report(&entries, Some(&participants), Some(&roi_map), &cfg).unwrap();
        assert_eq!(report.subjects_total, 10);
        assert_eq!(report.groups, vec!["good", "poor"]);
        let hip = report
            .features
            .iter()
            .find(|f| f.feature == "hippocampus")
            .unwrap();
        let ctx = report
            .features
            .iter()
            .find(|f| f.feature == "cortex")
            .unwrap();
        assert!(hip.q_value.unwrap() < 0.05, "hip q={:?}", hip.q_value);
        assert!(ctx.q_value.unwrap() > 0.2, "ctx q={:?}", ctx.q_value);
    }
}
