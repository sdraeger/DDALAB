use super::open;
use crate::cli::args::QualityArgs;
use crate::cli::dda_params::seconds_to_samples;
use crate::cli::{execution_error, input_error, output, Failure};
use crate::quality::{evaluate_reader_quality, QualityConfig, QualityReport};

pub fn compute(args: &QualityArgs) -> Result<QualityReport, Failure> {
    let reference = args.reference.parse().map_err(input_error)?;
    let (_, reader) = open(&args.file, args.sr, reference.as_ref()).map_err(input_error)?;
    let info = reader.info();
    let rate = info.sample_rate_hz;
    if (args.wl_s.is_some() || args.ws_s.is_some()) && (!rate.is_finite() || rate <= 0.0) {
        return Err(input_error(format!(
            "{}: cannot convert physical-time parameters without a positive sampling rate (got {rate})",
            args.file
        )));
    }
    let window_length = match args.wl_s {
        Some(s) => seconds_to_samples(s, rate, "--wl-s").map_err(input_error)? as usize,
        None => args.wl.unwrap_or(crate::DEFAULT_WINDOW_LENGTH) as usize,
    };
    let window_step = match args.ws_s {
        Some(s) => seconds_to_samples(s, rate, "--ws-s").map_err(input_error)? as usize,
        None => match args.ws {
            Some(ws) => ws as usize,
            None if args.wl_s.is_some() => (window_length / 2).max(1),
            None => crate::DEFAULT_WINDOW_STEP as usize,
        },
    };
    let (first, last) = args.range.samples(info, &args.file).map_err(input_error)?;
    let cfg = QualityConfig {
        line_freq_hz: args.line_freq,
        line_band_half_width_hz: 2.0,
        broadband_low_hz: 0.5,
        broadband_high_hz: 200.0,
        max_line_power_ratio: args.max_line_ratio,
        min_window_std_ratio: args.min_std_ratio,
        max_window_std_ratio: 10.0,
        window_length,
        window_step,
        start_sample: first,
        end_sample: Some(last.saturating_add(1)),
        channels: args.channels.clone(),
    };
    evaluate_reader_quality(&*reader, &cfg).map_err(execution_error)
}

pub fn execute(args: QualityArgs) -> Result<(), Failure> {
    let report = compute(&args)?;
    output::write_json(&report, args.compact, args.output.as_deref()).map_err(execution_error)
}
