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
