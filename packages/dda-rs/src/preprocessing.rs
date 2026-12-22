//! Zero-phase Butterworth bandpass and notch IIR filtering (forward-backward SOS `filtfilt`)
//! matching the biquad design used in `ddalab-web/src/core/filter.ts`.

use crate::error::{DDAError, Result};
use crate::types::PreprocessingOptions;
use std::f64::consts::PI;

/// 4th-order Butterworth cascade: two 2nd-order sections (forward+backward = 8th-order zero-phase).
const BUTTERWORTH_Q: [f64; 2] = [0.541_196_100_146_197, 1.306_562_964_876_376_6];
const NOTCH_WIDTH_HZ: f64 = 2.0;

#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Biquad {
    fn lowpass(hz: f64, q: f64, rate: f64) -> Self {
        let w = 2.0 * PI * hz / rate;
        let (sin_w, cos_w) = w.sin_cos();
        let alpha = sin_w / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w) * 0.5) / a0,
            b1: (1.0 - cos_w) / a0,
            b2: ((1.0 - cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }

    fn highpass(hz: f64, q: f64, rate: f64) -> Self {
        let w = 2.0 * PI * hz / rate;
        let (sin_w, cos_w) = w.sin_cos();
        let alpha = sin_w / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w) * 0.5) / a0,
            b1: -(1.0 + cos_w) / a0,
            b2: ((1.0 + cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }

    fn notch(hz: f64, rate: f64) -> Self {
        let w = 2.0 * PI * hz / rate;
        let (sin_w, cos_w) = w.sin_cos();
        let q = (hz / NOTCH_WIDTH_HZ).max(1.0);
        let alpha = sin_w / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: 1.0 / a0,
            b1: (-2.0 * cos_w) / a0,
            b2: 1.0 / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
        }
    }

    #[inline]
    fn filter_in_place(&self, signal: &mut [f64]) {
        let (mut z1, mut z2) = (0.0_f64, 0.0_f64);
        let (b0, b1, b2, a1, a2) = (self.b0, self.b1, self.b2, self.a1, self.a2);
        for x in signal.iter_mut() {
            let v = *x;
            let y = b0 * v + z1;
            z1 = b1 * v - a1 * y + z2;
            z2 = b2 * v - a2 * y;
            *x = y;
        }
    }

    #[inline]
    fn step(&self, x: f64, z1: &mut f64, z2: &mut f64) -> f64 {
        let y = self.b0 * x + *z1;
        *z1 = self.b1 * x - self.a1 * y + *z2;
        *z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Stateful strictly causal multi-channel biquad cascade for real-time sample-by-sample streaming.
#[derive(Debug, Clone)]
pub struct CausalBiquadCascade {
    sections: Vec<Biquad>,
    state: Vec<(f64, f64)>,
    n_channels: usize,
}

impl CausalBiquadCascade {
    pub fn new(n_channels: usize, spec: FilterSpec, sample_rate_hz: f64) -> Self {
        let mut sections = Vec::with_capacity(6);
        if spec.is_active() && sample_rate_hz.is_finite() && sample_rate_hz > 0.0 {
            let nyquist = sample_rate_hz * 0.5;
            if let Some(hp) = spec.highpass.filter(|&f| f > 0.0 && f < nyquist) {
                for q in BUTTERWORTH_Q {
                    sections.push(Biquad::highpass(hp, q, sample_rate_hz));
                }
            }
            if let Some(lp) = spec.lowpass.filter(|&f| f > 0.0 && f < nyquist) {
                for q in BUTTERWORTH_Q {
                    sections.push(Biquad::lowpass(lp, q, sample_rate_hz));
                }
            }
            if let Some(notch) = spec.notch.filter(|&f| f > 0.0 && f < nyquist) {
                sections.push(Biquad::notch(notch, sample_rate_hz));
            }
        }
        let state = vec![(0.0, 0.0); n_channels * sections.len()];
        Self {
            sections,
            state,
            n_channels,
        }
    }

    pub fn is_active(&self) -> bool {
        !self.sections.is_empty()
    }

    /// Filters one multi-channel sample row causally in place.
    #[inline]
    pub fn process_row(&mut self, row: &mut [f64]) {
        if self.sections.is_empty() {
            return;
        }
        let n_sec = self.sections.len();
        for (ch, val) in row.iter_mut().take(self.n_channels).enumerate() {
            let mut x = *val;
            if !x.is_finite() {
                continue;
            }
            let base = ch * n_sec;
            for (s, sec) in self.sections.iter().enumerate() {
                let (ref mut z1, ref mut z2) = self.state[base + s];
                x = sec.step(x, z1, z2);
            }
            *val = x;
        }
    }
}

/// Complete filter specification (bandpass + optional power-line notch).
#[derive(Debug, Clone, Copy, Default)]
pub struct FilterSpec {
    pub highpass: Option<f64>,
    pub lowpass: Option<f64>,
    pub notch: Option<f64>,
}

impl FilterSpec {
    pub fn from_options(options: &PreprocessingOptions) -> Self {
        Self {
            highpass: options.highpass,
            lowpass: options.lowpass,
            notch: options.notch,
        }
    }

    pub fn is_active(&self) -> bool {
        self.highpass.is_some() || self.lowpass.is_some() || self.notch.is_some()
    }
}

/// Samples of context needed on each side of a block so zero-phase `filtfilt` matches a whole-recording pass.
pub fn settling_halo(spec: FilterSpec, sample_rate_hz: f64) -> usize {
    if !spec.is_active() || !(sample_rate_hz.is_finite() && sample_rate_hz > 0.0) {
        return 0;
    }
    let hp_s = spec
        .highpass
        .filter(|&f| f.is_finite() && f > 0.0)
        .map_or(0.0, |f| 4.0 / f);
    let lp_s = spec
        .lowpass
        .filter(|&f| f.is_finite() && f > 0.0)
        .map_or(0.0, |f| 4.0 / f);
    let notch_s = spec
        .notch
        .filter(|&f| f.is_finite() && f > 0.0)
        .map_or(0.0, |_| 4.0 / NOTCH_WIDTH_HZ);
    let max_s = hp_s.max(lp_s).max(notch_s);
    let min_halo = 64usize;
    let max_halo = (10.0 * sample_rate_hz).ceil().max(min_halo as f64) as usize;
    ((max_s * sample_rate_hz).ceil() as usize).clamp(min_halo, max_halo)
}

/// Validates filter cutoffs against `sample_rate_hz` and builds the biquad cascade.
pub fn validate_preprocessing(
    options: &PreprocessingOptions,
    sample_rate_hz: Option<f64>,
) -> Result<()> {
    let spec = FilterSpec::from_options(options);
    if !spec.is_active() {
        return Ok(());
    }
    let rate = sample_rate_hz.ok_or_else(|| {
        DDAError::InvalidParameter(
            "highpass/lowpass preprocessing requires sampling_rate to be set".to_string(),
        )
    })?;
    if !(rate.is_finite() && rate > 0.0) {
        return Err(DDAError::InvalidParameter(format!(
            "sampling_rate must be positive and finite for filtering, got {rate}"
        )));
    }
    let nyquist = rate * 0.5;
    if let Some(hp) = spec.highpass {
        if !(hp.is_finite() && hp > 0.0 && hp < nyquist) {
            return Err(DDAError::InvalidParameter(format!(
                "highpass {hp} Hz must be in (0, {nyquist}) Hz"
            )));
        }
    }
    if let Some(lp) = spec.lowpass {
        if !(lp.is_finite() && lp > 0.0 && lp < nyquist) {
            return Err(DDAError::InvalidParameter(format!(
                "lowpass {lp} Hz must be in (0, {nyquist}) Hz"
            )));
        }
    }
    if let (Some(hp), Some(lp)) = (spec.highpass, spec.lowpass) {
        if hp >= lp {
            return Err(DDAError::InvalidParameter(format!(
                "highpass ({hp} Hz) must be below lowpass ({lp} Hz)"
            )));
        }
    }
    if let Some(notch) = spec.notch {
        if !(notch.is_finite() && notch > 0.0 && notch < nyquist) {
            return Err(DDAError::InvalidParameter(format!(
                "notch {notch} Hz must be in (0, {nyquist}) Hz"
            )));
        }
    }
    Ok(())
}

/// Applies zero-phase forward-backward IIR filtering in place to one contiguous channel slice.
/// Uses odd-reflection edge padding (`2*x[0] - x[k]`) to minimize boundary transients.
/// Skips channels that contain non-finite samples or fewer than 4 points.
pub fn filtfilt_channel(signal: &mut [f64], spec: FilterSpec, sample_rate_hz: f64) {
    if !spec.is_active() || signal.len() < 4 || !(sample_rate_hz > 0.0) {
        return;
    }
    if signal.iter().any(|v| !v.is_finite()) {
        return;
    }
    let nyquist = sample_rate_hz * 0.5;
    let mut sections = Vec::with_capacity(6);
    if let Some(hp) = spec.highpass.filter(|&f| f > 0.0 && f < nyquist) {
        for q in BUTTERWORTH_Q {
            sections.push(Biquad::highpass(hp, q, sample_rate_hz));
        }
    }
    if let Some(lp) = spec.lowpass.filter(|&f| f > 0.0 && f < nyquist) {
        for q in BUTTERWORTH_Q {
            sections.push(Biquad::lowpass(lp, q, sample_rate_hz));
        }
    }
    if let Some(notch) = spec.notch.filter(|&f| f > 0.0 && f < nyquist) {
        sections.push(Biquad::notch(notch, sample_rate_hz));
    }
    if sections.is_empty() {
        return;
    }

    let n = signal.len();
    let pad = (n - 1).min((sections.len() * 6).max(32).min(sample_rate_hz as usize));
    let mut buf = Vec::with_capacity(n + 2 * pad);
    let x0 = signal[0];
    let xn = signal[n - 1];
    for k in (1..=pad).rev() {
        buf.push(2.0 * x0 - signal[k]);
    }
    buf.extend_from_slice(signal);
    for k in 1..=pad {
        buf.push(2.0 * xn - signal[n - 1 - k]);
    }

    // Forward pass through all sections.
    for sec in &sections {
        sec.filter_in_place(&mut buf);
    }
    // Reverse, backward pass, reverse back for zero phase distortion.
    buf.reverse();
    for sec in &sections {
        sec.filter_in_place(&mut buf);
    }
    buf.reverse();

    signal.copy_from_slice(&buf[pad..pad + n]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_phase_bandpass_attenuates_out_of_band_without_phase_shift() {
        let fs = 500.0;
        let n = 4000;
        // Mix 1 Hz drift + 10 Hz passband + 60 Hz line noise + 120 Hz high-freq noise.
        let make = |f: f64| -> Vec<f64> {
            (0..n)
                .map(|i| (2.0 * PI * f * (i as f64) / fs).sin())
                .collect()
        };
        let s10 = make(10.0);
        let s60 = make(60.0);
        let s120 = make(120.0);
        let mut mixed: Vec<f64> = (0..n).map(|i| 0.5 + s10[i] + s60[i] + s120[i]).collect();

        let spec = FilterSpec {
            highpass: Some(3.0),
            lowpass: Some(30.0),
            notch: Some(60.0),
        };
        filtfilt_channel(&mut mixed, spec, fs);

        // Inside steady-state interior [500..3500], 10 Hz component should remain in-phase (> 0.99 corr)
        // and out-of-band energy should be heavily attenuated.
        let mut dot = 0.0;
        let mut norm_m = 0.0;
        let mut norm_s = 0.0;
        for i in 500..3500 {
            dot += mixed[i] * s10[i];
            norm_m += mixed[i] * mixed[i];
            norm_s += s10[i] * s10[i];
        }
        let corr = dot / (norm_m.sqrt() * norm_s.sqrt());
        assert!(corr > 0.995, "expected zero-phase passband preservation, corr={corr}");
    }

    #[test]
    fn settling_halo_scales_with_filter_cutoff() {
        assert_eq!(settling_halo(FilterSpec::default(), 500.0), 0);
        let fast = FilterSpec {
            lowpass: Some(40.0),
            ..Default::default()
        };
        let slow = FilterSpec {
            highpass: Some(1.0),
            ..Default::default()
        };
        assert!(settling_halo(slow, 500.0) > settling_halo(fast, 500.0));
        assert!(settling_halo(slow, 500.0) >= 2000);
    }

    #[test]
    fn causal_online_filter_attenuates_60hz_and_dc_drift() {
        let fs = 500.0;
        let spec = FilterSpec {
            highpass: Some(2.0),
            lowpass: Some(40.0),
            notch: Some(60.0),
        };
        let mut filt = CausalBiquadCascade::new(1, spec, fs);
        let mut filt_noise = CausalBiquadCascade::new(1, spec, fs);
        let mut pass_energy = 0.0;
        let mut noise_energy = 0.0;
        for i in 0..3000 {
            let t = i as f64 / fs;
            let mut row_pass = [(2.0 * PI * 10.0 * t).sin()];
            let mut row_noise = [5.0 + 3.0 * (2.0 * PI * 60.0 * t).sin()];
            filt.process_row(&mut row_pass);
            filt_noise.process_row(&mut row_noise);
            if i >= 1500 {
                pass_energy += row_pass[0] * row_pass[0];
                noise_energy += row_noise[0] * row_noise[0];
            }
        }
        assert!(pass_energy > 500.0, "passband energy too low: {pass_energy}");
        assert!(
            noise_energy < 0.05 * pass_energy,
            "expected strong DC+60Hz attenuation: noise={noise_energy}, pass={pass_energy}"
        );
    }
}
