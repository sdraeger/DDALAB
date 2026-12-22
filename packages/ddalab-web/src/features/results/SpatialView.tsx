// Synchronized 2D scalp topomap (from 3D electrode coordinates) and sEEG shaft-depth layout.
import { useEffect, useMemo, useState } from "react";
import { engine } from "../../app/recordings";
import { colorIndex, LUTS, type MapName } from "../../render/colormaps";
import { overviewLevel, type ResultTile, TILE_CELLS } from "../../render/resultPyramid";
import { togglePinnedRow, useStore } from "../../store/store";
import styles from "./Results.module.css";
import { groupSeegShafts, projectTopomap } from "./viewsMath";

function lutRgb(lut: Uint8Array, value: number, lo: number, hi: number): string {
  if (!Number.isFinite(value)) return "var(--hairline)";
  const idx = colorIndex(value, lo, hi) * 4;
  return `rgb(${lut[idx]}, ${lut[idx + 1]}, ${lut[idx + 2]})`;
}

export default function SpatialView(props: {
  resultId: string;
  variantId: string;
  array: ResultTile["array"];
  rowLabels: string[];
  centers: number[];
  map: MapName;
  coords?: Record<string, [number, number, number]>;
}) {
  const { resultId, variantId, array, rowLabels, centers, map, coords } = props;
  const cursorS = useStore((s) => s.cursorS);
  const t0 = useStore((s) => s.view.t0);
  const t1 = useStore((s) => s.view.t1);

  const [mode, setMode] = useState<"cursor" | "mean">("cursor");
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

  const { slice, sliceLabel, lo, hi } = useMemo(() => {
    const rows = rowLabels.length;
    const out = new Float64Array(rows).fill(Number.NaN);
    let label = "Loading…";
    if (centers.length > 0) {
      if (
        mode === "cursor" &&
        cursorTile &&
        cursorWindow >= cursorTile.w0 &&
        cursorWindow < cursorTile.w0 + cursorTile.tile.windows
      ) {
        const localW = cursorWindow - cursorTile.w0;
        for (let r = 0; r < Math.min(rows, cursorTile.tile.rows); r++) {
          out[r] = cursorTile.tile.values[localW * cursorTile.tile.rows + r];
        }
        label = `t = ${(centers[cursorWindow] ?? targetS).toFixed(2)} s`;
      } else if (tile && tile.windows > 0) {
        const cFirst = centers[0] ?? 0;
        const cLast = centers[centers.length - 1] ?? cFirst + 1;
        const span = Math.max(1e-9, cLast - cFirst);
        const w0 = Math.max(0, Math.floor(((t0 - cFirst) / span) * (tile.windows - 1)));
        const w1 = Math.min(tile.windows - 1, Math.ceil(((t1 - cFirst) / span) * (tile.windows - 1)));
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
          if (n > 0) out[r] = sum / n;
        }
        label = `View mean [${t0.toFixed(1)}, ${t1.toFixed(1)}] s`;
      }
    }
    let minV = Number.POSITIVE_INFINITY;
    let maxV = Number.NEGATIVE_INFINITY;
    for (let i = 0; i < out.length; i++) {
      if (Number.isFinite(out[i])) {
        if (out[i] < minV) minV = out[i];
        if (out[i] > maxV) maxV = out[i];
      }
    }
    if (!Number.isFinite(minV) || !Number.isFinite(maxV) || minV === maxV) {
      minV = 0;
      maxV = 1;
    }
    return { slice: out, sliceLabel: label, lo: minV, hi: maxV };
  }, [rowLabels.length, centers, mode, cursorTile, cursorWindow, targetS, tile, t0, t1]);

  const topomap = useMemo(() => (coords ? projectTopomap(rowLabels, coords) : []), [rowLabels, coords]);
  const shafts = useMemo(() => groupSeegShafts(rowLabels), [rowLabels]);
  const lut = LUTS[map];

  if (error) return <p className={styles.message}>{error}</p>;

  return (
    <div className={styles.subview} data-appear>
      <div className={styles.subviewBar}>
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
        <span className={styles.subviewMeta}>{sliceLabel}</span>
      </div>
      <div className={styles.couplingGrid}>
        {topomap.length >= 3 && (
          <figure className={styles.subviewCard}>
            <figcaption className={styles.subviewCaption}>Scalp topomap (2D azimuthal)</figcaption>
            <svg
              viewBox="-120 -125 240 245"
              className={styles.subviewSvg}
              role="img"
              aria-label="2D electrode topomap"
            >
              {/* Head outline, nose, and ears */}
              <circle cx={0} cy={0} r={100} fill="none" stroke="var(--hairline)" strokeWidth={1.5} />
              <path d="M -12 -99 L 0 -116 L 12 -99" fill="none" stroke="var(--hairline)" strokeWidth={1.5} />
              <ellipse
                cx={-103}
                cy={0}
                rx={5}
                ry={14}
                fill="none"
                stroke="var(--hairline)"
                strokeWidth={1.2}
              />
              <ellipse
                cx={103}
                cy={0}
                rx={5}
                ry={14}
                fill="none"
                stroke="var(--hairline)"
                strokeWidth={1.2}
              />
              {topomap.map((pt) => {
                const v = slice[pt.rowIndex];
                const fill = lutRgb(lut, v, lo, hi);
                const sx = pt.x * 92;
                const sy = -pt.y * 92;
                return (
                  <a
                    key={pt.label}
                    href={`#row-${pt.rowIndex}`}
                    aria-label={`${pt.label}: ${Number.isFinite(v) ? v.toPrecision(4) : "n/a"}`}
                    onClick={(ev) => {
                      ev.preventDefault();
                      togglePinnedRow(pt.rowIndex);
                    }}
                  >
                    <circle cx={sx} cy={sy} r={7.5} fill={fill} stroke="var(--ink)" strokeWidth={0.8}>
                      <title>
                        {pt.label}: {Number.isFinite(v) ? v.toPrecision(4) : "n/a"}
                      </title>
                    </circle>
                    <text
                      x={sx}
                      y={sy + 14}
                      textAnchor="middle"
                      fontSize={7}
                      fill="var(--muted)"
                      style={{ pointerEvents: "none" }}
                    >
                      {pt.label}
                    </text>
                  </a>
                );
              })}
            </svg>
          </figure>
        )}
        {shafts.length > 0 && (
          <figure className={styles.subviewCard}>
            <figcaption className={styles.subviewCaption}>
              sEEG shaft depth ({shafts.length} shaft{shafts.length === 1 ? "" : "s"}, deep → superficial)
            </figcaption>
            <svg
              viewBox={`0 0 320 ${Math.max(120, shafts.length * 24 + 24)}`}
              className={styles.subviewSvg}
              role="img"
              aria-label="sEEG shaft depth map"
            >
              {shafts.map((s, si) => {
                const y = 18 + si * 24;
                const maxContacts = Math.max(1, ...shafts.map((g) => g.contacts.length));
                const step = Math.min(22, 230 / Math.max(1, maxContacts));
                return (
                  <g key={s.shaft}>
                    <text x={4} y={y + 4} fontSize={9} fill="var(--ink)" fontWeight={600}>
                      {s.shaft}
                    </text>
                    <line
                      x1={56}
                      y1={y}
                      x2={56 + (s.contacts.length - 1) * step}
                      y2={y}
                      stroke="var(--hairline)"
                      strokeWidth={1.5}
                    />
                    {s.contacts.map((c, ci) => {
                      const cx = 56 + ci * step;
                      const v = slice[c.rowIndex];
                      const fill = lutRgb(lut, v, lo, hi);
                      return (
                        <a
                          key={c.label}
                          href={`#row-${c.rowIndex}`}
                          aria-label={`${c.label}: ${Number.isFinite(v) ? v.toPrecision(4) : "n/a"}`}
                          onClick={(ev) => {
                            ev.preventDefault();
                            togglePinnedRow(c.rowIndex);
                          }}
                        >
                          <circle cx={cx} cy={y} r={6.5} fill={fill} stroke="var(--ink)" strokeWidth={0.7}>
                            <title>
                              {c.label}: {Number.isFinite(v) ? v.toPrecision(4) : "n/a"}
                            </title>
                          </circle>
                          <text
                            x={cx}
                            y={y + 3}
                            textAnchor="middle"
                            fontSize={6.5}
                            fill="var(--ground)"
                            style={{ pointerEvents: "none" }}
                          >
                            {c.depthIndex}
                          </text>
                        </a>
                      );
                    })}
                  </g>
                );
              })}
            </svg>
          </figure>
        )}
      </div>
    </div>
  );
}
