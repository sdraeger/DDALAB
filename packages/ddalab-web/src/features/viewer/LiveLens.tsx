// Live Viewport DDA Lens: computes a fast, in-memory DDA preview aligned to the visible waveform span [t0, t1]
// and visible channels, updating live as you scrub wl, ws, delays, or pan/zoom — with zero OPFS or History clutter.
import Play from "lucide-react/dist/esm/icons/play.mjs";
import X from "lucide-react/dist/esm/icons/x.mjs";
import { useEffect, useMemo, useRef, useState } from "react";
import { startRun, variants as variantsPromise } from "../../app/analyses";
import { engine } from "../../app/recordings";
import { STANDARD, validateRequest } from "../../core/ddaForm";
import type { DDARequest, DelayLandscapeResult, PreviewResult } from "../../core/types";
import { messageOf } from "../../core/words";
import { LUTS, mapOf } from "../../render/colormaps";
import { observeDevicePixels } from "../../render/devicePixels";
import { rowChannels, selectChannels, setDdaForm, setLiveLens, useStore } from "../../store/store";
import controls from "../../styles/controls.module.css";
import { channelLabels } from "../inspector/groups";
import styles from "./LiveLens.module.css";

const MAX_LENS_CHANNELS = 32;
const MAX_LENS_PAIRS = 64;
const DEBOUNCE_MS = 40;
const DELAY_PRESETS: readonly { label: string; delays: number[] }[] = [
  { label: "7, 10", delays: [7, 10] },
  { label: "3, 7", delays: [3, 7] },
  { label: "1, 2", delays: [1, 2] },
  { label: "5, 15", delays: [5, 15] },
];
const VARIANTS = ["ST", "CT", "CD", "DE", "SY"] as const;

/** Robust 2nd–98th percentile range over finite values in `data`. */
function robustRange(data: Float32Array): [number, number] {
  const finite: number[] = [];
  for (let i = 0; i < data.length; i++) {
    const v = data[i];
    if (Number.isFinite(v)) finite.push(v);
  }
  if (finite.length === 0) return [0, 1];
  finite.sort((a, b) => a - b);
  const lo = finite[Math.floor(0.02 * (finite.length - 1))];
  const hi = finite[Math.floor(0.98 * (finite.length - 1))];
  return hi > lo ? [lo, hi] : [lo - 1, hi + 1];
}

export function LiveLens({ recordingId }: { recordingId: string }) {
  const recording = useStore((s) => s.recordings[recordingId]);
  const t0 = useStore((s) => s.view.t0);
  const t1 = useStore((s) => s.view.t1);
  const firstChannel = useStore((s) => s.view.firstChannel);
  const rowCount = useStore((s) => s.view.rowCount);
  const chosenOnly = useStore((s) => s.view.chosenOnly);
  const colormap = useStore((s) => s.colormap);
  const gpu = useStore((s) => s.gpu);
  const busyRun = useStore((s) => s.run?.status === "running");

  const rate = recording?.info.sample_rate_hz ?? 256;
  const duration = recording?.info.duration_s ?? 0;

  // Interactive scrubbers: physical seconds so defaults work cleanly across 100 Hz – 2000 Hz recordings.
  const [variant, setVariant] = useState<(typeof VARIANTS)[number]>("ST");
  const [wlS, setWlS] = useState(() =>
    Math.min(2, Math.max(0.5, Number((256 / Math.max(64, rate)).toFixed(2)))),
  );
  const [wsS, setWsS] = useState(() =>
    Math.min(0.5, Math.max(0.1, Number((64 / Math.max(64, rate)).toFixed(2)))),
  );
  const [delayKey, setDelayKey] = useState("7, 10");
  const [customDelays, setCustomDelays] = useState<number[] | null>(null);
  const [showLandscape, setShowLandscape] = useState(false);
  const [landscape, setLandscape] = useState<DelayLandscapeResult | null>(null);
  const [landscapeLoading, setLandscapeLoading] = useState(false);
  const [landscapeHover, setLandscapeHover] = useState<string | null>(null);
  const [metric, setMetric] = useState<"q" | "fit_error">("q");
  const [preview, setPreview] = useState<PreviewResult | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [hover, setHover] = useState<string | null>(null);

  const canvasRef = useRef<HTMLCanvasElement>(null);
  const landscapeCanvasRef = useRef<HTMLCanvasElement>(null);
  const offscreenRef = useRef<HTMLCanvasElement | null>(null);
  const [rowLabels, setRowLabels] = useState<string[]>([]);

  const visibleChannels = useMemo(() => {
    if (!recording) return [];
    const order = rowChannels({ chosenOnly }, recording);
    return order.slice(firstChannel, firstChannel + Math.min(rowCount, MAX_LENS_CHANNELS));
  }, [recording, chosenOnly, firstChannel, rowCount]);

  const labels = useMemo(() => {
    if (!recording) return [];
    return channelLabels(recording.info.channels, recording.analysis_channels).labels;
  }, [recording]);

  const delays = useMemo(
    () => customDelays ?? DELAY_PRESETS.find((d) => d.label === delayKey)?.delays ?? STANDARD.delays,
    [customDelays, delayKey],
  );

  // Release the preview worker when the lens unmounts.
  useEffect(() => () => engine.stopPreview(), []);

  // Recompute live whenever the visible window, channels, or scrubbed parameters change (debounced 90 ms).
  useEffect(() => {
    if (!recording || visibleChannels.length === 0) return;
    const controller = new AbortController();
    const timer = setTimeout(() => {
      const spanS = Math.max(0.05, t1 - t0);
      const wl = Math.max(16, Math.min(Math.floor(spanS * rate * 0.5), Math.round(wlS * rate)));
      // Cap preview at ~320 windows so scrubbing stays responsive even on wide views.
      const minStep = Math.max(1, Math.ceil((spanS * rate) / 320));
      const ws = Math.max(minStep, Math.min(wl, Math.round(wsS * rate)));
      const startRow = Math.max(0, Math.floor(t0 * rate));
      const endRow = Math.min(recording.info.sample_count - 1, Math.ceil(t1 * rate));
      if (endRow - startRow < wl + Math.max(...delays) + 2) {
        setError("Zoom out or reduce window length to preview this span.");
        setPreview(null);
        return;
      }
      // Pair variants (CT/CD/SY) need at least 2 channels.
      const effectiveVariant =
        (variant === "CT" || variant === "CD" || variant === "SY") && visibleChannels.length < 2
          ? "ST"
          : variant;
      const mask = ["ST", "CT", "CD", "RESERVED", "DE", "SY"]
        .map((v) => (v === effectiveVariant ? "1" : "0"))
        .join(" ");
      const pairs: [number, number][] = [];
      if (effectiveVariant === "CT" || effectiveVariant === "CD") {
        for (let i = 0; i < visibleChannels.length && pairs.length < MAX_LENS_PAIRS; i++) {
          for (let j = i + 1; j < visibleChannels.length && pairs.length < MAX_LENS_PAIRS; j++) {
            pairs.push([visibleChannels[i], visibleChannels[j]]);
            if (effectiveVariant === "CD" && pairs.length < MAX_LENS_PAIRS) {
              pairs.push([visibleChannels[j], visibleChannels[i]]);
            }
          }
        }
      }
      const nextLabels: string[] =
        effectiveVariant === "ST"
          ? visibleChannels.map((c) => labels[c] ?? `Ch ${c + 1}`)
          : effectiveVariant === "CT"
            ? pairs.map(([a, b]) => `${labels[a] ?? a} & ${labels[b] ?? b}`)
            : effectiveVariant === "CD"
              ? pairs.map(([a, b]) => `${labels[a] ?? a} <- ${labels[b] ?? b}`)
              : effectiveVariant === "DE"
                ? [visibleChannels.map((c) => labels[c] ?? `Ch ${c + 1}`).join(" & ")]
                : (() => {
                    const out: string[] = [];
                    for (let i = 0; i < visibleChannels.length; i++) {
                      for (let j = i + 1; j < visibleChannels.length; j++) {
                        out.push(`${labels[visibleChannels[i]] ?? i} <-> ${labels[visibleChannels[j]] ?? j}`);
                      }
                    }
                    return out;
                  })();
      const request: DDARequest = {
        file_path: recording.info.input_files[0] ?? "recording",
        channels: visibleChannels,
        time_range: { start: startRow, end: endRow },
        preprocessing_options: { highpass: null, lowpass: null },
        algorithm_selection: { enabled_variants: [effectiveVariant], select_mask: mask },
        window_parameters: {
          window_length: wl,
          window_step: ws,
          ...(effectiveVariant === "CT" ? { ct_window_length: 2, ct_window_step: 1 } : {}),
        },
        delay_parameters: { delays },
        ...(effectiveVariant === "CT" ? { ct_channel_pairs: pairs } : {}),
        ...(effectiveVariant === "CD" ? { cd_channel_pairs: pairs } : {}),
        model_parameters: { dm: STANDARD.dm, order: STANDARD.order, nr_tau: delays.length },
        model_terms: STANDARD.modelTerms,
        sampling_rate: rate,
      };
      setLoading(true);
      setError(null);
      engine
        .preview(recordingId, request, { gpu, signal: controller.signal })
        .then((result) => {
          if (controller.signal.aborted) return;
          setRowLabels(nextLabels);
          setPreview(result);
          setLoading(false);
        })
        .catch((err: Error) => {
          if (controller.signal.aborted || err.name === "AbortError") return;
          setError(messageOf(err));
          setLoading(false);
        });
    }, DEBOUNCE_MS);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [recordingId, recording, visibleChannels, labels, t0, t1, rate, variant, wlS, wsS, delays, gpu]);

  // Compute 2D delay landscape (tau1 vs tau2) over the visible span when toggled on.
  useEffect(() => {
    if (!showLandscape || !recording || visibleChannels.length === 0) return;
    const controller = new AbortController();
    const timer = setTimeout(() => {
      const spanS = Math.max(0.05, t1 - t0);
      const wl = Math.max(16, Math.min(Math.floor(spanS * rate * 0.5), Math.round(wlS * rate)));
      const minStep = Math.max(1, Math.ceil((spanS * rate) / 64));
      const ws = Math.max(minStep, Math.min(wl, Math.round(wsS * rate)));
      const startRow = Math.max(0, Math.floor(t0 * rate));
      const endRow = Math.min(recording.info.sample_count, Math.ceil(t1 * rate));
      if (endRow - startRow < wl + 24) return;
      setLandscapeLoading(true);
      engine
        .delayLandscape(
          recordingId,
          {
            channels: visibleChannels.slice(0, 8),
            start_sample: startRow,
            end_sample: endRow,
            window_length: wl,
            window_step: ws,
            dm: STANDARD.dm,
            order: STANDARD.order,
            model_terms: STANDARD.modelTerms,
            delay_min: 1,
            delay_max: 20,
          },
          controller.signal,
        )
        .then((res) => {
          if (controller.signal.aborted) return;
          setLandscape(res);
          setLandscapeLoading(false);
        })
        .catch(() => {
          if (!controller.signal.aborted) setLandscapeLoading(false);
        });
    }, 120);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [showLandscape, recordingId, recording, visibleChannels, t0, t1, rate, wlS, wsS]);

  // Paint the 2D delay-space landscape canvas with active + best delay markers.
  useEffect(() => {
    if (!showLandscape) return;
    const canvas = landscapeCanvasRef.current;
    if (!canvas || !landscape) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const draw = (W: number, H: number) => {
      ctx.clearRect(0, 0, W, H);
      const n = landscape.delays.length;
      if (n === 0 || W === 0 || H === 0) return;
      let lo = Number.POSITIVE_INFINITY;
      let hi = Number.NEGATIVE_INFINITY;
      for (let i = 0; i < n; i++) {
        for (let j = i + 1; j < n; j++) {
          const v = landscape.mean_fit_error[i]?.[j];
          if (v !== null && v !== undefined && Number.isFinite(v)) {
            if (v < lo) lo = v;
            if (v > hi) hi = v;
          }
        }
      }
      if (!Number.isFinite(lo)) return;
      const inv = 1 / Math.max(1e-12, hi - lo);
      const lut = LUTS.batlow;
      const cw = W / n;
      const ch = H / n;
      for (let i = 0; i < n; i++) {
        for (let j = 0; j < n; j++) {
          const v = landscape.mean_fit_error[i]?.[j];
          if (v === null || v === undefined || !Number.isFinite(v)) continue;
          const idx = Math.min(255, Math.max(0, Math.floor((1 - (v - lo) * inv) * 255))) * 4;
          ctx.fillStyle = `rgb(${lut[idx]},${lut[idx + 1]},${lut[idx + 2]})`;
          ctx.fillRect(j * cw, i * ch, Math.ceil(cw), Math.ceil(ch));
        }
      }
      const markPair = (pair: number[], stroke: string) => {
        const i = landscape.delays.indexOf(pair[0]);
        const j = landscape.delays.indexOf(pair[1]);
        if (i < 0 || j < 0) return;
        ctx.strokeStyle = stroke;
        ctx.lineWidth = Math.max(1.5, Math.min(cw, ch) * 0.25);
        ctx.strokeRect(j * cw + 0.5, i * ch + 0.5, Math.max(2, cw - 1), Math.max(2, ch - 1));
      };
      markPair(landscape.best_pair, "#ffffff");
      if (delays.length >= 2) markPair(delays, "#f59e0b");
    };
    return observeDevicePixels(canvas, (size) => {
      canvas.width = size.W;
      canvas.height = size.H;
      draw(size.W, size.H);
    });
  }, [showLandscape, landscape, delays]);

  // Paint the live preview heatmap in a single ImageData blit aligned to [t0, t1].
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const draw = (W: number, H: number) => {
      ctx.clearRect(0, 0, W, H);
      if (!preview || preview.rows === 0 || preview.windows === 0 || W === 0 || H === 0) return;
      const values = metric === "fit_error" && preview.fitError ? preview.fitError : preview.q;
      const [lo, hi] = robustRange(values);
      const invRange = 1 / Math.max(1e-12, hi - lo);
      const lut = LUTS[mapOf(preview.variant, metric, false, colormap)];
      const span = Math.max(1e-6, t1 - t0);
      const { rows, windows } = preview;

      let off = offscreenRef.current;
      if (!off) {
        off = document.createElement("canvas");
        offscreenRef.current = off;
      }
      if (off.width !== windows || off.height !== rows) {
        off.width = windows;
        off.height = rows;
      }
      const octx = off.getContext("2d");
      if (!octx) return;
      const img = octx.createImageData(windows, rows);
      const pixels = img.data;
      for (let i = 0; i < rows * windows; i++) {
        const v = values[i];
        const p = i * 4;
        if (!Number.isFinite(v)) {
          pixels[p + 3] = 0;
          continue;
        }
        const idx = Math.min(255, Math.max(0, Math.floor((v - lo) * invRange * 255))) * 4;
        pixels[p] = lut[idx];
        pixels[p + 1] = lut[idx + 1];
        pixels[p + 2] = lut[idx + 2];
        pixels[p + 3] = 255;
      }
      octx.putImageData(img, 0, 0);

      const stepT = windows > 1 ? (preview.t1 - preview.t0) / (windows - 1) : span;
      const leftT = preview.t0 - stepT / 2;
      const rightT = preview.t1 + stepT / 2;
      const dx = ((leftT - t0) / span) * W;
      const dw = Math.max(1, ((rightT - leftT) / span) * W);
      ctx.imageSmoothingEnabled = false;
      ctx.drawImage(off, 0, 0, windows, rows, dx, 0, dw, H);
    };

    const stop = observeDevicePixels(canvas, (size) => {
      canvas.width = size.W;
      canvas.height = size.H;
      draw(size.W, size.H);
    });
    return stop;
  }, [preview, metric, colormap, t0, t1]);

  if (!recording) return null;

  const commitFullRun = async () => {
    const wl = Math.max(16, Math.round(wlS * rate));
    const ws = Math.max(1, Math.min(wl, Math.round(wsS * rate)));
    const nextForm = {
      expert: customDelays !== null || delayKey !== "7, 10",
      variants: [variant],
      windowLength: String(wl),
      windowStep: String(ws),
      delays: delays.join(", "),
      modelTerms: STANDARD.modelTerms.join(" "),
      dm: String(STANDARD.dm),
      order: String(STANDARD.order),
      nrTau: String(delays.length),
    };
    setDdaForm(nextForm);
    const channelsToRun =
      recording.selectedChannels.length > 0 ? recording.selectedChannels : visibleChannels;
    if (recording.selectedChannels.length === 0 && channelsToRun.length > 0) {
      selectChannels(channelsToRun, true);
    }
    const metadata = await variantsPromise;
    const chosenMeta = metadata.filter((v) => v.abbreviation === variant);
    const { request } = validateRequest(
      { ...nextForm, variants: chosenMeta, channels: channelsToRun, startS: 0, endS: duration },
      recording.info,
    );
    if (request) void startRun(recordingId, request);
  };

  const onPointerMove = (event: React.PointerEvent<HTMLCanvasElement>) => {
    if (!preview || preview.rows === 0 || preview.windows === 0) return setHover(null);
    const rect = event.currentTarget.getBoundingClientRect();
    const fracX = Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width));
    const fracY = Math.max(0, Math.min(1, (event.clientY - rect.top) / rect.height));
    const r = Math.min(preview.rows - 1, Math.floor(fracY * preview.rows));
    const w = Math.min(preview.windows - 1, Math.floor(fracX * preview.windows));
    const values = metric === "fit_error" && preview.fitError ? preview.fitError : preview.q;
    const v = values[r * preview.windows + w];
    const timeS = t0 + fracX * (t1 - t0);
    const chLabel =
      rowLabels[r] ?? (visibleChannels[r] !== undefined ? labels[visibleChannels[r]] : `Row ${r + 1}`);
    setHover(`${chLabel} · ${timeS.toFixed(2)} s · ${Number.isFinite(v) ? v.toPrecision(3) : "—"}`);
  };

  const applyDelays = (pair: [number, number]) => {
    setCustomDelays(pair);
    const label = `${pair[0]}, ${pair[1]}`;
    setDelayKey(label);
    setDdaForm({ expert: true, delays: label });
  };

  const cellOfLandscape = (event: React.MouseEvent<HTMLCanvasElement>) => {
    if (!landscape || landscape.delays.length === 0) return null;
    const rect = event.currentTarget.getBoundingClientRect();
    const n = landscape.delays.length;
    const j = Math.min(n - 1, Math.max(0, Math.floor(((event.clientX - rect.left) / rect.width) * n)));
    const i = Math.min(n - 1, Math.max(0, Math.floor(((event.clientY - rect.top) / rect.height) * n)));
    if (i >= j) return null;
    return {
      t1: landscape.delays[i],
      t2: landscape.delays[j],
      err: landscape.mean_fit_error[i]?.[j] ?? null,
    };
  };

  return (
    <section className={styles.lens} aria-label="Live DDA lens" data-appear>
      <div className={styles.bar}>
        <span className={styles.badge}>
          <span className={styles.dot} data-busy={loading || undefined} aria-hidden />
          Live DDA
        </span>
        <label className={styles.group}>
          <span className={styles.label}>Variant</span>
          <select
            className={styles.select}
            value={variant}
            onChange={(e) => setVariant(e.target.value as (typeof VARIANTS)[number])}
          >
            {VARIANTS.map((v) => (
              <option key={v} value={v}>
                {v}
              </option>
            ))}
          </select>
        </label>
        <label className={styles.group}>
          <span className={styles.label}>Window</span>
          <input
            type="range"
            className={styles.slider}
            min={0.25}
            max={4}
            step={0.05}
            value={wlS}
            onChange={(e) => setWlS(Number(e.target.value))}
          />
          <span className={styles.val}>{wlS.toFixed(2)}s</span>
        </label>
        <label className={styles.group}>
          <span className={styles.label}>Step</span>
          <input
            type="range"
            className={styles.slider}
            min={0.05}
            max={2}
            step={0.05}
            value={wsS}
            onChange={(e) => setWsS(Number(e.target.value))}
          />
          <span className={styles.val}>{wsS.toFixed(2)}s</span>
        </label>
        <label className={styles.group}>
          <span className={styles.label}>Delays</span>
          <select
            className={styles.select}
            value={delayKey}
            onChange={(e) => {
              setCustomDelays(null);
              setDelayKey(e.target.value);
            }}
          >
            {customDelays && !DELAY_PRESETS.some((d) => d.label === delayKey) && (
              <option value={delayKey}>[{delayKey}]</option>
            )}
            {DELAY_PRESETS.map((d) => (
              <option key={d.label} value={d.label}>
                [{d.label}]
              </option>
            ))}
          </select>
        </label>
        <button
          type="button"
          className={controls.quiet}
          aria-pressed={showLandscape}
          title="Sweep 2D (tau1, tau2) delay-space fit error on the visible span; click any cell to apply"
          onClick={() => setShowLandscape((v) => !v)}
        >
          Delay map
        </button>
        {preview?.fitError && (
          <label className={styles.group}>
            <select
              aria-label="Preview array"
              className={styles.select}
              value={metric}
              onChange={(e) => setMetric(e.target.value as "q" | "fit_error")}
            >
              <option value="q">Q</option>
              <option value="fit_error">Fit error (ρ)</option>
            </select>
          </label>
        )}
        <span className={styles.meta}>
          {loading
            ? "Updating…"
            : preview
              ? `${preview.elapsedMs < 10 ? preview.elapsedMs.toFixed(1) : Math.round(preview.elapsedMs)} ms · ${preview.rows}×${preview.windows}`
              : ""}
        </span>
        <div className={styles.actions}>
          <button
            type="button"
            className={controls.primary}
            disabled={busyRun}
            onClick={() => void commitFullRun()}
          >
            <Play aria-hidden />
            Save full run
          </button>
          <button
            type="button"
            className={controls.iconButton}
            aria-label="Close live DDA lens"
            onClick={() => {
              setLiveLens(false);
              engine.stopPreview();
            }}
          >
            <X aria-hidden />
          </button>
        </div>
      </div>
      {error ? (
        <p className={styles.error} role="status">
          {error}
        </p>
      ) : (
        <div className={styles.body} data-landscape={showLandscape || undefined}>
          <div className={styles.gutter} aria-hidden>
            {(rowLabels.length > 0
              ? rowLabels.slice(0, preview?.rows ?? rowLabels.length)
              : visibleChannels.slice(0, preview?.rows ?? visibleChannels.length).map((ch) => labels[ch])
            ).map((text) => (
              <span key={text} className={styles.gutterItem}>
                {text}
              </span>
            ))}
          </div>
          <div className={styles.plot}>
            <canvas
              ref={canvasRef}
              className={styles.canvas}
              onPointerMove={onPointerMove}
              onPointerLeave={() => setHover(null)}
            />
            {hover && <span className={styles.hover}>{hover}</span>}
          </div>
          {showLandscape && (
            <div className={styles.landscapePane}>
              <div className={styles.landscapeHead}>
                <span>τ₁ × τ₂</span>
                <span>
                  {landscapeLoading
                    ? "…"
                    : landscape
                      ? `best [${landscape.best_pair[0]},${landscape.best_pair[1]}]`
                      : ""}
                </span>
              </div>
              <canvas
                ref={landscapeCanvasRef}
                className={styles.landscapeCanvas}
                aria-label="2D delay-space fit error map"
                title="Click any upper-triangle cell to apply (tau1, tau2)"
                onPointerMove={(e) => {
                  const cell = cellOfLandscape(e);
                  setLandscapeHover(
                    cell && cell.err !== null ? `[${cell.t1},${cell.t2}] ρ=${cell.err.toPrecision(3)}` : null,
                  );
                }}
                onPointerLeave={() => setLandscapeHover(null)}
                onClick={(e) => {
                  const cell = cellOfLandscape(e);
                  if (cell) applyDelays([cell.t1, cell.t2]);
                }}
              />
              {landscapeHover && <span className={styles.landscapeHover}>{landscapeHover}</span>}
            </div>
          )}
        </div>
      )}
    </section>
  );
}
