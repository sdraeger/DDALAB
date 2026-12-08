import { describe, expect, it } from "vitest";
import { computeNovelty } from "./overviewLayer";

describe("computeNovelty", () => {
  it("finds distinct dynamical novelty peaks on a recording with transient bursts", () => {
    const cols = 100;
    const lows = new Float32Array(cols);
    const highs = new Float32Array(cols);
    for (let x = 0; x < cols; x++) {
      // Quiet baseline with amplitude 1.0
      lows[x] = -0.5;
      highs[x] = 0.5;
    }
    // Inject two sharp bursts at col 25 (t = 25s) and col 72 (t = 72s)
    for (const center of [25, 72]) {
      for (let dx = -2; dx <= 2; dx++) {
        const amp = 6 - Math.abs(dx) * 1.5;
        lows[center + dx] = -amp;
        highs[center + dx] = amp;
      }
    }

    const { scores, peaks } = computeNovelty(lows, highs, 100);
    expect(scores).toHaveLength(cols);
    expect(peaks.length).toBeGreaterThanOrEqual(2);
    const times = peaks.map((p) => p.timeS);
    expect(times.some((t) => Math.abs(t - 25.5) < 3)).toBe(true);
    expect(times.some((t) => Math.abs(t - 72.5) < 3)).toBe(true);
  });

  it("returns no peaks for an empty or constant signal", () => {
    const lows = new Float32Array(60).fill(0);
    const highs = new Float32Array(60).fill(0);
    const { peaks } = computeNovelty(lows, highs, 60);
    expect(peaks).toEqual([]);
  });
});
