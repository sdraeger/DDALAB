import { expect, test } from "vitest";
import { buildFigureSvg } from "./figureExport";

test("build_figure_svg_produces_valid_labeled_svg_with_markers_and_colorbar", () => {
  const svg = buildFigureSvg({
    title: "sub-01_ieeg.vhdr — Single Timeseries (ST)",
    subtitle: "WL 200, WS 100, delays [7, 10] · DDALAB 2.9.0",
    rowLabels: ["LA1", "LA2"],
    values: new Float32Array([0.1, -0.5, 0.4, 0.8, -0.2, 0.3]),
    windows: 3,
    rows: 2,
    t0: 0,
    t1: 10,
    map: "vik",
    lo: -1,
    hi: 1,
    valueName: "Q",
    annotations: [{ onset_s: 4.5, label: "seizure onset" }],
  });
  expect(svg).toContain("<svg ");
  expect(svg).toContain("sub-01_ieeg.vhdr");
  expect(svg).toContain("LA1");
  expect(svg).toContain("LA2");
  expect(svg).toContain("seizure onset");
  expect(svg).toContain("linearGradient");
  expect(svg).toContain("</svg>");
});

test("build_figure_svg_renders_aligned_waveforms_scale_bar_and_provenance_footer", () => {
  const svg = buildFigureSvg({
    title: "sub-01_ieeg.vhdr — Single Timeseries (ST)",
    subtitle: "WL 200, WS 100, delays [7, 10] · DDALAB 2.10.2",
    rowLabels: ["LA1", "LA2"],
    values: new Float32Array([0.1, -0.5, 0.4, 0.8, -0.2, 0.3]),
    windows: 3,
    rows: 2,
    t0: 0,
    t1: 10,
    map: "vik",
    lo: -1,
    hi: 1,
    valueName: "Q",
    annotations: [{ onset_s: 5, label: "onset" }],
    waveforms: [
      {
        label: "LA1",
        points: [
          [0, 0],
          [5, 1e-4],
          [10, -1e-4],
        ],
      },
      {
        label: "LA2",
        points: [
          [0, 2e-5],
          [5, -5e-5],
          [10, 3e-5],
        ],
      },
    ],
    scaleBar: { span: 1e-4, label: "100 µV" },
    provenance: "DDALAB 2.10.2 · sha256:abcdef123456 · ref:bipolar · filter:1–70Hz",
  });
  expect(svg).toContain("<polyline");
  expect(svg).toContain("100 µV");
  expect(svg).toContain("sha256:abcdef123456");
  expect(svg).toContain("ref:bipolar");
});
