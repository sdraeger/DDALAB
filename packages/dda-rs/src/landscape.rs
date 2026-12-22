//! Fast 2D delay-space landscape (`tau1` vs `tau2`) for interactive delay selection:
//! sweeps all delay pairs `delay_min <= tau1 < tau2 <= delay_max`, grouping by `max_delay = tau2`
//! so `PreparedWindow`s are built only once per `tau2` and solved with the fast Gram+Cholesky ST path.

use crate::engine::{
    analysis_window_count,
    dataset::AnalysisBounds,
    model::ModelSpec,
    normal_equations::{solve_window_fast_cpu, Layout},
    regression_batch::BasicJobs,
    window::{ColumnDataset, PreparedWindow},
};
use crate::error::{DDAError, Result};
use crate::io::Reader;
use crate::preprocessing::{filtfilt_channel, validate_preprocessing, FilterSpec};
use crate::profiling::Instant;
use crate::types::{
    AlgorithmSelection, DDARequest, DelayParameters, ModelParameters, PreprocessingOptions,
    TimeRange, WindowParameters,
};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Objective used to pick `best_pair` across the 2D delay grid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandscapeObjective {
    /// Minimize mean ST fit error `rho` (default).
    #[default]
    MinFitError,
    /// Maximize nonlinear gain `mean_rho(AR(1) linear surrogate) - mean_rho(observed)`.
    SurrogateGain,
    /// Maximize Cohen's d separation in ST `a1` between `[start, end]` and `[contrast_start, contrast_end]`.
    Contrast,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelayLandscapeRequest {
    pub channels: Vec<usize>,
    pub start_sample: u64,
    pub end_sample: u64,
    pub window_length: u32,
    pub window_step: u32,
    #[serde(default = "default_dm")]
    pub dm: u32,
    #[serde(default = "default_order")]
    pub order: u32,
    #[serde(default = "default_terms")]
    pub model_terms: Vec<i32>,
    #[serde(default = "default_delay_min")]
    pub delay_min: i32,
    #[serde(default = "default_delay_max")]
    pub delay_max: i32,
    #[serde(default)]
    pub preprocessing_options: PreprocessingOptions,
    #[serde(default)]
    pub sampling_rate: Option<f64>,
    #[serde(default)]
    pub objective: LandscapeObjective,
    #[serde(default)]
    pub contrast_start_sample: Option<u64>,
    #[serde(default)]
    pub contrast_end_sample: Option<u64>,
}

fn default_dm() -> u32 {
    4
}
fn default_order() -> u32 {
    4
}
fn default_terms() -> Vec<i32> {
    vec![1, 2, 10]
}
fn default_delay_min() -> i32 {
    1
}
fn default_delay_max() -> i32 {
    20
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelayLandscapeResult {
    pub delays: Vec<i32>,
    /// `[i][j]` mean ST fit error `rho` for `(delays[i], delays[j])` when `i < j`, `NaN` otherwise.
    pub mean_fit_error: Vec<Vec<f64>>,
    /// `[i][j]` mean ST first coefficient `a1` for `(delays[i], delays[j])` when `i < j`, `NaN` otherwise.
    pub mean_q: Vec<Vec<f64>>,
    pub best_pair: [i32; 2],
    pub min_fit_error: f64,
    pub windows: usize,
    pub elapsed_ms: f64,
    #[serde(default)]
    pub objective: LandscapeObjective,
    /// `[i][j]` objective score when `objective != MinFitError` (higher is better).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_matrix: Option<Vec<Vec<f64>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_score: Option<f64>,
}

/// Generates a deterministic AR(1) Gaussian linear surrogate matching each channel's mean, variance, and lag-1 autocorrelation.
fn ar1_surrogate_columns(columns: &[Vec<f64>], seed: u64) -> Vec<Vec<f64>> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut next_normal = || -> f64 {
        let u1: f64 = rng.gen_range(1e-12..1.0);
        let u2: f64 = rng.gen_range(0.0..1.0);
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    };
    columns
        .iter()
        .map(|ch| {
            let n = ch.len();
            if n < 3 {
                return ch.clone();
            }
            let finite: Vec<f64> = ch.iter().copied().filter(|v| v.is_finite()).collect();
            if finite.len() < 3 {
                return ch.clone();
            }
            let mean = finite.iter().sum::<f64>() / finite.len() as f64;
            let var = finite
                .iter()
                .map(|&v| (v - mean).powi(2))
                .sum::<f64>()
                / finite.len() as f64;
            let sd = var.sqrt().max(1e-12);
            let mut cov1 = 0.0;
            let mut denom = 0.0;
            for w in ch.windows(2) {
                if w[0].is_finite() && w[1].is_finite() {
                    let a = w[0] - mean;
                    let b = w[1] - mean;
                    cov1 += a * b;
                    denom += a * a;
                }
            }
            let phi = if denom > 1e-24 {
                (cov1 / denom).clamp(-0.995, 0.995)
            } else {
                0.0
            };
            let innov_sd = (1.0 - phi * phi).max(1e-6).sqrt() * sd;
            let mut out = Vec::with_capacity(n);
            let mut prev = sd * next_normal();
            out.push(mean + prev);
            for _ in 1..n {
                prev = phi * prev + innov_sd * next_normal();
                out.push(mean + prev);
            }
            out
        })
        .collect()
}

fn filter_columns_in_place(columns: &mut [Vec<f64>], req: &DelayLandscapeRequest, fallback_rate: Option<f64>) -> Result<()> {
    let spec = FilterSpec::from_options(&req.preprocessing_options);
    if !spec.is_active() {
        return Ok(());
    }
    let rate = req.sampling_rate.or(fallback_rate);
    validate_preprocessing(&req.preprocessing_options, rate)?;
    let fs = rate.unwrap();
    for ch in columns.iter_mut() {
        filtfilt_channel(ch, spec, fs);
    }
    Ok(())
}

pub fn compute_reader_delay_landscape(
    reader: &dyn Reader,
    req: &DelayLandscapeRequest,
) -> Result<DelayLandscapeResult> {
    let info = reader.info();
    let analysis = info.analysis_channels();
    if req.channels.is_empty() {
        return Err(DDAError::InvalidParameter(
            "delay landscape needs at least one channel".to_string(),
        ));
    }
    let rec_channels: Vec<usize> = req
        .channels
        .iter()
        .map(|&c| {
            analysis.get(c).copied().ok_or_else(|| {
                DDAError::InvalidParameter(format!(
                    "channel {c} out of range for {} analysis channels",
                    analysis.len()
                ))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let start = req.start_sample.min(info.sample_count);
    let end = req.end_sample.min(info.sample_count);
    if end <= start {
        return Err(DDAError::InvalidParameter(
            "delay landscape time range is empty".to_string(),
        ));
    }
    let mut columns = reader.read_columns(&rec_channels, start, (end - start) as usize)?;
    let mut eff_req = req.clone();
    if eff_req.sampling_rate.is_none() {
        eff_req.sampling_rate = Some(info.sample_rate_hz);
    }
    filter_columns_in_place(&mut columns, &eff_req, Some(info.sample_rate_hz))?;

    let contrast_cols = if eff_req.objective == LandscapeObjective::Contrast {
        if let (Some(cs), Some(ce)) = (eff_req.contrast_start_sample, eff_req.contrast_end_sample) {
            let cs = cs.min(info.sample_count);
            let ce = ce.min(info.sample_count);
            if ce <= cs {
                return Err(DDAError::InvalidParameter(
                    "contrast time range is empty".to_string(),
                ));
            }
            let mut c = reader.read_columns(&rec_channels, cs, (ce - cs) as usize)?;
            filter_columns_in_place(&mut c, &eff_req, Some(info.sample_rate_hz))?;
            Some(c)
        } else {
            None
        }
    } else {
        None
    };

    eff_req.preprocessing_options = PreprocessingOptions::default();
    compute_columns_delay_landscape_with_contrast(&columns, contrast_cols.as_deref(), &eff_req)
}

pub fn compute_columns_delay_landscape(
    columns: &[Vec<f64>],
    req: &DelayLandscapeRequest,
) -> Result<DelayLandscapeResult> {
    let mut cols = columns.to_vec();
    filter_columns_in_place(&mut cols, req, req.sampling_rate)?;
    let mut eff_req = req.clone();
    eff_req.preprocessing_options = PreprocessingOptions::default();
    compute_columns_delay_landscape_with_contrast(&cols, None, &eff_req)
}

fn sweep_columns_stats(
    columns: &[Vec<f64>],
    req: &DelayLandscapeRequest,
    delays: &[i32],
) -> Result<(usize, Vec<Vec<(f64, f64, f64)>>)> {
    let channels = columns.len();
    let rows = columns.first().map_or(0, Vec::len);
    let n_d = delays.len();
    let col_ds = ColumnDataset::from_columns(columns.to_vec(), 0, rows, req.dm as usize);
    let bounds = AnalysisBounds {
        start: 0,
        len: col_ds.rows,
    };

    let make_model = |tau1: i32, tau2: i32| -> Result<ModelSpec> {
        let dda_req = DDARequest {
            file_path: String::new(),
            channels: Some((0..channels).collect()),
            time_range: TimeRange {
                start: 0.0,
                end: rows.saturating_sub(1) as f64,
            },
            preprocessing_options: PreprocessingOptions::default(),
            algorithm_selection: AlgorithmSelection {
                enabled_variants: vec!["ST".to_string()],
                select_mask: None,
            },
            window_parameters: WindowParameters {
                window_length: req.window_length,
                window_step: req.window_step,
                ct_window_length: None,
                ct_window_step: None,
            },
            delay_parameters: DelayParameters {
                delays: vec![tau1, tau2],
            },
            ct_channel_pairs: None,
            cd_channel_pairs: None,
            model_parameters: Some(ModelParameters {
                dm: req.dm,
                order: req.order,
                nr_tau: 2,
            }),
            model_terms: Some(req.model_terms.clone()),
            variant_configs: None,
            sampling_rate: None,
        };
        ModelSpec::from_request(&dda_req)
    };

    // Group all pairs `(i, j)` with `i < j` by `j` (so `max_delay = delays[j]` is prepared ONCE per column `j`).
    let eval_j = |j: usize| -> Result<(usize, usize, Vec<(usize, f64, f64, f64)>)> {
        let tau2 = delays[j];
        let first_model = make_model(delays[0], tau2)?;
        let n_win = analysis_window_count(&bounds, &first_model)?;
        let windows: Vec<PreparedWindow> = (0..n_win)
            .map(|w| col_ds.prepare_window(w * req.window_step as usize, &first_model))
            .collect::<Result<Vec<_>>>()?;
        let all_ch: Vec<usize> = (0..channels).collect();
        let jobs = BasicJobs {
            channel_count: channels,
            st_channels: &all_ch,
            ct_groups: &[],
            de_groups: &[],
            cd_pairs: &[],
            sy_pairs: &[],
        };
        let layout = Layout::new(&jobs, first_model.primary_terms.len());
        let mut col_results = Vec::with_capacity(j);
        for i in 0..j {
            let model = if i == 0 {
                first_model.clone()
            } else {
                make_model(delays[i], tau2)?
            };
            let mut err_sum = 0.0_f64;
            let mut err_cnt = 0usize;
            let mut q_sum = 0.0_f64;
            let mut q_sq_sum = 0.0_f64;
            let mut q_cnt = 0usize;
            for win in &windows {
                let sol = solve_window_fast_cpu(win, &layout, &jobs, &model);
                for block in sol.st.iter().flatten() {
                    if block.rmse.is_finite() {
                        err_sum += block.rmse;
                        err_cnt += 1;
                    }
                    if let Some(&q0) = block.coefficients.first() {
                        if q0.is_finite() {
                            q_sum += q0;
                            q_sq_sum += q0 * q0;
                            q_cnt += 1;
                        }
                    }
                }
            }
            let mean_err = if err_cnt > 0 {
                err_sum / err_cnt as f64
            } else {
                f64::NAN
            };
            let (mean_q, var_q) = if q_cnt > 0 {
                let m = q_sum / q_cnt as f64;
                let v = (q_sq_sum / q_cnt as f64 - m * m).max(0.0);
                (m, v)
            } else {
                (f64::NAN, f64::NAN)
            };
            col_results.push((i, mean_err, mean_q, var_q));
        }
        Ok((j, n_win, col_results))
    };

    #[cfg(not(target_arch = "wasm32"))]
    let per_j: Vec<(usize, usize, Vec<(usize, f64, f64, f64)>)> = (1..n_d)
        .into_par_iter()
        .map(eval_j)
        .collect::<Result<Vec<_>>>()?;
    #[cfg(target_arch = "wasm32")]
    let per_j: Vec<(usize, usize, Vec<(usize, f64, f64, f64)>)> = (1..n_d)
        .map(eval_j)
        .collect::<Result<Vec<_>>>()?;

    let mut stats = vec![vec![(f64::NAN, f64::NAN, f64::NAN); n_d]; n_d];
    let mut windows_out = 0usize;
    for (j, n_win, entries) in per_j {
        if windows_out == 0 {
            windows_out = n_win;
        }
        for (i, err, q, vq) in entries {
            stats[i][j] = (err, q, vq);
        }
    }
    Ok((windows_out, stats))
}

pub fn compute_columns_delay_landscape_with_contrast(
    columns: &[Vec<f64>],
    contrast_columns: Option<&[Vec<f64>]>,
    req: &DelayLandscapeRequest,
) -> Result<DelayLandscapeResult> {
    let started = Instant::now();
    if req.delay_min < 1 || req.delay_max <= req.delay_min || req.delay_max - req.delay_min > 60 {
        return Err(DDAError::InvalidParameter(format!(
            "delay range [{}, {}] must satisfy 1 <= min < max <= min + 60",
            req.delay_min, req.delay_max
        )));
    }
    let channels = columns.len();
    let rows = columns.first().map_or(0, Vec::len);
    if channels == 0 || rows == 0 {
        return Err(DDAError::InvalidParameter(
            "delay landscape input is empty".to_string(),
        ));
    }

    let delays: Vec<i32> = (req.delay_min..=req.delay_max).collect();
    let n_d = delays.len();

    let (windows_out, stats_a) = match req.objective {
        LandscapeObjective::Contrast if contrast_columns.is_none() => {
            let mid = rows / 2;
            let first_half: Vec<Vec<f64>> = columns.iter().map(|c| c[..mid].to_vec()).collect();
            sweep_columns_stats(&first_half, req, &delays)?
        }
        _ => sweep_columns_stats(columns, req, &delays)?,
    };

    let stats_b = match req.objective {
        LandscapeObjective::MinFitError => None,
        LandscapeObjective::SurrogateGain => {
            let surr = ar1_surrogate_columns(columns, 0x5EED_DDA1);
            Some(sweep_columns_stats(&surr, req, &delays)?.1)
        }
        LandscapeObjective::Contrast => {
            if let Some(c) = contrast_columns {
                Some(sweep_columns_stats(c, req, &delays)?.1)
            } else {
                let mid = rows / 2;
                let second_half: Vec<Vec<f64>> = columns.iter().map(|c| c[mid..].to_vec()).collect();
                Some(sweep_columns_stats(&second_half, req, &delays)?.1)
            }
        }
    };

    let mut mean_fit_error = vec![vec![f64::NAN; n_d]; n_d];
    let mut mean_q = vec![vec![f64::NAN; n_d]; n_d];
    let mut score_matrix = (req.objective != LandscapeObjective::MinFitError)
        .then(|| vec![vec![f64::NAN; n_d]; n_d]);
    let mut best_pair = [delays[0], delays[1]];
    let mut min_fit_error = f64::INFINITY;
    let mut best_score = f64::NEG_INFINITY;

    for i in 0..n_d {
        for j in (i + 1)..n_d {
            let (err_a, q_a, var_a) = stats_a[i][j];
            mean_fit_error[i][j] = err_a;
            mean_q[i][j] = q_a;
            if err_a.is_finite() && err_a < min_fit_error {
                min_fit_error = err_a;
                if req.objective == LandscapeObjective::MinFitError {
                    best_pair = [delays[i], delays[j]];
                }
            }
            if let (Some(ref sb), Some(ref mut sm)) = (&stats_b, &mut score_matrix) {
                let (err_b, q_b, var_b) = sb[i][j];
                let score = match req.objective {
                    LandscapeObjective::SurrogateGain => {
                        if err_a.is_finite() && err_b.is_finite() {
                            err_b - err_a
                        } else {
                            f64::NAN
                        }
                    }
                    LandscapeObjective::Contrast => {
                        if q_a.is_finite() && q_b.is_finite() && var_a.is_finite() && var_b.is_finite() {
                            let pooled = (0.5 * (var_a + var_b)).sqrt().max(1e-9);
                            (q_b - q_a).abs() / pooled
                        } else {
                            f64::NAN
                        }
                    }
                    LandscapeObjective::MinFitError => f64::NAN,
                };
                sm[i][j] = score;
                if score.is_finite() && score > best_score {
                    best_score = score;
                    best_pair = [delays[i], delays[j]];
                }
            }
        }
    }

    Ok(DelayLandscapeResult {
        delays,
        mean_fit_error,
        mean_q,
        best_pair,
        min_fit_error: if min_fit_error.is_finite() {
            min_fit_error
        } else {
            f64::NAN
        },
        windows: windows_out,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        objective: req.objective,
        score_matrix,
        best_score: (req.objective != LandscapeObjective::MinFitError && best_score.is_finite())
            .then_some(best_score),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    #[test]
    fn delay_landscape_sweeps_upper_triangle_and_finds_best_pair() {
        let n = 2000;
        let ch0: Vec<f64> = (0..n)
            .map(|i| (2.0 * PI * 0.03 * i as f64).sin() + 0.3 * (2.0 * PI * 0.07 * i as f64).cos())
            .collect();
        let ch1: Vec<f64> = (0..n)
            .map(|i| (2.0 * PI * 0.05 * i as f64).cos() + 0.2 * (2.0 * PI * 0.11 * i as f64).sin())
            .collect();
        let req = DelayLandscapeRequest {
            channels: vec![0, 1],
            start_sample: 0,
            end_sample: n as u64,
            window_length: 400,
            window_step: 200,
            dm: 4,
            order: 4,
            model_terms: vec![1, 2, 10],
            delay_min: 1,
            delay_max: 12,
            preprocessing_options: PreprocessingOptions::default(),
            sampling_rate: None,
            objective: LandscapeObjective::MinFitError,
            contrast_start_sample: None,
            contrast_end_sample: None,
        };
        let res = compute_columns_delay_landscape(&[ch0.clone(), ch1.clone()], &req).unwrap();
        assert_eq!(res.delays.len(), 12);
        assert!(res.min_fit_error.is_finite() && res.min_fit_error > 0.0);
        assert!(res.best_pair[0] < res.best_pair[1]);
        assert!(res.mean_fit_error[0][1].is_finite());
        assert!(res.mean_fit_error[1][0].is_nan());

        let mut surr_req = req.clone();
        surr_req.objective = LandscapeObjective::SurrogateGain;
        let surr_res = compute_columns_delay_landscape(&[ch0.clone(), ch1.clone()], &surr_req).unwrap();
        assert!(surr_res.score_matrix.is_some());
        assert!(surr_res.best_score.is_some());

        let mut contrast_req = req;
        contrast_req.objective = LandscapeObjective::Contrast;
        let contrast_res = compute_columns_delay_landscape(&[ch0, ch1], &contrast_req).unwrap();
        assert!(contrast_res.score_matrix.is_some());
        assert!(contrast_res.best_score.is_some());
    }
}
