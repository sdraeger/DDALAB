// Event-locked epoch averaging: aligns DDA result windows around all occurrences of a chosen annotation label,
// displaying mean ± IQR (25th-75th percentile) across trials for pinned or top-variance rows.
import { useEffect, useMemo, useState } from "react";
import { engine } from "../../app/recordings";
import type { ResultTile } from "../../render/resultPyramid";
import styles from "./Results.module.css";
import { computeEpochAverage } from "./viewsMath";

const PALETTE = ["#2563eb", "#dc2626", "#059669", "#d97706"];

export default function EpochView(props: {
  resultId: string;
  variantId: string;
  array: ResultTile["array"];
  rowLabels: string[];
  pinnedRows: number[];
  centers: number[];
  annotations: { onset_s: number; label: string }[];
}) {
  const { resultId, variantId, array, rowLabels, pinnedRows, centers, annotations } = props;

  const grouped = useMemo(() => {
    const map = new Map<string, number[]>();
    for (const a of annotations) {
      const label = a.label.trim() || "Event";
      const list = map.get(label) ?? [];
      list.push(a.onset_s);
      map.set(label, list);
    }
    return [...map.entries()].sort((a, b) => b[1].length - a[1].length);
  }, [annotations]);

  const [selectedLabel, setSelectedLabel] = useState<string>(() => grouped[0]?.[0] ?? "");
  const [halfSpanS, setHalfSpanS] = useState(5);
  const [tile, setTile] = useState<ResultTile | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!grouped.some(([label]) => label === selectedLabel) && grouped[0]) {
      setSelectedLabel(grouped[0][0]);
    }
  }, [grouped, selectedLabel]);

  useEffect(() => {
    let cancelled = false;
    setError(null);
    engine
      .resultArray(resultId, variantId, array)
      .then((arr) => engine.resultTile(resultId, variantId, array, Math.max(0, arr.levels - 1), 0))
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

  const activeRows = useMemo(() => {
    if (pinnedRows.length > 0) return pinnedRows.slice(0, 4);
    const n = Math.min(rowLabels.length, 3);
    return Array.from({ length: n }, (_, i) => i);
  }, [pinnedRows, rowLabels.length]);

  const series = useMemo(() => {
    if (!tile || tile.windows === 0 || !selectedLabel) return [];
    const onsets = grouped.find(([label]) => label === selectedLabel)?.[1] ?? [];
    if (onsets.length === 0) return [];
    const cFirst = centers[0] ?? 0;
    const cLast = centers[centers.length - 1] ?? cFirst + 1;
    const tileCenters = Array.from(
      { length: tile.windows },
      (_, w) => cFirst + (tile.windows > 1 ? (w / (tile.windows - 1)) * (cLast - cFirst) : 0),
    );
    return activeRows
      .filter((r) => r >= 0 && r < tile.rows)
      .map((r, i) => {
        const rowValues = new Float64Array(tile.windows);
        for (let w = 0; w < tile.windows; w++) rowValues[w] = tile.values[w * tile.rows + r];
        return {
          row: r,
          label: rowLabels[r] ?? `Row ${r + 1}`,
          color: PALETTE[i % PALETTE.length],
          curve: computeEpochAverage(tileCenters, rowValues, onsets, halfSpanS, halfSpanS, 48),
        };
      });
  }, [tile, selectedLabel, grouped, centers, activeRows, rowLabels, halfSpanS]);

  if (error) {
    return (
      <p role="alert" className={styles.problem}>
        Epoch view unavailable: {error}
      </p>
    );
  }
  if (grouped.length === 0) {
    return (
      <p className={styles.message}>
        Add or open a recording with annotations to compute event-locked epochs.
      </p>
    );
  }

  let lo = Number.POSITIVE_INFINITY;
  let hi = Number.NEGATIVE_INFINITY;
  for (const s of series) {
    for (const arr of [s.curve.q25, s.curve.q75, s.curve.mean]) {
      for (const v of arr) {
        if (Number.isFinite(v)) {
          if (v < lo) lo = v;
          if (v > hi) hi = v;
        }
      }
    }
  }
  if (!Number.isFinite(lo) || hi <= lo) {
    lo = 0;
    hi = 1;
  }
  const pad = (hi - lo) * 0.08;
  lo -= pad;
  hi += pad;

  const W = 560;
  const H = 160;
  const ml = 46;
  const mr = 14;
  const mt = 12;
  const mb = 24;
  const pw = W - ml - mr;
  const ph = H - mt - mb;
  const xOf = (t: number) => ml + ((t + halfSpanS) / (2 * halfSpanS)) * pw;
  const yOf = (v: number) => mt + (1 - (v - lo) / (hi - lo)) * ph;
  const trialCount = series[0]?.curve.trials ?? 0;

  return (
    <div className={styles.subView}>
      <div className={styles.subBar}>
        <label className={styles.subControl}>
          <span>Event</span>
          <select
            className={styles.subSelect}
            value={selectedLabel}
            onChange={(e) => setSelectedLabel(e.target.value)}
          >
            {grouped.map(([label, onsets]) => (
              <option key={label} value={label}>
                {label} ({onsets.length})
              </option>
            ))}
          </select>
        </label>
        <div className={styles.toggles}>
          {[2, 5, 10].map((s) => (
            <button
              key={s}
              type="button"
              className={styles.toggle}
              data-pressed={halfSpanS === s || undefined}
              onClick={() => setHalfSpanS(s)}
            >
              ±{s}s
            </button>
          ))}
        </div>
        <span className={styles.subMeta}>
          {trialCount} aligned {trialCount === 1 ? "trial" : "trials"} · mean ± IQR
        </span>
        <div className={styles.epochLegend}>
          {series.map((s) => (
            <span key={s.row} className={styles.epochLegendItem}>
              <i style={{ background: s.color }} />
              {s.label}
            </span>
          ))}
        </div>
      </div>
      <svg
        viewBox={`0 0 ${W} ${H}`}
        className={styles.epochSvg}
        role="img"
        aria-label="Event-locked epoch average"
      >
        <line
          x1={xOf(0)}
          y1={mt}
          x2={xOf(0)}
          y2={mt + ph}
          stroke="var(--event)"
          strokeWidth="1"
          strokeDasharray="3,2"
        />
        <line x1={ml} y1={mt + ph} x2={ml + pw} y2={mt + ph} stroke="var(--hairline)" />
        <line x1={ml} y1={mt} x2={ml} y2={mt + ph} stroke="var(--hairline)" />
        {[-halfSpanS, -halfSpanS / 2, 0, halfSpanS / 2, halfSpanS].map((t) => (
          <text key={t} x={xOf(t)} y={H - 6} textAnchor="middle" fontSize="9.5" fill="var(--muted)">
            {t > 0 ? `+${t}s` : `${t}s`}
          </text>
        ))}
        <text x={ml - 5} y={mt + 7} textAnchor="end" fontSize="9" fill="var(--muted)">
          {hi.toPrecision(3)}
        </text>
        <text x={ml - 5} y={mt + ph} textAnchor="end" fontSize="9" fill="var(--muted)">
          {lo.toPrecision(3)}
        </text>
        {series.map((s) => {
          const ptsMean: string[] = [];
          const upper: string[] = [];
          const lower: string[] = [];
          for (let b = 0; b < s.curve.relS.length; b++) {
            const x = xOf(s.curve.relS[b]);
            if (Number.isFinite(s.curve.mean[b]))
              ptsMean.push(`${x.toFixed(1)},${yOf(s.curve.mean[b]).toFixed(1)}`);
            if (Number.isFinite(s.curve.q25[b]) && Number.isFinite(s.curve.q75[b])) {
              upper.push(`${x.toFixed(1)},${yOf(s.curve.q75[b]).toFixed(1)}`);
              lower.unshift(`${x.toFixed(1)},${yOf(s.curve.q25[b]).toFixed(1)}`);
            }
          }
          return (
            <g key={s.row}>
              {upper.length > 1 && (
                <polygon points={[...upper, ...lower].join(" ")} fill={s.color} fillOpacity={0.16} />
              )}
              {ptsMean.length > 1 && (
                <polyline points={ptsMean.join(" ")} fill="none" stroke={s.color} strokeWidth={1.6} />
              )}
            </g>
          );
        })}
      </svg>
    </div>
  );
}
