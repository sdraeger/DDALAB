//! Declarative, non-destructive signal quality rules evaluated directly on raw recordings:
//! - Line-noise power ratio (`[line_freq - half_width, line_freq + half_width]` vs broadband power)
//! - Amplifier saturation / clipping / flatline window masking (`std < min_std_ratio * median_std`
//!   or constant runs >= `NR_EXCLUDE`).
//! Matches the ECoG quality rules in the DDALAB JNM manuscript.

use crate::engine::window::NR_EXCLUDE;
use crate::error::{DDAError, Result};
use crate::io::Reader;
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityConfig {
    /// Power-line frequency in Hz (typically 60.0 or 50.0).
    #[serde(default = "default_line_freq")]
    pub line_freq_hz: f64,
    /// Half-width around `line_freq_hz` in Hz (default 2.0 => 58-62 Hz).
    #[serde(default = "default_line_half_width")]
    pub line_band_half_width_hz: f64,
    /// Broadband lower bound in Hz (default 0.5).
    #[serde(default = "default_broadband_low")]
    pub broadband_low_hz: f64,
    /// Broadband upper bound in Hz (default 200.0, clamped to Nyquist).
    #[serde(default = "default_broadband_high")]
    pub broadband_high_hz: f64,
    /// Exclude channel when line-band power / broadband power exceeds this threshold (default 0.10).
    #[serde(default = "default_max_line_ratio")]
    pub max_line_power_ratio: f64,
    /// Mask window when its raw std falls below `min_window_std_ratio * channel_median_std` (default 0.01).
    #[serde(default = "default_min_std_ratio")]
    pub min_window_std_ratio: f64,
    /// Mask window when its raw std exceeds `max_window_std_ratio * channel_median_std` (impulse/movement artifact; default 10.0, 0 disables).
    #[serde(default = "default_max_std_ratio")]
    pub max_window_std_ratio: f64,
    /// Window length in samples.
    pub window_length: usize,
    /// Window step in samples.
    pub window_step: usize,
    /// Optional start sample (inclusive, default 0).
    #[serde(default)]
    pub start_sample: u64,
    /// Optional end sample (exclusive; `None` = full recording).
    #[serde(default)]
    pub end_sample: Option<u64>,
    /// Optional subset of analysis channel indices (`None` = all analysis channels).
    #[serde(default)]
    pub channels: Option<Vec<usize>>,
}

fn default_line_freq() -> f64 {
    60.0
}
fn default_line_half_width() -> f64 {
    2.0
}
fn default_broadband_low() -> f64 {
    0.5
}
fn default_broadband_high() -> f64 {
    200.0
}
fn default_max_line_ratio() -> f64 {
    0.10
}
fn default_min_std_ratio() -> f64 {
    0.01
}
fn default_max_std_ratio() -> f64 {
    10.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelQuality {
    pub channel_index: usize,
    pub label: String,
    pub line_power_ratio: f64,
    pub excluded_line_noise: bool,
    pub median_window_std: f64,
    pub masked_window_count: usize,
    pub flatline_window_count: usize,
    #[serde(default)]
    pub impulse_window_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityReport {
    pub sample_rate_hz: f64,
    pub total_windows: usize,
    pub excluded_channels: Vec<usize>,
    pub channels: Vec<ChannelQuality>,
    /// `[channel_pos][window_idx]`: `true` when window is masked (saturation, flatline, or non-finite).
    pub window_mask: Vec<Vec<bool>>,
}

/// Evaluates quality rules directly from a `Reader` using columnar reads.
pub fn evaluate_reader_quality(reader: &dyn Reader, config: &QualityConfig) -> Result<QualityReport> {
    let info = reader.info();
    let analysis = info.analysis_channels();
    let chosen: Vec<usize> = match &config.channels {
        Some(list) if !list.is_empty() => {
            let mut out = Vec::with_capacity(list.len());
            for &idx in list {
                let rec_ch = *analysis.get(idx).ok_or_else(|| {
                    DDAError::InvalidParameter(format!(
                        "channel {idx} is out of range for {} analysis channels",
                        analysis.len()
                    ))
                })?;
                out.push(rec_ch);
            }
            out
        }
        _ => analysis.clone(),
    };
    let start = config.start_sample.min(info.sample_count);
    let end = config
        .end_sample
        .unwrap_or(info.sample_count)
        .min(info.sample_count);
    if end <= start {
        return Err(DDAError::InvalidParameter(
            "quality range is empty".to_string(),
        ));
    }
    let rows = (end - start) as usize;
    let labels: Vec<String> = chosen
        .iter()
        .map(|&c| info.channels[c].label.clone())
        .collect();
    let logical_indices: Vec<usize> = match &config.channels {
        Some(list) if !list.is_empty() => list.clone(),
        _ => (0..chosen.len()).collect(),
    };
    let columns = reader.read_columns(&chosen, start, rows)?;
    evaluate_columns_quality(&columns, &labels, &logical_indices, info.sample_rate_hz, config)
}

/// Evaluates line-noise ratio and per-window saturation/flatline masks on channel-major `columns`.
pub fn evaluate_columns_quality(
    columns: &[Vec<f64>],
    labels: &[String],
    channel_indices: &[usize],
    sample_rate_hz: f64,
    config: &QualityConfig,
) -> Result<QualityReport> {
    if config.window_length < 2 || config.window_step == 0 {
        return Err(DDAError::InvalidParameter(
            "window_length must be >= 2 and window_step >= 1".to_string(),
        ));
    }
    let n_samples = columns.first().map_or(0, Vec::len);
    let total_windows = if n_samples >= config.window_length {
        1 + (n_samples - config.window_length) / config.window_step
    } else {
        0
    };

    let eval_one = |idx: usize| -> (ChannelQuality, Vec<bool>) {
        let col = &columns[idx];
        let line_ratio = welch_line_power_ratio(
            col,
            sample_rate_hz,
            config.line_freq_hz,
            config.line_band_half_width_hz,
            config.broadband_low_hz,
            config.broadband_high_hz,
        );
        let excluded_line_noise =
            line_ratio.is_finite() && line_ratio > config.max_line_power_ratio;

        let mut stds = Vec::with_capacity(total_windows);
        let mut flat_flags = Vec::with_capacity(total_windows);
        for w in 0..total_windows {
            let s0 = w * config.window_step;
            let slice = &col[s0..s0 + config.window_length];
            let (std, has_flat) = window_std_and_flatline(slice);
            stds.push(std);
            flat_flags.push(has_flat);
        }
        let mut finite_stds: Vec<f64> = stds.iter().copied().filter(|v| v.is_finite()).collect();
        finite_stds.sort_by(|a, b| a.total_cmp(b));
        let median_std = if finite_stds.is_empty() {
            f64::NAN
        } else {
            let mid = finite_stds.len() / 2;
            if finite_stds.len() % 2 == 1 {
                finite_stds[mid]
            } else {
                0.5 * (finite_stds[mid - 1] + finite_stds[mid])
            }
        };
        let threshold = if median_std.is_finite() {
            median_std * config.min_window_std_ratio
        } else {
            f64::INFINITY
        };
        let high_threshold = if median_std.is_finite() && config.max_window_std_ratio > 0.0 {
            median_std * config.max_window_std_ratio
        } else {
            f64::INFINITY
        };

        let mut mask = vec![false; total_windows];
        let mut masked_count = 0usize;
        let mut flat_count = 0usize;
        let mut impulse_count = 0usize;
        for w in 0..total_windows {
            if flat_flags[w] {
                flat_count += 1;
            }
            let low_amp = !stds[w].is_finite() || stds[w] < threshold;
            let high_amp = stds[w].is_finite() && stds[w] > high_threshold;
            if high_amp {
                impulse_count += 1;
            }
            if low_amp || flat_flags[w] || high_amp {
                mask[w] = true;
                masked_count += 1;
            }
        }
        let ch_q = ChannelQuality {
            channel_index: channel_indices.get(idx).copied().unwrap_or(idx),
            label: labels
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("Ch {}", idx + 1)),
            line_power_ratio: line_ratio,
            excluded_line_noise,
            median_window_std: median_std,
            masked_window_count: masked_count,
            flatline_window_count: flat_count,
            impulse_window_count: impulse_count,
        };
        (ch_q, mask)
    };

    #[cfg(not(target_arch = "wasm32"))]
    let results: Vec<(ChannelQuality, Vec<bool>)> =
        (0..columns.len()).into_par_iter().map(eval_one).collect();
    #[cfg(target_arch = "wasm32")]
    let results: Vec<(ChannelQuality, Vec<bool>)> = (0..columns.len()).map(eval_one).collect();

    let mut channels = Vec::with_capacity(results.len());
    let mut window_mask = Vec::with_capacity(results.len());
    let mut excluded_channels = Vec::new();
    for (cq, mask) in results {
        if cq.excluded_line_noise {
            excluded_channels.push(cq.channel_index);
        }
        channels.push(cq);
        window_mask.push(mask);
    }

    Ok(QualityReport {
        sample_rate_hz,
        total_windows,
        excluded_channels,
        channels,
        window_mask,
    })
}

fn window_std_and_flatline(slice: &[f64]) -> (f64, bool) {
    let n = slice.len();
    if n < 2 {
        return (f64::NAN, false);
    }
    let mut sum = 0.0;
    let mut count = 0usize;
    let mut run_len = 1usize;
    let mut has_flat = false;
    let mut prev = slice[0];
    if prev.is_finite() {
        sum += prev;
        count += 1;
    }
    for &v in &slice[1..] {
        if v.is_finite() {
            sum += v;
            count += 1;
        }
        if v == prev {
            run_len += 1;
            if run_len >= NR_EXCLUDE {
                has_flat = true;
            }
        } else {
            run_len = 1;
        }
        prev = v;
    }
    if count < 2 {
        return (f64::NAN, has_flat);
    }
    let mean = sum / count as f64;
    let mut sq = 0.0;
    for &v in slice {
        if v.is_finite() {
            let d = v - mean;
            sq += d * d;
        }
    }
    ((sq / (count - 1) as f64).sqrt(), has_flat)
}

/// Welch Hann-windowed radix-2 FFT power ratio of `[line_hz - half_w, line_hz + half_w]`
/// relative to `[broad_lo, min(broad_hi, fs/2)]`.
fn welch_line_power_ratio(
    signal: &[f64],
    fs: f64,
    line_hz: f64,
    half_w: f64,
    broad_lo: f64,
    broad_hi: f64,
) -> f64 {
    if !(fs > 0.0) || signal.len() < 16 || line_hz >= fs * 0.5 {
        return 0.0;
    }
    // Choose a power-of-two segment length near 2 seconds (clamped to [64, 4096] and <= signal.len()).
    let target = (fs * 2.0).round() as usize;
    let mut nfft = 64usize;
    while nfft * 2 <= target.min(4096) && nfft * 2 <= signal.len() {
        nfft *= 2;
    }
    if nfft > signal.len() {
        return 0.0;
    }
    let hop = (nfft / 2).max(1);
    let hann: Vec<f64> = (0..nfft)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f64 / (nfft - 1) as f64).cos()))
        .collect();

    let half_bins = nfft / 2 + 1;
    let mut psd = vec![0.0_f64; half_bins];
    let mut segs = 0usize;
    let mut re = vec![0.0_f64; nfft];
    let mut im = vec![0.0_f64; nfft];

    let mut pos = 0usize;
    while pos + nfft <= signal.len() {
        let slice = &signal[pos..pos + nfft];
        if slice.iter().all(|v| v.is_finite()) {
            let mean: f64 = slice.iter().sum::<f64>() / nfft as f64;
            for i in 0..nfft {
                re[i] = (slice[i] - mean) * hann[i];
                im[i] = 0.0;
            }
            fft_radix2(&mut re, &mut im);
            for k in 0..half_bins {
                psd[k] += re[k] * re[k] + im[k] * im[k];
            }
            segs += 1;
        }
        pos += hop;
    }
    if segs == 0 {
        return f64::NAN;
    }

    let df = fs / nfft as f64;
    let hi_bound = broad_hi.min(fs * 0.5);
    let line_lo = line_hz - half_w;
    let line_hi = line_hz + half_w;
    let mut broad_power = 0.0;
    let mut line_power = 0.0;
    for (k, &p) in psd.iter().enumerate() {
        let f = k as f64 * df;
        if f >= broad_lo && f <= hi_bound {
            broad_power += p;
            if f >= line_lo && f <= line_hi {
                line_power += p;
            }
        }
    }
    if broad_power > 0.0 {
        line_power / broad_power
    } else {
        0.0
    }
}

/// In-place iterative radix-2 Cooley-Tukey FFT (`re.len() == im.len() == 2^m`).
fn fft_radix2(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = -2.0 * PI / len as f64;
        let (w_im, w_re) = angle.sin_cos();
        for start in (0..n).step_by(len) {
            let (mut ur, mut ui) = (1.0_f64, 0.0_f64);
            for k in 0..half {
                let u_idx = start + k;
                let v_idx = u_idx + half;
                let tr = ur * re[v_idx] - ui * im[v_idx];
                let ti = ur * im[v_idx] + ui * re[v_idx];
                re[v_idx] = re[u_idx] - tr;
                im[v_idx] = im[u_idx] - ti;
                re[u_idx] += tr;
                im[u_idx] += ti;
                let next_ur = ur * w_re - ui * w_im;
                ui = ur * w_im + ui * w_re;
                ur = next_ur;
            }
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_60hz_line_noise_and_saturated_windows() {
        let fs = 500.0;
        let n = 5000;
        // Ch 0: clean 10 Hz + 23 Hz signal; Ch 1: strong 60 Hz hum (> 80% power).
        // Ch 0 windows around [2000..3000] pinned at saturation (-12.65).
        let mut ch0: Vec<f64> = (0..n)
            .map(|i| {
                let t = i as f64 / fs;
                (2.0 * PI * 10.0 * t).sin() + 0.5 * (2.0 * PI * 23.0 * t).cos()
            })
            .collect();
        for v in &mut ch0[2000..2600] {
            *v = -12.65;
        }
        // Inject a high-amplitude impulse pop around [4000..4050].
        for i in 4000..4050 {
            ch0[i] = if i % 2 == 0 { 250.0 } else { -250.0 };
        }
        let ch1: Vec<f64> = (0..n)
            .map(|i| {
                let t = i as f64 / fs;
                0.1 * (2.0 * PI * 10.0 * t).sin() + 5.0 * (2.0 * PI * 60.0 * t).sin()
            })
            .collect();

        let cfg = QualityConfig {
            line_freq_hz: 60.0,
            line_band_half_width_hz: 2.0,
            broadband_low_hz: 0.5,
            broadband_high_hz: 200.0,
            max_line_power_ratio: 0.10,
            min_window_std_ratio: 0.01,
            max_window_std_ratio: 10.0,
            window_length: 500,
            window_step: 250,
            start_sample: 0,
            end_sample: None,
            channels: None,
        };
        let rep = evaluate_columns_quality(
            &[ch0, ch1],
            &["C0".into(), "C1".into()],
            &[0, 1],
            fs,
            &cfg,
        )
        .unwrap();

        assert!(!rep.channels[0].excluded_line_noise);
        assert!(rep.channels[1].excluded_line_noise);
        assert!(rep.channels[1].line_power_ratio > 0.8);
        assert_eq!(rep.excluded_channels, vec![1]);
        assert!(rep.channels[0].masked_window_count >= 2);
        assert!(rep.channels[0].flatline_window_count >= 1);
        assert!(rep.channels[0].impulse_window_count >= 1);
    }
}
