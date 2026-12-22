import { expect, test } from "vitest";
import {
  benjaminiHochberg,
  computeEpochAverage,
  computeEpochPermutationTest,
  couplingFdr,
  extractEpochTrials,
  groupSeegShafts,
  isPairwiseLabels,
  parseCouplingGraph,
  projectTopomap,
} from "./viewsMath";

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

test("benjaminiHochberg_and_couplingFdr_filter_significant_edges", () => {
  const { qValues, significant } = benjaminiHochberg([0.001, 0.01, 0.4, 0.8], 0.05);
  expect(qValues[0]).toBeCloseTo(0.004);
  expect(qValues[1]).toBeCloseTo(0.02);
  expect(significant).toEqual([true, true, false, false]);

  // CCDSIG stores empirical confidence 1 - p.
  const sigFdr = couplingFdr([0.995, 0.99, 0.4, 0.2], "CCDSIG", 0.05);
  expect(sigFdr.calibrated).toBe(true);
  expect(sigFdr.significant).toEqual([true, true, false, false]);

  // Non-CCDSIG variant uses robust MAD-z p-values.
  const ccdFdr = couplingFdr([0.0, 0.01, -0.01, 0.02, -0.02, 5.0], "CCDLOG", 0.05);
  expect(ccdFdr.calibrated).toBe(false);
  expect(ccdFdr.significant[5]).toBe(true);
  expect(ccdFdr.significant[0]).toBe(false);
});

test("computeEpochPermutationTest_detects_post_event_and_between_condition_shifts", () => {
  const centers = Array.from({ length: 400 }, (_, i) => i * 0.25);
  const onsetsA = [10, 20, 30, 40, 50, 60, 70, 80];
  const onsetsB = [15, 25, 35, 45, 55, 65, 75, 85];
  // Strong positive shift in [0.5, 1.5] s after Event A only.
  const values = centers.map((t) => (onsetsA.some((e) => t >= e + 0.5 && t <= e + 1.5) ? 8.0 : 0.0));
  const curve = computeEpochAverage(centers, values, onsetsA, 2, 2, 16);
  const trialsA = extractEpochTrials(centers, values, onsetsA, 2, 2, 16);
  const trialsB = extractEpochTrials(centers, values, onsetsB, 2, 2, 16);

  const baseStats = computeEpochPermutationTest(curve.relS, trialsA, null, 0.05, 300);
  expect(baseStats.mode).toBe("baseline");
  expect(baseStats.significantBins).toBeGreaterThan(0);

  const cmpStats = computeEpochPermutationTest(curve.relS, trialsA, trialsB, 0.05, 300);
  expect(cmpStats.mode).toBe("compare");
  expect(cmpStats.significantBins).toBeGreaterThan(0);
});

test("projectTopomap_and_groupSeegShafts_layout_contacts", () => {
  const coords: Record<string, [number, number, number]> = {
    Cz: [0, 0, 1],
    Fz: [0, 0.7, 0.7],
    Pz: [0, -0.7, 0.7],
    C4: [0.7, 0, 0.7],
  };
  const proj = projectTopomap(["Cz", "Fz", "Pz", "C4"], coords);
  expect(proj).toHaveLength(4);
  const fz = proj.find((p) => p.label === "Fz");
  const pz = proj.find((p) => p.label === "Pz");
  expect(fz && pz && fz.y > pz.y).toBe(true);

  const shafts = groupSeegShafts(["LA3", "LA1", "LA2", "RH1", "RH2", "Cz"]);
  expect(shafts.map((s) => s.shaft)).toEqual(["LA", "RH"]);
  expect(shafts[0].contacts.map((c) => c.label)).toEqual(["LA1", "LA2", "LA3"]);
});
