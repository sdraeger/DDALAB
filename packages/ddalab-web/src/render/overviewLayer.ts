// The overview strip: the whole recording as the envelope of its signal channels, drawn on a 2D canvas from the
// pyramid level whose tiles are few enough to fetch at once.
import { bucketSize, levelCount, tileCount } from "../core/opfs";
import { column, hatch, tickLabel, ticks } from "./axis";
import type { Colors } from "./themeColors";
import { decodeTile } from "./waveformLayer";

/** The overview fetches at most this many tiles. */
const MAX_TILES = 16;
const TILE_BUCKETS = 1024;

// shortcut: a recording shorter than the strip has pixels draws 64-sample buckets, blocky at full width; read raw
// rows for recordings under a few thousand buckets if that matters.
export function overviewLevel(rows: number): number {
  const top = levelCount(rows) - 1;
  let level = 0;
  while (level < top && tileCount(rows, level) > MAX_TILES) level++;
  return level;
}

/** BIDS types of auxiliary channels: DC, triggers, the heart and eyes and the like, whose levels would fill the strip. */
const AUXILIARY =
  /^(MISC|TRIG|DC|ADC|DAC|EKG|ECG|EMG|EOG|HEOG|VEOG|RESP|GSR|TEMP|PPG|AUDIO|SYSCLOCK|REF|PD|PUPIL)$/i;

/**
 * Which display channels the envelope covers: those of signal types, without auxiliary ones by BIDS type or a DC
 * label. All of them when none is left.
 */
export function signalChannels(channels: { label: string; bids_type: string | null }[]): boolean[] {
  const signal = channels.map((c) => !AUXILIARY.test(c.bids_type ?? "") && !/^DC\d*$/i.test(c.label.trim()));
  return signal.some(Boolean) ? signal : signal.map(() => true);
}

/** Per bucket of a tile, the smallest and largest display value over the `counted` channels: min, max interleaved. */
export function envelope(bytes: ArrayBuffer, params: Float32Array, counted: boolean[]): Float32Array {
  const { channels, buckets, values } = decodeTile(bytes);
  const out = new Float32Array(2 * buckets);
  const maxima = channels * buckets;
  for (let b = 0; b < buckets; b++) {
    let lo = Number.POSITIVE_INFINITY;
    let hi = Number.NEGATIVE_INFINITY;
    for (let c = 0; c < channels; c++) {
      if (!counted[c]) continue;
      const [gain, offset] = [params[2 * c], params[2 * c + 1]];
      const a = values[b * channels + c] * gain + offset;
      const z = values[maxima + b * channels + c] * gain + offset;
      lo = Math.min(lo, a, z);
      hi = Math.max(hi, a, z);
    }
    out[2 * b] = lo;
    out[2 * b + 1] = hi;
  }
  return out;
}

export interface OverviewScene {
  /** Device pixels. */
  width: number;
  height: number;
  dpr: number;
  rows: number;
  rate: number;
  level: number;
  /** Envelopes by tile index. */
  tiles: Map<number, Float32Array>;
  /** Percent of the scan done while one runs. */
  scanPercent: number | null;
  selection: { t0: number; t1: number } | null;
  /** Onsets of the file's events and of the user's annotations. */
  annotations: number[];
  user: number[];
  colors: Colors;
}

/** Top band of the strip that holds the tick labels, in CSS px. */
const TICK_BAND = 16;

export interface NoveltyPeak {
  timeS: number;
  score: number;
}

/**
 * Computes a normalized dynamical activity/novelty score in `[0, 1]` per pixel column directly from the overview
 * envelope (zero extra disk I/O), plus up to 5 well-separated local transition/activity peaks.
 */
export function computeNovelty(
  lows: Float32Array,
  highs: Float32Array,
  duration: number,
): { scores: Float32Array; peaks: NoveltyPeak[] } {
  const W = lows.length;
  const scores = new Float32Array(W);
  if (W === 0 || duration <= 0) return { scores, peaks: [] };
  const spans = new Float32Array(W).fill(Number.NaN);
  const finite: number[] = [];
  for (let c = 0; c < W; c++) {
    if (lows[c] <= highs[c]) {
      const s = highs[c] - lows[c];
      spans[c] = s;
      finite.push(s);
    }
  }
  if (finite.length < 4) return { scores, peaks: [] };
  finite.sort((a, b) => a - b);
  const median = finite[Math.floor(0.5 * (finite.length - 1))];
  const q25 = finite[Math.floor(0.25 * (finite.length - 1))];
  const p95 = finite[Math.floor(0.95 * (finite.length - 1))];
  // Require meaningful contrast above baseline so flat/constant recordings yield no spurious peaks.
  const dynamicSpan = p95 - median;
  if (!(dynamicSpan > Math.max(median * 0.35, 1e-12))) return { scores, peaks: [] };
  const changeScale = Math.max(median - q25, dynamicSpan * 0.35, 1e-12);

  const raw = new Float32Array(W);
  for (let c = 0; c < W; c++) {
    if (!Number.isFinite(spans[c])) continue;
    const prev = c > 0 && Number.isFinite(spans[c - 1]) ? spans[c - 1] : spans[c];
    const amp = Math.max(0, (spans[c] - median) / dynamicSpan);
    const change = Math.abs(spans[c] - prev) / (2.5 * changeScale);
    raw[c] = Math.min(1, amp * 0.7 + change * 0.3);
  }
  // 5-column smoothing keeps peaks stable against single-pixel noise.
  for (let c = 0; c < W; c++) {
    let sum = 0;
    let n = 0;
    for (let k = Math.max(0, c - 2); k <= Math.min(W - 1, c + 2); k++) {
      if (Number.isFinite(spans[k])) {
        sum += raw[k];
        n++;
      }
    }
    scores[c] = n > 0 ? sum / n : 0;
  }

  // Greedy peak picking: up to 5 peaks separated by at least 6% of the recording (min 2s).
  const minSepCols = Math.max(4, Math.round(W * Math.max(0.06, Math.min(0.25, 2 / duration))));
  const candidates: { col: number; score: number }[] = [];
  for (let c = 1; c < W - 1; c++) {
    const v = scores[c];
    if (v >= 0.45 && v >= scores[c - 1] && v >= scores[c + 1]) {
      candidates.push({ col: c, score: v });
    }
  }
  candidates.sort((a, b) => b.score - a.score);
  const picked: { col: number; score: number }[] = [];
  for (const cand of candidates) {
    if (picked.every((p) => Math.abs(p.col - cand.col) >= minSepCols)) {
      picked.push(cand);
      if (picked.length >= 5) break;
    }
  }
  picked.sort((a, b) => a.col - b.col);
  return {
    scores,
    peaks: picked.map((p) => ({ timeS: ((p.col + 0.5) / W) * duration, score: p.score })),
  };
}

export function drawOverview(ctx: CanvasRenderingContext2D, scene: OverviewScene): NoveltyPeak[] {
  const { width: W, height: H, dpr, rows, rate, level, tiles, colors } = scene;
  const duration = rows / rate;
  const band = Math.round(TICK_BAND * dpr);
  const plotH = H - band;
  const x = (s: number) => (s / duration) * W;
  ctx.clearRect(0, 0, W, H);

  // Ticks and their labels.
  ctx.font = `${11 * dpr}px ${colors.font}`;
  ctx.textBaseline = "middle";
  const { step, at } = ticks(0, duration, W / dpr, 64);
  for (const s of at) {
    const px = Math.round(x(s));
    ctx.fillStyle = colors.grid;
    ctx.fillRect(px, band, Math.max(1, Math.round(dpr)), plotH);
    ctx.fillStyle = colors.muted;
    ctx.fillText(tickLabel(s, step), px + 3 * dpr, band / 2);
  }

  if (scene.selection) {
    ctx.fillStyle = colors.wash;
    ctx.fillRect(
      x(scene.selection.t0),
      band,
      Math.max(1, x(scene.selection.t1) - x(scene.selection.t0)),
      plotH,
    );
  }

  // The envelope, one column per device pixel, scaled to the 99th percentile of the columns' magnitudes: a few
  // artifacts reach the edges and the rest of the recording keeps its shape.
  const size = bucketSize(level);
  const lows = new Float32Array(W).fill(Number.POSITIVE_INFINITY);
  const highs = new Float32Array(W).fill(Number.NEGATIVE_INFINITY);
  for (let c = 0; c < W; c++) {
    const b0 = Math.floor(((c / W) * rows) / size);
    const b1 = Math.max(b0, Math.ceil((((c + 1) / W) * rows) / size) - 1);
    for (let b = b0; b <= b1; b++) {
      const env = tiles.get(Math.floor(b / TILE_BUCKETS));
      const i = b % TILE_BUCKETS;
      if (!env || 2 * i + 1 >= env.length) continue;
      lows[c] = Math.min(lows[c], env[2 * i]);
      highs[c] = Math.max(highs[c], env[2 * i + 1]);
    }
  }
  const magnitudes = Array.from(lows, (lo, c) => Math.max(Math.abs(lo), Math.abs(highs[c])))
    .filter(Number.isFinite)
    .sort((a, b) => a - b);
  const peak = magnitudes[Math.floor(0.99 * (magnitudes.length - 1))] ?? 0;
  const middle = band + plotH / 2;
  const half = plotH / 2 - 2 * dpr;
  const scale = peak > 0 ? half / peak : 0;
  const y = (v: number) => middle - Math.max(-half, Math.min(half, v * scale));
  let hatchFrom = -1;
  const hatches: [number, number][] = [];
  ctx.fillStyle = colors.muted;
  for (let c = 0; c < W; c++) {
    if (lows[c] <= highs[c]) {
      if (hatchFrom >= 0) hatches.push([hatchFrom, c]);
      hatchFrom = -1;
      const top = Math.floor(y(highs[c]));
      ctx.fillRect(c, top, 1, Math.floor(y(lows[c])) + 1 - top);
    } else if (hatchFrom < 0) hatchFrom = c;
  }
  if (hatchFrom >= 0) hatches.push([hatchFrom, W]);
  for (const [from, to] of hatches) hatch(ctx, from, band, to - from, plotH, colors.muted, dpr);
  if (hatches.length > 0 && scene.scanPercent !== null) {
    const label = `Scanning overview ${scene.scanPercent}%`;
    const from = hatches[0][0] + 6 * dpr;
    const w = ctx.measureText(label).width;
    ctx.clearRect(from - 3 * dpr, middle - 8 * dpr, w + 6 * dpr, 16 * dpr);
    ctx.fillStyle = colors.muted;
    ctx.fillText(label, from, middle);
  }

  // Dynamical activity ribbon along the bottom edge of the overview strip: highlights transitions and bursts
  // computed directly from the overview tiles (zero extra disk reads).
  const { scores, peaks } = computeNovelty(lows, highs, duration);
  const ribbonH = Math.max(2, Math.round(3 * dpr));
  const ribbonY = H - ribbonH;
  for (let c = 0; c < W; c++) {
    const s = scores[c];
    if (s < 0.12) continue;
    ctx.globalAlpha = Math.min(0.95, 0.2 + s * 0.75);
    ctx.fillStyle = s >= 0.55 ? colors.event : colors.primary;
    ctx.fillRect(c, ribbonY, 1, ribbonH);
  }
  ctx.globalAlpha = 1;

  // The events as on the plots, dashed red for the file's and solid ink for the user's, each on a ground halo.
  const line = Math.max(1, Math.round(dpr));
  const marks: [number[], string, boolean][] = [
    [scene.annotations, colors.event, true],
    [scene.user, colors.ink, false],
  ];
  for (const [onsets, color, dashed] of marks) {
    for (const onset of onsets) {
      const px = Math.round(x(onset));
      ctx.globalAlpha = 0.6;
      ctx.fillStyle = colors.ground;
      column(ctx, px - line, band, 3 * line, plotH, dashed, dpr);
      ctx.globalAlpha = 1;
      ctx.fillStyle = color;
      column(ctx, px, band, line, plotH, dashed, dpr);
    }
  }
  return peaks;
}
