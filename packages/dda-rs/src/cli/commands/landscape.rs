use super::open;
use crate::cli::args::LandscapeArgs;
use crate::cli::dda_params::seconds_to_samples;
use crate::cli::{execution_error, input_error, output, Failure};
use crate::error::DDAError;
use crate::landscape::{
    compute_reader_delay_landscape, DelayLandscapeRequest, DelayLandscapeResult, LandscapeObjective,
};
use crate::types::PreprocessingOptions;

pub fn compute(args: &LandscapeArgs) -> Result<DelayLandscapeResult, Failure> {
    let reference = args.reference.parse().map_err(input_error)?;
    let (_, reader) = open(&args.file, args.sr, reference.as_ref()).map_err(input_error)?;
    let info = reader.info();
    let analysis = info.analysis_channels();

    let channels = match args.channels.as_ref().filter(|c| !c.is_empty()) {
        Some(channels) => channels.clone(),
        None => (0..analysis.len())
            .filter(|&i| !info.channels[analysis[i]].is_bad())
            .collect(),
    };
    if channels.is_empty() {
        return Err(input_error(format!(
            "{} has no analysis channel to run on",
            args.file
        )));
    }

    let rate = info.sample_rate_hz;
    if (args.wl_s.is_some() || args.ws_s.is_some()) && (!rate.is_finite() || rate <= 0.0) {
        return Err(input_error(format!(
            "{}: cannot convert physical-time parameters without a positive sampling rate (got {rate})",
            args.file
        )));
    }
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
    if window_step > window_length {
        return Err(input_error(format!(
            "Window step ({window_step}) must not exceed window length ({window_length})"
        )));
    }

    let (first, last) = args.range.samples(info, &args.file).map_err(input_error)?;
    let objective = match args.objective.as_str() {
        "surrogate-gain" => LandscapeObjective::SurrogateGain,
        "contrast" => LandscapeObjective::Contrast,
        _ => LandscapeObjective::MinFitError,
    };
    let contrast_start_sample = args
        .contrast_start
        .map(|s| (s.max(0.0) * rate).floor() as u64);
    let contrast_end_sample = args
        .contrast_end
        .map(|s| (s.max(0.0) * rate).floor() as u64);
    let request = DelayLandscapeRequest {
        channels,
        start_sample: first,
        end_sample: last.saturating_add(1),
        window_length,
        window_step,
        dm: args.dm,
        order: args.order,
        model_terms: args.model.clone(),
        delay_min: args.delay_min,
        delay_max: args.delay_max,
        preprocessing_options: PreprocessingOptions {
            highpass: args.highpass,
            lowpass: args.lowpass,
            notch: args.notch,
        },
        sampling_rate: Some(rate),
        objective,
        contrast_start_sample,
        contrast_end_sample,
    };

    compute_reader_delay_landscape(&*reader, &request).map_err(|error| match error {
        DDAError::InvalidParameter(_) => input_error(error),
        other => execution_error(format!("{}: {other}", args.file)),
    })
}

pub fn execute(args: LandscapeArgs) -> Result<(), Failure> {
    let result = compute(&args)?;
    output::write_json(&result, args.compact, args.output.as_deref()).map_err(execution_error)
}
