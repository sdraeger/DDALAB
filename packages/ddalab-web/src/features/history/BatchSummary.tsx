// Cohort / Batch Summary Comparison View: aggregates stored DDA results across a batch into a sortable
// cross-recording comparison table with click-to-open heatmaps and CSV export. Loaded lazily from BatchEntry.
import Download from "lucide-react/dist/esm/icons/download.mjs";
import { useEffect, useMemo, useState } from "react";
import { useDownload } from "../../app/download";
import { engine } from "../../app/recordings";
import type { BatchRecord } from "../../core/batch";
import { openResult } from "../../store/store";
import controls from "../../styles/controls.module.css";
import styles from "./History.module.css";

interface CohortRow {
  path: string;
  name: string;
  resultId: string;
  variant: string;
  rows: number;
  windows: number;
  qMin: number | null;
  qMax: number | null;
  qSpan: number | null;
  peakRow: string;
}

type SortKey = "name" | "windows" | "qSpan" | "qMax";

const baseName = (path: string) => path.slice(path.lastIndexOf("/") + 1);
const fmtNum = (v: number | null) => (v === null || !Number.isFinite(v) ? "—" : v.toPrecision(3));

function csvEscape(value: string | number | null): string {
  const text = value === null ? "" : String(value);
  return /[",\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
}

export default function BatchSummary({ batch }: { batch: BatchRecord }) {
  const variants = batch.form.variants.length > 0 ? batch.form.variants : ["ST"];
  const [variant, setVariant] = useState(variants[0]);
  const [rows, setRows] = useState<CohortRow[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [sortBy, setSortBy] = useState<SortKey>("qSpan");
  const [desc, setDesc] = useState(true);
  const download = useDownload();

  const okResults = useMemo(
    () =>
      batch.results.filter(
        (r): r is typeof r & { resultId: string } => r.status === "ok" && Boolean(r.resultId),
      ),
    [batch.results],
  );

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);

    const load = async () => {
      const out: CohortRow[] = [];
      for (const entry of okResults) {
        if (cancelled) return;
        try {
          const manifest = await engine.resultManifest(entry.resultId);
          const vDoc =
            manifest.variants.find((v) => v.id === variant || v.label === variant) ?? manifest.variants[0];
          if (!vDoc) continue;
          const arr = await engine.resultArray(entry.resultId, vDoc.id, "q");
          let qMin = Number.POSITIVE_INFINITY;
          let qMax = Number.NEGATIVE_INFINITY;
          let bestAbs = -1;
          let bestIdx = 0;
          for (let r = 0; r < arr.rows; r++) {
            const lo = arr.rowMin[r];
            const hi = arr.rowMax[r];
            if (Number.isFinite(lo) && lo < qMin) qMin = lo;
            if (Number.isFinite(hi) && hi > qMax) qMax = hi;
            const peak = Math.max(
              Number.isFinite(lo) ? Math.abs(lo) : 0,
              Number.isFinite(hi) ? Math.abs(hi) : 0,
            );
            if (peak > bestAbs) {
              bestAbs = peak;
              bestIdx = r;
            }
          }
          const hasRange = Number.isFinite(qMin) && Number.isFinite(qMax);
          out.push({
            path: entry.path,
            name: baseName(entry.path),
            resultId: entry.resultId,
            variant: vDoc.id,
            rows: arr.rows,
            windows: arr.windows,
            qMin: hasRange ? qMin : null,
            qMax: hasRange ? qMax : null,
            qSpan: hasRange ? qMax - qMin : null,
            peakRow: vDoc.row_labels[bestIdx] ?? `ch ${bestIdx + 1}`,
          });
        } catch {
          // Skip results deleted from OPFS history since the batch ran.
        }
      }
      if (!cancelled) {
        setRows(out);
        setLoading(false);
      }
    };

    load().catch((err) => {
      if (!cancelled) {
        setError(err instanceof Error ? err.message : String(err));
        setLoading(false);
      }
    });

    return () => {
      cancelled = true;
    };
  }, [okResults, variant]);

  const sorted = useMemo(() => {
    const copy = [...rows];
    copy.sort((a, b) => {
      const dir = desc ? -1 : 1;
      if (sortBy === "name") return dir * a.name.localeCompare(b.name);
      const va = a[sortBy] ?? Number.NEGATIVE_INFINITY;
      const vb = b[sortBy] ?? Number.NEGATIVE_INFINITY;
      return dir * (va - vb);
    });
    return copy;
  }, [rows, sortBy, desc]);

  const toggleSort = (key: SortKey) => {
    if (sortBy === key) setDesc((d) => !d);
    else {
      setSortBy(key);
      setDesc(key !== "name");
    }
  };

  const exportCsv = () => {
    const header = [
      "recording",
      "path",
      "variant",
      "rows",
      "windows",
      "q_min",
      "q_max",
      "q_span",
      "peak_row",
    ];
    const lines = [
      header.join(","),
      ...sorted.map((r) =>
        [r.name, r.path, r.variant, r.rows, r.windows, r.qMin, r.qMax, r.qSpan, r.peakRow]
          .map(csvEscape)
          .join(","),
      ),
    ];
    const stem = (batch.root || "cohort").replace(/[^a-zA-Z0-9._-]+/g, "_");
    void download.save({
      name: `${stem}_${variant}_cohort_summary.csv`,
      make: () => new Blob([`${lines.join("\n")}\n`], { type: "text/csv;charset=utf-8" }),
    });
  };

  return (
    <div className={styles.cohort} data-appear>
      <div className={styles.cohortBar}>
        <span className={styles.subheading}>Cohort summary ({rows.length})</span>
        <div className={styles.cohortTools}>
          {variants.length > 1 && (
            <select
              aria-label="Cohort variant"
              className={styles.cohortSelect}
              value={variant}
              onChange={(e) => setVariant(e.target.value)}
            >
              {variants.map((v) => (
                <option key={v} value={v}>
                  {v}
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            className={controls.quiet}
            disabled={rows.length === 0 || download.busy}
            onClick={exportCsv}
          >
            <Download aria-hidden size={12} />
            CSV
          </button>
        </div>
      </div>

      {loading ? (
        <p className={styles.note}>Computing cohort metrics…</p>
      ) : error ? (
        <p role="alert" className={styles.error}>
          {error}
        </p>
      ) : sorted.length === 0 ? (
        <p className={styles.note}>No stored batch results are available to compare.</p>
      ) : (
        <div className={styles.cohortScroll}>
          <table className={styles.cohortTable}>
            <thead>
              <tr>
                <th>
                  <button type="button" className={styles.sortBtn} onClick={() => toggleSort("name")}>
                    Recording{sortBy === "name" ? (desc ? " ↓" : " ↑") : ""}
                  </button>
                </th>
                <th>
                  <button type="button" className={styles.sortBtn} onClick={() => toggleSort("qSpan")}>
                    Q span{sortBy === "qSpan" ? (desc ? " ↓" : " ↑") : ""}
                  </button>
                </th>
                <th>
                  <button type="button" className={styles.sortBtn} onClick={() => toggleSort("qMax")}>
                    Peak{sortBy === "qMax" ? (desc ? " ↓" : " ↑") : ""}
                  </button>
                </th>
                <th>
                  <button type="button" className={styles.sortBtn} onClick={() => toggleSort("windows")}>
                    Win{sortBy === "windows" ? (desc ? " ↓" : " ↑") : ""}
                  </button>
                </th>
              </tr>
            </thead>
            <tbody>
              {sorted.map((row) => (
                <tr key={row.resultId}>
                  <td>
                    <button
                      type="button"
                      className={styles.cohortLink}
                      title={`${row.path} · ${row.rows} rows · Q [${fmtNum(row.qMin)}, ${fmtNum(row.qMax)}]`}
                      onClick={() => openResult(row.resultId)}
                    >
                      {row.name}
                    </button>
                  </td>
                  <td>{fmtNum(row.qSpan)}</td>
                  <td title={`Peak channel: ${row.peakRow}`}>{row.peakRow}</td>
                  <td>{row.windows}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
