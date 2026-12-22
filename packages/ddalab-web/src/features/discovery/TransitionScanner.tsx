// Strictly causal ST regime-shift / seizure-onset scanner with contact and shaft latency ranking.
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { engine } from "../../app/recordings";
import type { DetectedTransition, DetectReport } from "../../core/types";
import { decimal, messageOf } from "../../core/words";
import { rowChannels, setView, useStore } from "../../store/store";
import controls from "../../styles/controls.module.css";
import { addAnnotations } from "../annotations/model";
import styles from "./DiscoveryPanel.module.css";

export default function TransitionScanner({ recordingId }: { recordingId: string }) {
  const recording = useStore((s) => s.recordings[recordingId]);
  const view = useStore((s) => s.view);
  const ddaForm = useStore((s) => s.ddaForm);

  const [baselineS, setBaselineS] = useState("30");
  const [zThreshold, setZThreshold] = useState("4");
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [report, setReport] = useState<DetectReport | null>(null);
  const [annotated, setAnnotated] = useState(false);
  const abortRef = useRef<AbortController | null>(null);
  const idPrefix = useId();

  useEffect(() => () => abortRef.current?.abort(), []);

  const targetChannels = useMemo(() => {
    if (!recording) return [];
    if (recording.selectedChannels.length > 0) return recording.selectedChannels;
    return rowChannels(view, recording).slice(0, 32);
  }, [recording, view]);

  if (!recording) return null;
  const { info, fingerprint } = recording;

  const runScan = () => {
    abortRef.current?.abort();
    const ac = new AbortController();
    abortRef.current = ac;
    setRunning(true);
    setError(null);
    setAnnotated(false);
    const wl = Math.max(16, Number(ddaForm.windowLength) || 200);
    const ws = Math.max(1, Math.min(wl, Number(ddaForm.windowStep) || 100));
    const delays = ddaForm.delays
      .split(/[\s,]+/)
      .map(Number)
      .filter((n) => Number.isInteger(n) && n > 0);
    const highpass = Number(ddaForm.highpass);
    const lowpass = Number(ddaForm.lowpass);
    const notch = ddaForm.notch === "50" ? 50 : ddaForm.notch === "60" ? 60 : undefined;
    engine
      .detectTransitions(
        recordingId,
        {
          channels: targetChannels.length > 0 ? targetChannels : undefined,
          window_length: wl,
          window_step: ws,
          delays: delays.length > 0 ? delays : undefined,
          preprocessing_options: {
            ...(highpass > 0 ? { highpass } : {}),
            ...(lowpass > 0 ? { lowpass } : {}),
            ...(notch ? { notch } : {}),
          },
          baseline_s: Math.max(2, Number(baselineS) || 30),
          z_threshold: Math.max(1.5, Number(zThreshold) || 4),
        },
        ac.signal,
      )
      .then((res) => {
        setReport(res);
      })
      .catch((err) => {
        if ((err as Error)?.name !== "AbortError") setError(messageOf(err));
      })
      .finally(() => setRunning(false));
  };

  const jumpTo = (t: DetectedTransition) => {
    const span = Math.max(10, view.t1 - view.t0);
    const t0 = Math.max(0, Math.min(info.duration_s - span, t.onset_s - span * 0.25));
    setView({ t0, t1: Math.min(info.duration_s, t0 + span) });
  };

  const saveAnnotations = async () => {
    if (!report || report.transitions.length === 0) return;
    const incoming = report.transitions.map((t, idx) => {
      const lead = t.shaft_ranks[0]?.lead_channel ?? t.channel_ranks[0]?.label ?? "";
      return {
        id: crypto.randomUUID(),
        onset_s: t.onset_s,
        duration_s: t.duration_s,
        label: lead ? `Transition #${idx + 1} (${lead})` : `Transition #${idx + 1}`,
      };
    });
    await addAnnotations(fingerprint, incoming);
    setAnnotated(true);
  };

  return (
    <section className={styles.panel} aria-label="Causal transition scan">
      <div className={styles.header}>
        <h3 className={styles.heading}>Causal transition scan</h3>
        <span className={styles.badge}>{targetChannels.length} ch</span>
      </div>
      <p className={styles.lead}>
        Rolling past-only ST baseline. Flags regime shifts and ranks lead shafts by onset latency.
      </p>
      <div className={styles.grid}>
        <label className={styles.field} htmlFor={`${idPrefix}-base`}>
          <span>Baseline (s)</span>
          <input
            id={`${idPrefix}-base`}
            type="number"
            min={2}
            step={5}
            value={baselineS}
            onChange={(e) => setBaselineS(e.target.value)}
            className={styles.input}
          />
        </label>
        <label className={styles.field} htmlFor={`${idPrefix}-z`}>
          <span>Z threshold</span>
          <input
            id={`${idPrefix}-z`}
            type="number"
            min={1.5}
            step={0.5}
            value={zThreshold}
            onChange={(e) => setZThreshold(e.target.value)}
            className={styles.input}
          />
        </label>
      </div>
      <div className={styles.spanTools}>
        <button
          type="button"
          className={controls.primary}
          disabled={running || info.sample_count === 0}
          onClick={runScan}
        >
          {running ? "Scanning..." : "Scan transitions"}
        </button>
        {report && report.transitions.length > 0 && (
          <button type="button" className={controls.button} onClick={saveAnnotations} disabled={annotated}>
            {annotated ? "Added to annotations" : "Add to annotations"}
          </button>
        )}
      </div>
      {error && (
        <p role="alert" className={styles.lead}>
          {error}
        </p>
      )}
      {report && (
        <div className={styles.spanList}>
          <p className={styles.lead}>
            {report.transitions.length === 0
              ? `No transitions above z = ${zThreshold} across ${report.total_windows} windows.`
              : `${report.transitions.length} transition${report.transitions.length === 1 ? "" : "s"} across ${report.total_windows} windows:`}
          </p>
          {report.transitions.map((t, idx) => (
            <div key={`${t.onset_s}-${t.end_s}`} className={styles.spanItem}>
              <button type="button" className={styles.spanJump} onClick={() => jumpTo(t)}>
                <span className={styles.spanTag}>
                  #{idx + 1}{" "}
                  {t.shaft_ranks[0] ? `${t.shaft_ranks[0].shaft} (${t.shaft_ranks[0].lead_channel})` : ""}
                </span>
                <span className={styles.spanTime}>
                  {decimal(t.onset_s)} s ({decimal(t.duration_s)} s, z={decimal(t.peak_score)})
                </span>
              </button>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}
