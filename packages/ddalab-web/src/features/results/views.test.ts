import { expect, test } from "vitest";
import { computeEpochAverage, isPairwiseLabels, parseCouplingGraph } from "./viewsMath";

test("parseCouplingGraph_builds_directed_matrix_and_edges", () => {
  const labels = ["F3 ← C3", "C3 ← F3", "F3 ← O1"];
  const values = [0.8, -0.2, 0.4];
  expect(isPairwiseLabels(labels)).toBe(true);
  const g = parseCouplingGraph(labels, values);
  expect(g.directed).toBe(true);
  expect(g.nodes).toEqual(["F3", "C3", "O1"]);
  expect(g.matrix[0][1]).toBeCloseTo(0.8);
  expect(g.matrix[1][0]).toBeCloseTo(-0.2);
  expect(g.matrix[0][2]).toBeCloseTo(0.4);
  expect(g.rowIndex[0][1]).toBe(0);
  expect(g.edges).toHaveLength(3);
});

test("parseCouplingGraph_symmetrizes_undirected_pairs", () => {
  const labels = ["Ch1 ↔ Ch2", "Ch2 & Ch3"];
  const g = parseCouplingGraph(labels, [1.5, 0.5]);
  expect(g.directed).toBe(false);
  expect(g.matrix[0][1]).toBeCloseTo(1.5);
  expect(g.matrix[1][0]).toBeCloseTo(1.5);
  expect(g.matrix[1][2]).toBeCloseTo(0.5);
  expect(g.matrix[2][1]).toBeCloseTo(0.5);
});

test("computeEpochAverage_aligns_multiple_events_with_mean_and_iqr", () => {
  // 100 windows at 0.5 s spacing from 0.5 s to 50 s; spike of +10 right at each event onset.
  const centers = Array.from({ length: 100 }, (_, i) => (i + 1) * 0.5);
  const onsets = [10, 25, 40];
  const values = centers.map((t) => (onsets.some((e) => Math.abs(t - e) < 0.6) ? 10 : 1));
  const curve = computeEpochAverage(centers, values, onsets, 2, 2, 8);
  expect(curve.trials).toBe(3);
  const centerBins = curve.relS
    .map((r, i) => ({ r, m: curve.mean[i], q25: curve.q25[i], q75: curve.q75[i] }))
    .filter((b) => Math.abs(b.r) < 0.5);
  const baselineBins = curve.relS.map((r, i) => ({ r, m: curve.mean[i] })).filter((b) => Math.abs(b.r) > 1.2);
  expect(centerBins.every((b) => b.m > 5)).toBe(true);
  expect(baselineBins.every((b) => Math.abs(b.m - 1) < 1e-9)).toBe(true);
});
