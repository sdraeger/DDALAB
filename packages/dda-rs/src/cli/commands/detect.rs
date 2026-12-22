use super::open;
use crate::cli::args::DetectArgs;
use crate::cli::dda_params::seconds_to_samples;
use crate::cli::{execution_error, input_error, output, Failure};
use crate::detect::{detect_reader_transitions, DetectConfig, DetectReport};
use crate::types::PreprocessingOptions;

pub fn compute(args: &DetectArgs) -> Result<DetectReport, Failure> {
    let reference = args.reference.parse().map_err(input_error)?;
    let (_, reader) = open(&args.file, args.sr, reference.as_ref()).map_err(input_error)?;
    let info = reader.info();
    let rate = info.sample_rate_hz;
    let window_length = match args.wl_s {
        Some(s) => seconds_to_samples(s, rate, "--wl-s").map_err(input_error)?,
        None => args.wl.unwrap_or(crate::DEFAULT_WINDOW_LENGTH),
    };
    let window_step = match args.ws_s {
        Some(s) => seconds_to_samples(s, rate, "--ws-s").map_err(input_error)?,
        None => match args.ws {
            Some(ws) => ws,
            None if args.wl_s.is_some() => (window_length / 2).max(1),
            None => crate::DEFAULT_WINDOW_STEP,
        },
    };
    let (first, last) = args.range.samples(info, &args.file).map_err(input_error)?;
    let cfg = DetectConfig {
        channels: args.channels.clone(),
        start_sample: first,
        end_sample: Some(last.saturating_add(1)),
        window_length,
        window_step,
        delays: args.delays.clone(),
        model_terms: args.model.clone(),
        preprocessing_options: PreprocessingOptions {
            highpass: args.highpass,
            lowpass: args.lowpass,
            notch: args.notch,
        },
        baseline_s: args.baseline_s,
        top_k: args.top_k,
        z_threshold: args.z_threshold,
        min_consecutive: args.min_consecutive,
        merge_gap_s: args.merge_gap_s,
        mask_artifacts: !args.no_artifact_mask,
    };
    detect_reader_transitions(&*reader, &cfg).map_err(execution_error)
}

pub fn execute(args: DetectArgs) -> Result<(), Failure> {
    let report = compute(&args)?;
    output::write_json(&report, args.compact, args.output.as_deref()).map_err(execution_error)
}
