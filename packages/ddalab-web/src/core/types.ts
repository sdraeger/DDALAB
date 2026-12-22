// The JSON the wasm ABI (packages/ddalab-wasm/src/lib.rs) takes and returns, as the Rust serde types write it.
// Field names stay snake_case. A field the Rust side skips when `None` is optional here.

export interface VariantInfo {
  abbreviation: string;
  /** The name variant configs use, as `cross_dynamical`. */
  app_id: string;
  name: string;
  /** The variant's bit in the SELECT mask "ST CT CD RESERVED DE SY" (omitted for CCD variants). */
  position?: number;
  channel_format: "individual" | "pairs" | "directed_pairs";
  documentation: string;
}

export interface EngineVersion {
  engine_version: string;
  git_commit: string | null;
  variants: VariantInfo[];
}

export interface OpenRequest {
  primary: string;
  files: { name: string; file_id: number; len: number }[];
  sample_rate_hz?: number;
  reference?: Reference;
}

/**
 * A reference the core derives the analysis channels with (dda_rs::io::Reference). `name` is the file a TSV came
 * from, for the command that redoes a run; the core ignores it.
 */
export type Reference =
  | { kind: "average" }
  | { kind: "bipolar" }
  | { kind: "laplacian"; neighbors?: number; electrodes_tsv?: string; name?: string }
  | { kind: "custom"; montage_tsv: string; name: string };

/** Parameters for `gpu_sums.wgsl` on one block's basic-flavor windows (dda_rs::blocks::GpuBlockPlan). */
export interface GpuBlockPlan {
  rows: number;
  vectors: number;
  windows: number;
  /** Flat `[p0, q0, p1, q1, ...]` dot-product vector index pairs for `gpu_sums.wgsl`. */
  pairs: number[];
}

/** A derived channel's sources and weights, by label. */
export interface ResolvedReference {
  reference: Reference;
  channels: { label: string; terms: { source: string; weight: number }[] }[];
}

/** One editable value (dda_rs::io::edit::Field): a recording field, or a channel column with an empty `value`. */
export interface MetadataField {
  key: string;
  name: string;
  value: string;
  max: number | null;
  ascii: boolean;
}

/** The editable metadata of a recording (dda_rs::io::edit::Metadata). */
export interface Metadata {
  writes_as: string;
  fields: MetadataField[];
  columns: MetadataField[];
  channels: { index: number; values: string[] }[];
  notes: string[];
}

/** A run of an edited copy's bytes: new bytes, a range of an input file, or the stored samples of rows `0..rows`. */
export type CopyPart =
  | { kind: "bytes"; bytes: number[] }
  | { kind: "slice"; file: string; start: number; end: number }
  | { kind: "samples"; rows: number };

export interface CopyFile {
  name: string;
  parts: CopyPart[];
}

export type RawType = "I16" | "I24" | "I32" | "F32" | "F64";
export type ChannelKind = "Signal" | "Annotation" | "Status" | "Other";

/** Physical value = `raw * gain + offset`, in SI units. */
export interface ChannelInfo {
  label: string;
  unit: string;
  sample_rate_hz: number;
  gain: number;
  offset: number;
  kind: ChannelKind;
  bids_status: string | null;
  bids_type: string | null;
  coords?: [number, number, number];
}

export interface Annotation {
  onset_s: number;
  duration_s: number;
  label: string;
  source: string;
}

export interface RecordingInfo {
  format: string;
  channels: ChannelInfo[];
  sample_rate_hz: number;
  /** Samples per channel at `sample_rate_hz`. */
  sample_count: number;
  duration_s: number;
  raw_type: RawType;
  annotations: Annotation[];
  warnings: string[];
  input_files: string[];
  /** The reference the analysis channels are derived with. */
  reference?: ResolvedReference;
}

export interface Opened {
  handle: number;
  info: RecordingInfo;
  /** Indices into `info.channels` of the display channels; request channel indices count in this list. */
  analysis_channels: number[];
}

export type CcdConditioningStrategy =
  | "all_selected"
  | "auto_target_sparse"
  | "auto_shared_parents"
  | "auto_group_omp";

export interface VariantChannelConfig {
  selected_channels?: number[];
  ct_channel_pairs?: [number, number][];
  cd_channel_pairs?: [number, number][];
  conditioning_channels?: number[];
  conditioning_strategy?: CcdConditioningStrategy;
  surrogate_shifts?: number[];
  temporal_lambda?: number;
  max_active_sources?: number;
}

export interface PreprocessingOptions {
  highpass?: number | null;
  lowpass?: number | null;
  notch?: number | null;
}

export interface DDARequest {
  file_path: string;
  /** Indices into the display channels. */
  channels?: number[] | null;
  time_range: { start: number; end: number };
  preprocessing_options: { highpass: number | null; lowpass: number | null; notch?: number | null };
  algorithm_selection: {
    enabled_variants: string[];
    /** "ST CT CD RESERVED DE SY" as six 0/1 digits separated by spaces. */
    select_mask?: string;
  };
  window_parameters: {
    window_length: number;
    window_step: number;
    ct_window_length?: number;
    ct_window_step?: number;
  };
  delay_parameters: { delays: number[] };
  ct_channel_pairs?: [number, number][];
  cd_channel_pairs?: [number, number][];
  model_parameters?: { dm: number; order: number; nr_tau: number };
  model_terms?: number[];
  variant_configs?: Record<string, VariantChannelConfig>;
  sampling_rate?: number;
}

/** Windows `w0..w1` of a request and the recording rows `row0..row1` they read. */
export interface Block {
  w0: number;
  w1: number;
  row0: number;
  row1: number;
}

export interface BundleLayout {
  arrays: { path: string; shape: number[]; header: number[] }[];
}

export interface Plan {
  blocks: Block[];
  layout: BundleLayout;
  windows: number;
}

/** The block's bytes of each bundle array (`array` indexes `layout.arrays`), at their file `offset`s. */
export interface BlockChunks {
  chunks: { array: number; offset: number; bytes: ArrayBuffer }[];
}

export interface Reproduction {
  expert_mode: boolean;
  compute_device: string;
  variant_ids: string[];
  selected_channel_indices: number[];
  selected_channel_names: string[];
  variant_channel_indices: Record<string, number[]>;
  variant_channel_names: Record<string, string[]>;
  variant_pair_indices: Record<string, [number, number][]>;
  variant_pair_names: Record<string, string[]>;
  window_length_samples: number;
  window_step_samples: number;
  delays: number[];
  model_terms: number[];
  model_dimension: number;
  polynomial_order: number;
  nr_tau: number;
  start_time_seconds: number;
  end_time_seconds: number;
  ddalab_version: string;
  input_sha256: Record<string, string>;
  engine_version: string;
  git_commit: string | null;
  reference?: ResolvedReference;
  request: DDARequest;
}

export interface VariantDocument {
  id: string;
  label: string;
  row_labels: string[];
  /** `[row][window]`; a non-finite value is `null`. */
  matrix: (number | null)[][];
  min_value: number | null;
  max_value: number | null;
  row_mean_absolute: number[] | null;
  row_peak_absolute: number[] | null;
  coefficient_matrices: (number | null)[][][] | null;
  fit_error_matrix: (number | null)[][] | null;
  /** The bundle files holding this variant's arrays. */
  arrays?: string[];
}

export interface ResultDocument {
  schema: string;
  id: string;
  file_name: string;
  created_at_iso: string;
  diagnostics: string[];
  window_centers_seconds: number[];
  variants: VariantDocument[];
  channel_coords?: Record<string, [number, number, number]>;
  reproduction: Reproduction;
}

export interface ManifestExtras {
  id: string;
  created_at_iso: string;
  input_sha256: Record<string, string>;
  windows: number;
  /** Where the run computed, when not the CPU alone: "webgpu". */
  compute_device?: string;
}

/** One labeled time span of an open recording for DDA structure selection / state separation. */
export interface ClassifySegmentSpec {
  label: string;
  group: string;
  start_s: number;
  end_s: number;
}

export interface ClassifySearchConfig {
  wl: number;
  ws: number;
  dm: number;
  order: number;
  n_terms: number;
  delays: number[];
  delay_range: [number, number];
  folds: number;
  shrinkage: number;
  nested: boolean;
}

export interface ClassifyRequest {
  segments: ClassifySegmentSpec[];
  channels: number[];
  config: ClassifySearchConfig;
  top?: number;
}

export interface ClassifyStructure {
  terms: number[];
  delays: number[];
}

export interface ClassifyScored {
  structure: ClassifyStructure;
  score: number;
}

export interface ClassifyLda {
  classes: string[];
  mean: number[];
  scale: number[];
  weights: number[][];
  bias: number[];
}

export interface ClassifyModel {
  structure: ClassifyStructure;
  wl: number;
  ws: number;
  dm: number;
  order: number;
  channels: string[];
  feature_names: string[];
  lda: ClassifyLda;
}

export interface ClassifyReport {
  classes: string[];
  segments_per_class: Record<string, number>;
  groups: number;
  folds: number;
  config: ClassifySearchConfig;
  ranking: ClassifyScored[];
  best: ClassifyStructure;
  search_score: number;
  nested_score: number | null;
  confusion: number[][];
  model: ClassifyModel;
  segments: { source: string; label: string; group: string }[];
}

/** An in-memory viewport DDA preview: no OPFS writes, aligned with the waveform's visible span. */
export interface PreviewResult {
  variant: string;
  rows: number;
  windows: number;
  /** Row-major `[row * windows + w]` Q values (Float32). */
  q: Float32Array;
  /** Optional row-major fit error values (Float32). */
  fitError: Float32Array | null;
  /** First and last window center in seconds (recording time). */
  t0: number;
  t1: number;
  /** Elapsed compute time in milliseconds inside the worker. */
  elapsedMs: number;
}

/** Declarative raw-signal quality rules (`dda_rs::quality::QualityConfig`). */
export interface QualityConfig {
  line_freq_hz?: number;
  line_band_half_width_hz?: number;
  broadband_low_hz?: number;
  broadband_high_hz?: number;
  max_line_power_ratio?: number;
  min_window_std_ratio?: number;
  max_window_std_ratio?: number;
  window_length: number;
  window_step: number;
  start_sample?: number;
  end_sample?: number;
  channels?: number[];
}

export interface ChannelQualityReport {
  channel_index: number;
  label: string;
  line_power_ratio: number;
  excluded_line_noise: boolean;
  median_window_std: number;
  masked_window_count: number;
  flatline_window_count: number;
  impulse_window_count?: number;
}

export interface QualityReport {
  sample_rate_hz: number;
  total_windows: number;
  excluded_channels: number[];
  channels: ChannelQualityReport[];
  /** `[channelPos][windowIdx]`: `true` when window is masked (saturation, flatline, impulse, or non-finite). */
  window_mask: boolean[][];
}

export type LandscapeObjective = "min_fit_error" | "surrogate_gain" | "contrast";

/** 2D delay-space sweep (`dda_rs::landscape::DelayLandscapeRequest`). */
export interface DelayLandscapeRequest {
  channels: number[];
  start_sample: number;
  end_sample: number;
  window_length: number;
  window_step: number;
  dm?: number;
  order?: number;
  model_terms?: number[];
  delay_min?: number;
  delay_max?: number;
  objective?: LandscapeObjective;
  contrast_start_sample?: number;
  contrast_end_sample?: number;
  preprocessing_options?: PreprocessingOptions;
  sampling_rate?: number;
}

export interface DelayLandscapeResult {
  delays: number[];
  /** `[i][j]` mean ST fit error `rho` for `(delays[i], delays[j])` when `i < j`, `null` otherwise. */
  mean_fit_error: (number | null)[][];
  /** `[i][j]` mean ST `a1` for `(delays[i], delays[j])` when `i < j`, `null` otherwise. */
  mean_q: (number | null)[][];
  objective?: LandscapeObjective;
  score_matrix?: (number | null)[][];
  best_score?: number;
  best_pair: [number, number];
  min_fit_error: number;
  windows: number;
  elapsed_ms: number;
}

/** Strictly causal regime-shift / seizure-onset detector (`dda_rs::detect::DetectConfig`). */
export interface DetectConfig {
  channels?: number[];
  start_sample?: number;
  end_sample?: number;
  window_length?: number;
  window_step?: number;
  delays?: number[];
  model_terms?: number[];
  preprocessing_options?: PreprocessingOptions;
  baseline_s?: number;
  top_k?: number;
  z_threshold?: number;
  min_consecutive?: number;
  merge_gap_s?: number;
  mask_artifacts?: boolean;
}

export interface ChannelOnsetRank {
  channel_index: number;
  label: string;
  shaft: string;
  onset_s: number;
  latency_s: number;
  peak_z: number;
}

export interface ShaftOnsetRank {
  shaft: string;
  lead_channel: string;
  onset_s: number;
  latency_s: number;
  peak_z: number;
  active_contacts: number;
}

export interface DetectedTransition {
  onset_s: number;
  peak_s: number;
  end_s: number;
  duration_s: number;
  peak_score: number;
  channel_ranks: ChannelOnsetRank[];
  shaft_ranks: ShaftOnsetRank[];
}

export interface DetectReport {
  sample_rate_hz: number;
  total_windows: number;
  baseline_windows: number;
  transitions: DetectedTransition[];
  window_times_s: number[];
  aggregate_score: number[];
}
