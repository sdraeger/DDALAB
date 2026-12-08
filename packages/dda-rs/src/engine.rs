pub(crate) mod dataset;
#[cfg(all(feature = "cuda", target_os = "linux"))]
mod gpu;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
mod gpu_sums;
pub(crate) mod model;
pub(crate) mod normal_equations;
pub(crate) mod regression_batch;
mod solver;
pub(crate) mod variant_config;
pub(crate) mod window;

#[cfg(test)]
mod tests;

use crate::ccd_stats::{legacy_rmse_gain_from_rmse, log_mse_ratio_from_rmse, partial_r2_from_rmse};
use crate::error::{DDAError, Result};
use crate::profiling::Instant;
use crate::types::{CcdConditioningStrategy, DDARequest, DDAResult, VariantResult};
use crate::variants::Variant;
use dataset::{AnalysisBounds, MatrixDataset};
use model::ModelSpec;
use rayon::prelude::*;
use regression_batch::{solve_basic_windows, BasicJobs, BasicSolver, MAX_WINDOWS_PER_BATCH};
use serde::{Deserialize, Serialize};
use solver::{
    bic_like_score, build_channel_regression_window_with_inputs, circular_shift_series,
    compute_de_value, empirical_significance_confidence, greedy_sparse_unique_improvements_cached,
    solve_channel_with_inputs, solve_channel_with_surrogate_inputs, solve_channels_parallel,
    solve_temporally_regularized_windows, solve_zipped_parallel, synchronization_value,
};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use uuid::Uuid;
use variant_config::{
    collect_analysis_channels, labels_for_channels, labels_for_groups, labels_for_pairs,
    labels_for_sy, resolve_ccd_candidate_channels, resolve_ccd_conditioning_strategy,
    resolve_ccd_max_active_sources, resolve_ccd_pairs, resolve_ccd_surrogate_shifts,
    resolve_ccd_temporal_lambda, resolve_cd_pairs, resolve_ct_groups, resolve_de_groups,
    resolve_sy_pairs, resolve_variant_selected_channels, VariantMode,
};
use window::{ColumnDataset, PreparedWindow};

pub(crate) const PARALLEL_BATCH_MIN_LEN: usize = 4;
const CCD_NORMALIZED_EPSILON: f64 = 1e-12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComputeDevice {
    #[default]
    Cpu,
    Cuda(usize),
    /// Any graphics card through wgpu, by its index in `available_gpu_devices`.
    Gpu(usize),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CudaDeviceInfo {
    pub index: usize,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GpuDeviceInfo {
    pub index: usize,
    pub name: String,
    pub backend: String,
}

/// The graphics cards `ComputeDevice::Gpu` reaches, in index order; empty without the `gpu` feature.
pub fn available_gpu_devices() -> Vec<GpuDeviceInfo> {
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    {
        gpu_sums::available_devices()
    }
    #[cfg(not(all(feature = "gpu", not(target_arch = "wasm32"))))]
    {
        Vec::new()
    }
}

pub fn available_cuda_devices() -> Vec<CudaDeviceInfo> {
    #[cfg(all(feature = "cuda", target_os = "linux"))]
    {
        gpu::available_devices()
    }
    #[cfg(not(all(feature = "cuda", target_os = "linux")))]
    {
        Vec::new()
    }
}

/// The matrix of `samples`, with every channel index of `request` checked against its columns, so that a bad index
/// is an error here instead of a panic in a worker.
fn checked_dataset<'a>(
    request: &DDARequest,
    samples: &'a [Vec<f64>],
    channel_labels: Option<&[String]>,
) -> Result<MatrixDataset<'a>> {
    let dataset = MatrixDataset::new(samples, channel_labels)?;
    crate::blocks::validate_request(request, dataset.cols)?;
    Ok(dataset)
}

impl ComputeDevice {
    fn is_gpu(self) -> bool {
        matches!(self, Self::Cuda(_) | Self::Gpu(_))
    }
}

impl FromStr for ComputeDevice {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let value = value.trim().to_ascii_lowercase();
        if value == "cpu" {
            return Ok(Self::Cpu);
        }
        let expected =
            || format!("Unsupported device '{value}'; expected cpu, gpu, gpu:N, cuda, or cuda:N");
        match value.split_once(':') {
            None if value == "cuda" => Ok(Self::Cuda(0)),
            None if value == "gpu" => Ok(Self::Gpu(0)),
            Some(("cuda", index)) => index.parse().map(Self::Cuda).map_err(|_| expected()),
            Some(("gpu", index)) => index.parse().map(Self::Gpu).map_err(|_| expected()),
            _ => Err(expected()),
        }
    }
}

impl fmt::Display for ComputeDevice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cpu => formatter.write_str("cpu"),
            Self::Cuda(0) => formatter.write_str("cuda"),
            Self::Cuda(index) => write!(formatter, "cuda:{index}"),
            Self::Gpu(0) => formatter.write_str("gpu"),
            Self::Gpu(index) => write!(formatter, "gpu:{index}"),
        }
    }
}

/// How far a run is: windows done of the run's windows, reported for the first and last window and at most every
/// 125 ms between.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PureRustProgress {
    pub window_index: usize,
    pub total_windows: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CcdConditioningInspection {
    pub pairs: Vec<[usize; 2]>,
    pub conditioning_sets: Vec<Vec<usize>>,
    pub candidate_channels: Vec<usize>,
    pub strategy: CcdConditioningStrategy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CcdConditioningSubsetProfile {
    pub pair: [usize; 2],
    pub confounds: Vec<usize>,
    pub bic_like_score: f64,
    pub mean_rmse: f64,
    pub window_bic_scores: Vec<f64>,
    pub window_rmses: Vec<f64>,
}

/// Runs `request` on `samples` (rows of channels, labelled `channel_labels`) on the CPU.
pub fn run_request_on_matrix(
    request: &DDARequest,
    samples: &[Vec<f64>],
    channel_labels: Option<&[String]>,
) -> Result<DDAResult> {
    run_request_on_device(request, samples, channel_labels, ComputeDevice::Cpu, None)
}

/// Precomputed basic-flavor solutions (e.g. from browser WebGPU via `blocks::GpuBlockJob`).
pub(crate) struct ExternalGpuBasic {
    pub(crate) solutions: Vec<regression_batch::WindowSolutions>,
    pub(crate) problems: usize,
    pub(crate) cpu_fallbacks: usize,
}

/// Owned basic-flavor job specification resolved identically to `Runner::run`.
pub(crate) struct ResolvedBasicPlan {
    pub(crate) channel_count: usize,
    pub(crate) st_channels: Vec<usize>,
    pub(crate) ct_groups: Vec<Vec<usize>>,
    pub(crate) de_groups: Vec<Vec<usize>>,
    pub(crate) cd_pairs: Vec<[usize; 2]>,
    pub(crate) sy_pairs: Vec<[usize; 2]>,
}

impl ResolvedBasicPlan {
    pub(crate) fn as_jobs(&self) -> BasicJobs<'_> {
        BasicJobs {
            channel_count: self.channel_count,
            st_channels: &self.st_channels,
            ct_groups: &self.ct_groups,
            de_groups: &self.de_groups,
            cd_pairs: &self.cd_pairs,
            sy_pairs: &self.sy_pairs,
        }
    }
}

pub(crate) fn resolve_basic_plan(request: &DDARequest, cols: usize) -> ResolvedBasicPlan {
    let variant_mode = VariantMode::from_request(request);
    let st_channels = resolve_variant_selected_channels(request, cols, "ST");
    let de_channels = resolve_variant_selected_channels(request, cols, "DE");
    let sy_channels = resolve_variant_selected_channels(request, cols, "SY");
    let ct_groups = resolve_ct_groups(request, cols);
    let de_groups = resolve_de_groups(request, cols, &de_channels);
    let cd_pairs = resolve_cd_pairs(request, cols);
    let ccd_pairs = resolve_ccd_pairs(request, cols);
    let ccd_candidate_channels = resolve_ccd_candidate_channels(request, cols);
    let sy_pairs = resolve_sy_pairs(&sy_channels);
    let analysis_channels = collect_analysis_channels(
        &st_channels,
        &ct_groups,
        &de_groups,
        &cd_pairs,
        &ccd_pairs,
        &ccd_candidate_channels,
    );
    let enabled_st = variant_mode.st_enabled;
    let enabled_ct = variant_mode.ct_enabled;
    let enabled_cd = variant_mode.cd_enabled;
    let enabled_de = variant_mode.de_enabled;
    let enabled_sy = variant_mode.sy_mode > 0 && !sy_pairs.is_empty();
    ResolvedBasicPlan {
        channel_count: cols,
        st_channels: if enabled_st || enabled_cd || enabled_de {
            analysis_channels
        } else {
            Vec::new()
        },
        ct_groups: if enabled_ct { ct_groups } else { Vec::new() },
        de_groups: if enabled_de { de_groups } else { Vec::new() },
        cd_pairs: if enabled_cd { cd_pairs } else { Vec::new() },
        sy_pairs: if enabled_sy { sy_pairs } else { Vec::new() },
    }
}

/// `run_request_on_matrix` on `device`, telling `on_progress` how many windows are done.
pub fn run_request_on_device(
    request: &DDARequest,
    samples: &[Vec<f64>],
    channel_labels: Option<&[String]>,
    device: ComputeDevice,
    on_progress: Option<&mut dyn FnMut(&PureRustProgress)>,
) -> Result<DDAResult> {
    Runner { device }.run(request, samples, channel_labels, on_progress, None)
}

/// Runs `request` directly on channel-major `columns[channel][sample]` without row-major allocation or transpose.
pub fn run_request_on_columns(
    request: &DDARequest,
    columns: Vec<Vec<f64>>,
    channel_labels: Option<&[String]>,
    device: ComputeDevice,
    on_progress: Option<&mut dyn FnMut(&PureRustProgress)>,
) -> Result<DDAResult> {
    Runner { device }.run_columns(request, columns, channel_labels, on_progress)
}

/// Runs `request` on `samples` using already-solved basic-flavor windows (used by `blocks::GpuBlockJob::finish`).
pub(crate) fn run_request_with_precomputed_basic(
    request: &DDARequest,
    samples: &[Vec<f64>],
    channel_labels: Option<&[String]>,
    precomputed: ExternalGpuBasic,
) -> Result<DDAResult> {
    Runner {
        device: ComputeDevice::Cpu,
    }
    .run(request, samples, channel_labels, None, Some(precomputed))
}

/// The conditioning set the request's CCD strategy picks for each of its CCD pairs.
pub fn inspect_ccd_conditioning_sets_on_matrix(
    request: &DDARequest,
    samples: &[Vec<f64>],
    channel_labels: Option<&[String]>,
) -> Result<CcdConditioningInspection> {
    let dataset = checked_dataset(request, samples, channel_labels)?;
    let model = ModelSpec::from_request(request)?;
    let bounds = AnalysisBounds::from_request(request, dataset.rows)?;
    let ccd_pairs = resolve_ccd_pairs(request, dataset.cols);
    let strategy = resolve_ccd_conditioning_strategy(request);
    let candidate_channels = resolve_ccd_candidate_channels(request, dataset.cols);
    let needs_prepared_windows = !matches!(strategy, CcdConditioningStrategy::AllSelected);

    let windows = needs_prepared_windows
        .then(|| prepare_analysis_windows(&dataset, &bounds, &model))
        .transpose()?;
    let conditioning_sets = compute_ccd_pair_conditioning_sets(
        windows.as_deref(),
        &ccd_pairs,
        &candidate_channels,
        strategy,
        &model,
        resolve_ccd_max_active_sources(request).unwrap_or(3),
    );

    Ok(CcdConditioningInspection {
        pairs: ccd_pairs,
        conditioning_sets,
        candidate_channels,
        strategy,
    })
}

/// The fit of `pair`'s target conditioned on each of `confound_sets`, per window and averaged.
pub fn profile_ccd_conditioning_subsets_on_matrix(
    request: &DDARequest,
    samples: &[Vec<f64>],
    channel_labels: Option<&[String]>,
    pair: [usize; 2],
    confound_sets: &[Vec<usize>],
) -> Result<Vec<CcdConditioningSubsetProfile>> {
    let dataset = checked_dataset(request, samples, channel_labels)?;
    if let Some(channel) = pair
        .iter()
        .chain(confound_sets.iter().flatten())
        .find(|&&channel| channel >= dataset.cols)
    {
        return Err(DDAError::InvalidParameter(format!(
            "channel {channel} is out of range for {} channels",
            dataset.cols
        )));
    }
    let model = ModelSpec::from_request(request)?;
    let bounds = AnalysisBounds::from_request(request, dataset.rows)?;
    let windows = prepare_analysis_windows(&dataset, &bounds, &model)?;

    Ok(confound_sets
        .iter()
        .map(|confounds| {
            let (window_bic_scores, window_rmses) =
                conditioned_baseline_window_metrics(&windows, pair[0], confounds, &model);
            let bic_like_score = finite_mean(&window_bic_scores).unwrap_or(f64::INFINITY);
            let mean_rmse = finite_mean(&window_rmses).unwrap_or(f64::INFINITY);
            CcdConditioningSubsetProfile {
                pair,
                confounds: confounds.clone(),
                bic_like_score,
                mean_rmse,
                window_bic_scores,
                window_rmses,
            }
        })
        .collect())
}

struct Runner {
    device: ComputeDevice,
}

enum InputMatrix<'a> {
    Rows(&'a [Vec<f64>]),
    Columns(Vec<Vec<f64>>),
}

impl Runner {
    fn run(
        &self,
        request: &DDARequest,
        samples: &[Vec<f64>],
        channel_labels: Option<&[String]>,
        on_progress: Option<&mut dyn FnMut(&PureRustProgress)>,
        precomputed: Option<ExternalGpuBasic>,
    ) -> Result<DDAResult> {
        self.run_impl(
            request,
            InputMatrix::Rows(samples),
            channel_labels,
            on_progress,
            precomputed,
        )
    }

    fn run_columns(
        &self,
        request: &DDARequest,
        columns: Vec<Vec<f64>>,
        channel_labels: Option<&[String]>,
        on_progress: Option<&mut dyn FnMut(&PureRustProgress)>,
    ) -> Result<DDAResult> {
        self.run_impl(
            request,
            InputMatrix::Columns(columns),
            channel_labels,
            on_progress,
            None,
        )
    }

    fn run_impl(
        &self,
        request: &DDARequest,
        input: InputMatrix<'_>,
        channel_labels: Option<&[String]>,
        mut on_progress: Option<&mut dyn FnMut(&PureRustProgress)>,
        precomputed: Option<ExternalGpuBasic>,
    ) -> Result<DDAResult> {
        let (dataset_rows, dataset_cols, resolved_labels) = match &input {
            InputMatrix::Rows(samples) => {
                let ds = checked_dataset(request, samples, channel_labels)?;
                (ds.rows, ds.cols, ds.channel_labels)
            }
            InputMatrix::Columns(cols) => {
                if cols.is_empty() || cols[0].is_empty() {
                    return Err(DDAError::InvalidParameter(
                        "Input data matrix cannot be empty".to_string(),
                    ));
                }
                let n_cols = cols.len();
                let n_rows = cols[0].len();
                if cols.iter().any(|c| c.len() != n_rows) {
                    return Err(DDAError::InvalidParameter(
                        "All input channels must have equal sample count".to_string(),
                    ));
                }
                crate::blocks::validate_request(request, n_cols)?;
                let labels = match channel_labels {
                    Some(labels) if labels.len() == n_cols => labels.to_vec(),
                    _ => (0..n_cols).map(|i| format!("Ch{}", i + 1)).collect(),
                };
                (n_rows, n_cols, labels)
            }
        };
        let variant_mode = VariantMode::from_request(request);
        let model = ModelSpec::from_request(request)?;
        let bounds = AnalysisBounds::from_request(request, dataset_rows)?;
        let st_channels = resolve_variant_selected_channels(request, dataset_cols, "ST");
        let de_channels = resolve_variant_selected_channels(request, dataset_cols, "DE");
        let sy_channels = resolve_variant_selected_channels(request, dataset_cols, "SY");
        let ct_groups = resolve_ct_groups(request, dataset_cols);
        let de_groups = resolve_de_groups(request, dataset_cols, &de_channels);
        let cd_pairs = resolve_cd_pairs(request, dataset_cols);
        let ccd_pairs = resolve_ccd_pairs(request, dataset_cols);
        let ccd_conditioning_strategy = resolve_ccd_conditioning_strategy(request);
        let ccd_candidate_channels = resolve_ccd_candidate_channels(request, dataset_cols);
        let ccd_surrogate_shifts = resolve_ccd_surrogate_shifts(request);
        let ccd_temporal_lambda = resolve_ccd_temporal_lambda(request).unwrap_or(0.25);
        let ccd_max_active_sources = resolve_ccd_max_active_sources(request).unwrap_or(3);
        let sy_pairs = resolve_sy_pairs(&sy_channels);
        let analysis_channels = collect_analysis_channels(
            &st_channels,
            &ct_groups,
            &de_groups,
            &cd_pairs,
            &ccd_pairs,
            &ccd_candidate_channels,
        );

        let enabled_st = variant_mode.st_enabled;
        let enabled_ct = variant_mode.ct_enabled;
        let enabled_cd = variant_mode.cd_enabled;
        let enabled_ccd_core = (variant_mode.ccd_enabled
            || variant_mode.ccdlog_enabled
            || variant_mode.ccdpr2_enabled
            || variant_mode.ccdsig_enabled
            || variant_mode.ccdstab_enabled
            || variant_mode.trccd_enabled
            || variant_mode.mvccd_enabled)
            && !ccd_pairs.is_empty();
        let enabled_ccd = variant_mode.ccd_enabled && !ccd_pairs.is_empty();
        let enabled_ccdlog = variant_mode.ccdlog_enabled && !ccd_pairs.is_empty();
        let enabled_ccdpr2 = variant_mode.ccdpr2_enabled && !ccd_pairs.is_empty();
        let enabled_ccdsig = variant_mode.ccdsig_enabled && !ccd_pairs.is_empty();
        let enabled_ccdstab = variant_mode.ccdstab_enabled && !ccd_pairs.is_empty();
        let ccd_full_model_reuse = ccd_reuses_full_model(
            ccd_conditioning_strategy,
            enabled_ccdsig,
            &ccd_pairs,
            &ccd_candidate_channels,
        );
        let enabled_trccd = variant_mode.trccd_enabled && !ccd_pairs.is_empty();
        let enabled_mvccd = variant_mode.mvccd_enabled && !ccd_pairs.is_empty();
        let enabled_de = variant_mode.de_enabled;
        for (enabled, groups, name) in [
            (enabled_ct, &ct_groups, "CT"),
            (enabled_de, &de_groups, "DE"),
        ] {
            if enabled && groups.is_empty() {
                return Err(DDAError::InvalidParameter(format!(
                    "{name} has no channel groups; pass pairs or a group size (ct_wl) no larger than the channel count"
                )));
            }
        }
        let enabled_sy = variant_mode.sy_mode > 0 && !sy_pairs.is_empty();

        if !enabled_st
            && !enabled_ct
            && !enabled_cd
            && !enabled_ccd_core
            && !enabled_de
            && !enabled_sy
        {
            return Err(DDAError::InvalidParameter(
                "No DDA variants enabled for pure Rust engine".to_string(),
            ));
        }

        let native_window_marker = model.span();
        let num_windows = analysis_window_count(&bounds, &model)?;
        // TRCCD and auto-selected CCD conditioning sets use every window at once
        let needs_all_windows = enabled_trccd
            || (enabled_ccd_core
                && !matches!(
                    ccd_conditioning_strategy,
                    CcdConditioningStrategy::AllSelected
                ));
        let mut last_progress_emit = Instant::now() - Duration::from_secs(1);
        // Throttled: the first and last window always, others at most every 125 ms.
        let mut report = |window_number: usize| {
            let Some(callback) = on_progress.as_deref_mut() else {
                return;
            };
            if window_number > 1
                && window_number < num_windows
                && last_progress_emit.elapsed() < Duration::from_millis(125)
            {
                return;
            }
            last_progress_emit = Instant::now();
            callback(&PureRustProgress {
                window_index: window_number,
                total_windows: num_windows,
            });
        };

        let native_window_markers: Vec<f64> = (0..num_windows)
            .map(|window_idx| {
                (bounds.start + window_idx * model.window_step + native_window_marker) as f64
            })
            .collect();

        // Pre-transpose the full span needed by all windows (up to `dataset_rows`, since the last window
        // can read up to `model.span()` rows even when `bounds.len == span - 1`).
        let needed_rows = num_windows
            .saturating_sub(1)
            .saturating_mul(model.window_step)
            .saturating_add(native_window_marker)
            .min(dataset_rows.saturating_sub(bounds.start));
        let filter_spec = crate::preprocessing::FilterSpec::from_options(&request.preprocessing_options);
        // Retain raw row slice only if CCDSTAB needs recursive perturbed runs.
        let (rows_for_stab, column_dataset) = match input {
            InputMatrix::Rows(samples) => {
                let col_ds = (precomputed.is_none() || enabled_ccd_core || enabled_trccd).then(|| {
                    let mut c = ColumnDataset::from_rows(
                        samples,
                        bounds.start,
                        needed_rows,
                        dataset_cols,
                        model.dm,
                    );
                    if filter_spec.is_active() {
                        if let Some(rate) = request.sampling_rate {
                            c.transform_channels(|ch| {
                                crate::preprocessing::filtfilt_channel(ch, filter_spec, rate)
                            });
                        }
                    }
                    c
                });
                (Some(samples), col_ds)
            }
            InputMatrix::Columns(cols) => {
                let mut c = ColumnDataset::from_columns(cols, bounds.start, needed_rows, model.dm);
                if filter_spec.is_active() {
                    if let Some(rate) = request.sampling_rate {
                        c.transform_channels(|ch| {
                            crate::preprocessing::filtfilt_channel(ch, filter_spec, rate)
                        });
                    }
                }
                (None, Some(c))
            }
        };

        let prepared_windows = if needs_all_windows {
            let col_ds = column_dataset.as_ref().expect("built when needs_all_windows");
            let windows = (0..num_windows)
                .into_par_iter()
                .map(|window_idx| col_ds.prepare_window(window_idx * model.window_step, &model))
                .collect::<Result<Vec<_>>>()?;
            Some(windows)
        } else {
            None
        };

        let ccd_pair_conditioning_sets = if enabled_ccd_core {
            compute_ccd_pair_conditioning_sets(
                prepared_windows.as_deref(),
                &ccd_pairs,
                &ccd_candidate_channels,
                ccd_conditioning_strategy,
                &model,
                ccd_max_active_sources,
            )
        } else {
            Vec::new()
        };
        let ccd_target_conditioning_sets =
            build_target_conditioning_sets(&ccd_pairs, &ccd_pair_conditioning_sets);

        let mut st_matrix = empty_result_matrix(enabled_st, st_channels.len(), num_windows);
        let mut st_coefficient_matrices = enabled_st.then(|| {
            vec![vec![vec![f64::NAN; num_windows]; st_channels.len()]; model.primary_terms.len()]
        });
        let mut st_fit_error_matrix =
            empty_result_matrix(enabled_st, st_channels.len(), num_windows);
        let mut ct_matrix = empty_result_matrix(enabled_ct, ct_groups.len(), num_windows);
        let mut ct_coefficient_matrices = enabled_ct.then(|| {
            vec![vec![vec![f64::NAN; num_windows]; ct_groups.len()]; model.primary_terms.len()]
        });
        let mut ct_fit_error_matrix = empty_result_matrix(enabled_ct, ct_groups.len(), num_windows);
        let mut cd_matrix = empty_result_matrix(enabled_cd, cd_pairs.len(), num_windows);
        let mut ccd_matrix = empty_result_matrix(enabled_ccd_core, ccd_pairs.len(), num_windows);
        let mut ccdlog_matrix = empty_result_matrix(enabled_ccdlog, ccd_pairs.len(), num_windows);
        let mut ccdpr2_matrix = empty_result_matrix(enabled_ccdpr2, ccd_pairs.len(), num_windows);
        let mut ccdsig_matrix = empty_result_matrix(enabled_ccdsig, ccd_pairs.len(), num_windows);
        let mut mvccd_matrix = empty_result_matrix(enabled_mvccd, ccd_pairs.len(), num_windows);
        let mut trccd_matrix = empty_result_matrix(enabled_trccd, ccd_pairs.len(), num_windows);
        let mut ccdstab_matrix = empty_result_matrix(enabled_ccdstab, ccd_pairs.len(), num_windows);
        let mut de_matrix = empty_result_matrix(enabled_de, de_groups.len(), num_windows);
        let sy_rows = sy_pairs.len() * (1 + usize::from(variant_mode.sy_mode == 2));
        let mut sy_matrix = empty_result_matrix(enabled_sy, sy_rows, num_windows);
        let basic_jobs = BasicJobs {
            channel_count: dataset_cols,
            st_channels: if enabled_st || enabled_cd || enabled_de {
                &analysis_channels
            } else {
                &[]
            },
            ct_groups: if enabled_ct { &ct_groups } else { &[] },
            de_groups: if enabled_de { &de_groups } else { &[] },
            cd_pairs: if enabled_cd { &cd_pairs } else { &[] },
            sy_pairs: if enabled_sy { &sy_pairs } else { &[] },
        };
        let is_precomputed = precomputed.is_some();
        let mut basic_solver = match precomputed {
            Some(ext) => BasicSolver::Precomputed {
                solutions: ext.solutions,
                cursor: 0,
                problems: ext.problems,
                cpu_fallbacks: ext.cpu_fallbacks,
            },
            None => BasicSolver::new(self.device)?,
        };

        // Windows are prepared and solved in parallel a chunk at a time to bound memory,
        // then filled and reported in window order. A GPU chunk spans a full GPU batch;
        // on CPU, larger chunks amortize rayon barriers while keeping each window L2-hot.
        let min_chunk_len = if self.device.is_gpu() || is_precomputed {
            MAX_WINDOWS_PER_BATCH
        } else {
            64
        };
        let chunk_len = (rayon::current_num_threads() * 4).max(min_chunk_len);
        let cpu_fused_basic = matches!(basic_solver, BasicSolver::Cpu)
            && !enabled_ccd_core
            && prepared_windows.is_none();
        let cpu_layout = cpu_fused_basic
            .then(|| normal_equations::Layout::new(&basic_jobs, model.primary_terms.len()));
        // CCD and MVCCD are solved a chunk of windows at a time in parallel, like the basic jobs: with few pairs the
        // pairs alone leave most threads idle.
        let ccd_window = |prepared: &PreparedWindow| {
            let gram_cache = (!ccd_full_model_reuse || enabled_mvccd)
                .then(|| normal_equations::WindowChannelGramCache::compute(prepared, &model));
            let ccd = if ccd_full_model_reuse {
                solve_all_selected_ccd_values_with_full_model_reuse(
                    prepared,
                    &ccd_pairs,
                    &ccd_pair_conditioning_sets,
                    &ccd_candidate_channels,
                    &model,
                )
            } else {
                solve_zipped_parallel(
                    &ccd_pairs,
                    &ccd_pair_conditioning_sets,
                    |(pair, confounds)| {
                        let baseline = gram_cache
                            .as_ref()
                            .and_then(|c| c.solve_subset(pair[0], confounds))
                            .unwrap_or_else(|| {
                                solve_channel_with_inputs(prepared, pair[0], confounds, &model)
                            });
                        let mut conditioned_inputs = confounds.clone();
                        conditioned_inputs.push(pair[1]);
                        let conditioned = gram_cache
                            .as_ref()
                            .and_then(|c| c.solve_subset(pair[0], &conditioned_inputs))
                            .unwrap_or_else(|| {
                                solve_channel_with_inputs(
                                    prepared,
                                    pair[0],
                                    &conditioned_inputs,
                                    &model,
                                )
                            });
                        let observed = legacy_rmse_gain_from_rmse(baseline.rmse, conditioned.rmse);
                        let log_mse_ratio = log_mse_ratio_from_rmse(
                            baseline.rmse,
                            conditioned.rmse,
                            CCD_NORMALIZED_EPSILON,
                        );
                        let partial_r2 = partial_r2_from_rmse(baseline.rmse, conditioned.rmse);

                        let significance = if enabled_ccdsig {
                            let default_shifts;
                            let surrogate_shifts = match &ccd_surrogate_shifts {
                                Some(shifts) => shifts,
                                None => {
                                    default_shifts =
                                        default_surrogate_shifts(prepared.shifted_rows);
                                    &default_shifts
                                }
                            };
                            let source_series = extract_shifted_channel_series(prepared, pair[1]);
                            let null_scores = if let Some(fast_rmses) =
                                normal_equations::solve_ccdsig_surrogates_fast(
                                    prepared,
                                    pair[0],
                                    confounds,
                                    &source_series,
                                    surrogate_shifts,
                                    &model,
                                )
                            {
                                fast_rmses
                                    .into_iter()
                                    .map(|rmse| legacy_rmse_gain_from_rmse(baseline.rmse, rmse))
                                    .collect::<Vec<_>>()
                            } else {
                                surrogate_shifts
                                    .iter()
                                    .filter(|&&shift| shift > 0)
                                    .map(|&shift| {
                                        let shifted_source =
                                            circular_shift_series(&source_series, shift);
                                        let surrogate_block = solve_channel_with_surrogate_inputs(
                                            prepared,
                                            pair[0],
                                            confounds,
                                            &shifted_source,
                                            &model,
                                        );
                                        legacy_rmse_gain_from_rmse(
                                            baseline.rmse,
                                            surrogate_block.rmse,
                                        )
                                    })
                                    .collect::<Vec<_>>()
                            };
                            empirical_significance_confidence(observed, &null_scores)
                        } else {
                            f64::NAN
                        };

                        (observed, log_mse_ratio, partial_r2, significance)
                    },
                )
            };
            let mvccd = if enabled_mvccd {
                compute_mvccd_window_scores(
                    prepared,
                    gram_cache.as_ref(),
                    &ccd_pairs,
                    &ccd_target_conditioning_sets,
                    &model,
                    ccd_max_active_sources,
                )
            } else {
                Vec::new()
            };
            (ccd, mvccd)
        };
        let mut ccd_chunk = Vec::new();
        let mut prepared_chunk = Vec::new();
        let mut solved_chunk = Vec::new();
        for window_idx in 0..num_windows {
            let chunk_offset = window_idx % chunk_len;
            if chunk_offset == 0 {
                let chunk = window_idx..num_windows.min(window_idx + chunk_len);
                let chunk_count = chunk.len();
                if is_precomputed && !enabled_ccd_core {
                    let BasicSolver::Precomputed {
                        solutions, cursor, ..
                    } = &mut basic_solver
                    else {
                        unreachable!();
                    };
                    let end = (*cursor + chunk_count).min(solutions.len());
                    solved_chunk = solutions[*cursor..end].to_vec();
                    *cursor = end;
                } else if let Some(ref layout) = cpu_layout {
                    let col_ds = column_dataset.as_ref().expect("built when not precomputed");
                    solved_chunk = chunk
                        .clone()
                        .into_par_iter()
                        .map(|window_idx| {
                            let prepared =
                                col_ds.prepare_window(window_idx * model.window_step, &model)?;
                            Ok(normal_equations::solve_window_fast_cpu(
                                &prepared,
                                layout,
                                &basic_jobs,
                                &model,
                            ))
                        })
                        .collect::<Result<Vec<_>>>()?;
                } else {
                    if prepared_windows.is_none() {
                        let col_ds = column_dataset.as_ref().expect("built when not precomputed");
                        prepared_chunk = chunk
                            .clone()
                            .into_par_iter()
                            .map(|window_idx| {
                                col_ds.prepare_window(window_idx * model.window_step, &model)
                            })
                            .collect::<Result<Vec<_>>>()?;
                    }
                    let windows = prepared_windows
                        .as_deref()
                        .map_or(&prepared_chunk[..], |windows| &windows[chunk]);
                    solved_chunk =
                        solve_basic_windows(windows, &basic_jobs, &model, &mut basic_solver)?;
                    if enabled_ccd_core {
                        ccd_chunk = windows.par_iter().map(ccd_window).collect::<Vec<_>>();
                    }
                }
            }
            let solved = &solved_chunk[chunk_offset];
            report(window_idx + 1);

            let st_blocks = &solved.st;

            if let Some(matrix) = st_matrix.as_mut() {
                for (row_idx, &channel) in st_channels.iter().enumerate() {
                    if let Some(block) = st_blocks.get(channel).and_then(Option::as_ref) {
                        matrix[row_idx][window_idx] =
                            block.coefficients.first().copied().unwrap_or(f64::NAN);
                        if let Some(coefficient_matrices) = st_coefficient_matrices.as_mut() {
                            for (coefficient_idx, coefficient) in
                                block.coefficients.iter().copied().enumerate()
                            {
                                coefficient_matrices[coefficient_idx][row_idx][window_idx] =
                                    coefficient;
                            }
                        }
                        if let Some(errors) = st_fit_error_matrix.as_mut() {
                            errors[row_idx][window_idx] = block.rmse;
                        }
                    }
                }
            }

            if let Some(matrix) = ct_matrix.as_mut() {
                for (row_idx, block) in solved.ct.iter().enumerate() {
                    matrix[row_idx][window_idx] =
                        block.coefficients.first().copied().unwrap_or(f64::NAN);
                    if let Some(coefficient_matrices) = ct_coefficient_matrices.as_mut() {
                        for (coefficient_idx, coefficient) in
                            block.coefficients.iter().copied().enumerate()
                        {
                            coefficient_matrices[coefficient_idx][row_idx][window_idx] =
                                coefficient;
                        }
                    }
                    if let Some(errors) = ct_fit_error_matrix.as_mut() {
                        errors[row_idx][window_idx] = block.rmse;
                    }
                }
            }

            if let Some(matrix) = de_matrix.as_mut() {
                fill_result_column(
                    matrix,
                    window_idx,
                    de_groups.iter().enumerate().map(|(row_idx, group)| {
                        let ct_rmse = solved
                            .de
                            .get(row_idx)
                            .map(|block| block.rmse)
                            .unwrap_or(f64::NAN);
                        compute_de_value(group, st_blocks, ct_rmse)
                    }),
                );
            }

            if enabled_cd {
                let cd_values = cd_pairs.iter().zip(&solved.cd).map(|(pair, forward)| {
                    let baseline = st_blocks
                        .get(pair[0])
                        .and_then(Option::as_ref)
                        .map(|block| block.rmse)
                        .unwrap_or(f64::NAN);
                    legacy_rmse_gain_from_rmse(baseline, forward.rmse)
                });
                if let Some(matrix) = cd_matrix.as_mut() {
                    fill_result_column(matrix, window_idx, cd_values);
                }
            }

            if enabled_ccd_core {
                let ccd_values = &ccd_chunk[chunk_offset].0;
                if let Some(matrix) = ccd_matrix.as_mut() {
                    fill_result_column(matrix, window_idx, ccd_values.iter().map(|value| value.0));
                }
                if let Some(matrix) = ccdlog_matrix.as_mut() {
                    fill_result_column(matrix, window_idx, ccd_values.iter().map(|value| value.1));
                }
                if let Some(matrix) = ccdpr2_matrix.as_mut() {
                    fill_result_column(matrix, window_idx, ccd_values.iter().map(|value| value.2));
                }
                if let Some(matrix) = ccdsig_matrix.as_mut() {
                    fill_result_column(matrix, window_idx, ccd_values.iter().map(|value| value.3));
                }
            }

            if enabled_mvccd {
                if let Some(matrix) = mvccd_matrix.as_mut() {
                    fill_result_column(
                        matrix,
                        window_idx,
                        ccd_chunk[chunk_offset].1.iter().copied(),
                    );
                }
            }

            if let Some(matrix) = sy_matrix.as_mut() {
                let sy_values = solved
                    .sy_forward
                    .iter()
                    .zip(&solved.sy_reverse)
                    .map(|(forward, reverse)| (forward.rmse, reverse.rmse));
                for (pair_idx, (forward_rmse, reverse_rmse)) in sy_values.enumerate() {
                    if variant_mode.sy_mode == 2 {
                        let row_base = pair_idx * 2;
                        matrix[row_base][window_idx] = forward_rmse;
                        matrix[row_base + 1][window_idx] = reverse_rmse;
                    } else {
                        matrix[pair_idx][window_idx] =
                            synchronization_value(1, forward_rmse, reverse_rmse);
                    }
                }
            }
        }

        if enabled_trccd {
            if let Some(matrix) = trccd_matrix.as_mut() {
                let windows = prepared_windows.as_deref().unwrap_or(&[]);
                let regularized = compute_trccd_matrix(
                    windows,
                    &ccd_pairs,
                    &ccd_pair_conditioning_sets,
                    &model,
                    ccd_temporal_lambda,
                );
                for (pair_idx, row) in regularized.into_iter().enumerate() {
                    matrix[pair_idx] = row;
                }
            }
        }

        let mut stability_notes = Vec::new();
        if enabled_ccdstab {
            if let (Some(base_ccd), Some(samples)) = (ccd_matrix.as_ref(), rows_for_stab) {
                let (stability, failures) = self.compute_ccd_stability_matrix(
                    request,
                    samples,
                    channel_labels,
                    &native_window_markers,
                    &ccd_pairs,
                    base_ccd,
                )?;
                stability_notes = failures;
                if let Some(matrix) = ccdstab_matrix.as_mut() {
                    for (pair_idx, row) in stability.into_iter().enumerate() {
                        matrix[pair_idx] = row;
                    }
                }
            }
        }

        let ccd_labels = labels_for_pairs(&resolved_labels, &ccd_pairs, " <- ");
        let ccd_result_matrix = if enabled_ccd { ccd_matrix } else { None };
        let mut variant_results = Vec::new();
        if let Some(q_matrix) = st_matrix {
            variant_results.push(VariantResult {
                variant_id: "ST".to_string(),
                variant_name: Variant::label_of("ST"),
                q_matrix,
                coefficient_matrices: st_coefficient_matrices,
                fit_error_matrix: st_fit_error_matrix,
                channel_labels: Some(labels_for_channels(&resolved_labels, &st_channels)),
                error_values: Some(native_window_markers.clone()),
            });
        }
        if let Some(q_matrix) = ct_matrix {
            variant_results.push(VariantResult {
                variant_id: "CT".to_string(),
                variant_name: Variant::label_of("CT"),
                q_matrix,
                coefficient_matrices: ct_coefficient_matrices,
                fit_error_matrix: ct_fit_error_matrix,
                channel_labels: Some(labels_for_groups(
                    &resolved_labels,
                    &ct_groups,
                    " & ",
                )),
                error_values: Some(native_window_markers.clone()),
            });
        }
        push_variant_result(
            &mut variant_results,
            "CD",
            cd_matrix,
            &labels_for_pairs(&resolved_labels, &cd_pairs, " <- "),
            &native_window_markers,
        );
        for (variant_id, q_matrix) in [
            ("CCD", ccd_result_matrix),
            ("CCDLOG", ccdlog_matrix),
            ("CCDPR2", ccdpr2_matrix),
            ("CCDSIG", ccdsig_matrix),
            ("CCDSTAB", ccdstab_matrix),
            ("TRCCD", trccd_matrix),
            ("MVCCD", mvccd_matrix),
        ] {
            push_variant_result(
                &mut variant_results,
                variant_id,
                q_matrix,
                &ccd_labels,
                &native_window_markers,
            );
        }
        push_variant_result(
            &mut variant_results,
            "DE",
            de_matrix,
            &labels_for_groups(&resolved_labels, &de_groups, " & "),
            &native_window_markers,
        );
        push_variant_result(
            &mut variant_results,
            "SY",
            sy_matrix,
            &labels_for_sy(&resolved_labels, &sy_pairs, variant_mode.sy_mode),
            &native_window_markers,
        );

        let primary_q = variant_results
            .first()
            .map(|variant| variant.q_matrix.clone())
            .unwrap_or_default();

        let mut engine_notes = stability_notes;
        if self.device.is_gpu() {
            let cpu_only = [
                (enabled_ccd, "CCD"),
                (enabled_ccdlog, "CCDLOG"),
                (enabled_ccdpr2, "CCDPR2"),
                (enabled_ccdsig, "CCDSIG"),
                (enabled_ccdstab, "CCDSTAB"),
                (enabled_trccd, "TRCCD"),
                (enabled_mvccd, "MVCCD"),
            ]
            .into_iter()
            .filter_map(|(enabled, name)| enabled.then_some(name))
            .collect::<Vec<_>>();
            if !cpu_only.is_empty() {
                engine_notes.push(format!(
                    "{} ran on the CPU (CCD-family variants are CPU-only)",
                    cpu_only.join(", ")
                ));
            }
        }
        let (cpu_fallbacks, gpu_problems) = basic_solver.cpu_fallbacks();
        if cpu_fallbacks > 0 {
            engine_notes.push(format!(
                "{cpu_fallbacks} of {gpu_problems} GPU regressions were solved on the CPU (rank-deficient, ill-conditioned or non-finite on the GPU)"
            ));
        }

        Ok(DDAResult {
            #[cfg(not(target_arch = "wasm32"))]
            id: Uuid::new_v4().to_string(),
            #[cfg(target_arch = "wasm32")]
            id: String::new(),
            file_path: request.file_path.clone(),
            channels: resolved_labels,
            q_matrix: primary_q,
            variant_results: Some(variant_results),
            raw_output: None,
            window_parameters: request.window_parameters.clone(),
            delay_parameters: request.delay_parameters.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            created_at: chrono::Utc::now().to_rfc3339(),
            #[cfg(target_arch = "wasm32")]
            created_at: String::new(),
            error_values: Some(native_window_markers),
            engine_notes,
        })
    }

    fn compute_ccd_stability_matrix(
        &self,
        request: &DDARequest,
        samples: &[Vec<f64>],
        channel_labels: Option<&[String]>,
        base_markers: &[f64],
        ccd_pairs: &[[usize; 2]],
        base_ccd: &[Vec<f64>],
    ) -> Result<(Vec<Vec<f64>>, Vec<String>)> {
        let perturbed_requests = build_ccd_stability_requests(request);
        let mut runs = Vec::new();
        // A perturbed run that fails leaves CCDSTAB with fewer runs to compare, which the result's notes say.
        let mut failures = Vec::new();
        for (index, perturbed) in perturbed_requests.into_iter().enumerate() {
            let result = match self.run(&perturbed, samples, channel_labels, None, None) {
                Ok(result) => result,
                Err(error) => {
                    failures.push(format!(
                        "CCDSTAB perturbed run {} failed: {error}",
                        index + 1
                    ));
                    continue;
                }
            };
            {
                if let Some(variant) = result.variant_results.as_ref().and_then(|variants| {
                    variants.iter().find(|variant| variant.variant_id == "CCD")
                }) {
                    let markers = variant
                        .error_values
                        .clone()
                        .or_else(|| result.error_values.clone())
                        .unwrap_or_default();
                    runs.push((markers, variant.q_matrix.clone()));
                }
            }
        }

        let mut stability = vec![vec![f64::NAN; base_markers.len()]; ccd_pairs.len()];
        if runs.is_empty() {
            return Ok((stability, failures));
        }

        for (pair_idx, stability_row) in stability.iter_mut().enumerate() {
            for (window_idx, marker) in base_markers.iter().enumerate() {
                let reference = base_ccd
                    .get(pair_idx)
                    .and_then(|row| row.get(window_idx))
                    .copied()
                    .unwrap_or(f64::NAN);
                if !reference.is_finite() {
                    continue;
                }
                let threshold = reference.abs().max(1e-9) * 0.5;
                let mut valid = 0usize;
                let mut support = 0usize;
                for (markers, matrix) in &runs {
                    let aligned = nearest_aligned_value(markers, matrix, pair_idx, *marker);
                    if let Some(value) = aligned.filter(|value| value.is_finite()) {
                        valid += 1;
                        if same_sign(reference, value) && value.abs() >= threshold {
                            support += 1;
                        }
                    }
                }
                if valid > 0 {
                    stability_row[window_idx] = support as f64 / valid as f64;
                }
            }
        }

        Ok((stability, failures))
    }
}

fn push_variant_result(
    results: &mut Vec<VariantResult>,
    variant_id: &str,
    q_matrix: Option<Vec<Vec<f64>>>,
    channel_labels: &[String],
    window_markers: &[f64],
) {
    if let Some(q_matrix) = q_matrix {
        results.push(VariantResult {
            variant_id: variant_id.to_string(),
            variant_name: Variant::label_of(variant_id),
            q_matrix,
            coefficient_matrices: None,
            fit_error_matrix: None,
            channel_labels: Some(channel_labels.to_vec()),
            error_values: Some(window_markers.to_vec()),
        });
    }
}

fn empty_result_matrix(enabled: bool, rows: usize, columns: usize) -> Option<Vec<Vec<f64>>> {
    enabled.then(|| vec![vec![f64::NAN; columns]; rows])
}

fn fill_result_column(
    matrix: &mut [Vec<f64>],
    column: usize,
    values: impl IntoIterator<Item = f64>,
) {
    for (row, value) in values.into_iter().enumerate() {
        matrix[row][column] = value;
    }
}

fn extract_shifted_channel_series(prepared: &PreparedWindow, channel: usize) -> Vec<f64> {
    prepared.channel_shifted(channel).to_vec()
}

/// Whether every pair's conditioned model (its confounds and its source) is its target's full model, all candidates
/// but the target: then `solve_all_selected_ccd_values_with_full_model_reuse` fits that model once per target. CCDSIG
/// needs the pairwise fits for its surrogates.
fn ccd_reuses_full_model(
    strategy: CcdConditioningStrategy,
    ccdsig: bool,
    pairs: &[[usize; 2]],
    candidates: &[usize],
) -> bool {
    matches!(strategy, CcdConditioningStrategy::AllSelected)
        && !ccdsig
        && pairs.iter().all(|pair| candidates.contains(&pair[1]))
}

fn solve_all_selected_ccd_values_with_full_model_reuse(
    prepared: &PreparedWindow,
    ccd_pairs: &[[usize; 2]],
    ccd_pair_conditioning_sets: &[Vec<usize>],
    candidate_channels: &[usize],
    model: &ModelSpec,
) -> Vec<(f64, f64, f64, f64)> {
    if let Some(fast) = normal_equations::solve_all_selected_ccd_fast(
        prepared,
        ccd_pairs,
        ccd_pair_conditioning_sets,
        candidate_channels,
        model,
        CCD_NORMALIZED_EPSILON,
    ) {
        return fast;
    }
    let mut targets = ccd_pairs.iter().map(|pair| pair[0]).collect::<Vec<_>>();
    targets.sort_unstable();
    targets.dedup();

    let computed_blocks = solve_channels_parallel(&targets, |target| {
        let full_inputs = candidate_channels
            .iter()
            .copied()
            .filter(|channel| *channel != *target)
            .collect::<Vec<_>>();
        let block = solve_channel_with_inputs(prepared, *target, &full_inputs, model);
        (*target, block)
    });
    let mut full_blocks = vec![None; prepared.cols];
    for (target, block) in computed_blocks {
        full_blocks[target] = Some(block);
    }

    solve_zipped_parallel(
        ccd_pairs,
        ccd_pair_conditioning_sets,
        |(pair, confounds)| {
            let baseline = solve_channel_with_inputs(prepared, pair[0], confounds, model);
            let conditioned_rmse = full_blocks
                .get(pair[0])
                .and_then(Option::as_ref)
                .map(|block| block.rmse)
                .unwrap_or(f64::NAN);
            let observed = legacy_rmse_gain_from_rmse(baseline.rmse, conditioned_rmse);
            let log_mse_ratio =
                log_mse_ratio_from_rmse(baseline.rmse, conditioned_rmse, CCD_NORMALIZED_EPSILON);
            let partial_r2 = partial_r2_from_rmse(baseline.rmse, conditioned_rmse);
            (observed, log_mse_ratio, partial_r2, f64::NAN)
        },
    )
}

pub(crate) fn analysis_window_count(bounds: &AnalysisBounds, model: &ModelSpec) -> Result<usize> {
    let native_window_marker = model.span();
    let required_rows = native_window_marker.saturating_sub(1);
    if bounds.len < required_rows {
        return Err(DDAError::InvalidParameter(format!(
            "Selected range has {} samples but the current DDA contract needs at least {} samples (WL + 2*dm + max(TAU) - 1)",
            bounds.len, required_rows
        )));
    }
    if model.window_step == 0 {
        return Err(DDAError::InvalidParameter(
            "window_step must be greater than zero".to_string(),
        ));
    }
    Ok(1 + (bounds.len - required_rows) / model.window_step)
}

#[cfg(test)]
fn prepare_window_for_analysis(
    dataset: &MatrixDataset<'_>,
    bounds: &AnalysisBounds,
    model: &ModelSpec,
    window_idx: usize,
) -> Result<PreparedWindow> {
    let slice_start = bounds.start + window_idx * model.window_step;
    PreparedWindow::from_slice_padded(dataset.samples, slice_start, model.span(), dataset.cols, model)
}

pub(crate) fn prepare_analysis_windows(
    dataset: &MatrixDataset<'_>,
    bounds: &AnalysisBounds,
    model: &ModelSpec,
) -> Result<Vec<PreparedWindow>> {
    let n_win = analysis_window_count(bounds, model)?;
    let needed_rows = n_win
        .saturating_sub(1)
        .saturating_mul(model.window_step)
        .saturating_add(model.span())
        .min(dataset.rows.saturating_sub(bounds.start));
    let col_ds = ColumnDataset::from_rows(
        dataset.samples,
        bounds.start,
        needed_rows,
        dataset.cols,
        model.dm,
    );
    (0..n_win)
        .into_par_iter()
        .map(|window_idx| col_ds.prepare_window(window_idx * model.window_step, model))
        .collect()
}

fn compute_ccd_pair_conditioning_sets(
    prepared_windows: Option<&[PreparedWindow]>,
    ccd_pairs: &[[usize; 2]],
    candidate_channels: &[usize],
    strategy: CcdConditioningStrategy,
    model: &ModelSpec,
    auto_cap: usize,
) -> Vec<Vec<usize>> {
    match strategy {
        CcdConditioningStrategy::AllSelected => {
            all_selected_conditioning_sets(ccd_pairs, candidate_channels)
        }
        CcdConditioningStrategy::AutoTargetSparse
        | CcdConditioningStrategy::AutoSharedParents
        | CcdConditioningStrategy::AutoGroupOmp => {
            let Some(windows) = prepared_windows else {
                return all_selected_conditioning_sets(ccd_pairs, candidate_channels);
            };
            // Precompute per-window cross-channel Gram caches ONCE across all pairs/trials.
            let caches: Vec<normal_equations::WindowChannelGramCache> = windows
                .par_iter()
                .map(|w| normal_equations::WindowChannelGramCache::compute(w, model))
                .collect();
            // Pairs in parallel: each runs its own selection using the precomputed Gram caches.
            ccd_pairs
                .par_iter()
                .map(|pair| {
                    auto_select_conditioning_channels_for_pair(
                        windows,
                        &caches,
                        pair[0],
                        pair[1],
                        candidate_channels,
                        model,
                        AutoSelectionOptions {
                            strategy,
                            max_channels: auto_cap,
                        },
                    )
                })
                .collect()
        }
    }
}

fn all_selected_conditioning_sets(
    pairs: &[[usize; 2]],
    candidate_channels: &[usize],
) -> Vec<Vec<usize>> {
    pairs
        .iter()
        .map(|pair| {
            candidate_channels
                .iter()
                .copied()
                .filter(|channel| *channel != pair[0] && *channel != pair[1])
                .collect()
        })
        .collect()
}

#[derive(Clone, Copy)]
struct AutoSelectionOptions {
    strategy: CcdConditioningStrategy,
    max_channels: usize,
}

fn auto_select_conditioning_channels_for_pair(
    prepared_windows: &[PreparedWindow],
    caches: &[normal_equations::WindowChannelGramCache],
    target: usize,
    source: usize,
    candidate_channels: &[usize],
    model: &ModelSpec,
    options: AutoSelectionOptions,
) -> Vec<usize> {
    let usable_candidates = candidate_channels
        .iter()
        .copied()
        .filter(|channel| *channel != target && *channel != source)
        .filter(|channel| channel_is_usable(prepared_windows, *channel))
        .collect::<Vec<_>>();
    if usable_candidates.is_empty() {
        return Vec::new();
    }

    if matches!(options.strategy, CcdConditioningStrategy::AutoGroupOmp) {
        return omp_select_conditioning_subset(
            prepared_windows,
            caches,
            target,
            &usable_candidates,
            model,
            options.max_channels.max(1),
        );
    }

    let target_scores = aggregate_parent_support_scores(
        prepared_windows,
        caches,
        target,
        &usable_candidates,
        model,
        options.max_channels,
    );
    let ranked = match options.strategy {
        CcdConditioningStrategy::AutoTargetSparse => rank_channels_by_scores(&target_scores),
        CcdConditioningStrategy::AutoSharedParents => {
            let source_scores = aggregate_parent_support_scores(
                prepared_windows,
                caches,
                source,
                &usable_candidates,
                model,
                options.max_channels,
            );
            let mut shared = target_scores
                .iter()
                .map(|(channel, score)| {
                    (
                        *channel,
                        score.min(source_scores.get(channel).copied().unwrap_or(0.0)),
                    )
                })
                .filter(|(_, score)| score.is_finite() && *score > 0.0)
                .collect::<Vec<_>>();
            shared.sort_by(|left, right| {
                right
                    .1
                    .partial_cmp(&left.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| left.0.cmp(&right.0))
            });
            shared.into_iter().map(|(channel, _)| channel).collect()
        }
        CcdConditioningStrategy::AutoGroupOmp => usable_candidates,
        CcdConditioningStrategy::AllSelected => usable_candidates,
    };

    greedy_select_conditioning_subset(
        prepared_windows,
        caches,
        target,
        &ranked,
        model,
        options.max_channels.max(1),
    )
}

fn channel_is_usable(prepared_windows: &[PreparedWindow], channel: usize) -> bool {
    prepared_windows.iter().any(|prepared| {
        channel < prepared.cols
            && (prepared.channel_all_finite(channel)
                || (prepared.channel_shifted(channel).iter().any(|v| v.is_finite())
                    && prepared.channel_deriv(channel).iter().any(|v| v.is_finite())))
    })
}

fn aggregate_parent_support_scores(
    prepared_windows: &[PreparedWindow],
    caches: &[normal_equations::WindowChannelGramCache],
    target: usize,
    candidate_channels: &[usize],
    model: &ModelSpec,
    auto_cap: usize,
) -> std::collections::BTreeMap<usize, f64> {
    let mut sums = std::collections::BTreeMap::<usize, f64>::new();
    let mut counts = std::collections::BTreeMap::<usize, usize>::new();
    for (prepared, cache) in prepared_windows.iter().zip(caches.iter()) {
        for (channel, improvement) in greedy_sparse_unique_improvements_cached(
            prepared,
            Some(cache),
            target,
            candidate_channels,
            &[],
            model,
            auto_cap.max(1),
        ) {
            if improvement.is_finite() && improvement > 0.0 {
                *sums.entry(channel).or_insert(0.0) += improvement;
                *counts.entry(channel).or_insert(0) += 1;
            }
        }
    }
    candidate_channels
        .iter()
        .copied()
        .map(|channel| {
            let score = match (sums.get(&channel), counts.get(&channel)) {
                (Some(sum), Some(count)) if *count > 0 => *sum / (*count as f64),
                _ => 0.0,
            };
            (channel, score)
        })
        .collect()
}

fn rank_channels_by_scores(scores: &std::collections::BTreeMap<usize, f64>) -> Vec<usize> {
    let mut ranked = scores
        .iter()
        .filter(|(_, score)| score.is_finite() && **score > 0.0)
        .map(|(channel, score)| (*channel, *score))
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    ranked.into_iter().map(|(channel, _)| channel).collect()
}

fn greedy_select_conditioning_subset(
    prepared_windows: &[PreparedWindow],
    caches: &[normal_equations::WindowChannelGramCache],
    target: usize,
    ranked_candidates: &[usize],
    model: &ModelSpec,
    auto_cap: usize,
) -> Vec<usize> {
    let mut selected = Vec::new();
    let mut current_score =
        average_conditioned_baseline_score(prepared_windows, Some(caches), target, &selected, model);
    for &candidate in ranked_candidates.iter().take(auto_cap) {
        let mut trial = selected.clone();
        trial.push(candidate);
        let trial_score =
            average_conditioned_baseline_score(prepared_windows, Some(caches), target, &trial, model);
        if trial_score + 1e-9 < current_score {
            selected = trial;
            current_score = trial_score;
        }
    }
    selected
}

fn omp_select_conditioning_subset(
    prepared_windows: &[PreparedWindow],
    caches: &[normal_equations::WindowChannelGramCache],
    target: usize,
    candidate_channels: &[usize],
    model: &ModelSpec,
    auto_cap: usize,
) -> Vec<usize> {
    let mut selected = Vec::<usize>::new();
    let mut remaining = candidate_channels.to_vec();
    let mut current_score =
        average_conditioned_baseline_score(prepared_windows, Some(caches), target, &selected, model);

    for _ in 0..auto_cap.min(remaining.len()) {
        let mut best_candidate = None::<(usize, f64, f64)>;
        for &candidate in &remaining {
            let mut trial = selected.clone();
            trial.push(candidate);
            let (trial_score, trial_rmse) = average_conditioned_baseline_metrics(
                prepared_windows,
                Some(caches),
                target,
                &trial,
                model,
            );
            let required_gain = 1e-4 * current_score.abs().max(1.0);
            if current_score - trial_score <= required_gain {
                continue;
            }
            let take = match best_candidate {
                None => true,
                Some((best_channel, best_rmse, best_score)) => {
                    trial_rmse < best_rmse - 1e-12
                        || ((trial_rmse - best_rmse).abs() <= 1e-12
                            && (trial_score < best_score - 1e-12
                                || ((trial_score - best_score).abs() <= 1e-12
                                    && candidate < best_channel)))
                }
            };
            if take {
                best_candidate = Some((candidate, trial_rmse, trial_score));
            }
        }

        let Some((candidate, _trial_rmse, trial_score)) = best_candidate else {
            break;
        };
        selected.push(candidate);
        remaining.retain(|channel| *channel != candidate);
        current_score = trial_score;
    }

    selected.sort_unstable();
    selected
}

fn average_conditioned_baseline_score(
    prepared_windows: &[PreparedWindow],
    caches: Option<&[normal_equations::WindowChannelGramCache]>,
    target: usize,
    confounds: &[usize],
    model: &ModelSpec,
) -> f64 {
    average_conditioned_baseline_metrics(prepared_windows, caches, target, confounds, model).0
}

fn average_conditioned_baseline_metrics(
    prepared_windows: &[PreparedWindow],
    caches: Option<&[normal_equations::WindowChannelGramCache]>,
    target: usize,
    confounds: &[usize],
    model: &ModelSpec,
) -> (f64, f64) {
    let (window_scores, window_rmses) =
        conditioned_baseline_window_metrics_cached(prepared_windows, caches, target, confounds, model);
    (
        finite_mean(&window_scores).unwrap_or(f64::INFINITY),
        finite_mean(&window_rmses).unwrap_or(f64::INFINITY),
    )
}

fn conditioned_baseline_window_metrics(
    prepared_windows: &[PreparedWindow],
    target: usize,
    confounds: &[usize],
    model: &ModelSpec,
) -> (Vec<f64>, Vec<f64>) {
    conditioned_baseline_window_metrics_cached(prepared_windows, None, target, confounds, model)
}

fn conditioned_baseline_window_metrics_cached(
    prepared_windows: &[PreparedWindow],
    caches: Option<&[normal_equations::WindowChannelGramCache]>,
    target: usize,
    confounds: &[usize],
    model: &ModelSpec,
) -> (Vec<f64>, Vec<f64>) {
    let parameter_count = model.primary_terms.len() + confounds.len() * model.primary_terms.len();
    prepared_windows
        .par_iter()
        .enumerate()
        .map(|(w_idx, prepared)| {
            let rmse = caches
                .and_then(|c| c[w_idx].solve_subset(target, confounds))
                .unwrap_or_else(|| solve_channel_with_inputs(prepared, target, confounds, model))
                .rmse;
            (
                bic_like_score(rmse, model.window_length, parameter_count),
                rmse,
            )
        })
        .unzip()
}

fn finite_mean(values: &[f64]) -> Option<f64> {
    let mut total = 0.0;
    let mut count = 0usize;
    for value in values {
        if value.is_finite() {
            total += *value;
            count += 1;
        }
    }
    (count > 0).then_some(total / (count as f64))
}

fn build_target_conditioning_sets(
    ccd_pairs: &[[usize; 2]],
    pair_conditioning_sets: &[Vec<usize>],
) -> std::collections::BTreeMap<usize, Vec<usize>> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut grouped = BTreeMap::<usize, BTreeSet<usize>>::new();
    for (pair, confounds) in ccd_pairs.iter().zip(pair_conditioning_sets.iter()) {
        let entry = grouped.entry(pair[0]).or_default();
        for &channel in confounds {
            entry.insert(channel);
        }
    }
    grouped
        .into_iter()
        .map(|(target, channels)| (target, channels.into_iter().collect()))
        .collect()
}

fn default_surrogate_shifts(series_len: usize) -> Vec<usize> {
    if series_len < 8 {
        return Vec::new();
    }
    let mut shifts = vec![
        series_len / 6,
        series_len / 4,
        series_len / 3,
        series_len / 2,
        (2 * series_len) / 3,
    ];
    shifts.retain(|shift| *shift > 0 && *shift < series_len);
    shifts.sort_unstable();
    shifts.dedup();
    shifts
}

fn compute_mvccd_window_scores(
    prepared: &PreparedWindow,
    gram_cache: Option<&normal_equations::WindowChannelGramCache>,
    ccd_pairs: &[[usize; 2]],
    target_conditioning_sets: &std::collections::BTreeMap<usize, Vec<usize>>,
    model: &ModelSpec,
    max_active_sources: usize,
) -> Vec<f64> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut pairs_by_target: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (pair_idx, pair) in ccd_pairs.iter().enumerate() {
        pairs_by_target.entry(pair[0]).or_default().push(pair_idx);
    }

    let mut values = vec![0.0; ccd_pairs.len()];
    for (target, pair_indices) in pairs_by_target {
        let candidate_sources = pair_indices
            .iter()
            .map(|pair_idx| ccd_pairs[*pair_idx][1])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let fixed_inputs = target_conditioning_sets
            .get(&target)
            .into_iter()
            .flat_map(|channels| channels.iter().copied())
            .filter(|channel| *channel != target && !candidate_sources.contains(channel))
            .collect::<Vec<_>>();
        let improvements = greedy_sparse_unique_improvements_cached(
            prepared,
            gram_cache,
            target,
            &candidate_sources,
            &fixed_inputs,
            model,
            max_active_sources,
        );
        for pair_idx in pair_indices {
            let source = ccd_pairs[pair_idx][1];
            values[pair_idx] = improvements
                .iter()
                .find(|(candidate, _)| *candidate == source)
                .map(|(_, value)| *value)
                .unwrap_or(0.0);
        }
    }
    values
}

fn compute_trccd_matrix(
    prepared_windows: &[PreparedWindow],
    ccd_pairs: &[[usize; 2]],
    pair_conditioning_sets: &[Vec<usize>],
    model: &ModelSpec,
    lambda: f64,
) -> Vec<Vec<f64>> {
    solve_zipped_parallel(ccd_pairs, pair_conditioning_sets, |(pair, confounds)| {
        let conditioned_inputs = {
            let mut inputs = confounds.clone();
            inputs.push(pair[1]);
            inputs
        };
        let baseline_windows =
            build_regression_windows(prepared_windows, pair[0], confounds, model);
        let conditioned_windows =
            build_regression_windows(prepared_windows, pair[0], &conditioned_inputs, model);
        let baseline_blocks = solve_temporally_regularized_windows(&baseline_windows, lambda);
        let conditioned_blocks = solve_temporally_regularized_windows(&conditioned_windows, lambda);
        baseline_blocks
            .iter()
            .zip(conditioned_blocks.iter())
            .map(|(baseline, conditioned)| {
                legacy_rmse_gain_from_rmse(baseline.rmse, conditioned.rmse)
            })
            .collect::<Vec<_>>()
    })
}

fn build_regression_windows(
    prepared_windows: &[PreparedWindow],
    target: usize,
    inputs: &[usize],
    model: &ModelSpec,
) -> Vec<solver::RegressionWindow> {
    prepared_windows
        .iter()
        .map(|prepared| {
            build_channel_regression_window_with_inputs(prepared, target, inputs, model)
        })
        .collect()
}

fn build_ccd_stability_requests(request: &DDARequest) -> Vec<DDARequest> {
    let mut requests = Vec::new();
    let mut base = request.clone();
    base.algorithm_selection.enabled_variants = vec!["CCD".to_string()];
    base.algorithm_selection.select_mask = None;

    let base_wl = base.window_parameters.window_length.max(32);
    let base_ws = base.window_parameters.window_step.max(1);
    let mut delays = base.delay_parameters.delays.clone();
    if delays.is_empty() {
        delays = crate::types::DEFAULT_DELAYS.to_vec();
    }

    let mut shorter = base.clone();
    shorter.window_parameters.window_length = (base_wl.saturating_mul(4) / 5).max(32);
    shorter.window_parameters.window_step = (base_ws.saturating_mul(4) / 5).max(1);
    requests.push(shorter);

    let mut longer = base.clone();
    longer.window_parameters.window_length = (base_wl.saturating_mul(6) / 5).max(base_wl + 1);
    longer.window_parameters.window_step = (base_ws.saturating_mul(6) / 5).max(base_ws + 1);
    requests.push(longer);

    if delays.iter().all(|delay| *delay > 0) {
        let mut lower_delays = base.clone();
        lower_delays.delay_parameters.delays = delays.iter().map(|delay| delay - 1).collect();
        requests.push(lower_delays);
    }

    let mut mixed = base;
    mixed.window_parameters.window_length = (base_wl.saturating_mul(4) / 5).max(32);
    mixed.window_parameters.window_step = (base_ws.saturating_mul(4) / 5).max(1);
    if delays.iter().all(|delay| *delay > 0) {
        mixed.delay_parameters.delays = delays.iter().map(|delay| delay - 1).collect();
    }
    requests.push(mixed);

    dedup_stability_requests(requests)
}

fn dedup_stability_requests(requests: Vec<DDARequest>) -> Vec<DDARequest> {
    use std::collections::BTreeSet;

    let mut seen = BTreeSet::new();
    let mut deduped = Vec::new();
    for request in requests {
        let key = (
            request.window_parameters.window_length,
            request.window_parameters.window_step,
            request.delay_parameters.delays.clone(),
        );
        if seen.insert(key) {
            deduped.push(request);
        }
    }
    deduped
}

fn nearest_aligned_value(
    markers: &[f64],
    matrix: &[Vec<f64>],
    row_idx: usize,
    target_marker: f64,
) -> Option<f64> {
    let row = matrix.get(row_idx)?;
    row.get(nearest_marker(markers, target_marker)?).copied()
}

/// The index of the marker nearest `target`, the earlier one on a tie. Markers ascend (window positions), so a
/// binary search finds the two neighbours in O(log W) instead of a scan per window.
fn nearest_marker(markers: &[f64], target: f64) -> Option<usize> {
    let after = markers.partition_point(|&m| m < target);
    let candidates = [
        after.checked_sub(1),
        (after < markers.len()).then_some(after),
    ];
    candidates.into_iter().flatten().min_by(|&a, &b| {
        (markers[a] - target)
            .abs()
            .total_cmp(&(markers[b] - target).abs())
    })
}

fn same_sign(left: f64, right: f64) -> bool {
    (left > 0.0 && right > 0.0) || (left < 0.0 && right < 0.0)
}
