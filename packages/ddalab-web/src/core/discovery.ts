// Pure helpers for Condition-First Inverse DDA (state separation discovery): building grouped CV segments from
// annotations or painted waveform spans, ranking separating channels from LDA weights, and emitting declarative
// reproducible recipes (JSON, CLI, Python).
import type { Annotation, ClassifyReport, ClassifySegmentSpec } from "./types";

export interface ManualSpan {
  id: string;
  label: string;
  start_s: number;
  end_s: number;
}

export interface RankedChannel {
  channel: string;
  /** Index in `report.model.channels` (matches the request's channel order). */
  modelIndex: number;
  /** Normalized importance in `[0, 1]` relative to the top channel. */
  importance: number;
  /** Raw L2 discriminant contrast across the channel's DDA features. */
  contrast: number;
  /** Dominant feature name for this channel (e.g. `LA1:a2` or `LA1:rho`). */
  topFeature: string;
}

export interface DiscoveryRecipe {
  schema: "ddalab.discovery.v1";
  recording: string;
  sample_rate_hz: number;
  classes: string[];
  validation: {
    kind: "temporal_grouped_cv";
    exploratory: true;
    groups: number;
    folds: number;
    search_balanced_accuracy: number;
    nested_balanced_accuracy: number | null;
  };
  structure: {
    variant: "ST";
    terms: number[];
    delays: number[];
    window_length: number;
    window_step: number;
    dm: number;
    order: number;
    nr_tau: number;
  };
  top_channels: { channel: string; importance: number; top_feature: string }[];
  channels: string[];
}

/** Counts non-empty annotation labels sorted by frequency descending, then alphabetically. */
export function annotationLabelCounts(annotations: readonly Pick<Annotation, "label">[]): [string, number][] {
  const counts = new Map<string, number>();
  for (const a of annotations) {
    const label = a.label.trim();
    if (!label) continue;
    counts.set(label, (counts.get(label) ?? 0) + 1);
  }
  return [...counts.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
}

/**
 * Assigns each class's chronologically ordered spans into `block-01..block-K` so every fold holds out contiguous
 * temporal blocks while preserving both classes in every training split.
 */
function assignTemporalGroups(
  byClass: Map<string, { start_s: number; end_s: number }[]>,
  maxBlocks = 5,
): { segments: ClassifySegmentSpec[]; groups: number } {
  const sizes = [...byClass.values()].map((list) => list.length);
  const minCount = sizes.length > 0 ? Math.min(...sizes) : 0;
  const groups = Math.max(1, Math.min(maxBlocks, minCount));
  const segments: ClassifySegmentSpec[] = [];
  for (const [label, spans] of byClass) {
    const sorted = [...spans].sort((a, b) => a.start_s - b.start_s);
    for (let i = 0; i < sorted.length; i++) {
      const block = Math.min(groups - 1, Math.floor((i * groups) / sorted.length));
      segments.push({
        label,
        group: `block-${String(block + 1).padStart(2, "0")}`,
        start_s: sorted[i].start_s,
        end_s: sorted[i].end_s,
      });
    }
  }
  segments.sort((a, b) => a.start_s - b.start_s);
  return { segments, groups };
}

/**
 * Extracts non-overlapping `[start_s, end_s]` segments for two chosen event labels, assigning contiguous temporal
 * groups for out-of-sample cross-validation.
 */
export function buildAnnotationSegments(
  annotations: readonly Pick<Annotation, "onset_s" | "duration_s" | "label">[],
  labelA: string,
  labelB: string,
  epochS: number,
  durationS: number,
  minSpanS = 0.25,
): { segments: ClassifySegmentSpec[]; groups: number; counts: Record<string, number> } {
  const targetA = labelA.trim();
  const targetB = labelB.trim();
  if (!targetA || !targetB || targetA === targetB) {
    return { segments: [], groups: 0, counts: {} };
  }
  const raw: { label: string; start_s: number; end_s: number }[] = [];
  for (const a of annotations) {
    const label = a.label.trim();
    if (label !== targetA && label !== targetB) continue;
    const start_s = Math.max(0, a.onset_s);
    const span = a.duration_s >= minSpanS ? a.duration_s : epochS;
    const end_s = Math.min(durationS, start_s + Math.max(minSpanS, span));
    if (end_s - start_s >= minSpanS) raw.push({ label, start_s, end_s });
  }
  raw.sort((a, b) => a.start_s - b.start_s);
  // Drop overlapping intervals so no sample leaks across segments or folds.
  const kept: typeof raw = [];
  for (const seg of raw) {
    const prev = kept[kept.length - 1];
    if (!prev || seg.start_s >= prev.end_s - 1e-6) kept.push(seg);
  }
  const byClass = new Map<string, { start_s: number; end_s: number }[]>([
    [targetA, []],
    [targetB, []],
  ]);
  for (const seg of kept) byClass.get(seg.label)?.push({ start_s: seg.start_s, end_s: seg.end_s });
  const { segments, groups } = assignTemporalGroups(byClass);
  return {
    segments,
    groups,
    counts: {
      [targetA]: byClass.get(targetA)?.length ?? 0,
      [targetB]: byClass.get(targetB)?.length ?? 0,
    },
  };
}

/**
 * Turns user-painted waveform spans into grouped CV segments. When a class has fewer than `targetBlocks` spans
 * (for example, a user marked one long baseline stretch and one long ictal stretch), subdivides long spans into
 * contiguous non-overlapping sub-blocks of at least `minSubWindowS` so temporal cross-validation has >= 2 groups.
 */
export function splitManualSpans(
  spans: readonly ManualSpan[],
  minSubWindowS: number,
  targetBlocks = 3,
): { segments: ClassifySegmentSpec[]; groups: number; subdivided: boolean } {
  const byClass = new Map<string, { start_s: number; end_s: number }[]>();
  for (const s of spans) {
    const label = s.label.trim();
    const start_s = Math.min(s.start_s, s.end_s);
    const end_s = Math.max(s.start_s, s.end_s);
    if (!label || end_s - start_s < minSubWindowS) continue;
    const list = byClass.get(label) ?? [];
    list.push({ start_s, end_s });
    byClass.set(label, list);
  }
  if (byClass.size < 2) return { segments: [], groups: 0, subdivided: false };

  let subdivided = false;
  for (const [label, list] of byClass) {
    if (list.length >= targetBlocks) continue;
    const next: { start_s: number; end_s: number }[] = [];
    for (const span of list) {
      const len = span.end_s - span.start_s;
      const maxParts = Math.floor(len / minSubWindowS);
      const want = Math.min(Math.max(1, maxParts), Math.ceil(targetBlocks / list.length));
      if (want > 1) {
        subdivided = true;
        const step = len / want;
        for (let k = 0; k < want; k++) {
          next.push({ start_s: span.start_s + k * step, end_s: span.start_s + (k + 1) * step });
        }
      } else {
        next.push(span);
      }
    }
    byClass.set(label, next);
  }

  const { segments, groups } = assignTemporalGroups(byClass);
  return { segments, groups, subdivided };
}

/**
 * Ranks channels by their standardized LDA discriminant contrast across the channel's DDA features (`a_k` and `rho`).
 * For binary classification this equals `|w_1 - w_0|` per feature (L2-aggregated per channel); for multi-class, the
 * root-mean-square pairwise class contrast.
 */
export function rankChannelsFromReport(report: ClassifyReport): RankedChannel[] {
  const { channels, lda, structure, feature_names } = report.model;
  const perChannel = structure.terms.length + 1;
  const kClasses = lda.weights.length;
  if (channels.length === 0 || perChannel === 0 || kClasses < 2) return [];

  const featureContrast = (j: number): number => {
    let sumSq = 0;
    let pairs = 0;
    for (let a = 0; a < kClasses; a++) {
      for (let b = a + 1; b < kClasses; b++) {
        const diff = (lda.weights[a]?.[j] ?? 0) - (lda.weights[b]?.[j] ?? 0);
        if (Number.isFinite(diff)) sumSq += diff * diff;
        pairs++;
      }
    }
    return pairs > 0 ? Math.sqrt(sumSq / pairs) : 0;
  };

  const raw = channels.map((channel, modelIndex) => {
    const start = modelIndex * perChannel;
    let sumSq = 0;
    let bestVal = -1;
    let topFeature = feature_names[start] ?? `${channel}:a${structure.terms[0] ?? 1}`;
    for (let offset = 0; offset < perChannel; offset++) {
      const idx = start + offset;
      const c = featureContrast(idx);
      sumSq += c * c;
      if (c > bestVal) {
        bestVal = c;
        topFeature = feature_names[idx] ?? topFeature;
      }
    }
    return { channel, modelIndex, contrast: Math.sqrt(sumSq), topFeature };
  });

  const peak = raw.reduce((m, r) => Math.max(m, r.contrast), 0);
  return raw
    .map((r) => ({ ...r, importance: peak > 0 ? r.contrast / peak : 0 }))
    .sort((a, b) => b.contrast - a.contrast || a.modelIndex - b.modelIndex);
}

/** Builds a declarative JSON recipe plus equivalent CLI and Python commands from a discovery report. */
export function recipeFromReport(
  report: ClassifyReport,
  fileName: string,
  rateHz: number,
): { recipe: DiscoveryRecipe; json: string; cli: string; python: string } {
  const ranked = rankChannelsFromReport(report);
  const top = ranked.slice(0, Math.min(8, ranked.length));
  const recipe: DiscoveryRecipe = {
    schema: "ddalab.discovery.v1",
    recording: fileName,
    sample_rate_hz: rateHz,
    classes: report.classes,
    validation: {
      kind: "temporal_grouped_cv",
      exploratory: true,
      groups: report.groups,
      folds: report.folds,
      search_balanced_accuracy: Number(report.search_score.toFixed(4)),
      nested_balanced_accuracy: report.nested_score === null ? null : Number(report.nested_score.toFixed(4)),
    },
    structure: {
      variant: "ST",
      terms: report.best.terms,
      delays: report.best.delays,
      window_length: report.model.wl,
      window_step: report.model.ws,
      dm: report.model.dm,
      order: report.model.order,
      nr_tau: report.best.delays.length,
    },
    top_channels: top.map((r) => ({
      channel: r.channel,
      importance: Number(r.importance.toFixed(3)),
      top_feature: r.topFeature,
    })),
    channels: report.model.channels,
  };

  const quotedFile = fileName.includes(" ") ? `"${fileName}"` : fileName;
  const cli = [
    "ddalab run",
    quotedFile,
    "--variants ST",
    `--wl ${report.model.wl}`,
    `--ws ${report.model.ws}`,
    `--delays ${report.best.delays.join(",")}`,
    `--model ${report.best.terms.join(",")}`,
    `--dm ${report.model.dm}`,
    `--order ${report.model.order}`,
    top.length > 0 ? `--channels ${top.map((r) => r.channel).join(",")}` : "",
  ]
    .filter(Boolean)
    .join(" ");

  const python = [
    "import ddalab",
    `res = ddalab.run(${JSON.stringify(fileName)}, variants=["ST"], wl=${report.model.wl}, ws=${report.model.ws},`,
    `                 delays=${JSON.stringify(report.best.delays)}, model_terms=${JSON.stringify(report.best.terms)},`,
    `                 channels=${JSON.stringify(top.map((r) => r.channel))})`,
  ].join("\n");

  return { recipe, json: JSON.stringify(recipe, null, 2), cli, python };
}
