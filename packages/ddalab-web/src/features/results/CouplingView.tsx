// Synchronized directed coupling matrix + circular network graph for pairwise DDA variants (CD, CCD*, CT, SY, DE).
import { useEffect, useMemo, useState } from "react";
import { engine } from "../../app/recordings";
import { colorIndex, LUTS, type MapName } from "../../render/colormaps";
import { overviewLevel, type ResultTile, TILE_CELLS } from "../../render/resultPyramid";
import { setShownResult, useStore } from "../../store/store";
import styles from "./Results.module.css";
import { couplingFdr, parseCouplingGraph } from "./viewsMath";

export default function CouplingView(props: {
  resultId: string;
  variantId: string;
  array: ResultTile["array"];
  rowLabels: string[];
  centers: number[];
  map: MapName;
}) {
  const { resultId, variantId, array, rowLabels, centers, map } = props;
  const cursorS = useStore((s) => s.cursorS);
  const t0 = useStore((s) => s.view.t0);
  const t1 = useStore((s) => s.view.t1);

  const [mode, setMode] = useState<"cursor" | "mean">("cursor");
  const [thresholdFrac, setThresholdFrac] = useState(0.35);
  const [fdrOnly, setFdrOnly] = useState(() => variantId.toUpperCase() === "CCDSIG");
  const [tile, setTile] = useState<ResultTile | null>(null);
  const [cursorTile, setCursorTile] = useState<{ tile: ResultTile; w0: number } | null>(null);
  const [error, setError] = useState<string | null>(null);

  const targetS = cursorS !== null && cursorS >= t0 && cursorS <= t1 ? cursorS : (t0 + t1) / 2;
  const cursorWindow = useMemo(() => {
    if (centers.length === 0) return 0;
    const cFirst = centers[0] ?? 0;
    const cLast = centers[centers.length - 1] ?? cFirst + 1;
    const span = Math.max(1e-9, cLast - cFirst);
    return Math.min(
      centers.length - 1,
      Math.max(0, Math.round(((targetS - cFirst) / span) * (centers.length - 1))),
    );
  }, [centers, targetS]);
  const cursorTileIdx = Math.floor(cursorWindow / TILE_CELLS);

  useEffect(() => {
    let cancelled = false;
    setError(null);
    engine
      .resultArray(resultId, variantId, array)
      .then((arr) => engine.resultTile(resultId, variantId, array, overviewLevel(arr.windows, arr.levels), 0))
      .then((loaded) => {
        if (!cancelled) setTile(loaded);
      })
      .catch((err: Error) => {
        if (!cancelled) setError(err.message);
      });
    return () => {
      cancelled = true;
    };
  }, [resultId, variantId, array]);

  useEffect(() => {
    if (mode !== "cursor") return;
    let cancelled = false;
    engine
      .resultTile(resultId, variantId, array, 0, cursorTileIdx)
      .then((loaded) => {
        if (!cancelled) setCursorTile({ tile: loaded, w0: cursorTileIdx * TILE_CELLS });
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [mode, resultId, variantId, array, cursorTileIdx]);

  const { slice, sliceLabel } = useMemo(() => {
    const rows = rowLabels.length;
    const out = new Float64Array(rows).fill(Number.NaN);
    if (centers.length === 0) return { slice: out, sliceLabel: "Loading…" };
    const cFirst = centers[0] ?? 0;
    const cLast = centers[centers.length - 1] ?? cFirst + 1;
    const span = Math.max(1e-9, cLast - cFirst);

    if (mode === "cursor") {
      if (
        cursorTile &&
        cursorWindow >= cursorTile.w0 &&
        cursorWindow < cursorTile.w0 + cursorTile.tile.windows
      ) {
        const localW = cursorWindow - cursorTile.w0;
        for (let r = 0; r < Math.min(rows, cursorTile.tile.rows); r++) {
          out[r] = cursorTile.tile.values[localW * cursorTile.tile.rows + r];
        }
        return { slice: out, sliceLabel: `t = ${(centers[cursorWindow] ?? targetS).toFixed(2)} s` };
      }
      if (!tile || tile.windows === 0) return { slice: out, sliceLabel: "Loading…" };
      const w = Math.min(
        tile.windows - 1,
        Math.max(0, Math.round(((targetS - cFirst) / span) * (tile.windows - 1))),
      );
      for (let r = 0; r < Math.min(rows, tile.rows); r++) {
        out[r] = tile.values[w * tile.rows + r];
      }
      return { slice: out, sliceLabel: `t = ${targetS.toFixed(2)} s` };
    }

    if (!tile || tile.windows === 0) return { slice: out, sliceLabel: "Loading…" };
    const w0 = Math.min(
      tile.windows - 1,
      Math.max(0, Math.floor(((t0 - cFirst) / span) * (tile.windows - 1))),
    );
    const w1 = Math.min(
      tile.windows - 1,
      Math.max(w0, Math.ceil(((t1 - cFirst) / span) * (tile.windows - 1))),
    );
    for (let r = 0; r < Math.min(rows, tile.rows); r++) {
      let sum = 0;
      let n = 0;
      for (let w = w0; w <= w1; w++) {
        const v = tile.values[w * tile.rows + r];
        if (Number.isFinite(v)) {
          sum += v;
          n++;
        }
      }
      out[r] = n > 0 ? sum / n : Number.NaN;
    }
    return { slice: out, sliceLabel: `Mean ${t0.toFixed(1)}–${t1.toFixed(1)} s` };
  }, [tile, cursorTile, cursorWindow, targetS, rowLabels.length, centers, t0, t1, mode]);

  const graph = useMemo(() => parseCouplingGraph(rowLabels, slice), [rowLabels, slice]);
  const fdr = useMemo(() => couplingFdr(slice, variantId, 0.05), [slice, variantId]);
  const lut = LUTS[map];

  if (error) {
    return (
      <p role="alert" className={styles.problem}>
        Coupling view unavailable: {error}
      </p>
    );
  }
  if (graph.nodes.length === 0) {
    return <p className={styles.message}>No pairwise coupling rows in this variant.</p>;
  }

  const n = graph.nodes.length;
  const maxShow = Math.min(n, 24);
  const visibleNodes = graph.nodes.slice(0, maxShow);
  const cutoff = graph.maxAbs * thresholdFrac;
  const activeEdges = graph.edges.filter(
    (e) =>
      Number.isFinite(e.value) &&
      (fdrOnly ? fdr.significant[e.row] : Math.abs(e.value) >= cutoff) &&
      visibleNodes.includes(e.source) &&
      visibleNodes.includes(e.target),
  );

  // Circular layout coordinates in a 220x220 SVG.
  const cx = 110;
  const cy = 110;
  const radius = 82;
  const nodePos = new Map(
    visibleNodes.map((name, i) => {
      const theta = (2 * Math.PI * i) / visibleNodes.length - Math.PI / 2;
      return [name, { x: cx + radius * Math.cos(theta), y: cy + radius * Math.sin(theta), theta }];
    }),
  );

  return (
    <div className={styles.subView}>
      <div className={styles.subBar}>
        <span className={styles.subTitle}>
          {graph.directed ? "Directed coupling" : "Pairwise coupling"} · {sliceLabel}
        </span>
        <div className={styles.toggles}>
          <button
            type="button"
            className={styles.toggle}
            data-pressed={mode === "cursor" || undefined}
            onClick={() => setMode("cursor")}
          >
            Cursor
          </button>
          <button
            type="button"
            className={styles.toggle}
            data-pressed={mode === "mean" || undefined}
            onClick={() => setMode("mean")}
          >
            View mean
          </button>
        </div>
        <button
          type="button"
          className={styles.toggle}
          aria-pressed={fdrOnly}
          data-pressed={fdrOnly || undefined}
          title={
            fdr.calibrated
              ? "Filter edges by Benjamini-Hochberg FDR (q < 0.05) on CCDSIG surrogate p-values"
              : "Filter edges by Benjamini-Hochberg FDR (q < 0.05) on robust MAD-z p-values"
          }
          onClick={() => setFdrOnly((v) => !v)}
        >
          BH-FDR (q &lt; 0.05)
        </button>
        {!fdrOnly && (
          <label className={styles.subControl}>
            <span>Threshold {Math.round(thresholdFrac * 100)}%</span>
            <input
              type="range"
              min={0}
              max={0.95}
              step={0.05}
              value={thresholdFrac}
              onChange={(e) => setThresholdFrac(Number(e.target.value))}
            />
          </label>
        )}
        <span className={styles.subMeta}>
          {activeEdges.length} / {graph.edges.length} edges
          {fdrOnly ? (fdr.calibrated ? " · surrogate FDR" : " · MAD-z FDR") : ""}
        </span>
      </div>
      <div className={styles.couplingGrid}>
        <div className={styles.matrixWrap}>
          <table className={styles.couplingMatrix} aria-label="Coupling adjacency matrix">
            <thead>
              <tr>
                <th aria-label="Target by source">{graph.directed ? "T \\ S" : ""}</th>
                {visibleNodes.map((src) => (
                  <th key={src} title={src}>
                    {src}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {visibleNodes.map((tgt, ti) => (
                <tr key={tgt}>
                  <th title={tgt}>{tgt}</th>
                  {visibleNodes.map((src, si) => {
                    const v = graph.matrix[ti]?.[si] ?? Number.NaN;
                    const row = graph.rowIndex[ti]?.[si] ?? -1;
                    const finite = Number.isFinite(v);
                    const idx = finite ? colorIndex(v, graph.minVal, graph.maxVal) : 0;
                    const bg = finite
                      ? `rgb(${lut[4 * idx]},${lut[4 * idx + 1]},${lut[4 * idx + 2]})`
                      : "transparent";
                    return (
                      <td key={src} style={{ background: bg }}>
                        {row >= 0 && (
                          <button
                            type="button"
                            className={styles.matrixCellBtn}
                            title={`${tgt} ${graph.directed ? "←" : "↔"} ${src}: ${finite ? v.toPrecision(3) : "—"} (click to plot)`}
                            onClick={() => setShownResult({ row })}
                          />
                        )}
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <svg
          viewBox="0 0 220 220"
          className={styles.networkSvg}
          role="img"
          aria-label="Coupling network graph"
        >
          <defs>
            <marker
              id="ddalab-arrow"
              viewBox="0 0 10 10"
              refX="8"
              refY="5"
              markerWidth="5"
              markerHeight="5"
              orient="auto-start-reverse"
            >
              <path d="M 0 1 L 10 5 L 0 9 z" fill="currentColor" />
            </marker>
          </defs>
          {activeEdges.map((e) => {
            const p0 = nodePos.get(e.source);
            const p1 = nodePos.get(e.target);
            if (!p0 || !p1) return null;
            const dx = p1.x - p0.x;
            const dy = p1.y - p0.y;
            const dist = Math.max(1, Math.hypot(dx, dy));
            const pad = 10;
            const x1 = p0.x + (dx / dist) * pad;
            const y1 = p0.y + (dy / dist) * pad;
            const x2 = p1.x - (dx / dist) * pad;
            const y2 = p1.y - (dy / dist) * pad;
            const norm = graph.maxAbs > 0 ? Math.abs(e.value) / graph.maxAbs : 0.5;
            const cIdx = colorIndex(e.value, graph.minVal, graph.maxVal);
            const stroke = `rgb(${lut[4 * cIdx]},${lut[4 * cIdx + 1]},${lut[4 * cIdx + 2]})`;
            return (
              <a
                key={`${e.row}-${e.source}-${e.target}`}
                href={`#row-${e.row}`}
                aria-label={`${e.target} ${e.directed ? "from" : "with"} ${e.source}: ${e.value.toPrecision(3)}`}
                onClick={(ev) => {
                  ev.preventDefault();
                  setShownResult({ row: e.row });
                }}
              >
                <line
                  x1={x1}
                  y1={y1}
                  x2={x2}
                  y2={y2}
                  stroke={stroke}
                  strokeOpacity={0.3 + 0.7 * norm}
                  strokeWidth={1 + 2.5 * norm}
                  markerEnd={e.directed ? "url(#ddalab-arrow)" : undefined}
                  style={{ cursor: "pointer", color: stroke }}
                >
                  <title>{`${e.target} ${e.directed ? "←" : "↔"} ${e.source}: ${e.value.toPrecision(3)}`}</title>
                </line>
              </a>
            );
          })}
          {visibleNodes.map((name) => {
            const pos = nodePos.get(name);
            if (!pos) return null;
            const lx = cx + (radius + 17) * Math.cos(pos.theta);
            const ly = cy + (radius + 17) * Math.sin(pos.theta);
            return (
              <g key={name}>
                <circle cx={pos.x} cy={pos.y} r={5} className={styles.networkNode} />
                <text x={lx} y={ly + 3} textAnchor="middle" fontSize="8.5" className={styles.networkLabel}>
                  {name.length > 7 ? `${name.slice(0, 6)}…` : name}
                </text>
              </g>
            );
          })}
        </svg>
      </div>
    </div>
  );
}
