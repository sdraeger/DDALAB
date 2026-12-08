// Condition-First Inverse DDA (State Separation Discovery): pick two states from BIDS/EDF+ annotations or painted
// waveform spans, run grouped cross-validated DDA structure selection & LDA in WASM, and apply the winning model,
// delays, and separating channels directly to the workspace or export as a declarative recipe.
import Copy from "lucide-react/dist/esm/icons/copy.mjs";
import Plus from "lucide-react/dist/esm/icons/plus.mjs";
import Sparkles from "lucide-react/dist/esm/icons/sparkles.mjs";
import X from "lucide-react/dist/esm/icons/x.mjs";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { engine } from "../../app/recordings";
import {
  annotationLabelCounts,
  buildAnnotationSegments,
  type ManualSpan,
  rankChannelsFromReport,
  recipeFromReport,
  splitManualSpans,
} from "../../core/discovery";
import type { ClassifyReport } from "../../core/types";
import type { UserAnnotation } from "../../core/userAnnotations";
import { decimal, messageOf } from "../../core/words";
import {
  rowChannels,
  selectChannels,
  setDdaForm,
  setLiveLens,
  setSelectedChannels,
  setView,
  useStore,
} from "../../store/store";
import controls from "../../styles/controls.module.css";
import { listed } from "../annotations/model";
import { channelLabels } from "../inspector/groups";
import styles from "./DiscoveryPanel.module.css";

const EMPTY_USER: UserAnnotation[] = [];
const MAX_DISCOVERY_CHANNELS = 16;

type Mode = "annotations" | "spans";

export default function DiscoveryPanel({ recordingId }: { recordingId: string }) {
  const recording = useStore((s) => s.recordings[recordingId]);
  const userAnnotations = useStore((s) =>
    recording ? (s.annotations[recording.fingerprint] ?? EMPTY_USER) : EMPTY_USER,
  );
  const selection = useStore((s) => s.selection);
  const view = useStore((s) => s.view);

  const info = recording?.info;
  const rate = info?.sample_rate_hz ?? 0;
  const duration = info?.duration_s ?? 0;

  const allAnnotations = useMemo(
    () => (info ? listed(info.annotations, info.input_files, userAnnotations) : []),
    [info, userAnnotations],
  );
  const labelCounts = useMemo(() => annotationLabelCounts(allAnnotations), [allAnnotations]);

  const [mode, setMode] = useState<Mode>(() => (labelCounts.length >= 2 ? "annotations" : "spans"));
  const [labelA, setLabelA] = useState(() => labelCounts[0]?.[0] ?? "");
  const [labelB, setLabelB] = useState(() => labelCounts[1]?.[0] ?? "");
  const [epochS, setEpochS] = useState("2");
  const [nameA, setNameA] = useState("Baseline");
  const [nameB, setNameB] = useState("Event");
  const [spans, setSpans] = useState<ManualSpan[]>([]);
  const [maxDelay, setMaxDelay] = useState("12");
  const [nested, setNested] = useState(true);

  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [report, setReport] = useState<ClassifyReport | null>(null);
  const [reportChannelIndices, setReportChannelIndices] = useState<number[]>([]);
  const [copied, setCopied] = useState<string | null>(null);
  const abortRef = useRef<AbortController | null>(null);

  const idPrefix = useId();

  // Sync default annotation labels if file annotations arrive asynchronously (e.g. EDF+).
  useEffect(() => {
    if (labelCounts.length >= 2 && (!labelA || !labelB)) {
      setLabelA(labelCounts[0][0]);
      setLabelB(labelCounts[1][0]);
      setMode("annotations");
    }
  }, [labelCounts, labelA, labelB]);

  useEffect(() => () => abortRef.current?.abort(), []);

  const targetChannels = useMemo(() => {
    if (!recording) return [];
    if (recording.selectedChannels.length > 0) {
      return recording.selectedChannels.slice(0, MAX_DISCOVERY_CHANNELS);
    }
    const visible = rowChannels(view, recording);
    return visible.slice(view.firstChannel, view.firstChannel + Math.min(8, view.rowCount));
  }, [recording, view]);

  const channelNames = useMemo(
    () => (recording ? channelLabels(recording.info.channels, recording.analysis_channels).labels : []),
    [recording],
  );

  // Default window length (~0.5 s clamped to [64, 512] samples) so short epochs still yield >= 1 window.
  const wlSamples = useMemo(() => {
    if (rate <= 0) return 128;
    return Math.max(64, Math.min(512, Math.round(rate * 0.5)));
  }, [rate]);
  const wsSamples = Math.max(16, Math.round(wlSamples / 2));
  const minSubWindowS = rate > 0 ? Math.max(0.5, (wlSamples + 32) / rate) : 0.5;

  const built = useMemo(() => {
    if (mode === "annotations") {
      const ep = Math.max(minSubWindowS, Number(epochS) || 2);
      const res = buildAnnotationSegments(allAnnotations, labelA, labelB, ep, duration, minSubWindowS);
      return { segments: res.segments, groups: res.groups, subdivided: false };
    }
    return splitManualSpans(spans, minSubWindowS, 3);
  }, [mode, allAnnotations, labelA, labelB, epochS, duration, spans, minSubWindowS]);

  const classTotals = useMemo(() => {
    const map = new Map<string, number>();
    for (const seg of built.segments) map.set(seg.label, (map.get(seg.label) ?? 0) + 1);
    return [...map.entries()];
  }, [built.segments]);

  const canRun =
    !running &&
    recording !== undefined &&
    targetChannels.length > 0 &&
    classTotals.length >= 2 &&
    built.groups >= 2;

  const addSpan = (label: string) => {
    const t0 = selection ? Math.min(selection.t0, selection.t1) : view.t0;
    const t1 = selection ? Math.max(selection.t0, selection.t1) : view.t1;
    if (t1 - t0 < minSubWindowS) {
      setError(`Span needs at least ${decimal(minSubWindowS)} s for window length ${wlSamples} samples.`);
      return;
    }
    setError(null);
    setSpans((prev) => [
      ...prev,
      {
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        label: label.trim() || "State",
        start_s: t0,
        end_s: t1,
      },
    ]);
  };

  const runDiscovery = async () => {
    if (!recording || !canRun) return;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    setRunning(true);
    setError(null);
    setCopied(null);
    const delayHi = Math.max(4, Math.min(20, Math.round(Number(maxDelay) || 12)));
    const folds = Math.max(2, Math.min(5, built.groups));
    try {
      const result = await engine.classify(
        recordingId,
        {
          segments: built.segments,
          channels: targetChannels,
          config: {
            wl: wlSamples,
            ws: wsSamples,
            dm: 4,
            order: 4,
            n_terms: 3,
            delays: [Math.min(7, delayHi - 1), Math.min(10, delayHi)],
            delay_range: [1, delayHi],
            folds,
            shrinkage: 0.25,
            nested: nested && built.groups >= 3,
          },
          top: 5,
        },
        controller.signal,
      );
      if (controller.signal.aborted) return;
      setReport(result);
      setReportChannelIndices(targetChannels);
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") return;
      setError(messageOf(err));
    } finally {
      if (abortRef.current === controller) setRunning(false);
    }
  };

  const ranked = useMemo(() => (report ? rankChannelsFromReport(report) : []), [report]);
  const recipe = useMemo(
    () => (report && info ? recipeFromReport(report, info.input_files[0], info.sample_rate_hz) : null),
    [report, info],
  );

  const applyDiscoveredModel = () => {
    if (!report) return;
    setDdaForm({
      expert: true,
      variants: ["ST"],
      windowLength: String(report.model.wl),
      windowStep: String(report.model.ws),
      delays: report.best.delays.join(", "),
      modelTerms: report.best.terms.join(" "),
      dm: String(report.model.dm),
      order: String(report.model.order),
      nrTau: String(report.best.delays.length),
    });
    const topIndices = ranked
      .slice(0, Math.min(6, ranked.length))
      .map((r) => reportChannelIndices[r.modelIndex])
      .filter((idx): idx is number => idx !== undefined);
    if (topIndices.length > 0) setSelectedChannels(topIndices);
    setLiveLens(true);
  };

  const copyText = async (kind: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(kind);
      setTimeout(() => setCopied((cur) => (cur === kind ? null : cur)), 2000);
    } catch {
      setError("Clipboard access was denied by the browser.");
    }
  };

  if (!recording || !info) return null;

  return (
    <section className={styles.panel} aria-labelledby={`${idPrefix}-title`} data-appear>
      <div className={styles.header}>
        <h3 id={`${idPrefix}-title`} className={styles.heading}>
          State separation
        </h3>
        <span className={styles.badge}>Inverse DDA</span>
      </div>
      <p className={styles.lead}>
        Mark two physiological states to search ST DDA terms and delays by out-of-sample cross-validation.
      </p>

      <fieldset className={styles.modeBar} aria-label="State source">
        <button
          type="button"
          className={styles.modeButton}
          aria-pressed={mode === "annotations"}
          onClick={() => setMode("annotations")}
        >
          Annotations ({labelCounts.length})
        </button>
        <button
          type="button"
          className={styles.modeButton}
          aria-pressed={mode === "spans"}
          onClick={() => setMode("spans")}
        >
          Painted spans ({spans.length})
        </button>
      </fieldset>

      {mode === "annotations" ? (
        labelCounts.length < 2 ? (
          <p className={styles.note}>
            Need at least two distinct annotation labels in this recording. Switch to{" "}
            <strong>Painted spans</strong> or mark events with <code>A</code>.
          </p>
        ) : (
          <div className={styles.grid}>
            <div className={styles.field}>
              <label htmlFor={`${idPrefix}-a`}>State A</label>
              <select
                id={`${idPrefix}-a`}
                className={styles.select}
                value={labelA}
                onChange={(e) => setLabelA(e.target.value)}
              >
                {labelCounts.map(([lbl, count]) => (
                  <option key={lbl} value={lbl}>
                    {lbl} ({count})
                  </option>
                ))}
              </select>
            </div>
            <div className={styles.field}>
              <label htmlFor={`${idPrefix}-b`}>State B</label>
              <select
                id={`${idPrefix}-b`}
                className={styles.select}
                value={labelB}
                onChange={(e) => setLabelB(e.target.value)}
              >
                {labelCounts.map(([lbl, count]) => (
                  <option key={lbl} value={lbl}>
                    {lbl} ({count})
                  </option>
                ))}
              </select>
            </div>
            <div className={styles.field}>
              <label htmlFor={`${idPrefix}-ep`}>Point-event epoch (s)</label>
              <input
                id={`${idPrefix}-ep`}
                type="number"
                min={0.5}
                max={30}
                step={0.5}
                className={styles.input}
                value={epochS}
                onChange={(e) => setEpochS(e.target.value)}
              />
            </div>
            <div className={styles.field}>
              <label htmlFor={`${idPrefix}-dmax`}>Max delay (samples)</label>
              <input
                id={`${idPrefix}-dmax`}
                type="number"
                min={4}
                max={20}
                step={1}
                className={styles.input}
                value={maxDelay}
                onChange={(e) => setMaxDelay(e.target.value)}
              />
            </div>
          </div>
        )
      ) : (
        <>
          <div className={styles.grid}>
            <div className={styles.field}>
              <label htmlFor={`${idPrefix}-na`}>State A name</label>
              <input
                id={`${idPrefix}-na`}
                type="text"
                className={styles.input}
                value={nameA}
                onChange={(e) => setNameA(e.target.value)}
              />
            </div>
            <div className={styles.field}>
              <label htmlFor={`${idPrefix}-nb`}>State B name</label>
              <input
                id={`${idPrefix}-nb`}
                type="text"
                className={styles.input}
                value={nameB}
                onChange={(e) => setNameB(e.target.value)}
              />
            </div>
          </div>
          <div className={styles.spanTools}>
            <button type="button" className={controls.button} onClick={() => addSpan(nameA)}>
              <Plus aria-hidden />
              Add {selection ? "selection" : "view"} as {nameA || "A"}
            </button>
            <button type="button" className={controls.button} onClick={() => addSpan(nameB)}>
              <Plus aria-hidden />
              Add {selection ? "selection" : "view"} as {nameB || "B"}
            </button>
          </div>
          {spans.length > 0 && (
            <ul className={styles.spanList} aria-label="Marked state spans">
              {spans.map((span) => (
                <li key={span.id} className={styles.spanItem}>
                  <button
                    type="button"
                    className={styles.spanJump}
                    onClick={() => setView({ t0: span.start_s, t1: Math.max(span.end_s, span.start_s + 1) })}
                  >
                    <span className={styles.spanTag}>{span.label}</span>
                    <span className={styles.spanTime}>
                      {decimal(span.start_s)}–{decimal(span.end_s)} s
                    </span>
                  </button>
                  <button
                    type="button"
                    className={styles.removeBtn}
                    aria-label={`Remove ${span.label} span`}
                    onClick={() => setSpans((prev) => prev.filter((s) => s.id !== span.id))}
                  >
                    <X aria-hidden size={12} />
                  </button>
                </li>
              ))}
            </ul>
          )}
          <div className={styles.field}>
            <label htmlFor={`${idPrefix}-dmax2`}>Max delay (samples)</label>
            <input
              id={`${idPrefix}-dmax2`}
              type="number"
              min={4}
              max={20}
              step={1}
              className={styles.input}
              value={maxDelay}
              onChange={(e) => setMaxDelay(e.target.value)}
            />
          </div>
        </>
      )}

      <label className={styles.checkbox}>
        <input type="checkbox" checked={nested} onChange={(e) => setNested(e.target.checked)} />
        Nested cross-validation (unbiased outer score)
      </label>

      <p className={styles.note}>
        {targetChannels.length} channels ({recording.selectedChannels.length > 0 ? "chosen" : "visible"}) ·{" "}
        {built.segments.length} segments across {built.groups} temporal folds
        {built.subdivided ? " (long spans auto-split)" : ""}.
      </p>

      <div className={styles.actions}>
        <button
          type="button"
          className={controls.primary}
          disabled={!canRun}
          onClick={() => void runDiscovery()}
        >
          <Sparkles aria-hidden />
          {running ? "Searching structures…" : "Separate states"}
        </button>
        {running && (
          <button
            type="button"
            className={controls.quiet}
            onClick={() => {
              abortRef.current?.abort();
              setRunning(false);
            }}
          >
            Cancel
          </button>
        )}
      </div>

      {error && (
        <p role="alert" className={styles.error}>
          {error}
        </p>
      )}

      {report && (
        <div className={styles.report} data-appear>
          <p className={styles.provenance}>
            <strong>Exploratory (single-recording temporal CV):</strong> {report.folds}-fold grouped across{" "}
            {report.groups} temporal blocks. Validate on held-out recordings before publication claims.
          </p>

          <div className={styles.metrics}>
            <div className={styles.metric}>
              <span className={styles.metricLabel}>
                {report.nested_score !== null ? "Nested balanced acc." : "CV balanced acc."}
              </span>
              <span className={styles.metricValue}>
                {((report.nested_score ?? report.search_score) * 100).toFixed(1)}%
              </span>
            </div>
            <div className={styles.metric}>
              <span className={styles.metricLabel}>Search score</span>
              <span className={styles.metricValue}>{(report.search_score * 100).toFixed(1)}%</span>
            </div>
          </div>

          <div>
            <h4 className={styles.subheading}>Best ST structure</h4>
            <dl className={styles.structure}>
              <dt>Terms</dt>
              <dd>[{report.best.terms.join(", ")}]</dd>
              <dt>Delays</dt>
              <dd>
                [{report.best.delays.join(", ")}] samples
                {rate > 0
                  ? ` (${report.best.delays.map((d) => `${((d * 1000) / rate).toFixed(1)} ms`).join(", ")})`
                  : ""}
              </dd>
              <dt>Window / step</dt>
              <dd>
                {report.model.wl} / {report.model.ws} samples
              </dd>
            </dl>
          </div>

          {report.confusion.length > 0 && (
            <div>
              <h4 className={styles.subheading}>Out-of-fold confusion</h4>
              <table className={styles.table}>
                <thead>
                  <tr>
                    <th>True \ Pred</th>
                    {report.classes.map((cls) => (
                      <th key={cls}>{cls}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {report.classes.map((cls, r) => (
                    <tr key={cls}>
                      <th>{cls}</th>
                      {report.classes.map((predCls, c) => (
                        <td key={`${cls}-${predCls}`}>{report.confusion[r]?.[c] ?? 0}</td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          {ranked.length > 0 && (
            <div>
              <h4 className={styles.subheading}>Top separating channels</h4>
              <div className={styles.channelList}>
                {ranked.slice(0, 6).map((item) => {
                  const recIdx = reportChannelIndices[item.modelIndex];
                  const label = (recIdx !== undefined && channelNames[recIdx]) || item.channel;
                  return (
                    <button
                      key={item.channel}
                      type="button"
                      className={styles.channelRow}
                      title={`${item.topFeature} — click to include in DDA channels`}
                      onClick={() => recIdx !== undefined && selectChannels([recIdx], true)}
                    >
                      <span className={styles.channelName}>{label}</span>
                      <span className={styles.barTrack} aria-hidden>
                        <span
                          className={styles.barFill}
                          style={{ width: `${Math.max(4, Math.round(item.importance * 100))}%` }}
                        />
                      </span>
                      <span className={styles.pct}>{Math.round(item.importance * 100)}%</span>
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <div className={styles.actions}>
            <button type="button" className={controls.primary} onClick={applyDiscoveredModel}>
              Apply &amp; open Live DDA
            </button>
          </div>

          {recipe && (
            <div className={styles.recipeActions}>
              <button
                type="button"
                className={controls.quiet}
                onClick={() => void copyText("json", recipe.json)}
              >
                <Copy aria-hidden size={12} />
                {copied === "json" ? "Copied JSON" : "Copy recipe JSON"}
              </button>
              <button
                type="button"
                className={controls.quiet}
                onClick={() => void copyText("cli", recipe.cli)}
              >
                <Copy aria-hidden size={12} />
                {copied === "cli" ? "Copied CLI" : "Copy CLI"}
              </button>
              <button
                type="button"
                className={controls.quiet}
                onClick={() => void copyText("python", recipe.python)}
              >
                <Copy aria-hidden size={12} />
                {copied === "python" ? "Copied Python" : "Copy Python"}
              </button>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
