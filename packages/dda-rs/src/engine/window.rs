use crate::error::{DDAError, Result};
use rayon::prelude::*;

use super::model::ModelSpec;
use super::PARALLEL_BATCH_MIN_LEN;

/// Runs of this many equal samples in a window are missing.
pub(crate) const NR_EXCLUDE: usize = 10;

/// Pre-transposed channel-major view of a recording slice `[bounds.start .. bounds.start + bounds.len]`.
/// For channels without NaNs, infinities, or constant runs >= `NR_EXCLUDE`, the unnormalized derivative
/// is computed once for the entire recording and reused across all overlapping windows.
pub(crate) struct ColumnDataset {
    /// Channel-major raw samples (length `rows` per channel, ±inf mapped to NaN).
    channels: Vec<Vec<f64>>,
    /// Precomputed raw derivative for clean channels (length `rows - 2 * dm`, offset by `dm`), `None` if dirty.
    raw_deriv: Vec<Option<Vec<f64>>>,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    dm: usize,
}

impl ColumnDataset {
    /// Builds directly from channel-major slices `columns[channel][sample]` (zero transpose).
    /// Maps `±inf` to `NaN` in place and precomputes raw derivatives once for clean channels.
    pub(crate) fn from_columns(
        mut columns: Vec<Vec<f64>>,
        start: usize,
        len: usize,
        dm: usize,
    ) -> Self {
        let cols = columns.len();
        let total = columns.first().map_or(0, Vec::len);
        let end = (start + len).min(total);
        let rows = end.saturating_sub(start);

        let build_deriv = |col: &mut Vec<f64>| -> Option<Vec<f64>> {
            if start > 0 || end < col.len() {
                *col = col[start..end].to_vec();
            }
            let mut non_finite = false;
            for v in col.iter_mut() {
                if !v.is_finite() {
                    if v.is_infinite() {
                        *v = f64::NAN;
                    }
                    non_finite = true;
                }
            }
            if non_finite || dm == 0 || rows <= 2 * dm || has_constant_run(col, NR_EXCLUDE) {
                None
            } else {
                let mut d = vec![0.0_f64; rows - 2 * dm];
                compute_deriv_finite(col, &mut d, dm, 0);
                Some(d)
            }
        };

        let raw_deriv = if cols >= PARALLEL_BATCH_MIN_LEN && rayon::current_thread_index().is_none()
        {
            columns.par_iter_mut().map(build_deriv).collect()
        } else {
            columns.iter_mut().map(build_deriv).collect()
        };

        Self {
            channels: columns,
            raw_deriv,
            rows,
            cols,
            dm,
        }
    }

    /// Applies an in-place channel transform (e.g. zero-phase filtering) and recomputes raw derivatives.
    pub(crate) fn transform_channels<F>(&mut self, f: F)
    where
        F: Fn(&mut [f64]) + Sync + Send,
    {
        let rows = self.rows;
        let dm = self.dm;
        let recompute = |(col, deriv): (&mut Vec<f64>, &mut Option<Vec<f64>>)| {
            f(col);
            let mut non_finite = false;
            for v in col.iter_mut() {
                if !v.is_finite() {
                    if v.is_infinite() {
                        *v = f64::NAN;
                    }
                    non_finite = true;
                }
            }
            *deriv = if non_finite || dm == 0 || rows <= 2 * dm || has_constant_run(col, NR_EXCLUDE)
            {
                None
            } else {
                let mut d = vec![0.0_f64; rows - 2 * dm];
                compute_deriv_finite(col, &mut d, dm, 0);
                Some(d)
            };
        };
        if self.cols >= PARALLEL_BATCH_MIN_LEN && rayon::current_thread_index().is_none() {
            self.channels
                .par_iter_mut()
                .zip(self.raw_deriv.par_iter_mut())
                .for_each(recompute);
        } else {
            self.channels
                .iter_mut()
                .zip(self.raw_deriv.iter_mut())
                .for_each(recompute);
        }
    }

    pub(crate) fn from_rows(
        samples: &[Vec<f64>],
        start: usize,
        len: usize,
        cols: usize,
        dm: usize,
    ) -> Self {
        let end = (start + len).min(samples.len());
        let rows = end.saturating_sub(start);
        let slice = &samples[start..end];
        let build_channel = |c: usize| -> (Vec<f64>, Option<Vec<f64>>) {
            let mut col = vec![0.0_f64; rows];
            let mut non_finite = false;
            for (r, row) in slice.iter().enumerate() {
                let mut v = row[c];
                if !v.is_finite() {
                    if v.is_infinite() {
                        v = f64::NAN;
                    }
                    non_finite = true;
                }
                col[r] = v;
            }
            let deriv = if non_finite
                || dm == 0
                || rows <= 2 * dm
                || has_constant_run(&col, NR_EXCLUDE)
            {
                None
            } else {
                let mut d = vec![0.0_f64; rows - 2 * dm];
                compute_deriv_finite(&col, &mut d, dm, 0);
                Some(d)
            };
            (col, deriv)
        };

        let (channels, raw_deriv): (Vec<Vec<f64>>, Vec<Option<Vec<f64>>>) =
            if cols >= PARALLEL_BATCH_MIN_LEN && rayon::current_thread_index().is_none() {
                (0..cols).into_par_iter().map(build_channel).unzip()
            } else {
                (0..cols).map(build_channel).unzip()
            };

        Self {
            channels,
            raw_deriv,
            rows,
            cols,
            dm,
        }
    }

    /// Prepares one window starting at relative offset `rel_start` (0 = `bounds.start`) with zero
    /// row-major transpose and zero redundant derivative computation on clean channels.
    pub(crate) fn prepare_window(&self, rel_start: usize, model: &ModelSpec) -> Result<PreparedWindow> {
        let span = model.span();
        let dm = model.dm;
        if dm == 0 {
            return Err(DDAError::InvalidParameter(
                "the derivative needs dm of at least 1".to_string(),
            ));
        }
        if span <= 2 * dm {
            return Err(DDAError::InvalidParameter(format!(
                "Need more than 2*dm={} rows for derivative computation, got {}",
                2 * dm,
                span
            )));
        }
        let shifted_rows = span
            .checked_sub(2 * dm)
            .ok_or_else(|| DDAError::InvalidParameter("Invalid shifted row count".to_string()))?;
        let window_length = shifted_rows.checked_sub(model.max_delay).ok_or_else(|| {
            DDAError::InvalidParameter(
                "Window length became negative after max(TAU) trim".to_string(),
            )
        })?;
        let cols = self.cols;
        let max_delay = model.max_delay;
        let in_bounds = rel_start + span <= self.rows;
        let can_reuse_deriv = in_bounds && dm == self.dm;

        let mut shifted = vec![0.0_f64; cols * shifted_rows];
        let mut deriv = vec![f64::NAN; cols * window_length];
        let mut all_finite = vec![false; cols];
        let mut scratch = Vec::new();

        for c in 0..cols {
            let col_shifted = &mut shifted[c * shifted_rows..(c + 1) * shifted_rows];
            let col_deriv = &mut deriv[c * window_length..(c + 1) * window_length];

            if can_reuse_deriv {
                if let Some(ref pre_deriv) = self.raw_deriv[c] {
                    // Fast path: clean channel in-bounds — reuse precomputed raw derivative directly.
                    let src = &self.channels[c][rel_start + dm..rel_start + dm + shifted_rows];
                    let (mean, scale) = mean_and_std_finite(src);
                    if scale.is_finite() && scale != 0.0 {
                        let inv_scale = 1.0 / scale;
                        for (dst, &v) in col_shifted.iter_mut().zip(src) {
                            *dst = (v - mean) * inv_scale;
                        }
                        let d_src = &pre_deriv[rel_start + max_delay..rel_start + max_delay + window_length];
                        for (dst, &v) in col_deriv.iter_mut().zip(d_src) {
                            *dst = v * inv_scale;
                        }
                        all_finite[c] = mean.is_finite() && inv_scale.is_finite();
                    } else {
                        col_shifted.copy_from_slice(src);
                        col_deriv.fill(f64::NAN);
                        all_finite[c] = false;
                    }
                    continue;
                }
            }

            // Fallback path: padded final window or channel containing NaN/flat runs.
            scratch.resize(span, 0.0);
            let avail_end = (rel_start + span).min(self.rows);
            let avail = avail_end.saturating_sub(rel_start);
            if avail > 0 {
                scratch[..avail].copy_from_slice(&self.channels[c][rel_start..avail_end]);
            }
            if avail < span {
                let filler = if avail > 0 {
                    scratch[avail - 1]
                } else {
                    f64::NAN
                };
                scratch[avail..span].fill(filler);
            }
            let mut any_nan = scratch.iter().any(|v| !v.is_finite());
            if apply_nan_runs_1d(&mut scratch, NR_EXCLUDE) {
                any_nan = true;
            }
            if !any_nan {
                compute_deriv_finite(&scratch, col_deriv, dm, max_delay);
                let src = &scratch[dm..dm + shifted_rows];
                let (mean, scale) = mean_and_std_finite(src);
                if scale.is_finite() && scale != 0.0 {
                    let inv_scale = 1.0 / scale;
                    for (dst, &v) in col_shifted.iter_mut().zip(src) {
                        *dst = (v - mean) * inv_scale;
                    }
                    for v in col_deriv.iter_mut() {
                        *v *= inv_scale;
                    }
                    all_finite[c] = mean.is_finite() && inv_scale.is_finite();
                } else {
                    col_shifted.copy_from_slice(src);
                    col_deriv.fill(f64::NAN);
                    all_finite[c] = false;
                }
            } else {
                compute_deriv_nan_aware(&scratch, col_deriv, dm, max_delay);
                let src = &scratch[dm..dm + shifted_rows];
                let (mean, scale) = mean_and_std_nan_aware(src);
                if scale.is_finite() && scale != 0.0 {
                    let inv_scale = 1.0 / scale;
                    let mut clean = true;
                    for (dst, &v) in col_shifted.iter_mut().zip(src) {
                        let s = (v - mean) * inv_scale;
                        if !s.is_finite() {
                            clean = false;
                        }
                        *dst = s;
                    }
                    for v in col_deriv.iter_mut() {
                        *v *= inv_scale;
                        if !v.is_finite() {
                            clean = false;
                        }
                    }
                    all_finite[c] = clean;
                } else {
                    col_shifted.copy_from_slice(src);
                    col_deriv.fill(f64::NAN);
                    all_finite[c] = false;
                }
            }
        }

        Ok(PreparedWindow {
            shifted,
            deriv,
            cols,
            shifted_rows,
            window_length,
            max_delay,
            all_finite,
        })
    }
}

/// Returns true if `col` contains any run of at least `nr_exclude` identical values.
fn has_constant_run(col: &[f64], nr_exclude: usize) -> bool {
    if nr_exclude == 0 || col.len() < nr_exclude {
        return false;
    }
    let mut run_len = 1usize;
    let mut prev = col[0];
    for &cur in &col[1..] {
        if prev == cur {
            run_len += 1;
            if run_len >= nr_exclude {
                return true;
            }
        } else {
            run_len = 1;
        }
        prev = cur;
    }
    false
}

/// Contiguous channel-major prepared window: channel `c` occupies
/// `shifted[c * shifted_rows .. (c + 1) * shifted_rows]` and
/// `deriv[c * window_length .. (c + 1) * window_length]`.
#[derive(Debug, Clone)]
pub(crate) struct PreparedWindow {
    shifted: Vec<f64>,
    deriv: Vec<f64>,
    pub(crate) cols: usize,
    pub(crate) shifted_rows: usize,
    pub(crate) window_length: usize,
    pub(crate) max_delay: usize,
    /// True when channel `c` has zero NaN/non-finite entries in both `shifted` and `deriv`.
    all_finite: Vec<bool>,
}

impl PreparedWindow {
    #[inline]
    pub(crate) fn channel_shifted(&self, channel: usize) -> &[f64] {
        let start = channel * self.shifted_rows;
        &self.shifted[start..start + self.shifted_rows]
    }

    #[inline]
    pub(crate) fn channel_deriv(&self, channel: usize) -> &[f64] {
        let start = channel * self.window_length;
        &self.deriv[start..start + self.window_length]
    }

    #[inline]
    pub(crate) fn channel_all_finite(&self, channel: usize) -> bool {
        self.all_finite[channel]
    }

    #[allow(dead_code)]
    pub(crate) fn from_raw(raw_window: &[Vec<f64>], model: &ModelSpec) -> Result<Self> {
        if raw_window.is_empty() {
            return Err(DDAError::InvalidParameter(
                "Raw DDA window is empty".to_string(),
            ));
        }
        let cols = raw_window[0].len();
        Self::from_slice_padded(raw_window, 0, raw_window.len(), cols, model)
    }

    /// Prepares one window directly from `samples[start..start + span]`, repeating the last
    /// available sample of each channel if `start + span > samples.len()`.
    pub(crate) fn from_slice_padded(
        samples: &[Vec<f64>],
        start: usize,
        span: usize,
        cols: usize,
        model: &ModelSpec,
    ) -> Result<Self> {
        if span == 0 || start >= samples.len() {
            return Err(DDAError::InvalidParameter(
                "Raw DDA window is empty".to_string(),
            ));
        }
        let dm = model.dm;
        if dm == 0 {
            return Err(DDAError::InvalidParameter(
                "the derivative needs dm of at least 1".to_string(),
            ));
        }
        if span <= 2 * dm {
            return Err(DDAError::InvalidParameter(format!(
                "Need more than 2*dm={} rows for derivative computation, got {}",
                2 * dm,
                span
            )));
        }
        let shifted_rows = span
            .checked_sub(2 * dm)
            .ok_or_else(|| DDAError::InvalidParameter("Invalid shifted row count".to_string()))?;
        let window_length = shifted_rows.checked_sub(model.max_delay).ok_or_else(|| {
            DDAError::InvalidParameter(
                "Window length became negative after max(TAU) trim".to_string(),
            )
        })?;

        // Transpose row-major input into contiguous channel-major buffer in one pass,
        // mapping ±inf to NaN and padding past EOF with each channel's own last sample.
        let avail_end = (start + span).min(samples.len());
        let avail = avail_end - start;
        let mut raw_cols = vec![0.0_f64; cols * span];
        let mut has_non_finite = vec![false; cols];

        for (r, row) in samples[start..avail_end].iter().enumerate() {
            for c in 0..cols {
                let mut v = row[c];
                if !v.is_finite() {
                    if v.is_infinite() {
                        v = f64::NAN;
                    }
                    has_non_finite[c] = true;
                }
                raw_cols[c * span + r] = v;
            }
        }
        if avail < span {
            let last_row = &samples[avail_end - 1];
            for c in 0..cols {
                let mut filler = last_row[c];
                if !filler.is_finite() {
                    if filler.is_infinite() {
                        filler = f64::NAN;
                    }
                    has_non_finite[c] = true;
                }
                raw_cols[c * span + avail..c * span + span].fill(filler);
            }
        }

        let mut shifted = vec![0.0_f64; cols * shifted_rows];
        let mut deriv = vec![f64::NAN; cols * window_length];
        let mut all_finite = vec![false; cols];

        let max_delay = model.max_delay;
        let process_channel =
            |(col_raw, (col_shifted, (col_deriv, (non_finite, is_all_finite)))): (
                &mut [f64],
                (&mut [f64], (&mut [f64], (bool, &mut bool))),
            )| {
                let mut any_nan = non_finite;
                if apply_nan_runs_1d(col_raw, NR_EXCLUDE) {
                    any_nan = true;
                }
                if !any_nan {
                    compute_deriv_finite(col_raw, col_deriv, dm, max_delay);
                    let src = &col_raw[dm..dm + shifted_rows];
                    let (mean, scale) = mean_and_std_finite(src);
                    if scale.is_finite() && scale != 0.0 {
                        let inv_scale = 1.0 / scale;
                        for (dst, &v) in col_shifted.iter_mut().zip(src) {
                            *dst = (v - mean) * inv_scale;
                        }
                        for v in col_deriv.iter_mut() {
                            *v *= inv_scale;
                        }
                        *is_all_finite = mean.is_finite() && inv_scale.is_finite();
                    } else {
                        col_shifted.copy_from_slice(src);
                        col_deriv.fill(f64::NAN);
                        *is_all_finite = false;
                    }
                } else {
                    compute_deriv_nan_aware(col_raw, col_deriv, dm, max_delay);
                    let src = &col_raw[dm..dm + shifted_rows];
                    let (mean, scale) = mean_and_std_nan_aware(src);
                    if scale.is_finite() && scale != 0.0 {
                        let inv_scale = 1.0 / scale;
                        let mut clean = true;
                        for (dst, &v) in col_shifted.iter_mut().zip(src) {
                            let s = (v - mean) * inv_scale;
                            if !s.is_finite() {
                                clean = false;
                            }
                            *dst = s;
                        }
                        for v in col_deriv.iter_mut() {
                            *v *= inv_scale;
                            if !v.is_finite() {
                                clean = false;
                            }
                        }
                        *is_all_finite = clean;
                    } else {
                        col_shifted.copy_from_slice(src);
                        col_deriv.fill(f64::NAN);
                        *is_all_finite = false;
                    }
                }
            };

        if cols >= PARALLEL_BATCH_MIN_LEN && rayon::current_thread_index().is_none() {
            raw_cols
                .par_chunks_exact_mut(span)
                .zip(shifted.par_chunks_exact_mut(shifted_rows))
                .zip(deriv.par_chunks_exact_mut(window_length))
                .zip(has_non_finite.par_iter().copied())
                .zip(all_finite.par_iter_mut())
                .for_each(|((((r, s), d), nf), af)| process_channel((r, (s, (d, (nf, af))))));
        } else {
            raw_cols
                .chunks_exact_mut(span)
                .zip(shifted.chunks_exact_mut(shifted_rows))
                .zip(deriv.chunks_exact_mut(window_length))
                .zip(has_non_finite.iter().copied())
                .zip(all_finite.iter_mut())
                .for_each(|((((r, s), d), nf), af)| process_channel((r, (s, (d, (nf, af))))));
        }

        Ok(PreparedWindow {
            shifted,
            deriv,
            cols,
            shifted_rows,
            window_length,
            max_delay,
            all_finite,
        })
    }
}

/// Replaces runs of at least `nr_exclude` equal values with `NaN` in place; returns true if any run was masked.
fn apply_nan_runs_1d(col: &mut [f64], nr_exclude: usize) -> bool {
    let rows = col.len();
    if nr_exclude == 0 || rows < nr_exclude {
        return false;
    }
    let mut masked = false;
    let mut run_start = 0usize;
    let mut run_len = 1usize;
    let mut prev = col[0];
    for row in 1..rows {
        let cur = col[row];
        if prev == cur {
            run_len += 1;
        } else {
            if run_len >= nr_exclude {
                col[run_start..row].fill(f64::NAN);
                masked = true;
            }
            run_start = row;
            run_len = 1;
        }
        prev = cur;
    }
    if run_len >= nr_exclude {
        col[run_start..rows].fill(f64::NAN);
        masked = true;
    }
    masked
}

fn compute_deriv_finite(col: &[f64], out: &mut [f64], dm: usize, max_delay: usize) {
    let base = dm + max_delay;
    let n = out.len();
    if dm == 4 {
        let p1 = &col[base + 1..base + 1 + n];
        let m1 = &col[base - 1..base - 1 + n];
        let p2 = &col[base + 2..base + 2 + n];
        let m2 = &col[base - 2..base - 2 + n];
        let p3 = &col[base + 3..base + 3 + n];
        let m3 = &col[base - 3..base - 3 + n];
        let p4 = &col[base + 4..base + 4 + n];
        let m4 = &col[base - 4..base - 4 + n];
        for i in 0..n {
            let v = (p1[i] - m1[i])
                + (p2[i] - m2[i]) * 0.5
                + (p3[i] - m3[i]) / 3.0
                + (p4[i] - m4[i]) * 0.25;
            out[i] = v * 0.25;
        }
    } else {
        let inv_dm = 1.0 / (dm as f64);
        out.fill(0.0);
        for stencil in 1..=dm {
            let inv_s = 1.0 / (stencil as f64);
            let plus = &col[base + stencil..base + stencil + n];
            let minus = &col[base - stencil..base - stencil + n];
            for i in 0..n {
                out[i] += (plus[i] - minus[i]) * inv_s;
            }
        }
        for v in out.iter_mut() {
            *v *= inv_dm;
        }
    }
}

fn compute_deriv_nan_aware(col: &[f64], out: &mut [f64], dm: usize, max_delay: usize) {
    let base = dm + max_delay;
    let inv_dm = 1.0 / (dm as f64);
    for (i, dst) in out.iter_mut().enumerate() {
        let center = base + i;
        let mut valid = !col[center].is_nan();
        let mut value = 0.0;
        if valid {
            for stencil in 1..=dm {
                let plus = col[center + stencil];
                let minus = col[center - stencil];
                if plus.is_nan() || minus.is_nan() {
                    valid = false;
                    break;
                }
                value += (plus - minus) / (stencil as f64);
            }
        }
        *dst = if valid { value * inv_dm } else { f64::NAN };
    }
}

#[inline]
fn mean_and_std_finite(slice: &[f64]) -> (f64, f64) {
    let n = slice.len();
    if n < 2 {
        return (f64::NAN, f64::NAN);
    }
    let mut s0 = 0.0;
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    let mut s3 = 0.0;
    let chunks = slice.chunks_exact(4);
    let rem = chunks.remainder();
    for c in chunks {
        s0 += c[0];
        s1 += c[1];
        s2 += c[2];
        s3 += c[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for &v in rem {
        sum += v;
    }
    let mean = sum / (n as f64);

    let mut q0 = 0.0;
    let mut q1 = 0.0;
    let mut q2 = 0.0;
    let mut q3 = 0.0;
    let chunks = slice.chunks_exact(4);
    let rem = chunks.remainder();
    for c in chunks {
        let d0 = c[0] - mean;
        let d1 = c[1] - mean;
        let d2 = c[2] - mean;
        let d3 = c[3] - mean;
        q0 += d0 * d0;
        q1 += d1 * d1;
        q2 += d2 * d2;
        q3 += d3 * d3;
    }
    let mut sq = (q0 + q1) + (q2 + q3);
    for &v in rem {
        let d = v - mean;
        sq += d * d;
    }
    (mean, (sq / ((n - 1) as f64)).sqrt())
}

fn mean_and_std_nan_aware(slice: &[f64]) -> (f64, f64) {
    let mut sum = 0.0;
    let mut count = 0usize;
    for &v in slice {
        if !v.is_nan() {
            sum += v;
            count += 1;
        }
    }
    if count < 2 {
        return (sum / (count as f64), f64::NAN);
    }
    let mean = sum / (count as f64);
    let mut sq = 0.0;
    for &v in slice {
        if !v.is_nan() {
            let d = v - mean;
            sq += d * d;
        }
    }
    (mean, (sq / ((count - 1) as f64)).sqrt())
}
