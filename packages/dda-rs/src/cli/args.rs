use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "ddalab",
    version,
    about = "Delay Differential Analysis (DDA) command-line tool",
    long_about = "Run DDA analysis with the built-in Rust engine.\n\
                  All execution is handled inside dda-rs."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Increase verbosity (-v, -vv, -vvv)
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run DDA analysis on a data file
    Run(RunArgs),
    /// Show backend information
    Info(InfoArgs),
    /// List available DDA analysis variants
    Variants(VariantsArgs),
    /// Validate a data file
    Validate(ValidateArgs),
    /// Run batch DDA analysis across multiple files
    Batch(BatchArgs),
    /// Show a recording's channels, annotations and warnings
    Inspect(InspectArgs),
    /// Write physical samples of a recording to a .npy file
    Samples(SamplesArgs),
    /// Serve DDALAB to AI agents over MCP on stdin and stdout (`claude mcp add ddalab -- ddalab mcp`)
    Mcp(McpArgs),
    /// Find the DDA model that separates labeled segments best, and train its classifier
    Classify(ClassifyArgs),
    /// Classify recordings, segment by segment, with a model `ddalab classify` trained
    Predict(PredictArgs),
    /// Run DDA live on a Lab Streaming Layer stream: results to stdout, LSL outlets and the web app
    Stream(StreamArgs),
    /// Sweep 2D ST delay pairs (tau1 < tau2) and return the mean fit-error landscape as JSON
    Landscape(LandscapeArgs),
    /// Evaluate declarative signal quality rules (line noise, flatline/clipping, impulse artifacts)
    Quality(QualityArgs),
    /// Strictly causal regime-shift / seizure-onset detector with contact and shaft latency ranking
    Detect(DetectArgs),
    /// Multi-subject group statistics joining batch results, participants.tsv, events, and optional ROI tables
    Group(GroupArgs),
}

#[derive(Args)]
pub struct StreamArgs {
    /// The LSL stream to read, by its name (or its type, with --by type)
    #[arg(long)]
    pub stream: String,

    /// What --stream names
    #[arg(long, value_parser = ["name", "type"], default_value = "name")]
    pub by: String,

    /// Seconds to wait for the stream
    #[arg(long, default_value_t = 10.0, value_parser = positive_seconds)]
    pub timeout: f64,

    #[command(flatten)]
    pub reference: ReferenceArgs,

    /// DDA variants to run live: ST, DE and SY on every channel, CT and CD on --ct-pairs and --cd-pairs
    #[arg(long, num_args = 1.., default_values_t = ["ST".to_string()])]
    pub variants: Vec<String>,

    /// CT channel pairs as "i,j"
    #[arg(long, num_args = 1..)]
    pub ct_pairs: Option<Vec<String>>,

    /// CD directed channel pairs as "i,j"
    #[arg(long, num_args = 1..)]
    pub cd_pairs: Option<Vec<String>>,

    /// Window length in samples
    #[arg(long, default_value_t = crate::DEFAULT_WINDOW_LENGTH, value_parser = clap::value_parser!(u32).range(1..))]
    pub wl: u32,

    /// Samples between windows: a result every ws samples
    #[arg(long, default_value_t = crate::DEFAULT_WINDOW_STEP, value_parser = clap::value_parser!(u32).range(1..))]
    pub ws: u32,

    /// Delay values
    #[arg(long, num_args = 1.., default_values_t = crate::DEFAULT_DELAYS)]
    pub delays: Vec<i32>,

    /// Model term indices
    #[arg(long, num_args = 1.., default_values_t = crate::DEFAULT_MODEL_TERMS)]
    pub model: Vec<i32>,

    /// A report of `ddalab classify`: the class of the latest segment of its channels, every --every seconds
    #[arg(long)]
    pub classify: Option<String>,

    /// Seconds per classified segment, as `ddalab classify --segment` trained it
    #[arg(long, default_value_t = 10.0, requires = "classify", value_parser = positive_seconds)]
    pub segment: f64,

    /// Seconds between classifications
    #[arg(long, default_value_t = 1.0, requires = "classify", value_parser = positive_seconds)]
    pub every: f64,

    /// Publish the results as LSL streams: <stream>-<variant> with a value per row, and <stream>-class markers
    #[arg(long)]
    pub outlet: bool,

    /// Serve samples and results to the web app on ws://127.0.0.1:PORT, which prints the address with its token
    #[arg(long)]
    pub serve: Option<u16>,

    /// Stop after this many seconds of stream; default: until interrupted
    #[arg(long)]
    pub duration: Option<f64>,

    /// Causal online Butterworth highpass cutoff in Hz
    #[arg(long)]
    pub highpass: Option<f64>,

    /// Causal online Butterworth lowpass cutoff in Hz
    #[arg(long)]
    pub lowpass: Option<f64>,

    /// Causal online power-line notch frequency in Hz (e.g. 50 or 60)
    #[arg(long)]
    pub notch: Option<f64>,

    /// Record filtered stream samples (`samples.csv`) and live DDA results (`results.jsonl`) to this directory
    #[arg(long)]
    pub record: Option<String>,

    /// Leave out the JSON line per result on stdout
    #[arg(long)]
    pub quiet: bool,
}

/// Where the labels come from: a table, annotations, or a participants column.
#[derive(Args)]
#[command(group(clap::ArgGroup::new("labels").required(true).args(["samples", "classes", "participants"])))]
pub struct ClassifyArgs {
    /// A TSV of labeled stretches: the columns file and label, and optional start and end (seconds; default the
    /// whole recording) and group (default the subject, sub-<label> in the path, else the file)
    #[arg(long)]
    pub samples: Option<String>,

    /// Recordings whose annotations (--classes) or subjects (--participants) give the labels
    #[arg(long, num_args = 1..)]
    pub files: Option<Vec<String>>,

    /// Classes from annotations: NAME takes the annotations whose text contains NAME, NAME=TEXT those containing TEXT,
    /// ignoring case. An annotation matching two classes goes to the first
    #[arg(long, num_args = 1.., requires = "files")]
    pub classes: Option<Vec<String>>,

    /// A class for stretches no annotation covers (more than a segment away from any): as many segments per recording
    /// as its annotated classes have, or --max-segments when it has none
    #[arg(long, requires = "classes")]
    pub rest: Option<String>,

    /// A BIDS participants.tsv: each recording is labeled with the --column value of its subject's row
    #[arg(long, requires_all = ["files", "column"])]
    pub participants: Option<String>,

    /// The participants.tsv column holding the class
    #[arg(long)]
    pub column: Option<String>,

    /// Seconds per segment: labeled stretches are cut into segments this long, and shorter events are lengthened
    #[arg(long, default_value_t = 10.0, value_parser = positive_seconds)]
    pub segment: f64,

    /// Most segments of one labeled stretch, evenly spaced
    #[arg(long, default_value_t = 20)]
    pub max_segments: usize,

    /// Channels by label. Default: the analysis channels of the first recording that BIDS does not mark bad. Every
    /// recording must have them
    #[arg(long, num_args = 1..)]
    pub channels: Option<Vec<String>>,

    /// Sampling rate in Hz for text files, which store none
    #[arg(long)]
    pub sr: Option<f64>,

    #[command(flatten)]
    pub reference: ReferenceArgs,

    /// Window length in samples
    #[arg(long, default_value_t = crate::DEFAULT_WINDOW_LENGTH, value_parser = clap::value_parser!(u32).range(1..))]
    pub wl: u32,

    /// Window step in samples
    #[arg(long, default_value_t = crate::DEFAULT_WINDOW_STEP, value_parser = clap::value_parser!(u32).range(1..))]
    pub ws: u32,

    /// Embedding dimension
    #[arg(long, default_value_t = crate::DEFAULT_MODEL_DIMENSION)]
    pub dm: u32,

    /// Polynomial order: the terms searched are the monomials up to it
    #[arg(long, default_value_t = crate::DEFAULT_POLYNOMIAL_ORDER)]
    pub order: u32,

    /// Model terms per structure
    #[arg(long, default_value_t = 3)]
    pub terms: usize,

    /// The two delays the term search runs at
    #[arg(long, num_args = 2, default_values_t = crate::DEFAULT_DELAYS)]
    pub delays: Vec<i32>,

    /// The smallest and largest delay of the delay search
    #[arg(long, num_args = 2, default_values_t = [1, 20])]
    pub delay_range: Vec<i32>,

    /// Folds of the grouped cross-validation (at most the number of groups)
    #[arg(long, default_value_t = 5)]
    pub folds: usize,

    /// Shrinkage of the LDA covariance toward a scaled identity, 0 to 1
    #[arg(long, default_value_t = 0.1)]
    pub shrinkage: f64,

    /// Skip the nested cross-validation, which scores the whole search without the optimism of choosing on the
    /// same folds
    #[arg(long)]
    pub no_nested: bool,

    /// Structures the report ranks
    #[arg(long, default_value_t = 20)]
    pub top: usize,

    /// The report JSON, with the trained model `ddalab predict` reads
    #[arg(short, long)]
    pub output: String,

    /// Optional zero-phase Butterworth highpass cutoff in Hz
    #[arg(long)]
    pub highpass: Option<f64>,

    /// Optional zero-phase Butterworth lowpass cutoff in Hz
    #[arg(long)]
    pub lowpass: Option<f64>,

    /// Optional zero-phase power-line notch frequency in Hz (e.g. 50 or 60)
    #[arg(long)]
    pub notch: Option<f64>,

    /// No progress on stderr
    #[arg(long)]
    pub quiet: bool,
}

#[derive(Args)]
pub struct PredictArgs {
    /// A report of `ddalab classify` (or its `model` alone)
    #[arg(long)]
    pub model: String,

    /// Recordings to classify; the model's reference and channels apply
    #[arg(long, num_args = 1.., required = true)]
    pub files: Vec<String>,

    /// Seconds per segment
    #[arg(long, default_value_t = 10.0, value_parser = positive_seconds)]
    pub segment: f64,

    /// Sampling rate in Hz for text files, which store none
    #[arg(long)]
    pub sr: Option<f64>,

    /// Output JSON (default: stdout)
    #[arg(short, long)]
    pub output: Option<String>,
}

#[derive(Args)]
pub struct McpArgs {
    /// Also give the agent annotation text and raw samples. HIPAA mode, the default, keeps both from the model
    /// provider: use this only for recordings without patient data
    #[arg(long = "no-hipaa", action = clap::ArgAction::SetFalse)]
    pub hipaa: bool,
}

/// Re-referencing, for the commands that read a recording.
#[derive(Args, Clone, Default)]
pub struct ReferenceArgs {
    /// Re-reference the analysis channels: average, bipolar, laplacian, or a montage TSV with the columns channel,
    /// source and weight. The derived channels replace the analysis channels, so --channels counts them
    #[arg(long)]
    pub reference: Option<String>,

    /// Electrode positions for --reference laplacian, a TSV with the columns name, x, y and z. Default: the
    /// subject's *_electrodes.tsv beside the recording
    #[arg(long, requires = "reference")]
    pub electrodes: Option<String>,
}

/// Default `--block-mb`.
pub const DEFAULT_BLOCK_MB: u64 = 512;

/// The DDA request `run` and `batch` make: `DdaArgs::request` turns these into a `DDARequest`.
#[derive(Args, Clone)]
pub struct DdaArgs {
    /// 0-based indices into the analysis channels (`ddalab inspect` shows the list).
    /// Defaults to every analysis channel BIDS channels.tsv does not mark bad.
    #[arg(long, num_args = 1..)]
    pub channels: Option<Vec<usize>>,

    /// Variants to run.
    /// Accepts abbreviations (ST, CT, CD, DE, SY) and app IDs
    /// (single_timeseries, cross_timeseries, cross_dynamical,
    ///  dynamical_ergodicity, synchronization).
    #[arg(long, default_values_t = vec!["ST".to_string()], num_args = 1..)]
    pub variants: Vec<String>,

    /// Window length in samples (default: 2000; mutually exclusive with --wl-s)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub wl: Option<u32>,

    /// Window length in seconds, converted to samples from each recording's sampling rate
    #[arg(long, conflicts_with = "wl", value_parser = positive_seconds)]
    pub wl_s: Option<f64>,

    /// Window step in samples (default: 1000, or half of --wl-s when --wl-s is used; mutually exclusive with --ws-s)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub ws: Option<u32>,

    /// Window step in seconds, converted to samples from each recording's sampling rate
    #[arg(long, conflicts_with = "ws", value_parser = positive_seconds)]
    pub ws_s: Option<f64>,

    /// Channels per CT and DE group when no pairs are given (default: every selected channel)
    #[arg(long)]
    pub ct_wl: Option<u32>,

    /// Channel stride between CT and DE groups (default: --ct-wl)
    #[arg(long)]
    pub ct_ws: Option<u32>,

    /// Delay values (tau) in samples (default: 7 10; mutually exclusive with --delays-ms)
    #[arg(long, num_args = 1..)]
    pub delays: Option<Vec<i32>>,

    /// Delay values (tau) in milliseconds, converted to samples from each recording's sampling rate
    #[arg(long, num_args = 1.., conflicts_with = "delays", value_parser = non_negative_ms)]
    pub delays_ms: Option<Vec<f64>>,

    /// Model term indices (for -MODEL), e.g. 1 2 10
    /// Defaults to backend defaults when omitted.
    #[arg(long, num_args = 1..)]
    pub model: Option<Vec<i32>>,

    /// Model dimension
    #[arg(long, default_value_t = crate::DEFAULT_MODEL_DIMENSION)]
    pub dm: u32,

    /// Polynomial order
    #[arg(long, default_value_t = crate::DEFAULT_POLYNOMIAL_ORDER)]
    pub order: u32,

    /// Number of tau values
    #[arg(long, default_value_t = crate::DEFAULT_NUM_TAU)]
    pub nr_tau: u32,

    /// CT channel pairs as "i,j" (e.g., "0,1" "0,2")
    #[arg(long, num_args = 1..)]
    pub ct_pairs: Option<Vec<String>>,

    /// CD directed channel pairs as "i,j" (e.g., "0,1" "1,0")
    #[arg(long, num_args = 1..)]
    pub cd_pairs: Option<Vec<String>>,

    /// Path to variant config JSON (app-compatible shape)
    /// Example:
    /// {"single_timeseries":{"selectedChannels":[0,1]},
    ///  "cross_timeseries":{"ctChannelPairs":[[0,1]]},
    ///  "cross_dynamical":{"cdChannelPairs":[[1,0]]}}
    #[arg(long)]
    pub variant_configs: Option<String>,

    /// Sampling rate in Hz
    #[arg(long)]
    pub sr: Option<f64>,

    /// Zero-phase Butterworth highpass cutoff in Hz
    #[arg(long)]
    pub highpass: Option<f64>,

    /// Zero-phase Butterworth lowpass cutoff in Hz
    #[arg(long)]
    pub lowpass: Option<f64>,

    /// Zero-phase power-line notch frequency in Hz (e.g. 50 or 60)
    #[arg(long)]
    pub notch: Option<f64>,

    #[command(flatten)]
    pub reference: ReferenceArgs,
}

/// The stretch of the recording `run` analyzes: seconds, or samples, which win. Default: all of it.
#[derive(Args, Clone, Default)]
pub struct RangeArgs {
    /// Start time in seconds
    #[arg(long)]
    pub start: Option<f64>,

    /// End time in seconds
    #[arg(long)]
    pub end: Option<f64>,

    /// Start sample index (alternative to --start)
    #[arg(long)]
    pub start_sample: Option<u64>,

    /// End sample index (alternative to --end)
    #[arg(long)]
    pub end_sample: Option<u64>,
}

#[derive(Args)]
pub struct RunArgs {
    /// Input data file path (EDF, BDF, BrainVision .vhdr, EEGLAB .set, FIFF .fif, NWB .nwb, ASCII/TXT/CSV)
    #[arg(long)]
    pub file: String,

    #[command(flatten)]
    pub dda: DdaArgs,

    #[command(flatten)]
    pub range: RangeArgs,

    /// Result document file (default: stdout)
    #[arg(short, long, conflicts_with = "bundle")]
    pub output: Option<String>,

    /// Write a bundle directory instead of one document: `manifest.json` and one .npy file per array
    #[arg(long)]
    pub bundle: Option<String>,

    /// Memory budget for the samples one block of windows reads, in MiB
    #[arg(long, default_value_t = DEFAULT_BLOCK_MB)]
    pub block_mb: u64,

    /// Compact JSON output (no indentation)
    #[arg(long, default_value_t = false)]
    pub compact: bool,

    /// Suppress progress messages on stderr
    #[arg(long, default_value_t = false)]
    pub quiet: bool,

    /// Compute device: cpu, gpu or gpu:N (any graphics card), cuda or cuda:N
    #[arg(long, default_value = "cpu")]
    pub device: crate::ComputeDevice,
}

#[derive(Args)]
pub struct InfoArgs {
    /// Output as JSON
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Args)]
pub struct VariantsArgs {
    /// Output as JSON
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Args)]
pub struct ValidateArgs {
    /// Input data file path
    #[arg(long)]
    pub file: String,

    /// Output as JSON
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Args)]
pub struct InspectArgs {
    /// Recording path (EDF, BDF, BrainVision .vhdr, ASCII/CSV)
    #[arg(long)]
    pub file: String,

    /// Sampling rate in Hz for text files, which store none
    #[arg(long)]
    pub sr: Option<f64>,

    #[command(flatten)]
    pub reference: ReferenceArgs,

    /// Output as JSON
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Args)]
pub struct SamplesArgs {
    /// Recording path (EDF, BDF, BrainVision .vhdr, ASCII/CSV)
    #[arg(long)]
    pub file: String,

    /// 0-based channel indices in the analysis channel list (`ddalab inspect` shows it)
    #[arg(long, num_args = 1.., required = true)]
    pub channels: Vec<usize>,

    /// First sample to write
    #[arg(long, default_value_t = 0)]
    pub start_sample: u64,

    /// Number of samples to write per channel
    #[arg(long)]
    pub count: usize,

    /// Sampling rate in Hz for text files, which store none
    #[arg(long)]
    pub sr: Option<f64>,

    #[command(flatten)]
    pub reference: ReferenceArgs,

    /// Output .npy file: little-endian f64, shape (count, channels), SI units
    #[arg(short, long)]
    pub output: String,
}

#[derive(Args)]
pub struct LandscapeArgs {
    /// Input data file path (EDF, BDF, BrainVision .vhdr, EEGLAB .set, FIFF .fif, NWB .nwb, ASCII/TXT/CSV)
    #[arg(long)]
    pub file: String,

    /// 0-based indices into the analysis channels (`ddalab inspect` shows the list).
    /// Defaults to every analysis channel BIDS channels.tsv does not mark bad.
    #[arg(long, num_args = 1..)]
    pub channels: Option<Vec<usize>>,

    #[command(flatten)]
    pub range: RangeArgs,

    /// Window length in samples (default: 2000; mutually exclusive with --wl-s)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub wl: Option<u32>,

    /// Window length in seconds, converted to samples from the recording's sampling rate
    #[arg(long, conflicts_with = "wl", value_parser = positive_seconds)]
    pub wl_s: Option<f64>,

    /// Window step in samples (default: 1000, or half of --wl-s when --wl-s is used; mutually exclusive with --ws-s)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub ws: Option<u32>,

    /// Window step in seconds, converted to samples from the recording's sampling rate
    #[arg(long, conflicts_with = "ws", value_parser = positive_seconds)]
    pub ws_s: Option<f64>,

    /// Smallest delay (tau) in samples (1 <= delay_min < delay_max <= delay_min + 60)
    #[arg(long, default_value_t = 1)]
    pub delay_min: i32,

    /// Largest delay (tau) in samples (1 <= delay_min < delay_max <= delay_min + 60)
    #[arg(long, default_value_t = 20)]
    pub delay_max: i32,

    /// Model dimension
    #[arg(long, default_value_t = crate::DEFAULT_MODEL_DIMENSION)]
    pub dm: u32,

    /// Polynomial order
    #[arg(long, default_value_t = crate::DEFAULT_POLYNOMIAL_ORDER)]
    pub order: u32,

    /// Model term indices (for -MODEL), e.g. 1 2 10
    #[arg(long, num_args = 1.., default_values_t = crate::DEFAULT_MODEL_TERMS)]
    pub model: Vec<i32>,

    /// Sampling rate in Hz for text files, which store none
    #[arg(long)]
    pub sr: Option<f64>,

    #[command(flatten)]
    pub reference: ReferenceArgs,

    /// Objective to rank delay pairs: min-fit-error (default), surrogate-gain, or contrast
    #[arg(long, default_value = "min-fit-error", value_parser = ["min-fit-error", "surrogate-gain", "contrast"])]
    pub objective: String,

    /// Contrast segment start time in seconds (for --objective contrast)
    #[arg(long)]
    pub contrast_start: Option<f64>,

    /// Contrast segment end time in seconds (for --objective contrast)
    #[arg(long)]
    pub contrast_end: Option<f64>,

    /// Optional zero-phase Butterworth highpass cutoff in Hz
    #[arg(long)]
    pub highpass: Option<f64>,

    /// Optional zero-phase Butterworth lowpass cutoff in Hz
    #[arg(long)]
    pub lowpass: Option<f64>,

    /// Optional zero-phase power-line notch frequency in Hz (e.g. 50 or 60)
    #[arg(long)]
    pub notch: Option<f64>,

    /// Output JSON file (default: stdout)
    #[arg(short, long)]
    pub output: Option<String>,

    /// Compact JSON output (no indentation)
    #[arg(long, default_value_t = false)]
    pub compact: bool,
}

#[derive(Args)]
pub struct QualityArgs {
    /// Input data file path
    #[arg(long)]
    pub file: String,

    /// 0-based analysis channel indices (default: all analysis channels)
    #[arg(long, num_args = 1..)]
    pub channels: Option<Vec<usize>>,

    #[command(flatten)]
    pub range: RangeArgs,

    /// Window length in samples
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub wl: Option<u32>,

    /// Window length in seconds
    #[arg(long, conflicts_with = "wl", value_parser = positive_seconds)]
    pub wl_s: Option<f64>,

    /// Window step in samples
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub ws: Option<u32>,

    /// Window step in seconds
    #[arg(long, conflicts_with = "ws", value_parser = positive_seconds)]
    pub ws_s: Option<f64>,

    /// Power-line frequency in Hz (50 or 60)
    #[arg(long, default_value_t = 60.0)]
    pub line_freq: f64,

    /// Exclude channels whose line-band/broadband power ratio exceeds this value
    #[arg(long, default_value_t = 0.10)]
    pub max_line_ratio: f64,

    /// Mask windows whose std falls below ratio * channel median std
    #[arg(long, default_value_t = 0.01)]
    pub min_std_ratio: f64,

    /// Sampling rate in Hz for text files
    #[arg(long)]
    pub sr: Option<f64>,

    #[command(flatten)]
    pub reference: ReferenceArgs,

    /// Output JSON file (default: stdout)
    #[arg(short, long)]
    pub output: Option<String>,

    /// Compact JSON output
    #[arg(long, default_value_t = false)]
    pub compact: bool,
}

#[derive(Args)]
pub struct DetectArgs {
    /// Input data file path
    #[arg(long)]
    pub file: String,

    /// 0-based analysis channel indices (default: all analysis channels not marked bad)
    #[arg(long, num_args = 1..)]
    pub channels: Option<Vec<usize>>,

    #[command(flatten)]
    pub range: RangeArgs,

    /// Window length in samples
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub wl: Option<u32>,

    /// Window length in seconds
    #[arg(long, conflicts_with = "wl", value_parser = positive_seconds)]
    pub wl_s: Option<f64>,

    /// Window step in samples
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub ws: Option<u32>,

    /// Window step in seconds
    #[arg(long, conflicts_with = "ws", value_parser = positive_seconds)]
    pub ws_s: Option<f64>,

    /// Delay values (tau) in samples
    #[arg(long, num_args = 1.., default_values_t = crate::DEFAULT_DELAYS)]
    pub delays: Vec<i32>,

    /// Model term indices
    #[arg(long, num_args = 1.., default_values_t = crate::DEFAULT_MODEL_TERMS)]
    pub model: Vec<i32>,

    /// Optional zero-phase Butterworth highpass cutoff in Hz
    #[arg(long)]
    pub highpass: Option<f64>,

    /// Optional zero-phase Butterworth lowpass cutoff in Hz
    #[arg(long)]
    pub lowpass: Option<f64>,

    /// Optional zero-phase power-line notch frequency in Hz
    #[arg(long)]
    pub notch: Option<f64>,

    /// Strictly causal rolling baseline duration in seconds
    #[arg(long, default_value_t = 30.0, value_parser = positive_seconds)]
    pub baseline_s: f64,

    /// Top-K channel robust z-scores averaged for the aggregate transition score
    #[arg(long, default_value_t = 3)]
    pub top_k: usize,

    /// Robust MAD z-score threshold for flagging a regime shift
    #[arg(long, default_value_t = 4.0)]
    pub z_threshold: f64,

    /// Minimum consecutive supra-threshold windows required to confirm an onset
    #[arg(long, default_value_t = 2)]
    pub min_consecutive: usize,

    /// Merge detected transitions separated by fewer than this many seconds
    #[arg(long, default_value_t = 5.0)]
    pub merge_gap_s: f64,

    /// Disable masking flatline/impulse artifact windows prior to baseline scoring
    #[arg(long, default_value_t = false)]
    pub no_artifact_mask: bool,

    /// Sampling rate in Hz for text files
    #[arg(long)]
    pub sr: Option<f64>,

    #[command(flatten)]
    pub reference: ReferenceArgs,

    /// Output JSON file (default: stdout)
    #[arg(short, long)]
    pub output: Option<String>,

    /// Compact JSON output
    #[arg(long, default_value_t = false)]
    pub compact: bool,
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("group_input").required(true).args(["manifest", "results"])))]
pub struct GroupArgs {
    /// Batch manifest JSON written by `ddalab batch`
    #[arg(long, group = "group_input")]
    pub manifest: Option<String>,

    /// Explicit list of DDALAB result JSON documents
    #[arg(long, num_args = 1.., group = "group_input")]
    pub results: Option<Vec<String>>,

    /// BIDS participants.tsv file for group stratification
    #[arg(long)]
    pub participants: Option<String>,

    /// Column in participants.tsv defining subject groups (e.g., group, outcome)
    #[arg(long, requires = "participants")]
    pub group_col: Option<String>,

    /// Optional TSV mapping channels/contacts to anatomical ROIs (columns: [subject], channel, roi)
    #[arg(long)]
    pub roi_map: Option<String>,

    /// Variant to aggregate (default: ST)
    #[arg(long, default_value = "ST")]
    pub variant: String,

    /// Metric to aggregate: q (default) or fit_error
    #[arg(long, default_value = "q", value_parser = ["q", "fit_error"])]
    pub metric: String,

    /// Optional annotation label substring to restrict windows to matching event spans
    #[arg(long)]
    pub event: Option<String>,

    /// Seconds before event onset when filtering by --event
    #[arg(long, default_value_t = 0.0)]
    pub event_pre_s: f64,

    /// Seconds after event onset when annotation duration is 0
    #[arg(long, default_value_t = 2.0)]
    pub event_post_s: f64,

    /// Number of subject-level permutations for two-group p-values
    #[arg(long, default_value_t = 1000)]
    pub permutations: usize,

    /// Deterministic PRNG seed for permutation tests
    #[arg(long, default_value_t = 0xDD41_AB01)]
    pub seed: u64,

    /// Optional tidy CSV path for per-subject feature rows
    #[arg(long)]
    pub csv: Option<String>,

    /// Output JSON file (default: stdout)
    #[arg(short, long)]
    pub output: Option<String>,

    /// Compact JSON output
    #[arg(long, default_value_t = false)]
    pub compact: bool,
}

#[derive(Args)]
pub struct BatchArgs {
    /// Glob pattern to match input files (e.g., "data/*.edf")
    #[arg(long, group = "input")]
    pub glob: Option<String>,

    /// Explicit list of input file paths
    #[arg(long, num_args = 1.., group = "input")]
    pub files: Option<Vec<String>>,

    /// BIDS directory to auto-discover compatible data files
    #[arg(long, group = "input")]
    pub bids_dir: Option<String>,

    #[command(flatten)]
    pub dda: DdaArgs,

    /// Output directory for the result documents `<stem>.<sha8>.dda.json`
    /// (default: each document is inlined in the manifest on stdout)
    #[arg(long)]
    pub output_dir: Option<String>,

    /// Write outputs under --output-dir using BIDS-Derivatives paths (`sub-<id>/..._desc-dda<VAR>_dda.json`) and dataset_description.json
    #[arg(long, default_value_t = false, requires = "output_dir")]
    pub bids_derivatives: bool,

    /// Memory budget for the samples one block of windows reads, in MiB
    #[arg(long, default_value_t = DEFAULT_BLOCK_MB)]
    pub block_mb: u64,

    /// Continue processing remaining files after a failure
    #[arg(long, default_value_t = false)]
    pub continue_on_error: bool,

    /// List matched files without running analysis
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,

    /// Compact JSON output (no indentation)
    #[arg(long, default_value_t = false)]
    pub compact: bool,

    /// Suppress progress messages on stderr
    #[arg(long, default_value_t = false)]
    pub quiet: bool,

    /// Compute device: cpu, gpu or gpu:N (any graphics card), cuda or cuda:N
    #[arg(long, default_value = "cpu")]
    pub device: crate::ComputeDevice,

    /// Evaluate quality rules per recording and exclude line-noise channels before running DDA
    #[arg(long, default_value_t = false)]
    pub exclude_noisy: bool,

    /// Power-line frequency in Hz for --exclude-noisy (50 or 60)
    #[arg(long, default_value_t = 60.0)]
    pub line_freq: f64,
}

/// Parse a channel pair string "i,j" into [usize; 2].
pub fn parse_pair(s: &str) -> Result<[usize; 2], String> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 2 {
        return Err(format!(
            "Invalid pair format '{}': expected 'i,j' where i and j are integers",
            s
        ));
    }
    let a = parts[0].trim().parse::<usize>().map_err(|_| {
        format!(
            "Invalid pair '{}': '{}' is not a valid integer",
            s, parts[0]
        )
    })?;
    let b = parts[1].trim().parse::<usize>().map_err(|_| {
        format!(
            "Invalid pair '{}': '{}' is not a valid integer",
            s, parts[1]
        )
    })?;
    Ok([a, b])
}

/// Parse a list of pair strings into Vec<[usize; 2]>.
pub fn parse_pairs(pairs: &[String]) -> Result<Vec<[usize; 2]>, String> {
    pairs.iter().map(|s| parse_pair(s)).collect()
}

/// A duration in seconds above zero: a zero or negative segment would cut a stretch into infinitely many.
fn positive_seconds(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(seconds) if seconds.is_finite() && seconds > 0.0 => Ok(seconds),
        _ => Err(format!("{text} is not a positive number of seconds")),
    }
}

/// A non-negative delay in milliseconds.
fn non_negative_ms(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(ms) if ms.is_finite() && ms >= 0.0 => Ok(ms),
        _ => Err(format!("{text} is not a non-negative number of milliseconds")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_pair_valid() {
        assert_eq!(parse_pair("0,1").unwrap(), [0, 1]);
        assert_eq!(parse_pair("3,7").unwrap(), [3, 7]);
        assert_eq!(parse_pair("0, 1").unwrap(), [0, 1]);
    }

    #[test]
    fn test_parse_pair_invalid() {
        assert!(parse_pair("abc").is_err());
        assert!(parse_pair("0,1,2").is_err());
        assert!(parse_pair("0").is_err());
        assert!(parse_pair("a,b").is_err());
    }

    #[test]
    fn test_parse_pairs() {
        let pairs = vec!["0,1".to_string(), "2,3".to_string()];
        let result = parse_pairs(&pairs).unwrap();
        assert_eq!(result, vec![[0, 1], [2, 3]]);
    }
}
