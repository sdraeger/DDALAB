import { describe, expect, it } from "vitest";
import {
  annotationLabelCounts,
  buildAnnotationSegments,
  rankChannelsFromReport,
  recipeFromReport,
  splitManualSpans,
} from "./discovery";
import type { ClassifyReport } from "./types";

describe("discovery helpers", () => {
  it("counts and sorts annotation labels by frequency then name", () => {
    const counts = annotationLabelCounts([
      { label: "ictal" },
      { label: "baseline" },
      { label: "ictal" },
      { label: "" },
      { label: "artifact" },
      { label: "baseline" },
    ]);
    expect(counts).toEqual([
      ["baseline", 2],
      ["ictal", 2],
      ["artifact", 1],
    ]);
  });

  it("extracts non-overlapping annotation segments with balanced temporal groups", () => {
    const annotations = [
      { onset_s: 0, duration_s: 2, label: "rest" },
      { onset_s: 1, duration_s: 2, label: "task" }, // overlaps previous -> dropped
      { onset_s: 4, duration_s: 0, label: "task" }, // point event -> uses epochS=2
      { onset_s: 8, duration_s: 2, label: "rest" },
      { onset_s: 12, duration_s: 2, label: "task" },
      { onset_s: 16, duration_s: 2, label: "rest" },
      { onset_s: 20, duration_s: 2, label: "task" },
    ];
    const res = buildAnnotationSegments(annotations, "rest", "task", 2, 30);
    expect(res.counts).toEqual({ rest: 3, task: 3 });
    expect(res.groups).toBe(3);
    expect(res.segments).toHaveLength(6);
    // Every group contains one segment from each class.
    const groups = new Map<string, Set<string>>();
    for (const seg of res.segments) {
      const set = groups.get(seg.group) ?? new Set();
      set.add(seg.label);
      groups.set(seg.group, set);
    }
    expect(groups.size).toBe(3);
    for (const labels of groups.values()) {
      expect(labels.has("rest")).toBe(true);
      expect(labels.has("task")).toBe(true);
    }
  });

  it("subdivides single long painted spans into temporal folds", () => {
    const res = splitManualSpans(
      [
        { id: "a", label: "Baseline", start_s: 0, end_s: 12 },
        { id: "b", label: "Ictal", start_s: 20, end_s: 32 },
      ],
      1,
      3,
    );
    expect(res.subdivided).toBe(true);
    expect(res.groups).toBe(3);
    expect(res.segments).toHaveLength(6);
    expect(res.segments.filter((s) => s.label === "Baseline")).toHaveLength(3);
    expect(res.segments.filter((s) => s.label === "Ictal")).toHaveLength(3);
  });

  it("ranks separating channels by standardized LDA discriminant contrast and emits recipes", () => {
    const report: ClassifyReport = {
      classes: ["Baseline", "Ictal"],
      segments_per_class: { Baseline: 3, Ictal: 3 },
      groups: 3,
      folds: 3,
      config: {
        wl: 128,
        ws: 64,
        dm: 4,
        order: 4,
        n_terms: 3,
        delays: [7, 10],
        delay_range: [1, 12],
        folds: 3,
        shrinkage: 0.25,
        nested: true,
      },
      ranking: [{ structure: { terms: [1, 2, 10], delays: [4, 9] }, score: 0.92 }],
      best: { terms: [1, 2, 10], delays: [4, 9] },
      search_score: 0.92,
      nested_score: 0.88,
      confusion: [
        [3, 0],
        [1, 2],
      ],
      model: {
        structure: { terms: [1, 2, 10], delays: [4, 9] },
        wl: 128,
        ws: 64,
        dm: 4,
        order: 4,
        channels: ["LA1", "LA2"],
        feature_names: ["LA1:a1", "LA1:a2", "LA1:a10", "LA1:rho", "LA2:a1", "LA2:a2", "LA2:a10", "LA2:rho"],
        lda: {
          classes: ["Baseline", "Ictal"],
          mean: [0, 0, 0, 0, 0, 0, 0, 0],
          scale: [1, 1, 1, 1, 1, 1, 1, 1],
          weights: [
            [0.1, 0.0, 0.0, 0.0, -2.0, 0.5, 0.0, 0.0],
            [0.2, 0.0, 0.0, 0.0, 2.0, -0.5, 0.0, 0.0],
          ],
          bias: [0, 0],
        },
      },
      segments: [],
    };

    const ranked = rankChannelsFromReport(report);
    expect(ranked[0].channel).toBe("LA2");
    expect(ranked[0].importance).toBeCloseTo(1, 5);
    expect(ranked[0].topFeature).toBe("LA2:a1");
    expect(ranked[1].channel).toBe("LA1");
    expect(ranked[1].importance).toBeLessThan(0.1);

    const out = recipeFromReport(report, "sub-01_ieeg.vhdr", 500);
    expect(out.recipe.schema).toBe("ddalab.discovery.v1");
    expect(out.recipe.validation.exploratory).toBe(true);
    expect(out.cli).toContain("--delays 4,9");
    expect(out.cli).toContain("--model 1,2,10");
    expect(out.cli).toContain("--channels LA2,LA1");
    expect(out.python).toContain("delays=[4,9]");
  });
});
