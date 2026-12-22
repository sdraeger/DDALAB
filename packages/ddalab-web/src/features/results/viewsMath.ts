// Pure math helpers for CouplingView (directed/undirected adjacency matrix) and EpochView (event-locked averaging).

export interface CouplingEdge {
  row: number;
  source: string;
  target: string;
  directed: boolean;
  value: number;
}

export interface CouplingGraph {
  nodes: string[];
  directed: boolean;
  /** `[targetIdx][sourceIdx]` value (or NaN if absent). */
  matrix: number[][];
  /** `[targetIdx][sourceIdx]` original row index (or -1 if absent). */
  rowIndex: number[][];
  edges: CouplingEdge[];
  minAbs: number;
  maxAbs: number;
  minVal: number;
  maxVal: number;
}

const DIRECTED_RE = /^(.+?)\s*(?:←|<-)\s*(.+)$/;
const UNDIRECTED_RE = /^(.+?)\s*(?:↔|<->|&)\s*(.+)$/;

/** Parses pairwise row labels and a 1D slice of values into a C x C matrix + edge list. */
export function parseCouplingGraph(rowLabels: string[], values: ArrayLike<number>): CouplingGraph {
  const nodeSet = new Set<string>();
  const rawEdges: CouplingEdge[] = [];
  let anyDirected = false;

  for (let r = 0; r < rowLabels.length; r++) {
    const label = rowLabels[r] ?? "";
    const v = Number(values[r]);
    const dir = DIRECTED_RE.exec(label);
    if (dir) {
      const target = dir[1].trim();
      const source = dir[2].trim();
      anyDirected = true;
      nodeSet.add(target);
      nodeSet.add(source);
      rawEdges.push({ row: r, source, target, directed: true, value: v });
      continue;
    }
    const undir = UNDIRECTED_RE.exec(label);
    if (undir) {
      const a = undir[1].trim();
      const b = undir[2].trim();
      nodeSet.add(a);
      nodeSet.add(b);
      rawEdges.push({ row: r, source: a, target: b, directed: false, value: v });
    }
  }

  const nodes = [...nodeSet];
  const idx = new Map(nodes.map((n, i) => [n, i]));
  const n = nodes.length;
  const matrix = Array.from({ length: n }, () => new Array<number>(n).fill(Number.NaN));
  const rowIndex = Array.from({ length: n }, () => new Array<number>(n).fill(-1));

  let minAbs = Number.POSITIVE_INFINITY;
  let maxAbs = 0;
  let minVal = Number.POSITIVE_INFINITY;
  let maxVal = Number.NEGATIVE_INFINITY;

  for (const e of rawEdges) {
    const ti = idx.get(e.target);
    const si = idx.get(e.source);
    if (ti === undefined || si === undefined) continue;
    matrix[ti][si] = e.value;
    rowIndex[ti][si] = e.row;
    if (!e.directed) {
      matrix[si][ti] = e.value;
      rowIndex[si][ti] = e.row;
    }
    if (Number.isFinite(e.value)) {
      const a = Math.abs(e.value);
      if (a < minAbs) minAbs = a;
      if (a > maxAbs) maxAbs = a;
      if (e.value < minVal) minVal = e.value;
      if (e.value > maxVal) maxVal = e.value;
    }
  }

  return {
    nodes,
    directed: anyDirected,
    matrix,
    rowIndex,
    edges: rawEdges,
    minAbs: Number.isFinite(minAbs) ? minAbs : 0,
    maxAbs,
    minVal: Number.isFinite(minVal) ? minVal : 0,
    maxVal: Number.isFinite(maxVal) ? maxVal : 1,
  };
}

export function isPairwiseLabels(rowLabels: string[]): boolean {
  return rowLabels.some((l) => DIRECTED_RE.test(l) || UNDIRECTED_RE.test(l));
}

export interface EpochCurve {
  /** Relative time in seconds for each bin (`-preS .. +postS`). */
  relS: number[];
  mean: number[];
  q25: number[];
  q75: number[];
  trials: number;
}

function quantile(sorted: number[], p: number): number {
  if (sorted.length === 0) return Number.NaN;
  const pos = (sorted.length - 1) * p;
  const lo = Math.floor(pos);
  const hi = Math.ceil(pos);
  return lo === hi ? sorted[lo] : sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo);
}

/**
 * Computes event-locked mean and IQR across `eventOnsets` over `[-preS, +postS]` divided into `bins` uniform bins.
 */
export function computeEpochAverage(
  centers: ArrayLike<number>,
  rowValues: ArrayLike<number>,
  eventOnsets: number[],
  preS: number,
  postS: number,
  bins = 48,
): EpochCurve {
  const relS = Array.from({ length: bins }, (_, b) => -preS + ((b + 0.5) / bins) * (preS + postS));
  const buckets: number[][] = Array.from({ length: bins }, () => []);
  const totalW = Math.min(centers.length, rowValues.length);
  const span = preS + postS;
  if (totalW === 0 || span <= 0 || eventOnsets.length === 0) {
    return {
      relS,
      mean: new Array(bins).fill(Number.NaN),
      q25: new Array(bins).fill(Number.NaN),
      q75: new Array(bins).fill(Number.NaN),
      trials: 0,
    };
  }
  const c0 = centers[0];
  const cLast = centers[totalW - 1];
  let trials = 0;

  for (const onset of eventOnsets) {
    if (onset + postS < c0 || onset - preS > cLast) continue;
    let used = false;
    let lo = 0;
    let hi = totalW;
    const startT = onset - preS;
    const endT = onset + postS;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (centers[mid] < startT) lo = mid + 1;
      else hi = mid;
    }
    for (let w = lo; w < totalW && centers[w] <= endT; w++) {
      const v = rowValues[w];
      if (!Number.isFinite(v)) continue;
      const b = Math.min(bins - 1, Math.max(0, Math.floor(((centers[w] - startT) / span) * bins)));
      buckets[b].push(v);
      used = true;
    }
    if (used) trials++;
  }

  const mean = new Array<number>(bins).fill(Number.NaN);
  const q25 = new Array<number>(bins).fill(Number.NaN);
  const q75 = new Array<number>(bins).fill(Number.NaN);
  for (let b = 0; b < bins; b++) {
    const arr = buckets[b];
    if (arr.length === 0) continue;
    arr.sort((a, c) => a - c);
    let sum = 0;
    for (const v of arr) sum += v;
    mean[b] = sum / arr.length;
    q25[b] = quantile(arr, 0.25);
    q75[b] = quantile(arr, 0.75);
  }
  return { relS, mean, q25, q75, trials };
}

/** Benjamini-Hochberg FDR adjustment returning q-values and significance flags at `alpha`. */
export function benjaminiHochberg(
  pValues: ArrayLike<number>,
  alpha = 0.05,
): { qValues: number[]; significant: boolean[] } {
  const n = pValues.length;
  const qValues = new Array<number>(n).fill(Number.NaN);
  const significant = new Array<boolean>(n).fill(false);
  const valid: { idx: number; p: number }[] = [];
  for (let i = 0; i < n; i++) {
    const p = Number(pValues[i]);
    if (Number.isFinite(p)) valid.push({ idx: i, p: Math.min(1, Math.max(0, p)) });
  }
  const m = valid.length;
  if (m === 0) return { qValues, significant };
  valid.sort((a, b) => a.p - b.p);
  let minQ = 1;
  for (let rank = m; rank >= 1; rank--) {
    const item = valid[rank - 1];
    minQ = Math.min(minQ, (item.p * m) / rank);
    qValues[item.idx] = Math.min(1, minQ);
    significant[item.idx] = qValues[item.idx] <= alpha;
  }
  return { qValues, significant };
}

/** Complementary error function approximation (Abramowitz & Stegun 7.1.26, max error < 1.5e-7). */
function erfcApprox(x: number): number {
  const z = Math.abs(x);
  const t = 1 / (1 + 0.5 * z);
  const r =
    t *
    Math.exp(
      -z * z -
        1.26551223 +
        t *
          (1.00002368 +
            t *
              (0.37409196 +
                t *
                  (0.09678418 +
                    t *
                      (-0.18628806 +
                        t *
                          (0.27886807 +
                            t * (-1.13520398 + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))),
    );
  return x >= 0 ? r : 2 - r;
}

/**
 * Computes per-edge BH-FDR q-values for a coupling slice.
 * For `CCDSIG` (which stores surrogate confidence `1 - p`), uses the exact empirical p-values directly;
 * for other variants, computes two-sided robust MAD-z p-values across finite edges.
 */
export function couplingFdr(
  values: ArrayLike<number>,
  variantId: string,
  alpha = 0.05,
): { pValues: number[]; qValues: number[]; significant: boolean[]; calibrated: boolean } {
  const n = values.length;
  const pValues = new Array<number>(n).fill(Number.NaN);
  const isSig = variantId.toUpperCase() === "CCDSIG";
  if (isSig) {
    for (let i = 0; i < n; i++) {
      const v = Number(values[i]);
      if (Number.isFinite(v)) pValues[i] = Math.min(1, Math.max(1e-6, 1 - v));
    }
    const { qValues, significant } = benjaminiHochberg(pValues, alpha);
    return { pValues, qValues, significant, calibrated: true };
  }

  const finite: number[] = [];
  for (let i = 0; i < n; i++) {
    const v = Number(values[i]);
    if (Number.isFinite(v)) finite.push(v);
  }
  if (finite.length < 2) {
    return {
      pValues,
      qValues: pValues.slice(),
      significant: new Array<boolean>(n).fill(false),
      calibrated: false,
    };
  }
  finite.sort((a, b) => a - b);
  const med = quantile(finite, 0.5);
  const absDev = finite.map((v) => Math.abs(v - med)).sort((a, b) => a - b);
  const mad = quantile(absDev, 0.5);
  const sigma = mad > 1e-12 ? 1.4826 * mad : Math.max(1e-12, (finite[finite.length - 1] - finite[0]) / 4);
  for (let i = 0; i < n; i++) {
    const v = Number(values[i]);
    if (Number.isFinite(v)) {
      const z = Math.abs(v - med) / sigma;
      pValues[i] = Math.min(1, Math.max(1e-12, erfcApprox(z / Math.SQRT2)));
    }
  }
  const { qValues, significant } = benjaminiHochberg(pValues, alpha);
  return { pValues, qValues, significant, calibrated: false };
}

/** Deterministic xorshift32 PRNG for reproducible permutation tests. */
function mulberry32(seed: number) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Extracts a `[trial][bin]` matrix of per-trial bin means around each onset in `eventOnsets`. */
export function extractEpochTrials(
  centers: ArrayLike<number>,
  rowValues: ArrayLike<number>,
  eventOnsets: number[],
  preS: number,
  postS: number,
  bins = 40,
): number[][] {
  const totalW = Math.min(centers.length, rowValues.length);
  const span = preS + postS;
  if (totalW === 0 || span <= 0 || eventOnsets.length === 0) return [];
  const c0 = centers[0];
  const cLast = centers[totalW - 1];
  const trials: number[][] = [];

  for (const onset of eventOnsets) {
    if (onset + postS < c0 || onset - preS > cLast) continue;
    const sums = new Float64Array(bins);
    const counts = new Uint32Array(bins);
    let lo = 0;
    let hi = totalW;
    const startT = onset - preS;
    const endT = onset + postS;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (centers[mid] < startT) lo = mid + 1;
      else hi = mid;
    }
    let any = false;
    for (let w = lo; w < totalW && centers[w] <= endT; w++) {
      const v = rowValues[w];
      if (!Number.isFinite(v)) continue;
      const b = Math.min(bins - 1, Math.max(0, Math.floor(((centers[w] - startT) / span) * bins)));
      sums[b] += v;
      counts[b]++;
      any = true;
    }
    if (any) {
      trials.push(Array.from({ length: bins }, (_, b) => (counts[b] > 0 ? sums[b] / counts[b] : Number.NaN)));
    }
  }
  return trials;
}

export interface EpochStatResult {
  pValues: number[];
  qValues: number[];
  significant: boolean[];
  significantBins: number;
  mode: "baseline" | "compare";
}

/**
 * Runs a seeded permutation test per epoch bin with BH-FDR (`q <= alpha`).
 * When `compareTrials` is absent, runs a paired sign-flip test of each post-event bin against each trial's
 * own pre-event baseline (`relS < 0`). When `compareTrials` is provided, runs a two-sample permutation test
 * between Event A and Event B across all bins.
 */
export function computeEpochPermutationTest(
  relS: number[],
  trialsA: number[][],
  compareTrials?: number[][] | null,
  alpha = 0.05,
  nPerm = 400,
): EpochStatResult {
  const bins = relS.length;
  const pValues = new Array<number>(bins).fill(Number.NaN);
  const rand = mulberry32(0xdda1ab57);

  if (compareTrials && compareTrials.length >= 2 && trialsA.length >= 2) {
    for (let b = 0; b < bins; b++) {
      const a = trialsA.map((t) => t[b]).filter(Number.isFinite);
      const c = compareTrials.map((t) => t[b]).filter(Number.isFinite);
      if (a.length < 2 || c.length < 2) continue;
      const meanA = a.reduce((s, v) => s + v, 0) / a.length;
      const meanC = c.reduce((s, v) => s + v, 0) / c.length;
      const obs = Math.abs(meanA - meanC);
      const pool = [...a, ...c];
      const nA = a.length;
      const nTot = pool.length;
      let totalSum = 0;
      for (const v of pool) totalSum += v;
      let ge = 0;
      for (let p = 0; p < nPerm; p++) {
        // Fisher-Yates partial shuffle for first nA elements.
        let sumA = 0;
        for (let i = 0; i < nA; i++) {
          const j = i + Math.floor(rand() * (nTot - i));
          const tmp = pool[i];
          pool[i] = pool[j];
          pool[j] = tmp;
          sumA += pool[i];
        }
        const mA = sumA / nA;
        const mC = (totalSum - sumA) / (nTot - nA);
        if (Math.abs(mA - mC) >= obs - 1e-12) ge++;
      }
      pValues[b] = (ge + 1) / (nPerm + 1);
    }
    const { qValues, significant } = benjaminiHochberg(pValues, alpha);
    return {
      pValues,
      qValues,
      significant,
      significantBins: significant.filter(Boolean).length,
      mode: "compare",
    };
  }

  // Paired sign-flip test of each post-event bin against each trial's own pre-event baseline mean.
  const preBins = relS.flatMap((t, i) => (t < 0 ? [i] : []));
  if (trialsA.length >= 2 && preBins.length > 0) {
    const baseMeans = trialsA.map((trial) => {
      let s = 0;
      let k = 0;
      for (const bi of preBins) {
        if (Number.isFinite(trial[bi])) {
          s += trial[bi];
          k++;
        }
      }
      return k > 0 ? s / k : Number.NaN;
    });
    for (let b = 0; b < bins; b++) {
      if (relS[b] < 0) continue;
      const diffs: number[] = [];
      for (let ti = 0; ti < trialsA.length; ti++) {
        const v = trialsA[ti][b];
        const base = baseMeans[ti];
        if (Number.isFinite(v) && Number.isFinite(base)) diffs.push(v - base);
      }
      if (diffs.length < 2) continue;
      const obs = Math.abs(diffs.reduce((s, v) => s + v, 0) / diffs.length);
      let ge = 0;
      for (let p = 0; p < nPerm; p++) {
        let sum = 0;
        for (let i = 0; i < diffs.length; i++) {
          sum += rand() < 0.5 ? diffs[i] : -diffs[i];
        }
        if (Math.abs(sum / diffs.length) >= obs - 1e-12) ge++;
      }
      pValues[b] = (ge + 1) / (nPerm + 1);
    }
  }
  const { qValues, significant } = benjaminiHochberg(pValues, alpha);
  return {
    pValues,
    qValues,
    significant,
    significantBins: significant.filter(Boolean).length,
    mode: "baseline",
  };
}

export interface ProjectedSensor {
  label: string;
  rowIndex: number;
  /** Azimuthal equidistant 2D scalp coordinate in `[-1, 1]` (+x = right, +y = anterior/nose). */
  x: number;
  y: number;
}

/**
 * Projects 3D electrode coordinates `[x, y, z]` onto a 2D azimuthal equidistant scalp disc.
 * Centers around the sensor cloud centroid and scales so the furthest sensor sits at radius 0.92.
 */
export function projectTopomap(
  rowLabels: string[],
  coords: Record<string, [number, number, number]>,
): ProjectedSensor[] {
  const matched: { label: string; rowIndex: number; xyz: [number, number, number] }[] = [];
  for (let i = 0; i < rowLabels.length; i++) {
    const lbl = rowLabels[i];
    const xyz = coords[lbl];
    if (xyz && Number.isFinite(xyz[0]) && Number.isFinite(xyz[1]) && Number.isFinite(xyz[2])) {
      matched.push({ label: lbl, rowIndex: i, xyz });
    }
  }
  if (matched.length < 3) return [];
  let cx = 0;
  let cy = 0;
  let cz = 0;
  for (const m of matched) {
    cx += m.xyz[0];
    cy += m.xyz[1];
    cz += m.xyz[2];
  }
  cx /= matched.length;
  cy /= matched.length;
  cz /= matched.length;

  const raw: { label: string; rowIndex: number; px: number; py: number; r: number }[] = [];
  let maxR = 1e-9;
  for (const m of matched) {
    const dx = m.xyz[0] - cx;
    const dy = m.xyz[1] - cy;
    const dz = m.xyz[2] - cz;
    const norm = Math.hypot(dx, dy, dz) || 1;
    const ux = dx / norm;
    const uy = dy / norm;
    const uz = Math.max(-1, Math.min(1, dz / norm));
    // Polar angle from vertex (+z = top of head)
    const theta = Math.acos(uz);
    const phi = Math.atan2(uy, ux);
    const r = theta / Math.PI;
    const px = r * Math.cos(phi);
    const py = r * Math.sin(phi);
    maxR = Math.max(maxR, Math.hypot(px, py));
    raw.push({ label: m.label, rowIndex: m.rowIndex, px, py, r });
  }
  const scale = 0.9 / maxR;
  return raw.map((p) => ({
    label: p.label,
    rowIndex: p.rowIndex,
    x: p.px * scale,
    y: p.py * scale,
  }));
}

export interface SeegShaftGroup {
  shaft: string;
  contacts: { label: string; rowIndex: number; depthIndex: number }[];
}

/** Groups sEEG / depth contact labels (`LA1`, `LA2`, `LA1-LA2`) into shafts ordered by contact index. */
export function groupSeegShafts(rowLabels: string[]): SeegShaftGroup[] {
  const map = new Map<string, { label: string; rowIndex: number; depthIndex: number }[]>();
  for (let i = 0; i < rowLabels.length; i++) {
    const label = rowLabels[i];
    if (/ (?:←|↔|&|<-|<->) /.test(label)) continue;
    const primary = label.split("-")[0]?.trim() ?? label;
    const m = primary.match(/^([A-Za-z][A-Za-z' ]*?)(\d+)$/);
    if (!m) continue;
    const shaft = m[1].trim();
    const depthIndex = Number(m[2]);
    if (!shaft || !Number.isFinite(depthIndex)) continue;
    const list = map.get(shaft) ?? [];
    list.push({ label, rowIndex: i, depthIndex });
    map.set(shaft, list);
  }
  const groups: SeegShaftGroup[] = [];
  for (const [shaft, contacts] of map) {
    if (contacts.length < 2) continue;
    contacts.sort((a, b) => a.depthIndex - b.depthIndex);
    groups.push({ shaft, contacts });
  }
  groups.sort((a, b) => a.shaft.localeCompare(b.shaft));
  return groups;
}
