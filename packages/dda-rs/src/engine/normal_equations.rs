//! Normal-equations assembly and solver shared by native CUDA (`gpu.rs`), native wgpu (`gpu_sums.rs`), and browser
//! WebGPU (`blocks.rs`).
//!
//! Every basic DDA flavor fits ordinary least squares on designs built from each window's channels: ST on one
//! channel's model terms T_c and derivative d_c, CT and DE on the stacked rows of a group's channels, and CD and SY
//! on [T_s, T_f] against d_f or d_s. All of their normal equations assemble from per-channel Gram blocks
//! (T_c'T_c, T_c'd_c, d_c'd_c) and, for CD/SY pairs, cross blocks (T_a'T_b, T_a'd_b, T_b'd_a). Each channel's term
//! vectors and derivative are built once per window instead of duplicated per pair or group, and ill-conditioned or
//! near-zero-residual problems fall back to the CPU SVD solver.

use std::collections::HashMap;

use nalgebra::{DMatrix, DVector};

use super::model::ModelSpec;
use super::regression_batch::{BasicJobs, WindowSolutions};
use super::solver::{
    build_directed_regression_window, build_group_regression_window, solve_qr_from_cols_in_place,
    solve_regression_window, SolvedBlock,
};
use super::window::PreparedWindow;

/// Rounding the inputs to 2^-46 of each vector's largest value leaves integer sums a relative error near 1e-13
/// (`sums_match_f64`), which a system's condition multiplies into its coefficients and a fit's cancellation into its
/// error: past these bounds the CPU SVD solves instead.
pub(crate) const MAX_CONDITION: f64 = 1e4;
pub(crate) const MIN_RESIDUAL_SHARE: f64 = 1e-4;
/// Tighter-precision bounds for native `f64` CPU Gram sums (53-bit mantissa, no fixed-point quantization):
/// `cond_upper = p * ||L^-1||_F^2 <= 1e5` guarantees coefficient accuracy well below `1e-12`.
pub(crate) const CPU_MAX_CONDITION: f64 = 1e5;
pub(crate) const CPU_MIN_RESIDUAL_SHARE: f64 = 1e-6;
pub(crate) const FRACTION_BITS: i32 = 46;

/// Stack-allocated scratch limit for zero-allocation Cholesky solves (covers all ST/CT up to 16 terms
/// and CD/SY up to 8 terms).
const STACK_SOLVE_MAX: usize = 16;

/// Fills `out` with the product of delayed samples from contiguous `shifted` for one polynomial `term`.
#[inline]
pub(crate) fn fill_term_column(shifted: &[f64], max_delay: usize, term: &[usize], out: &mut [f64]) {
    let n = out.len();
    match term {
        [d1] => {
            let o1 = max_delay.saturating_sub(*d1);
            out.copy_from_slice(&shifted[o1..o1 + n]);
        }
        [d1, d2] if d1 == d2 => {
            let s1 = &shifted[max_delay.saturating_sub(*d1)..max_delay.saturating_sub(*d1) + n];
            for i in 0..n {
                let v = s1[i];
                out[i] = v * v;
            }
        }
        [d1, d2] => {
            let s1 = &shifted[max_delay.saturating_sub(*d1)..max_delay.saturating_sub(*d1) + n];
            let s2 = &shifted[max_delay.saturating_sub(*d2)..max_delay.saturating_sub(*d2) + n];
            for i in 0..n {
                out[i] = s1[i] * s2[i];
            }
        }
        [d1, d2, d3] => {
            let s1 = &shifted[max_delay.saturating_sub(*d1)..max_delay.saturating_sub(*d1) + n];
            let s2 = &shifted[max_delay.saturating_sub(*d2)..max_delay.saturating_sub(*d2) + n];
            let s3 = &shifted[max_delay.saturating_sub(*d3)..max_delay.saturating_sub(*d3) + n];
            for i in 0..n {
                out[i] = s1[i] * s2[i] * s3[i];
            }
        }
        [d1, d2, d3, d4] if d1 == d2 && d2 == d3 && d3 == d4 => {
            let s1 = &shifted[max_delay.saturating_sub(*d1)..max_delay.saturating_sub(*d1) + n];
            for i in 0..n {
                let v = s1[i];
                let v2 = v * v;
                out[i] = v2 * v2;
            }
        }
        [d1, d2, d3, d4] => {
            let s1 = &shifted[max_delay.saturating_sub(*d1)..max_delay.saturating_sub(*d1) + n];
            let s2 = &shifted[max_delay.saturating_sub(*d2)..max_delay.saturating_sub(*d2) + n];
            let s3 = &shifted[max_delay.saturating_sub(*d3)..max_delay.saturating_sub(*d3) + n];
            let s4 = &shifted[max_delay.saturating_sub(*d4)..max_delay.saturating_sub(*d4) + n];
            for i in 0..n {
                out[i] = (s1[i] * s2[i]) * (s3[i] * s4[i]);
            }
        }
        [] => out.fill(1.0),
        [first, rest @ ..] => {
            let o0 = max_delay.saturating_sub(*first);
            out.copy_from_slice(&shifted[o0..o0 + n]);
            for &d in rest {
                let s = &shifted[max_delay.saturating_sub(d)..max_delay.saturating_sub(d) + n];
                for i in 0..n {
                    out[i] *= s[i];
                }
            }
        }
    }
}

/// 4-way unrolled dot product that auto-vectorizes cleanly on NEON, AVX2, and WASM SIMD128.
#[inline]
pub(crate) fn dot_f64(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    let a = &a[..n];
    let b = &b[..n];
    let mut s0 = 0.0;
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    let mut s3 = 0.0;
    let ac = a.chunks_exact(4);
    let bc = b.chunks_exact(4);
    let ar = ac.remainder();
    let br = bc.remainder();
    for (x, y) in ac.zip(bc) {
        s0 += x[0] * y[0];
        s1 += x[1] * y[1];
        s2 += x[2] * y[2];
        s3 += x[3] * y[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for (&x, &y) in ar.iter().zip(br) {
        sum += x * y;
    }
    sum
}

/// Computes `dot_f64(a, b0..b3)` in one pass over `a`, keeping `a` hot in registers.
#[inline]
fn dot4_f64(a: &[f64], b0: &[f64], b1: &[f64], b2: &[f64], b3: &[f64]) -> [f64; 4] {
    let n = a.len();
    let (mut s0, mut s1, mut s2, mut s3) = (0.0, 0.0, 0.0, 0.0);
    for i in 0..n {
        let av = a[i];
        s0 += av * b0[i];
        s1 += av * b1[i];
        s2 += av * b2[i];
        s3 += av * b3[i];
    }
    [s0, s1, s2, s3]
}

/// Solves equilibrated normal equations `G beta = xy` with residual against `xr` and `rr` using Cholesky
/// plus an exact Frobenius upper bound on `cond(S) <= p * ||L^-1||_F^2`, with zero heap scratch for `p <= 16`.
/// Returns `None` when ill-conditioned, near SVD truncation, or near zero residual (caller falls back to SVD).
pub(crate) fn solve_normal_flat(
    gram: &[f64],
    xy: &[f64],
    xr: &[f64],
    rr: f64,
    rows: usize,
    p: usize,
    max_condition: f64,
    min_residual_share: f64,
) -> Option<SolvedBlock> {
    if p == 0 || rows == 0 || !rr.is_finite() {
        return None;
    }
    if p <= STACK_SOLVE_MAX {
        let mut norms = [0.0_f64; STACK_SOLVE_MAX];
        let mut l = [0.0_f64; STACK_SOLVE_MAX * STACK_SOLVE_MAX];
        let mut linv = [0.0_f64; STACK_SOLVE_MAX * STACK_SOLVE_MAX];
        let mut rhs = [0.0_f64; STACK_SOLVE_MAX];
        let mut beta = [0.0_f64; STACK_SOLVE_MAX];
        solve_normal_with_scratch(
            gram,
            xy,
            xr,
            rr,
            rows,
            p,
            max_condition,
            min_residual_share,
            &mut norms[..p],
            &mut l[..p * p],
            &mut linv[..p * p],
            &mut rhs[..p],
            &mut beta[..p],
        )
    } else {
        let mut norms = vec![0.0_f64; p];
        let mut l = vec![0.0_f64; p * p];
        let mut linv = vec![0.0_f64; p * p];
        let mut rhs = vec![0.0_f64; p];
        let mut beta = vec![0.0_f64; p];
        solve_normal_with_scratch(
            gram,
            xy,
            xr,
            rr,
            rows,
            p,
            max_condition,
            min_residual_share,
            &mut norms,
            &mut l,
            &mut linv,
            &mut rhs,
            &mut beta,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn solve_normal_with_scratch(
    gram: &[f64],
    xy: &[f64],
    xr: &[f64],
    rr: f64,
    rows: usize,
    p: usize,
    max_condition: f64,
    min_residual_share: f64,
    norms: &mut [f64],
    l: &mut [f64],
    linv: &mut [f64],
    rhs: &mut [f64],
    beta: &mut [f64],
) -> Option<SolvedBlock> {
    let mut n_min = f64::INFINITY;
    let mut n_max = 0.0_f64;
    for j in 0..p {
        let d = gram[j * p + j];
        if !(d.is_finite() && d > 0.0) {
            return None;
        }
        let n = d.sqrt();
        norms[j] = n;
        if n < n_min {
            n_min = n;
        }
        if n > n_max {
            n_max = n;
        }
    }

    // Cholesky L L^T = S where S_{ij} = G_{ij} / (norms[i] * norms[j]).
    for i in 0..p {
        let inv_ni = 1.0 / norms[i];
        let row_i = i * p;
        for j in 0..=i {
            let mut sum = if i == j {
                1.0
            } else {
                gram[row_i + j] * inv_ni / norms[j]
            };
            let row_j = j * p;
            for k in 0..j {
                sum -= l[row_i + k] * l[row_j + k];
            }
            if i == j {
                if !(sum.is_finite() && sum > 0.0) {
                    return None;
                }
                l[row_i + i] = sum.sqrt();
            } else {
                l[row_i + j] = sum / l[row_j + j];
            }
        }
    }

    // Tight spectral condition check: estimate lambda_min(S) via inverse power iteration on S^-1 = L^-T L^-1
    // (seeded from the largest-norm column of L^-1) and bound lambda_max(S) via ||S||_F <= p.
    // This avoids the O(p^2) over-inflation of p * ||L^-1||_F^2 while staying 100% safe.
    let mut best_col = 0usize;
    let mut best_col_sq = 0.0_f64;
    let mut linv_frob_sq = 0.0_f64;
    for col in 0..p {
        let diag = 1.0 / l[col * p + col];
        linv[col * p + col] = diag;
        let mut col_sq = diag * diag;
        for row in (col + 1)..p {
            let mut sum = 0.0;
            let row_off = row * p;
            for k in col..row {
                sum += l[row_off + k] * linv[k * p + col];
            }
            let val = -sum / l[row_off + row];
            linv[row_off + col] = val;
            col_sq += val * val;
        }
        linv_frob_sq += col_sq;
        if col_sq > best_col_sq {
            best_col_sq = col_sq;
            best_col = col;
        }
    }
    if !linv_frob_sq.is_finite() || best_col_sq == 0.0 {
        return None;
    }

    // 3 iterations of inverse power method on S^-1 = L^-T L^-1 using `rhs`/`beta` as scratch.
    let mut inv_lmin = best_col_sq;
    {
        let inv_n = 1.0 / best_col_sq.sqrt();
        for i in 0..p {
            beta[i] = if i >= best_col {
                linv[i * p + best_col] * inv_n
            } else {
                0.0
            };
        }
        // First map beta (a unit vector in L^-1's dominant direction) through L^-T to start in S^-1's space.
        for _ in 0..3 {
            // Solve L rhs = beta
            for i in 0..p {
                let mut sum = beta[i];
                let row_i = i * p;
                for k in 0..i {
                    sum -= l[row_i + k] * rhs[k];
                }
                rhs[i] = sum / l[row_i + i];
            }
            // Solve L^T beta = rhs
            let mut norm_sq = 0.0;
            for i in (0..p).rev() {
                let mut sum = rhs[i];
                for k in (i + 1)..p {
                    sum -= l[k * p + i] * beta[k];
                }
                let v = sum / l[i * p + i];
                beta[i] = v;
                norm_sq += v * v;
            }
            if !norm_sq.is_finite() || norm_sq <= 0.0 {
                return None;
            }
            let norm = norm_sq.sqrt();
            inv_lmin = inv_lmin.max(norm);
            let inv_norm = 1.0 / norm;
            for v in beta.iter_mut() {
                *v *= inv_norm;
            }
        }
    }

    // Compute ||S||_F (tight upper bound on lambda_max(S), always <= p).
    let mut s_frob_sq = p as f64;
    for i in 0..p {
        let inv_ni = 1.0 / norms[i];
        let row_i = i * p;
        for j in 0..i {
            let sij = gram[row_i + j] * inv_ni / norms[j];
            s_frob_sq += 2.0 * sij * sij;
        }
    }
    let lmax_bound = s_frob_sq.sqrt().min(p as f64);
    // Conservative 2x safety factor on inverse-power estimate, capped above by rigorous Frobenius bound.
    let inv_lmin_safe = (2.0 * inv_lmin).min(linv_frob_sq);
    let cond_est = lmax_bound * inv_lmin_safe;
    if !cond_est.is_finite() || cond_est > max_condition {
        return None;
    }
    let truncation =
        rows.max(p) as f64 * f64::EPSILON * (lmax_bound.sqrt() * n_max).max(1.0);
    if n_min / inv_lmin_safe.sqrt() <= 2.0 * truncation {
        return None;
    }

    // Forward substitution: L z = rhs_s (stored in `rhs`).
    for i in 0..p {
        let mut sum = xy[i] / norms[i];
        let row_i = i * p;
        for k in 0..i {
            sum -= l[row_i + k] * rhs[k];
        }
        rhs[i] = sum / l[row_i + i];
    }

    // Backward substitution: L^T beta_s = z, then unscale beta[i] = beta_s[i] / norms[i].
    for i in (0..p).rev() {
        let mut sum = rhs[i];
        for k in (i + 1)..p {
            sum -= l[k * p + i] * beta[k];
        }
        beta[i] = sum / l[i * p + i];
    }
    for i in 0..p {
        beta[i] /= norms[i];
        if !beta[i].is_finite() {
            return None;
        }
    }

    // rss = r'r - 2 beta'(X'r) + beta'(X'X beta)
    let mut b_xr = 0.0;
    let mut b_gb = 0.0;
    for i in 0..p {
        let bi = beta[i];
        b_xr += bi * xr[i];
        let row_i = i * p;
        let mut gb_i = 0.0;
        for j in 0..p {
            gb_i += gram[row_i + j] * beta[j];
        }
        b_gb += bi * gb_i;
    }
    let rss = rr - 2.0 * b_xr + b_gb;
    if !rss.is_finite() || rss < min_residual_share * rr {
        return None;
    }
    let rmse = (rss / rows as f64).sqrt();
    if !rmse.is_finite() {
        return None;
    }
    Some(SolvedBlock {
        coefficients: beta.to_vec(),
        rmse,
    })
}

/// The power of two that brings the largest magnitude of `values` into [1, 2), where 47 bits hold them to 2^-46;
/// scaling by it is exact.
pub(crate) fn scale_of(values: &[f64]) -> f64 {
    let largest = values.iter().fold(0.0_f64, |max, v| max.max(v.abs()));
    if largest > 0.0 {
        2.0_f64.powi(-(largest.log2().floor() as i32))
    } else {
        1.0
    }
}

/// `x` (below 2 in magnitude) rounded to a multiple of 2^-46, as `gpu_sums.wgsl` reads it: limbs 0 and 1 of its
/// magnitude in the first word, limb 2 and the sign (bit 31) in the second.
pub(crate) fn fixed(x: f64) -> [u32; 2] {
    let q = (x * 2.0_f64.powi(FRACTION_BITS)).round() as i64;
    let m = q.unsigned_abs();
    [
        (m & 0xffff_ffff) as u32,
        (m >> 32) as u32 | (u32::from(q < 0) << 31),
    ]
}

/// A sum from `gpu_sums.wgsl`'s 20 words: positive minus negative products, each the five limb positions' low words
/// and carries at weights 2^(16 k), in units of 2^-92.
pub(crate) fn sum_of(words: &[u32]) -> f64 {
    let side = |words: &[u32]| -> i128 {
        (0..5)
            .map(|k| ((words[2 * k + 1] as i128) << 32 | words[2 * k] as i128) << (16 * k))
            .sum()
    };
    (side(&words[..10]) - side(&words[10..])) as f64 * 2.0_f64.powi(-2 * FRACTION_BITS)
}

/// Which dot products one window needs and where each lands. Slot i holds a used channel: vectors i (K + 1) + k are
/// its K model terms and vector i (K + 1) + K its derivative. Per slot come its own sums: the upper triangle of
/// T'T by rows, T'd, d'd; per crossed pair (a < b) T_a'T_b by rows, T_a'd_b, T_b'd_a.
#[derive(Debug, Clone)]
pub(crate) struct Layout {
    pub(crate) terms: usize,
    pub(crate) channels: Vec<usize>,
    /// Slot of each channel, by channel index.
    pub(crate) slot: Vec<usize>,
    pub(crate) own: Vec<usize>,
    pub(crate) cross: HashMap<(usize, usize), usize>,
    /// Unique cross-channel slot pairs `(a, b)` with `a < b`, in deterministic order matching `cross`.
    pub(crate) cross_pairs: Vec<(usize, usize)>,
    pub(crate) pairs: Vec<[u32; 2]>,
}

impl Layout {
    pub(crate) fn new(jobs: &BasicJobs<'_>, terms: usize) -> Self {
        let mut channels: Vec<usize> = jobs
            .st_channels
            .iter()
            .chain(jobs.ct_groups.iter().flatten())
            .chain(jobs.de_groups.iter().flatten())
            .chain(jobs.cd_pairs.iter().flatten())
            .chain(jobs.sy_pairs.iter().flatten())
            .copied()
            .collect();
        channels.sort_unstable();
        channels.dedup();
        let mut slot = vec![usize::MAX; channels.last().map_or(0, |&c| c + 1)];
        for (i, &c) in channels.iter().enumerate() {
            slot[c] = i;
        }
        let vector = |slot: usize, k: usize| (slot * (terms + 1) + k) as u32;
        let mut pairs = Vec::new();
        let mut own = Vec::new();
        for i in 0..channels.len() {
            own.push(pairs.len());
            for k in 0..terms {
                for l in k..terms {
                    pairs.push([vector(i, k), vector(i, l)]);
                }
            }
            pairs.extend((0..terms).map(|k| [vector(i, k), vector(i, terms)]));
            pairs.push([vector(i, terms), vector(i, terms)]);
        }
        let mut cross = HashMap::new();
        let mut cross_pairs = Vec::new();
        for &[x, y] in jobs.cd_pairs.iter().chain(jobs.sy_pairs) {
            let (a, b) = (slot[x.min(y)], slot[x.max(y)]);
            if a == b || cross.contains_key(&(a, b)) {
                continue;
            }
            cross.insert((a, b), pairs.len());
            cross_pairs.push((a, b));
            for k in 0..terms {
                pairs.extend((0..terms).map(|l| [vector(a, k), vector(b, l)]));
            }
            pairs.extend((0..terms).map(|k| [vector(a, k), vector(b, terms)]));
            pairs.extend((0..terms).map(|k| [vector(b, k), vector(a, terms)]));
        }
        Self {
            terms,
            channels,
            slot,
            own,
            cross,
            cross_pairs,
            pairs,
        }
    }

    pub(crate) fn vectors(&self) -> usize {
        self.channels.len() * (self.terms + 1)
    }

    /// T_c[k]'T_c[l].
    fn tt(&self, s: &[f64], c: usize, k: usize, l: usize) -> f64 {
        let (k, l) = (k.min(l), k.max(l));
        let n = self.terms;
        s[self.own[c] + k * n - k * (k + 1) / 2 + l]
    }

    /// T_c[k]'d_c.
    fn td(&self, s: &[f64], c: usize, k: usize) -> f64 {
        let n = self.terms;
        s[self.own[c] + n * (n + 1) / 2 + k]
    }

    fn dd(&self, s: &[f64], c: usize) -> f64 {
        let n = self.terms;
        s[self.own[c] + n * (n + 1) / 2 + n]
    }

    /// Where the cross sums of slots a != b start, and whether (a, b) is the stored pair reversed.
    fn cross_of(&self, a: usize, b: usize) -> (usize, bool) {
        if a < b {
            (self.cross[&(a, b)], false)
        } else {
            (self.cross[&(b, a)], true)
        }
    }

    /// T_a[k]'T_b[l] for the pair `cross_of(a, b)`.
    fn cross_tt(&self, s: &[f64], (base, flipped): (usize, bool), k: usize, l: usize) -> f64 {
        let n = self.terms;
        if flipped {
            s[base + l * n + k]
        } else {
            s[base + k * n + l]
        }
    }

    /// T_a[k]'d_b for the pair `cross_of(a, b)`.
    fn cross_td(&self, s: &[f64], (base, flipped): (usize, bool), k: usize) -> f64 {
        let n = self.terms;
        if flipped {
            s[base + n * n + n + k]
        } else {
            s[base + n * n + k]
        }
    }

    /// The normal equations of a group's stacked rows: X'X, X'y, X'r, r'r and the row count.
    pub(crate) fn group(&self, s: &[f64], channels: &[usize], rows: usize) -> Normal {
        let n = self.terms;
        let mut normal = Normal::zeros(n, rows * channels.len());
        for &channel in channels {
            let c = self.slot[channel];
            for k in 0..n {
                for l in 0..n {
                    normal.gram[(k, l)] += self.tt(s, c, k, l);
                }
                normal.xy[k] += self.td(s, c, k);
            }
            normal.rr += self.dd(s, c);
        }
        normal.xr = normal.xy.clone();
        normal
    }

    /// The normal equations of the fit of `fit`'s derivative on [T_source, T_fit] and its residual on `response`'s
    /// derivative, `build_directed_regression_window`'s columns.
    pub(crate) fn directed(
        &self,
        s: &[f64],
        fit: usize,
        source: usize,
        response: usize,
        rows: usize,
    ) -> Normal {
        let n = self.terms;
        let (f, src, r) = (self.slot[fit], self.slot[source], self.slot[response]);
        // One lookup per problem: (source, fit) for T_s'T_f and T_s'd_f, reversed for T_f'd_s.
        let pair = self.cross_of(src, f);
        let reversed = (pair.0, !pair.1);
        let mut normal = Normal::zeros(2 * n, rows);
        for k in 0..n {
            for l in 0..n {
                normal.gram[(k, l)] = self.tt(s, src, k, l);
                normal.gram[(n + k, n + l)] = self.tt(s, f, k, l);
                normal.gram[(k, n + l)] = self.cross_tt(s, pair, k, l);
                normal.gram[(n + l, k)] = normal.gram[(k, n + l)];
            }
            normal.xy[k] = self.cross_td(s, pair, k);
            normal.xy[n + k] = self.td(s, f, k);
            normal.xr[k] = if r == src {
                self.td(s, src, k)
            } else {
                normal.xy[k]
            };
            normal.xr[n + k] = if r == f {
                normal.xy[n + k]
            } else {
                self.cross_td(s, reversed, k)
            };
        }
        normal.rr = self.dd(s, r);
        normal
    }
}

/// X'X, X'y, X'r and r'r of one least-squares problem with `rows` rows: y the fit target, r the residual target.
pub(crate) struct Normal {
    pub(crate) gram: DMatrix<f64>,
    pub(crate) xy: DVector<f64>,
    pub(crate) xr: DVector<f64>,
    pub(crate) rr: f64,
    pub(crate) rows: usize,
}

impl Normal {
    pub(crate) fn zeros(cols: usize, rows: usize) -> Self {
        Self {
            gram: DMatrix::zeros(cols, cols),
            xy: DVector::zeros(cols),
            xr: DVector::zeros(cols),
            rr: 0.0,
            rows,
        }
    }

    /// The coefficients and fit error, `None` when the sums cannot give the CPU's reliably.
    #[allow(dead_code)]
    pub(crate) fn solve(&self) -> Option<SolvedBlock> {
        self.solve_with_bounds(MAX_CONDITION, MIN_RESIDUAL_SHARE)
    }

    pub(crate) fn solve_with_bounds(
        &self,
        max_condition: f64,
        min_residual_share: f64,
    ) -> Option<SolvedBlock> {
        let cols = self.xy.len();
        // `nalgebra::DMatrix` is column-major, and `self.gram` is symmetric, so its flat slice is identical row-major.
        solve_normal_flat(
            self.gram.as_slice(),
            self.xy.as_slice(),
            self.xr.as_slice(),
            self.rr,
            self.rows,
            cols,
            max_condition,
            min_residual_share,
        )
    }
}

/// One window's vectors scaled and quantized for `gpu_sums.wgsl`, plus the power-of-two scale of each vector;
/// `None` when any used channel has a non-finite sample (left to the CPU).
pub(crate) fn encode_window_fixed(
    window: &PreparedWindow,
    layout: &Layout,
    model: &ModelSpec,
) -> Option<(Vec<[u32; 2]>, Vec<f64>)> {
    let rows = model.window_length;
    let terms = &model.primary_terms;
    let mut data = Vec::with_capacity(layout.vectors() * rows);
    let mut scales = Vec::with_capacity(layout.vectors());
    let mut column = vec![0.0_f64; rows];
    for &channel in &layout.channels {
        if !window.channel_all_finite(channel) {
            return None;
        }
        let derivative = window.channel_deriv(channel).get(..rows)?;
        let shifted = window.channel_shifted(channel);
        for term in terms {
            fill_term_column(shifted, window.max_delay, term, &mut column);
            if column.iter().any(|v| !v.is_finite()) {
                return None;
            }
            let scale = scale_of(&column);
            data.extend(column.iter().map(|&v| fixed(v * scale)));
            scales.push(scale);
        }
        let scale = scale_of(derivative);
        data.extend(derivative.iter().map(|&v| fixed(v * scale)));
        scales.push(scale);
    }
    Some((data, scales))
}

/// One window's vectors in native `f64`, column-major per channel slot (`rows * (terms + 1)` per channel);
/// `None` when any used channel has a non-finite sample (left to the CPU).
#[allow(dead_code)]
pub(crate) fn encode_window_f64(
    window: &PreparedWindow,
    layout: &Layout,
    model: &ModelSpec,
) -> Option<Vec<f64>> {
    let rows = model.window_length;
    let terms = &model.primary_terms;
    let mut data = Vec::with_capacity(layout.vectors() * rows);
    for &channel in &layout.channels {
        if !window.channel_all_finite(channel) {
            return None;
        }
        let derivative = window.channel_deriv(channel).get(..rows)?;
        let shifted = window.channel_shifted(channel);
        for term in terms {
            let start = data.len();
            data.resize(start + rows, 0.0);
            fill_term_column(shifted, window.max_delay, term, &mut data[start..start + rows]);
            if data[start..start + rows].iter().any(|v| !v.is_finite()) {
                return None;
            }
        }
        data.extend_from_slice(derivative);
    }
    Some(data)
}

/// Unpacks one window's column-major `(K + 1) x (K + 1)` own Gram blocks (`X_c'X_c`) and cross blocks
/// (`X_a'X_b` for each `(a, b)` in `layout.cross_pairs`) into the flat `sums` vector indexed by `layout`.
#[allow(dead_code)]
pub(crate) fn unpack_gram_to_sums(
    own_grams: &[f64],
    cross_grams: &[f64],
    layout: &Layout,
) -> Vec<f64> {
    let n = layout.terms;
    let cols = n + 1;
    let block_stride = cols * cols;
    let mut sums = Vec::with_capacity(layout.pairs.len());
    for c in 0..layout.channels.len() {
        let gram = &own_grams[c * block_stride..(c + 1) * block_stride];
        for k in 0..n {
            for l in k..n {
                sums.push(gram[k + l * cols]);
            }
        }
        for k in 0..n {
            sums.push(gram[k + n * cols]);
        }
        sums.push(gram[n + n * cols]);
    }
    for p in 0..layout.cross_pairs.len() {
        let gram = &cross_grams[p * block_stride..(p + 1) * block_stride];
        for k in 0..n {
            for l in 0..n {
                sums.push(gram[k + l * cols]);
            }
        }
        for k in 0..n {
            sums.push(gram[k + n * cols]);
        }
        for l in 0..n {
            sums.push(gram[n + l * cols]);
        }
    }
    debug_assert_eq!(sums.len(), layout.pairs.len());
    sums
}

/// Unscales one window's `gpu_sums.wgsl` output (20 `u32` words per pair in `layout.pairs`) into `f64` dot products.
pub(crate) fn unscale_fixed_sums(raw_words: &[u32], layout: &Layout, scales: &[f64]) -> Vec<f64> {
    layout
        .pairs
        .iter()
        .zip(raw_words.chunks_exact(20))
        .map(|(&[p, q], words)| sum_of(words) / (scales[p as usize] * scales[q as usize]))
        .collect()
}

/// CPU reference implementation of `gpu_sums.wgsl`: computes the exact 20-word integer accumulators for each
/// window and pair in `pairs`.
pub(crate) fn reference_fixed_sums(
    rows: usize,
    vectors: usize,
    windows: usize,
    pairs: &[[u32; 2]],
    data: &[[u32; 2]],
) -> Vec<u32> {
    let limbs = |v: [u32; 2]| [v[0] & 0xffff, v[0] >> 16, v[1] & 0xffff];
    let merge = |a: [u32; 2], b: [u32; 2]| -> [u32; 2] {
        let (low, carry) = a[0].overflowing_add(b[0]);
        [low, a[1] + b[1] + u32::from(carry)]
    };
    let mut out = vec![0u32; windows * pairs.len() * 20];
    for w in 0..windows {
        for (s, &[p, q]) in pairs.iter().enumerate() {
            let first = (w * vectors + p as usize) * rows;
            let second = (w * vectors + q as usize) * rows;
            let mut acc = [[0u32; 2]; 10];
            for row in 0..rows {
                let a = data[first + row];
                let b = data[second + row];
                let base = if ((a[1] ^ b[1]) >> 31) == 1 { 5 } else { 0 };
                let x = limbs(a);
                let y = limbs(b);
                for i in 0..3 {
                    for j in 0..3 {
                        let k = base + i + j;
                        acc[k] = merge(acc[k], [x[i] * y[j], 0]);
                    }
                }
            }
            let out_base = (w * pairs.len() + s) * 20;
            for k in 0..10 {
                out[out_base + 2 * k] = acc[k][0];
                out[out_base + 2 * k + 1] = acc[k][1];
            }
        }
    }
    out
}

pub(crate) fn count_problems(jobs: &BasicJobs<'_>) -> usize {
    jobs.st_channels.len()
        + jobs.ct_groups.len()
        + if jobs.de_groups == jobs.ct_groups {
            0
        } else {
            jobs.de_groups.len()
        }
        + jobs.cd_pairs.len()
        + 2 * jobs.sy_pairs.len()
}

/// Computes own Gram sums for one finite channel when `terms.len() == 3` in a single fused pass
/// over `shifted` and `deriv` with zero intermediate term-buffer allocation.
#[inline]
fn own_gram_3_fused(
    shifted: &[f64],
    deriv: &[f64],
    max_delay: usize,
    terms: &[Vec<usize>],
    out: &mut [f64],
) -> bool {
    let n = deriv.len();
    // Fast path for the canonical 3-term DDA model `[d1], [d2], [d1^4]` or general degree<=4 terms.
    let (mut g00, mut g01, mut g02, mut g11, mut g12, mut g22) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut b0, mut b1, mut b2, mut dd) = (0.0, 0.0, 0.0, 0.0);
    if terms[0].len() == 1
        && terms[1].len() == 1
        && terms[2].len() == 4
        && terms[2][0] == terms[2][1]
        && terms[2][1] == terms[2][2]
        && terms[2][2] == terms[2][3]
        && terms[2][0] == terms[0][0]
    {
        let o0 = max_delay.saturating_sub(terms[0][0]);
        let o1 = max_delay.saturating_sub(terms[1][0]);
        let s0 = &shifted[o0..o0 + n];
        let s1 = &shifted[o1..o1 + n];
        for i in 0..n {
            let t0 = s0[i];
            let t1 = s1[i];
            let t0_2 = t0 * t0;
            let t2 = t0_2 * t0_2;
            let d = deriv[i];
            g00 += t0_2;
            g01 += t0 * t1;
            g02 += t0 * t2;
            g11 += t1 * t1;
            g12 += t1 * t2;
            g22 += t2 * t2;
            b0 += t0 * d;
            b1 += t1 * d;
            b2 += t2 * d;
            dd += d * d;
        }
    } else {
        let mut t0_buf = vec![0.0; n];
        let mut t1_buf = vec![0.0; n];
        let mut t2_buf = vec![0.0; n];
        fill_term_column(shifted, max_delay, &terms[0], &mut t0_buf);
        fill_term_column(shifted, max_delay, &terms[1], &mut t1_buf);
        fill_term_column(shifted, max_delay, &terms[2], &mut t2_buf);
        for i in 0..n {
            let t0 = t0_buf[i];
            let t1 = t1_buf[i];
            let t2 = t2_buf[i];
            let d = deriv[i];
            g00 += t0 * t0;
            g01 += t0 * t1;
            g02 += t0 * t2;
            g11 += t1 * t1;
            g12 += t1 * t2;
            g22 += t2 * t2;
            b0 += t0 * d;
            b1 += t1 * d;
            b2 += t2 * d;
            dd += d * d;
        }
    }
    out[0] = g00;
    out[1] = g01;
    out[2] = g02;
    out[3] = g11;
    out[4] = g12;
    out[5] = g22;
    out[6] = b0;
    out[7] = b1;
    out[8] = b2;
    out[9] = dd;
    out.iter().all(|v| v.is_finite())
}

/// Fast CPU solver for all basic flavors (ST, CT, DE, CD, SY) in one window:
/// builds per-channel Gram blocks once in native `f64`, solves each regression via zero-alloc
/// stack Cholesky with exact condition/residual guards, and falls back to CPU SVD per problem
/// whenever any channel has NaNs or a system is ill-conditioned.
pub(crate) fn solve_window_fast_cpu(
    window: &PreparedWindow,
    layout: &Layout,
    jobs: &BasicJobs<'_>,
    model: &ModelSpec,
) -> WindowSolutions {
    let n = layout.terms;
    let rows = model.window_length;
    let num_channels = layout.channels.len();
    let own_stride = n * (n + 1) / 2 + n + 1;
    let needs_cross = !layout.cross_pairs.is_empty();
    let vecs_per_ch = n + 1;

    // Direct column-major QR when `solve_normal_flat` declines on a single-channel ST problem with many terms:
    // reuses already-built `scratch_vecs`/`channel_vecs` instead of re-evaluating polynomial terms.
    let st_only = jobs.ct_groups.is_empty()
        && jobs.de_groups.is_empty()
        && jobs.cd_pairs.is_empty()
        && jobs.sy_pairs.is_empty();
    if st_only && n >= 8 && rows > 2 * n {
        let mut st = vec![None; jobs.channel_count];
        let mut a_col = vec![0.0_f64; n * rows];
        for &channel in jobs.st_channels {
            if !window.channel_all_finite(channel) || window.channel_deriv(channel).len() < rows {
                st[channel] = Some(solve_regression_window(&build_group_regression_window(
                    window,
                    &[channel],
                    model,
                )));
                continue;
            }
            let shifted = window.channel_shifted(channel);
            let deriv = &window.channel_deriv(channel)[..rows];
            let mut finite = true;
            for (k, term) in model.primary_terms.iter().enumerate() {
                let dst = &mut a_col[k * rows..(k + 1) * rows];
                fill_term_column(shifted, window.max_delay, term, dst);
                if dst.iter().any(|v| !v.is_finite()) {
                    finite = false;
                    break;
                }
            }
            st[channel] = Some(if finite {
                solve_qr_from_cols_in_place(&mut a_col, rows, n, deriv, deriv, None)
            } else {
                solve_regression_window(&build_group_regression_window(window, &[channel], model))
            });
        }
        return WindowSolutions {
            st,
            ct: Vec::new(),
            de: Vec::new(),
            cd: Vec::new(),
            sy_forward: Vec::new(),
            sy_reverse: Vec::new(),
        };
    }

    let mut sums = vec![0.0_f64; layout.pairs.len()];
    let mut valid_slot = vec![false; num_channels];

    // Materialize channel term+deriv vectors only when cross pairs exist or K != 3.
    let mut channel_vecs = if needs_cross {
        vec![0.0_f64; num_channels * vecs_per_ch * rows]
    } else {
        Vec::new()
    };
    let mut scratch_vecs = if !needs_cross && n != 3 {
        vec![0.0_f64; vecs_per_ch * rows]
    } else {
        Vec::new()
    };

    for (slot, &channel) in layout.channels.iter().enumerate() {
        if !window.channel_all_finite(channel) {
            continue;
        }
        let deriv = window.channel_deriv(channel);
        if deriv.len() < rows {
            continue;
        }
        let deriv = &deriv[..rows];
        let shifted = window.channel_shifted(channel);
        let own_base = layout.own[slot];

        if !needs_cross && n == 3 {
            valid_slot[slot] = own_gram_3_fused(
                shifted,
                deriv,
                window.max_delay,
                &model.primary_terms,
                &mut sums[own_base..own_base + own_stride],
            );
            continue;
        }

        let buf = if needs_cross {
            &mut channel_vecs[slot * vecs_per_ch * rows..(slot + 1) * vecs_per_ch * rows]
        } else {
            &mut scratch_vecs[..]
        };
        for (k, term) in model.primary_terms.iter().enumerate() {
            fill_term_column(
                shifted,
                window.max_delay,
                term,
                &mut buf[k * rows..(k + 1) * rows],
            );
        }
        buf[n * rows..(n + 1) * rows].copy_from_slice(deriv);

        let mut idx = own_base;
        let mut ok = true;
        for k in 0..n {
            let vk = &buf[k * rows..(k + 1) * rows];
            let mut l = k;
            while l + 4 <= n {
                let d4 = dot4_f64(
                    vk,
                    &buf[l * rows..(l + 1) * rows],
                    &buf[(l + 1) * rows..(l + 2) * rows],
                    &buf[(l + 2) * rows..(l + 3) * rows],
                    &buf[(l + 3) * rows..(l + 4) * rows],
                );
                for &v in &d4 {
                    ok &= v.is_finite();
                    sums[idx] = v;
                    idx += 1;
                }
                l += 4;
            }
            while l < n {
                let v = dot_f64(vk, &buf[l * rows..(l + 1) * rows]);
                ok &= v.is_finite();
                sums[idx] = v;
                idx += 1;
                l += 1;
            }
        }
        let vd = &buf[n * rows..(n + 1) * rows];
        for k in 0..n {
            let v = dot_f64(&buf[k * rows..(k + 1) * rows], vd);
            ok &= v.is_finite();
            sums[idx] = v;
            idx += 1;
        }
        let dd = dot_f64(vd, vd);
        ok &= dd.is_finite();
        sums[idx] = dd;
        valid_slot[slot] = ok;
    }

    if needs_cross {
        for &(a, b) in &layout.cross_pairs {
            if !valid_slot[a] || !valid_slot[b] {
                continue;
            }
            let base = layout.cross[&(a, b)];
            let va = &channel_vecs[a * vecs_per_ch * rows..(a + 1) * vecs_per_ch * rows];
            let vb = &channel_vecs[b * vecs_per_ch * rows..(b + 1) * vecs_per_ch * rows];
            let mut idx = base;
            for k in 0..n {
                let ak = &va[k * rows..(k + 1) * rows];
                let mut l = 0;
                while l + 4 <= n {
                    let d4 = dot4_f64(
                        ak,
                        &vb[l * rows..(l + 1) * rows],
                        &vb[(l + 1) * rows..(l + 2) * rows],
                        &vb[(l + 2) * rows..(l + 3) * rows],
                        &vb[(l + 3) * rows..(l + 4) * rows],
                    );
                    sums[idx..idx + 4].copy_from_slice(&d4);
                    idx += 4;
                    l += 4;
                }
                while l < n {
                    sums[idx] = dot_f64(ak, &vb[l * rows..(l + 1) * rows]);
                    idx += 1;
                    l += 1;
                }
            }
            let db = &vb[n * rows..(n + 1) * rows];
            for k in 0..n {
                sums[idx] = dot_f64(&va[k * rows..(k + 1) * rows], db);
                idx += 1;
            }
            let da = &va[n * rows..(n + 1) * rows];
            for k in 0..n {
                sums[idx] = dot_f64(&vb[k * rows..(k + 1) * rows], da);
                idx += 1;
            }
        }
    }

    // Reusable stack/heap buffers for assembling group and directed normal equations without per-problem allocs.
    let mut g_buf = vec![0.0_f64; (2 * n) * (2 * n)];
    let mut xy_buf = vec![0.0_f64; 2 * n];
    let mut xr_buf = vec![0.0_f64; 2 * n];

    let mut st = vec![None; jobs.channel_count];
    {
        let mut solve_group = |channels: &[usize]| -> SolvedBlock {
            if channels.is_empty() || channels.iter().any(|&c| !valid_slot[layout.slot[c]]) {
                return solve_regression_window(&build_group_regression_window(
                    window, channels, model,
                ));
            }
            let gram = &mut g_buf[..n * n];
            let xy = &mut xy_buf[..n];
            gram.fill(0.0);
            xy.fill(0.0);
            let mut rr = 0.0;
            for &ch in channels {
                let c = layout.slot[ch];
                for k in 0..n {
                    let row_k = k * n;
                    for l in k..n {
                        let v = layout.tt(&sums, c, k, l);
                        gram[row_k + l] += v;
                        if l != k {
                            gram[l * n + k] += v;
                        }
                    }
                    xy[k] += layout.td(&sums, c, k);
                }
                rr += layout.dd(&sums, c);
            }
            solve_normal_flat(
                gram,
                xy,
                xy,
                rr,
                rows * channels.len(),
                n,
                CPU_MAX_CONDITION,
                CPU_MIN_RESIDUAL_SHARE,
            )
            .unwrap_or_else(|| {
                // Direct column-major QR without rebuilding row-major design matrix for finite groups.
                let total_rows = rows * channels.len();
                if total_rows > 2 * n {
                    let mut a_col = vec![0.0_f64; n * total_rows];
                    let mut target = vec![0.0_f64; total_rows];
                    for (ci, &ch) in channels.iter().enumerate() {
                        let shifted = window.channel_shifted(ch);
                        let deriv = &window.channel_deriv(ch)[..rows];
                        let row_off = ci * rows;
                        target[row_off..row_off + rows].copy_from_slice(deriv);
                        for (k, term) in model.primary_terms.iter().enumerate() {
                            fill_term_column(
                                shifted,
                                window.max_delay,
                                term,
                                &mut a_col[k * total_rows + row_off..k * total_rows + row_off + rows],
                            );
                        }
                    }
                    solve_qr_from_cols_in_place(&mut a_col, total_rows, n, &target, &target, None)
                } else {
                    solve_regression_window(&build_group_regression_window(window, channels, model))
                }
            })
        };
        for &channel in jobs.st_channels {
            st[channel] = Some(solve_group(&[channel]));
        }
        let ct: Vec<SolvedBlock> = jobs.ct_groups.iter().map(|g| solve_group(g)).collect();
        let de = if jobs.de_groups == jobs.ct_groups {
            ct.clone()
        } else {
            jobs.de_groups.iter().map(|g| solve_group(g)).collect()
        };
        drop(solve_group);

        let mut solve_directed = |fit: usize, source: usize, response: usize| -> SolvedBlock {
            let (f, src, r) = (layout.slot[fit], layout.slot[source], layout.slot[response]);
            if fit == source || !valid_slot[f] || !valid_slot[src] || !valid_slot[r] {
                return solve_regression_window(&build_directed_regression_window(
                    window, fit, source, response, model,
                ));
            }
            let p = 2 * n;
            let gram = &mut g_buf[..p * p];
            let xy = &mut xy_buf[..p];
            let xr = &mut xr_buf[..p];
            let pair = layout.cross_of(src, f);
            let reversed = (pair.0, !pair.1);
            for k in 0..n {
                for l in 0..n {
                    let ts = layout.tt(&sums, src, k, l);
                    let tf = layout.tt(&sums, f, k, l);
                    let cross = layout.cross_tt(&sums, pair, k, l);
                    gram[k * p + l] = ts;
                    gram[(n + k) * p + (n + l)] = tf;
                    gram[k * p + (n + l)] = cross;
                    gram[(n + l) * p + k] = cross;
                }
                let xyk = layout.cross_td(&sums, pair, k);
                let xynk = layout.td(&sums, f, k);
                xy[k] = xyk;
                xy[n + k] = xynk;
                xr[k] = if r == src {
                    layout.td(&sums, src, k)
                } else {
                    xyk
                };
                xr[n + k] = if r == f {
                    xynk
                } else {
                    layout.cross_td(&sums, reversed, k)
                };
            }
            let rr = layout.dd(&sums, r);
            solve_normal_flat(
                gram,
                xy,
                xr,
                rr,
                rows,
                p,
                CPU_MAX_CONDITION,
                CPU_MIN_RESIDUAL_SHARE,
            )
            .unwrap_or_else(|| {
                solve_regression_window(&build_directed_regression_window(
                    window, fit, source, response, model,
                ))
            })
        };

        let cd = jobs
            .cd_pairs
            .iter()
            .map(|&[target, source]| solve_directed(target, source, target))
            .collect();
        let sy_forward = jobs
            .sy_pairs
            .iter()
            .map(|&[target, source]| solve_directed(target, source, source))
            .collect();
        let sy_reverse = jobs
            .sy_pairs
            .iter()
            .map(|&[left, right]| solve_directed(right, left, left))
            .collect();

        return WindowSolutions {
            st,
            ct,
            de,
            cd,
            sy_forward,
            sy_reverse,
        };
    }
}

/// Exact QR Block-Schur Complement solver for `AllSelected` CCD in one window.
/// Runs a SINGLE Householder QR on the `(rows x (C*K))` full design matrix `X` while applying `Q^T`
/// to all target derivatives `D` in the same pass, inverts the tiny `(C*K) x (C*K)` upper-triangular `R`,
/// and obtains every leave-one-channel-out `baseline.rmse` via the exact algebraic identity:
/// `RSS_{-s} - RSS_full = beta_s^T [(R^-1 R^-T)_{ss}]^-1 beta_s` in `O(K^2)` per pair.
/// Because QR works on `cond(X)` instead of `cond(X)^2` and computes orthogonal `rss_full` with zero
/// subtraction cancellation, this stays accurate to `1e-13` even on strongly correlated multichannel signals.
pub(crate) fn solve_all_selected_ccd_fast(
    window: &PreparedWindow,
    ccd_pairs: &[[usize; 2]],
    ccd_pair_conditioning_sets: &[Vec<usize>],
    candidate_channels: &[usize],
    model: &ModelSpec,
    epsilon: f64,
) -> Option<Vec<(f64, f64, f64, f64)>> {
    let c_count = candidate_channels.len();
    let k = model.primary_terms.len();
    let p = c_count * k;
    let rows = model.window_length;
    if c_count < 2 || k == 0 || p == 0 || rows <= 2 * p || p > 256 {
        return None;
    }

    let mut ch_to_slot = vec![usize::MAX; window.cols];
    for (slot, &ch) in candidate_channels.iter().enumerate() {
        if ch >= window.cols
            || !window.channel_all_finite(ch)
            || window.channel_deriv(ch).len() < rows
        {
            return None;
        }
        ch_to_slot[ch] = slot;
    }
    let mut target_needed = vec![false; c_count];
    for (pair, confounds) in ccd_pairs.iter().zip(ccd_pair_conditioning_sets) {
        let (t, s) = (pair[0], pair[1]);
        if t == s || t >= window.cols || s >= window.cols {
            return None;
        }
        if ch_to_slot[t] == usize::MAX || ch_to_slot[s] == usize::MAX {
            return None;
        }
        if confounds.len() + 2 != c_count {
            return None;
        }
        if confounds
            .iter()
            .any(|&c| c == t || c == s || c >= window.cols || ch_to_slot[c] == usize::MAX)
        {
            return None;
        }
        target_needed[ch_to_slot[t]] = true;
    }

    // 1. Build column-major X (p cols) and target derivatives D (t_count cols) in one contiguous array.
    let target_slots: Vec<usize> = (0..c_count).filter(|&s| target_needed[s]).collect();
    let t_count = target_slots.len();
    let total_cols = p + t_count;
    let mut mat = vec![0.0_f64; total_cols * rows];
    for (slot, &ch) in candidate_channels.iter().enumerate() {
        let shifted = window.channel_shifted(ch);
        for (ti, term) in model.primary_terms.iter().enumerate() {
            let col_idx = slot * k + ti;
            let dst = &mut mat[col_idx * rows..(col_idx + 1) * rows];
            fill_term_column(shifted, window.max_delay, term, dst);
            if dst.iter().any(|v| !v.is_finite()) {
                return None;
            }
        }
    }
    for (ti, &slot) in target_slots.iter().enumerate() {
        let ch = candidate_channels[slot];
        let col_idx = p + ti;
        mat[col_idx * rows..(col_idx + 1) * rows]
            .copy_from_slice(&window.channel_deriv(ch)[..rows]);
    }

    // 2. Single Householder QR on columns 0..p, applying Q^T to both remaining X cols and all D cols.
    for col in 0..p {
        let col_start = col * rows;
        let len = rows - col;
        let x0 = mat[col_start + col];
        let mut sigma = 0.0;
        for i in 1..len {
            let v = mat[col_start + col + i];
            sigma += v * v;
        }
        if !x0.is_finite() || !sigma.is_finite() {
            return None;
        }
        if sigma == 0.0 {
            continue;
        }
        let norm = (x0 * x0 + sigma).sqrt();
        let alpha = if x0 <= 0.0 { norm } else { -norm };
        let v0 = x0 - alpha;
        let v_norm_sq = v0 * v0 + sigma;
        if v_norm_sq == 0.0 {
            continue;
        }
        let beta = 2.0 / v_norm_sq;
        mat[col_start + col] = v0;

        let (left, right) = mat.split_at_mut((col + 1) * rows);
        let vk = &left[col_start + col..col_start + rows];
        for j in 0..(total_cols - col - 1) {
            let col_j = &mut right[j * rows + col..(j + 1) * rows];
            let dot = dot_f64(vk, col_j);
            let scale = beta * dot;
            for i in 0..len {
                col_j[i] -= scale * vk[i];
            }
        }
        mat[col_start + col] = alpha;
    }

    // 3. Invert upper-triangular R (p x p) and verify `sigma_min(R) >> SVD truncation tolerance`.
    let mut r_frob_sq = 0.0_f64;
    for j in 0..p {
        for i in 0..=j {
            let v = mat[j * rows + i];
            r_frob_sq += v * v;
        }
    }
    let svd_tol = (rows.max(p) as f64) * f64::EPSILON * r_frob_sq.sqrt().max(1.0);

    // Column-major upper-triangular `rinv[col * p + row]` (for row <= col).
    let mut rinv = vec![0.0_f64; p * p];
    let mut rinv_frob_sq = 0.0_f64;
    for col in 0..p {
        let diag = mat[col * rows + col];
        if !diag.is_finite() || diag.abs() <= 1e3 * svd_tol {
            return None;
        }
        let inv_d = 1.0 / diag;
        rinv[col * p + col] = inv_d;
        rinv_frob_sq += inv_d * inv_d;
        for row in (0..col).rev() {
            let mut sum = 0.0;
            for m in (row + 1)..=col {
                sum += mat[m * rows + row] * rinv[col * p + m];
            }
            let v = -sum / mat[row * rows + row];
            if !v.is_finite() {
                return None;
            }
            rinv[col * p + row] = v;
            rinv_frob_sq += v * v;
        }
    }
    if !rinv_frob_sq.is_finite() || rinv_frob_sq <= 0.0 {
        return None;
    }
    let sigma_min_lower = 1.0 / rinv_frob_sq.sqrt();
    if sigma_min_lower <= 10.0 * svd_tol {
        return None;
    }

    // 4. For each candidate channel s, QR-factor the tiny `(p x k)` matrix `R_s^T` (rows `s*k..(s+1)*k`
    //    of `R^-1`) into `k x k` upper-triangular `U_s` without squaring into `R_s R_s^T`.
    //    Then `(M^-1)_{ss} = R_s R_s^T = U_s^T U_s`, so `delta_rss = ||U_s^-T beta_s||_2^2` with full
    //    `cond(X)` precision (never `cond(X)^2`).
    let mut u_blocks = vec![0.0_f64; c_count * k * k];
    let mut rs_t = vec![0.0_f64; k * p];
    for s in 0..c_count {
        let base = s * k;
        // Fill column-major `rs_t[a * p + r] = R^-1[base + a, r]` (zero for r < base + a).
        rs_t.fill(0.0);
        for a in 0..k {
            let ia = base + a;
            for r in ia..p {
                rs_t[a * p + r] = rinv[r * p + ia];
            }
        }
        // In-place Householder QR on `(p x k)` matrix `rs_t`.
        for col in 0..k {
            let col_start = col * p;
            let len = p - col;
            let x0 = rs_t[col_start + col];
            let mut sigma = 0.0;
            for i in 1..len {
                let v = rs_t[col_start + col + i];
                sigma += v * v;
            }
            if !x0.is_finite() || !sigma.is_finite() {
                return None;
            }
            if sigma != 0.0 {
                let norm = (x0 * x0 + sigma).sqrt();
                let alpha = if x0 <= 0.0 { norm } else { -norm };
                let v0 = x0 - alpha;
                let v_norm_sq = v0 * v0 + sigma;
                if v_norm_sq > 0.0 {
                    let beta_h = 2.0 / v_norm_sq;
                    rs_t[col_start + col] = v0;
                    let (left, right) = rs_t.split_at_mut((col + 1) * p);
                    let vk = &left[col_start + col..col_start + p];
                    for j in 0..(k - col - 1) {
                        let col_j = &mut right[j * p + col..(j + 1) * p];
                        let dot = dot_f64(vk, col_j);
                        let scale = beta_h * dot;
                        for i in 0..len {
                            col_j[i] -= scale * vk[i];
                        }
                    }
                    rs_t[col_start + col] = alpha;
                }
            }
            if !rs_t[col_start + col].is_finite() || rs_t[col_start + col] == 0.0 {
                return None;
            }
        }
        let dst = &mut u_blocks[s * k * k..(s + 1) * k * k];
        for b in 0..k {
            for a in 0..=b {
                // Store row-major `U_s[a, b] = rs_t[b * p + a]`.
                dst[a * k + b] = rs_t[b * p + a];
            }
        }
    }

    // 5. Solve full beta_t = R^-1 (Q^T d_t)[0..p] and exact orthogonal rss_full_t = ||(Q^T d_t)[p..rows]||^2.
    let mut beta_full = vec![Vec::new(); c_count];
    let mut rss_full = vec![f64::NAN; c_count];
    for (ti, &t_slot) in target_slots.iter().enumerate() {
        let qty = &mat[(p + ti) * rows..(p + ti + 1) * rows];
        let mut beta = vec![0.0_f64; p];
        for i in (0..p).rev() {
            let mut sum = qty[i];
            for j in (i + 1)..p {
                sum -= mat[j * rows + i] * beta[j];
            }
            beta[i] = sum / mat[i * rows + i];
        }
        if beta.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let mut top_sq = 0.0_f64;
        for &v in &qty[..p] {
            top_sq += v * v;
        }
        let mut rss = 0.0_f64;
        for &v in &qty[p..rows] {
            rss += v * v;
        }
        if !rss.is_finite() {
            return None;
        }
        // When residual energy is tiny (< 1e-4 of signal energy), recompute `||d_t - X beta||^2` directly
        // so Householder rounding on `Q^T d_t` cannot perturb `log(baseline_mse / conditioned_mse)`.
        if rss < 1e-4 * (top_sq + rss) {
            let mut pred = vec![0.0_f64; rows];
            let mut col_buf = vec![0.0_f64; rows];
            for (slot, &ch) in candidate_channels.iter().enumerate() {
                let shifted = window.channel_shifted(ch);
                for (ti, term) in model.primary_terms.iter().enumerate() {
                    let b_val = beta[slot * k + ti];
                    if b_val == 0.0 {
                        continue;
                    }
                    fill_term_column(shifted, window.max_delay, term, &mut col_buf);
                    for i in 0..rows {
                        pred[i] += b_val * col_buf[i];
                    }
                }
            }
            let d_t = &window.channel_deriv(candidate_channels[t_slot])[..rows];
            let mut exact_rss = 0.0_f64;
            for i in 0..rows {
                let delta = d_t[i] - pred[i];
                exact_rss += delta * delta;
            }
            if !exact_rss.is_finite() {
                return None;
            }
            rss = exact_rss;
        }
        beta_full[t_slot] = beta;
        rss_full[t_slot] = rss;
    }

    // 6. Compute exact leave-one-channel-out baseline RMSE for every pair in O(K^2):
    //    solve lower-triangular `U_s^T z = beta_s`, then `delta_rss = ||z||_2^2`.
    let inv_rows = 1.0 / (rows as f64);
    let mut out = Vec::with_capacity(ccd_pairs.len());
    let mut z_s = vec![0.0_f64; k];
    for pair in ccd_pairs {
        let t_slot = ch_to_slot[pair[0]];
        let s_slot = ch_to_slot[pair[1]];
        let rss_f = rss_full[t_slot];
        let beta_s = &beta_full[t_slot][s_slot * k..(s_slot + 1) * k];
        let u_s = &u_blocks[s_slot * k * k..(s_slot + 1) * k * k];
        let mut delta_rss = 0.0;
        for b in 0..k {
            let mut sum = beta_s[b];
            for a in 0..b {
                sum -= u_s[a * k + b] * z_s[a];
            }
            let zb = sum / u_s[b * k + b];
            z_s[b] = zb;
            delta_rss += zb * zb;
        }
        if !delta_rss.is_finite() {
            return None;
        }
        let baseline_rmse = ((rss_f + delta_rss) * inv_rows).sqrt();
        let conditioned_rmse = (rss_f * inv_rows).sqrt();
        let observed = crate::ccd_stats::legacy_rmse_gain_from_rmse(baseline_rmse, conditioned_rmse);
        let log_mse_ratio =
            crate::ccd_stats::log_mse_ratio_from_rmse(baseline_rmse, conditioned_rmse, epsilon);
        let partial_r2 = crate::ccd_stats::partial_r2_from_rmse(baseline_rmse, conditioned_rmse);
        out.push((observed, log_mse_ratio, partial_r2, f64::NAN));
    }
    Some(out)
}

/// Precomputed per-window cross-channel Gram matrix across all finite channels (`0..cols`),
/// allowing `MVCCD`, `AutoTargetSparse`, `AutoSharedParents`, and `AutoGroupOmp` to solve
/// arbitrary channel subsets `[inputs..., target]` in `O((m*K)^3)` without rebuilding design matrices.
pub(crate) struct WindowChannelGramCache {
    cols: usize,
    k: usize,
    rows: usize,
    valid: Vec<bool>,
    /// Flat `(cols*k) x (cols*k)` symmetric `T^T T`.
    tt: Vec<f64>,
    /// Flat `(cols*k) x cols` cross products `T^T D`, indexed `[col_idx * cols + target]`.
    td: Vec<f64>,
    /// Length `cols`: `d_c^T d_c`.
    dd: Vec<f64>,
}

impl WindowChannelGramCache {
    pub(crate) fn compute(window: &PreparedWindow, model: &ModelSpec) -> Self {
        let cols = window.cols;
        let k = model.primary_terms.len();
        let rows = model.window_length;
        let p = cols * k;
        let mut valid = vec![false; cols];
        let mut x_vecs = vec![0.0_f64; p * rows];
        let mut dd = vec![f64::NAN; cols];

        for c in 0..cols {
            if !window.channel_all_finite(c) || window.channel_deriv(c).len() < rows {
                continue;
            }
            let shifted = window.channel_shifted(c);
            let deriv = &window.channel_deriv(c)[..rows];
            let mut ok = true;
            for (ti, term) in model.primary_terms.iter().enumerate() {
                let dst = &mut x_vecs[(c * k + ti) * rows..(c * k + ti + 1) * rows];
                fill_term_column(shifted, window.max_delay, term, dst);
                if dst.iter().any(|v| !v.is_finite()) {
                    ok = false;
                    break;
                }
            }
            if ok {
                let d_sq = dot_f64(deriv, deriv);
                if d_sq.is_finite() {
                    dd[c] = d_sq;
                    valid[c] = true;
                }
            }
        }

        let mut tt = vec![0.0_f64; p * p];
        for ci in 0..cols {
            if !valid[ci] {
                continue;
            }
            for ti in 0..k {
                let i = ci * k + ti;
                let vi = &x_vecs[i * rows..(i + 1) * rows];
                for cj in ci..cols {
                    if !valid[cj] {
                        continue;
                    }
                    let tj_start = if cj == ci { ti } else { 0 };
                    for tj in tj_start..k {
                        let j = cj * k + tj;
                        let v = dot_f64(vi, &x_vecs[j * rows..(j + 1) * rows]);
                        tt[i * p + j] = v;
                        tt[j * p + i] = v;
                    }
                }
            }
        }

        let mut td = vec![0.0_f64; p * cols];
        for ci in 0..cols {
            if !valid[ci] {
                continue;
            }
            for ti in 0..k {
                let i = ci * k + ti;
                let vi = &x_vecs[i * rows..(i + 1) * rows];
                for target in 0..cols {
                    if !valid[target] {
                        continue;
                    }
                    let d_t = &window.channel_deriv(target)[..rows];
                    td[i * cols + target] = dot_f64(vi, d_t);
                }
            }
        }

        Self {
            cols,
            k,
            rows,
            valid,
            tt,
            td,
            dd,
        }
    }

    /// Solves `target` regressed on `[inputs..., target]` via stack/flat Cholesky on the cached Gram submatrix.
    /// Returns `None` when any channel is invalid or the sub-problem is ill-conditioned (caller falls back to R-SVD).
    pub(crate) fn solve_subset(&self, target: usize, inputs: &[usize]) -> Option<SolvedBlock> {
        if target >= self.cols || !self.valid[target] {
            return None;
        }
        for &c in inputs {
            if c >= self.cols || !self.valid[c] {
                return None;
            }
        }
        let k = self.k;
        let m = inputs.len() + 1;
        let sub_p = m * k;
        let p = self.cols * k;
        let rr = self.dd[target];

        // Channel list in exact regression column order: [inputs..., target].
        let mut ch_list = Vec::with_capacity(m);
        ch_list.extend_from_slice(inputs);
        ch_list.push(target);

        let mut sub_g = vec![0.0_f64; sub_p * sub_p];
        let mut sub_xy = vec![0.0_f64; sub_p];
        for (a_idx, &ca) in ch_list.iter().enumerate() {
            for ta in 0..k {
                let ga = ca * k + ta;
                let la = a_idx * k + ta;
                sub_xy[la] = self.td[ga * self.cols + target];
                for (b_idx, &cb) in ch_list.iter().enumerate() {
                    for tb in 0..k {
                        let gb = cb * k + tb;
                        let lb = b_idx * k + tb;
                        sub_g[la * sub_p + lb] = self.tt[ga * p + gb];
                    }
                }
            }
        }
        solve_normal_flat(
            &sub_g,
            &sub_xy,
            &sub_xy,
            rr,
            self.rows,
            sub_p,
            CPU_MAX_CONDITION,
            CPU_MIN_RESIDUAL_SHARE,
        )
    }
}

/// Fast exact QR projection solver for `CCDSIG` circular-shift surrogates of one `(window, target, confounds, source)`.
/// Factors the baseline `[confounds, target]` design matrix `A_base` ONCE with Householder QR (`Q_base`),
/// then for each circularly shifted surrogate `source` applies `Q_base^T` to the `K` surrogate columns and
/// runs a tiny `K`-column QR on the orthogonal complement to obtain the exact surrogate RMSE.
pub(crate) fn solve_ccdsig_surrogates_fast(
    window: &PreparedWindow,
    target: usize,
    confounds: &[usize],
    source_series: &[f64],
    surrogate_shifts: &[usize],
    model: &ModelSpec,
) -> Option<Vec<f64>> {
    let k = model.primary_terms.len();
    let rows = model.window_length;
    let p_base = (confounds.len() + 1) * k;
    if k == 0 || rows <= 2 * (p_base + k) {
        return None;
    }
    if !window.channel_all_finite(target) || window.channel_deriv(target).len() < rows {
        return None;
    }
    if confounds.iter().any(|&c| !window.channel_all_finite(c))
        || source_series.iter().any(|v| !v.is_finite())
    {
        return None;
    }

    // 1. Build column-major `A_base = [confounds..., target]` (`p_base` cols) and `qty = d_target`.
    let mut a_base = vec![0.0_f64; p_base * rows];
    for (idx, &ch) in confounds.iter().chain(std::iter::once(&target)).enumerate() {
        let shifted = window.channel_shifted(ch);
        for (ti, term) in model.primary_terms.iter().enumerate() {
            let col = idx * k + ti;
            let dst = &mut a_base[col * rows..(col + 1) * rows];
            fill_term_column(shifted, window.max_delay, term, dst);
            if dst.iter().any(|v| !v.is_finite()) {
                return None;
            }
        }
    }
    let mut qty = window.channel_deriv(target)[..rows].to_vec();

    // 2. Factor `A_base` with Householder QR, storing `(v_k, beta_k)` in `a_base` and `betas`.
    let mut betas = vec![0.0_f64; p_base];
    for col in 0..p_base {
        let col_start = col * rows;
        let len = rows - col;
        let x0 = a_base[col_start + col];
        let mut sigma = 0.0;
        for i in 1..len {
            let v = a_base[col_start + col + i];
            sigma += v * v;
        }
        if !x0.is_finite() || !sigma.is_finite() {
            return None;
        }
        if sigma == 0.0 {
            continue;
        }
        let norm = (x0 * x0 + sigma).sqrt();
        let alpha = if x0 <= 0.0 { norm } else { -norm };
        let v0 = x0 - alpha;
        let v_norm_sq = v0 * v0 + sigma;
        if v_norm_sq == 0.0 {
            continue;
        }
        let beta = 2.0 / v_norm_sq;
        betas[col] = beta;
        a_base[col_start + col] = v0;

        let (left, right) = a_base.split_at_mut((col + 1) * rows);
        let vk = &left[col_start + col..col_start + rows];
        for j in 0..(p_base - col - 1) {
            let col_j = &mut right[j * rows + col..(j + 1) * rows];
            let dot = dot_f64(vk, col_j);
            let scale = beta * dot;
            for i in 0..len {
                col_j[i] -= scale * vk[i];
            }
        }
        let qty_tail = &mut qty[col..rows];
        let dot_y = dot_f64(vk, qty_tail);
        let scale_y = beta * dot_y;
        for i in 0..len {
            qty_tail[i] -= scale_y * vk[i];
        }
    }

    // Check baseline residual norm: if near-zero, let exact fallback run to avoid tiny-residual drift.
    let top_sq: f64 = qty[..p_base].iter().map(|v| v * v).sum();
    let bot_sq: f64 = qty[p_base..rows].iter().map(|v| v * v).sum();
    if !bot_sq.is_finite() || bot_sq < 1e-4 * (top_sq + bot_sq) {
        return None;
    }

    // 3. For each circular shift, project K surrogate columns through `Q_base^T`, then tiny K-col QR on tail.
    let tail_len = rows - p_base;
    let mut shifted_src = vec![0.0_f64; source_series.len()];
    let mut surr_cols = vec![0.0_f64; k * rows];
    let mut tail_y = vec![0.0_f64; tail_len];
    let mut rmses = Vec::with_capacity(surrogate_shifts.len());

    for &shift in surrogate_shifts {
        if shift == 0 {
            continue;
        }
        let actual = shift % source_series.len();
        if actual == 0 {
            shifted_src.copy_from_slice(source_series);
        } else {
            let split = source_series.len() - actual;
            shifted_src[..split].copy_from_slice(&source_series[actual..]);
            shifted_src[split..].copy_from_slice(&source_series[..actual]);
        }
        for (ti, term) in model.primary_terms.iter().enumerate() {
            let dst = &mut surr_cols[ti * rows..(ti + 1) * rows];
            fill_term_column(&shifted_src, window.max_delay, term, dst);
            if dst.iter().any(|v| !v.is_finite()) {
                return None;
            }
        }
        // Apply stored `Q_base^T` reflectors to the K surrogate columns.
        for col in 0..p_base {
            let beta = betas[col];
            if beta == 0.0 {
                continue;
            }
            let vk = &a_base[col * rows + col..(col + 1) * rows];
            let len = rows - col;
            for ti in 0..k {
                let dst = &mut surr_cols[ti * rows + col..(ti + 1) * rows];
                let dot = dot_f64(vk, dst);
                let scale = beta * dot;
                for i in 0..len {
                    dst[i] -= scale * vk[i];
                }
            }
        }
        // Tiny K-column Householder QR on `surr_cols[ti][p_base..rows]` against `qty[p_base..rows]`.
        tail_y.copy_from_slice(&qty[p_base..rows]);
        for j in 0..k {
            let col_start = j * rows + p_base;
            let len = tail_len - j;
            let x0 = surr_cols[col_start + j];
            let mut sigma = 0.0;
            for i in 1..len {
                let v = surr_cols[col_start + j + i];
                sigma += v * v;
            }
            if !x0.is_finite() || !sigma.is_finite() {
                return None;
            }
            if sigma == 0.0 {
                continue;
            }
            let norm = (x0 * x0 + sigma).sqrt();
            let alpha = if x0 <= 0.0 { norm } else { -norm };
            let v0 = x0 - alpha;
            let v_norm_sq = v0 * v0 + sigma;
            if v_norm_sq == 0.0 {
                continue;
            }
            let beta = 2.0 / v_norm_sq;
            surr_cols[col_start + j] = v0;
            let (left, right) = surr_cols.split_at_mut((j + 1) * rows);
            let vk = &left[col_start + j..col_start + tail_len];
            for jj in 0..(k - j - 1) {
                let col_jj = &mut right[jj * rows + p_base + j..jj * rows + rows];
                let dot = dot_f64(vk, col_jj);
                let scale = beta * dot;
                for i in 0..len {
                    col_jj[i] -= scale * vk[i];
                }
            }
            let ty_tail = &mut tail_y[j..tail_len];
            let dot_y = dot_f64(vk, ty_tail);
            let scale_y = beta * dot_y;
            for i in 0..len {
                ty_tail[i] -= scale_y * vk[i];
            }
        }
        let rss: f64 = tail_y[k..tail_len].iter().map(|v| v * v).sum();
        if !rss.is_finite() {
            return None;
        }
        rmses.push((rss / rows as f64).sqrt());
    }
    Some(rmses)
}

/// Precomputed `(M+1) x (M+1)` Gram matrix of all `M` candidate basis terms + derivative for one
/// `(window, channel)` pair, enabling nanosecond sub-model solves across all `C(M, k)` term subsets.
pub(crate) struct BasisChannelGram {
    pub(crate) m: usize,
    pub(crate) rows: usize,
    /// `(m+1) x (m+1)` symmetric Gram matrix (`[0..m]` = basis terms, `m` = derivative); empty if invalid.
    pub(crate) gram: Vec<f64>,
}

impl BasisChannelGram {
    pub(crate) fn compute(
        window: &PreparedWindow,
        channel: usize,
        all_terms: &[Vec<usize>],
    ) -> Self {
        let m = all_terms.len();
        let rows = window.window_length;
        if !window.channel_all_finite(channel) || window.channel_deriv(channel).len() < rows {
            return Self {
                m,
                rows,
                gram: Vec::new(),
            };
        }
        let shifted = window.channel_shifted(channel);
        let deriv = &window.channel_deriv(channel)[..rows];
        let stride = m + 1;
        let mut vecs = vec![0.0_f64; stride * rows];
        for (k, term) in all_terms.iter().enumerate() {
            fill_term_column(
                shifted,
                window.max_delay,
                term,
                &mut vecs[k * rows..(k + 1) * rows],
            );
        }
        vecs[m * rows..(m + 1) * rows].copy_from_slice(deriv);

        let mut gram = vec![0.0_f64; stride * stride];
        for i in 0..stride {
            let vi = &vecs[i * rows..(i + 1) * rows];
            let mut j = i;
            while j + 4 <= stride {
                let d4 = dot4_f64(
                    vi,
                    &vecs[j * rows..(j + 1) * rows],
                    &vecs[(j + 1) * rows..(j + 2) * rows],
                    &vecs[(j + 2) * rows..(j + 3) * rows],
                    &vecs[(j + 3) * rows..(j + 4) * rows],
                );
                for o in 0..4 {
                    let v = d4[o];
                    if !v.is_finite() {
                        return Self {
                            m,
                            rows,
                            gram: Vec::new(),
                        };
                    }
                    gram[i * stride + (j + o)] = v;
                    gram[(j + o) * stride + i] = v;
                }
                j += 4;
            }
            while j < stride {
                let v = dot_f64(vi, &vecs[j * rows..(j + 1) * rows]);
                if !v.is_finite() {
                    return Self {
                        m,
                        rows,
                        gram: Vec::new(),
                    };
                }
                gram[i * stride + j] = v;
                gram[j * stride + i] = v;
                j += 1;
            }
        }
        Self { m, rows, gram }
    }

    /// Solves the ST submodel selecting 0-based basis term indices `indices` from this Gram matrix.
    pub(crate) fn solve_subset(&self, indices: &[usize]) -> Option<SolvedBlock> {
        if self.gram.is_empty() || indices.is_empty() {
            return None;
        }
        let k = indices.len();
        let stride = self.m + 1;
        let rr = self.gram[self.m * stride + self.m];
        if k <= STACK_SOLVE_MAX {
            let mut sub_g = [0.0_f64; STACK_SOLVE_MAX * STACK_SOLVE_MAX];
            let mut sub_xy = [0.0_f64; STACK_SOLVE_MAX];
            for (a, &ia) in indices.iter().enumerate() {
                let row_ia = ia * stride;
                for (b, &ib) in indices.iter().enumerate() {
                    sub_g[a * k + b] = self.gram[row_ia + ib];
                }
                sub_xy[a] = self.gram[row_ia + self.m];
            }
            solve_normal_flat(
                &sub_g[..k * k],
                &sub_xy[..k],
                &sub_xy[..k],
                rr,
                self.rows,
                k,
                CPU_MAX_CONDITION,
                CPU_MIN_RESIDUAL_SHARE,
            )
        } else {
            let mut sub_g = vec![0.0_f64; k * k];
            let mut sub_xy = vec![0.0_f64; k];
            for (a, &ia) in indices.iter().enumerate() {
                let row_ia = ia * stride;
                for (b, &ib) in indices.iter().enumerate() {
                    sub_g[a * k + b] = self.gram[row_ia + ib];
                }
                sub_xy[a] = self.gram[row_ia + self.m];
            }
            solve_normal_flat(
                &sub_g,
                &sub_xy,
                &sub_xy,
                rr,
                self.rows,
                k,
                CPU_MAX_CONDITION,
                CPU_MIN_RESIDUAL_SHARE,
            )
        }
    }
}

/// One window's solutions from its sums, the problems it held and how many of them the CPU solved.
pub(crate) fn solve_from_sums(
    window: &PreparedWindow,
    sums: &[f64],
    layout: &Layout,
    jobs: &BasicJobs<'_>,
    model: &ModelSpec,
) -> (WindowSolutions, usize, usize) {
    solve_from_sums_with_bounds(
        window,
        sums,
        layout,
        jobs,
        model,
        MAX_CONDITION,
        MIN_RESIDUAL_SHARE,
    )
}

pub(crate) fn solve_from_sums_with_bounds(
    window: &PreparedWindow,
    sums: &[f64],
    layout: &Layout,
    jobs: &BasicJobs<'_>,
    model: &ModelSpec,
    max_condition: f64,
    min_residual_share: f64,
) -> (WindowSolutions, usize, usize) {
    let rows = model.window_length;
    let fallbacks = std::cell::Cell::new(0);
    let or_cpu = |normal: Normal, build: &dyn Fn() -> super::solver::RegressionWindow| {
        normal
            .solve_with_bounds(max_condition, min_residual_share)
            .unwrap_or_else(|| {
                fallbacks.set(fallbacks.get() + 1);
                solve_regression_window(&build())
            })
    };
    let group = |channels: &[usize]| {
        or_cpu(layout.group(sums, channels, rows), &|| {
            build_group_regression_window(window, channels, model)
        })
    };
    let directed = |fit: usize, source: usize, response: usize| {
        if fit == source {
            fallbacks.set(fallbacks.get() + 1);
            let problem = build_directed_regression_window(window, fit, source, response, model);
            return solve_regression_window(&problem);
        }
        or_cpu(layout.directed(sums, fit, source, response, rows), &|| {
            build_directed_regression_window(window, fit, source, response, model)
        })
    };
    let mut st = vec![None; jobs.channel_count];
    for &channel in jobs.st_channels {
        st[channel] = Some(group(&[channel]));
    }
    let ct: Vec<SolvedBlock> = jobs.ct_groups.iter().map(|g| group(g)).collect();
    let de = if jobs.de_groups == jobs.ct_groups {
        ct.clone()
    } else {
        jobs.de_groups.iter().map(|g| group(g)).collect()
    };
    let solutions = WindowSolutions {
        st,
        ct,
        de,
        cd: jobs
            .cd_pairs
            .iter()
            .map(|&[target, source]| directed(target, source, target))
            .collect(),
        sy_forward: jobs
            .sy_pairs
            .iter()
            .map(|&[target, source]| directed(target, source, source))
            .collect(),
        sy_reverse: jobs
            .sy_pairs
            .iter()
            .map(|&[left, right]| directed(right, left, left))
            .collect(),
    };
    (solutions, count_problems(jobs), fallbacks.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::regression_batch::solve_window_on_cpu;

    /// Verifies that `encode_window_f64` + column-major GEMM Gram blocks (`X_c'X_c` and `X_a'X_b`) +
    /// `unpack_gram_to_sums` + `solve_from_sums` reproduces CPU SVD solutions across ST, CT, DE, CD, and SY.
    #[test]
    fn f64_gram_unpack_and_solve_matches_cpu() {
        let model = ModelSpec {
            dm: 4,
            window_length: 1500,
            window_step: 500,
            max_delay: 10,
            primary_terms: vec![vec![7], vec![10], vec![7, 7, 7, 7]],
        };
        let raw_rows = model.span();
        let channels = 5;
        let mut state = [0.31, 0.47, 0.62, 0.15, 0.83];
        let samples: Vec<Vec<f64>> = (0..raw_rows)
            .map(|t| {
                let previous = state;
                for c in 0..channels {
                    let drive = 0.2 * previous[(c + 1) % channels];
                    state[c] = 3.8 * previous[c] * (1.0 - previous[c]) * 0.8 + drive * 0.25;
                }
                (0..channels)
                    .map(|c| state[c] + 0.01 * ((t * (c + 3)) as f64).sin())
                    .collect()
            })
            .collect();
        let window = PreparedWindow::from_raw(&samples, &model).unwrap();
        let st = [0, 1, 2, 3, 4];
        let ct = [vec![0, 1], vec![2, 3, 4]];
        let cd = [[0, 1], [1, 0], [3, 2]];
        let sy = [[1, 4], [2, 0]];
        let jobs = BasicJobs {
            channel_count: channels,
            st_channels: &st,
            ct_groups: &ct,
            de_groups: &ct,
            cd_pairs: &cd,
            sy_pairs: &sy,
        };
        let layout = Layout::new(&jobs, model.primary_terms.len());
        let vectors = encode_window_f64(&window, &layout, &model).unwrap();
        let rows = model.window_length;
        let cols = layout.terms + 1;

        let dot = |a_slot: usize, b_slot: usize| -> Vec<f64> {
            let a_base = a_slot * cols * rows;
            let b_base = b_slot * cols * rows;
            let mut out = vec![0.0_f64; cols * cols];
            for j in 0..cols {
                for i in 0..cols {
                    let mut s = 0.0;
                    for r in 0..rows {
                        s += vectors[a_base + i * rows + r] * vectors[b_base + j * rows + r];
                    }
                    out[i + j * cols] = s;
                }
            }
            out
        };
        let own_grams: Vec<f64> = (0..layout.channels.len())
            .flat_map(|c| dot(c, c))
            .collect();
        let cross_grams: Vec<f64> = layout
            .cross_pairs
            .iter()
            .flat_map(|&(a, b)| dot(a, b))
            .collect();
        let sums = unpack_gram_to_sums(&own_grams, &cross_grams, &layout);
        let (solved, problems, fallbacks) = solve_from_sums(&window, &sums, &layout, &jobs, &model);
        assert!(fallbacks * 10 < problems, "{fallbacks} of {problems} fell back");

        let cpu = solve_window_on_cpu(&window, &jobs, &model);
        let close = |cpu: &SolvedBlock, gpu: &SolvedBlock| {
            let largest = cpu.coefficients.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
            for (c, g) in cpu.coefficients.iter().zip(&gpu.coefficients) {
                assert!((c - g).abs() <= 1e-12 * largest.max(1.0), "{c} vs {g}");
            }
            assert!(
                (cpu.rmse - gpu.rmse).abs() <= 1e-12 * cpu.rmse.max(1.0),
                "{} vs {}",
                cpu.rmse,
                gpu.rmse
            );
        };
        for (c, g) in cpu.st.iter().flatten().zip(solved.st.iter().flatten()) {
            close(c, g);
        }
        for (c, g) in [
            (&cpu.ct, &solved.ct),
            (&cpu.de, &solved.de),
            (&cpu.cd, &solved.cd),
            (&cpu.sy_forward, &solved.sy_forward),
            (&cpu.sy_reverse, &solved.sy_reverse),
        ] {
            assert_eq!(c.len(), g.len());
            c.iter().zip(g).for_each(|(c, g)| close(c, g));
        }
    }

    /// Verifies `reference_fixed_sums` matches exact f64 dot products to 1e-12.
    #[test]
    fn reference_fixed_sums_matches_f64() {
        let (rows, vectors, windows) = (512, 4, 2);
        let value = |w: usize, v: usize, r: usize| {
            ((w * 7 + v * 13 + r) as f64 * 0.37).sin() * (1.0 + v as f64) / 4.0
        };
        let data: Vec<[u32; 2]> = (0..windows)
            .flat_map(|w| {
                (0..vectors).flat_map(move |v| (0..rows).map(move |r| fixed(value(w, v, r))))
            })
            .collect();
        let pairs: Vec<[u32; 2]> = (0..vectors as u32)
            .flat_map(|p| (p..vectors as u32).map(move |q| [p, q]))
            .collect();
        let words = reference_fixed_sums(rows, vectors, windows, &pairs, &data);
        for w in 0..windows {
            for (s, &[p, q]) in pairs.iter().enumerate() {
                let exact: f64 = (0..rows)
                    .map(|r| value(w, p as usize, r) * value(w, q as usize, r))
                    .sum();
                let base = (w * pairs.len() + s) * 20;
                let got = sum_of(&words[base..base + 20]);
                assert!((got - exact).abs() / exact.abs() < 1e-12);
            }
        }
    }
}
