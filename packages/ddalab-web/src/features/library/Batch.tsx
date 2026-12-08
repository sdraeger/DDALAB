// The batch in the Folder section: "Run on all N" and its panel (the settings it takes, the channel rule, the
// interval, Start), then the batch's progress in place of the panel. The tree rows' marks are FolderTree's.
import { Popover } from "@base-ui/react/popover";
import Check from "lucide-react/dist/esm/icons/check.mjs";
import ListChecks from "lucide-react/dist/esm/icons/list-checks.mjs";
import Play from "lucide-react/dist/esm/icons/play.mjs";
import { use, useId, useLayoutEffect, useRef, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import { variants } from "../../app/analyses";
import { cancelBatch, startBatch } from "../../app/batch";
import type { BatchInput, BatchRecord } from "../../core/batch";
import { batchOutcome } from "../../core/batch";
import { readSettings, STANDARD } from "../../core/ddaForm";
import { activeRecording, type State, togglePanel, useStore } from "../../store/store";
import controls from "../../styles/controls.module.css";
import styles from "./Batch.module.css";
import { recordingOf, useRunPercent } from "./BatchStatus";

/** The labels of the active recording's chosen channels. */
const selectedLabels = (s: State) => {
  const recording = activeRecording(s);
  return (
    recording?.selectedChannels.map((i) => recording.info.channels[recording.analysis_channels[i]].label) ??
    []
  );
};

export function BatchAction(props: {
  recordings: BatchInput[];
  root: string;
  handle?: FileSystemDirectoryHandle;
  remote?: BatchRecord["remote"];
}) {
  const running = useStore((s) => s.batch?.status === "running");
  const [open, setOpen] = useState(false);
  // Where focus goes once the panel closes: the DDA settings or the batch's progress, else back to the trigger.
  const next = useRef<string | null>(null);
  const n = props.recordings.length;
  return (
    <Popover.Root
      open={open}
      onOpenChange={(value) => {
        if (value) next.current = null;
        setOpen(value);
      }}
    >
      <Popover.Trigger className={`${controls.quiet} ${styles.action}`} disabled={running || n === 0}>
        <ListChecks aria-hidden />
        Run on all {n}
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner sideOffset={6} align="start">
          <Popover.Popup
            className={controls.panel}
            finalFocus={() => (next.current && document.querySelector<HTMLElement>(next.current)) || true}
          >
            <BatchPanel
              {...props}
              onClose={(focus) => {
                next.current = focus;
                setOpen(false);
              }}
            />
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}

function BatchPanel(props: {
  recordings: BatchInput[];
  root: string;
  handle?: FileSystemDirectoryHandle;
  remote?: BatchRecord["remote"];
  onClose(focus: string): void;
}) {
  const { recordings } = props;
  const id = useId();
  const form = useStore((s) => s.ddaForm);
  const metadata = use(variants);
  const labels = useStore(useShallow(selectedLabels));
  const open = useStore((s) => s.activeRecordingId !== null);
  const busy = useStore((s) => s.run?.status === "running");
  const [rule, setRule] = useState<"signal" | "labels">("signal");
  const [excludeNoisy, setExcludeNoisy] = useState(false);
  const [whole, setWhole] = useState(true);
  const [range, setRange] = useState({ start: "0", end: "10" });

  const chosen = metadata.filter((v) => form.variants.includes(v.abbreviation));
  const formError = Object.values(readSettings(form, chosen).errors)[0];
  const [startS, endS] = [Number(range.start), Number(range.end)];
  const typed = range.start.trim() !== "" && range.end.trim() !== "";
  const rangeError =
    !whole && !(typed && startS >= 0 && endS > startS)
      ? "Type the start and the end in seconds, the end after the start"
      : undefined;
  const labelsError =
    rule === "labels" && labels.length === 0 ? "Choose channels of an open recording first" : undefined;
  const reason =
    (formError && `The DDA settings: ${formError}`) ??
    labelsError ??
    rangeError ??
    (busy ? "Another recording's run is in progress." : undefined);
  const model = form.expert
    ? `Delays ${form.delays}, terms ${form.modelTerms}, dimension ${form.dm}, order ${form.order}`
    : `Standard, delays ${STANDARD.delays.join(" ")}`;

  function start() {
    if (reason) return;
    void startBatch(
      {
        root: props.root,
        handle: props.handle,
        remote: props.remote,
        channels: rule === "signal" ? { kind: "signal" } : { kind: "labels", labels },
        interval: whole ? { kind: "whole" } : { kind: "range", startS, endS },
        ...(excludeNoisy && { excludeNoisy: true }),
      },
      recordings,
    );
    props.onClose("[data-batch-cancel]");
  }
  function changeSettings() {
    if (!useStore.getState().panels.inspector) togglePanel("inspector");
    props.onClose("[data-dda-settings]");
  }

  return (
    <div className={styles.panel}>
      <Popover.Title className={styles.title}>
        Run on all {recordings.length} {recordings.length === 1 ? "recording" : "recordings"}
      </Popover.Title>
      <Popover.Description className={styles.note}>
        One recording at a time. Each result goes to the history.
      </Popover.Description>
      <section aria-labelledby={`${id}-settings`} className={styles.group}>
        <h3 id={`${id}-settings`} className={styles.legend}>
          DDA settings
        </h3>
        <dl className={styles.fields}>
          <dt>Variants</dt>
          <dd>{form.variants.join(" ") || "None"}</dd>
          <dt>Window</dt>
          <dd>
            {form.windowLength} samples, step {form.windowStep}
          </dd>
          <dt>Model</dt>
          <dd>{model}</dd>
        </dl>
        {open ? (
          <button type="button" className={`${controls.quiet} ${styles.link}`} onClick={changeSettings}>
            Change them in the inspector
          </button>
        ) : (
          <p className={styles.note}>Open a recording to change them in the inspector.</p>
        )}
      </section>
      <fieldset className={styles.group}>
        <legend className={styles.legend}>Channels</legend>
        <label className={styles.choice}>
          <input
            type="radio"
            name={`${id}-channels`}
            checked={rule === "signal"}
            onChange={() => setRule("signal")}
          />
          <span>
            Signal channels
            <span className={styles.note}>The good ones where channels.tsv rates them, else all</span>
          </span>
        </label>
        <label className={styles.choice}>
          <input
            type="radio"
            name={`${id}-channels`}
            checked={rule === "labels"}
            onChange={() => setRule("labels")}
          />
          <span>
            Channels named like the current selection
            <span className={styles.note}>
              {labels.length > 0 ? labels.join(", ") : "No channels are selected"}
            </span>
          </span>
        </label>
        <label className={styles.choice}>
          <input
            type="checkbox"
            checked={excludeNoisy}
            onChange={(event) => setExcludeNoisy(event.target.checked)}
          />
          <span>
            Exclude noisy channels
            <span className={styles.note}>Drop channels exceeding 10% power-line noise before DDA</span>
          </span>
        </label>
      </fieldset>
      <fieldset className={styles.group}>
        <legend className={styles.legend}>Interval</legend>
        <label className={styles.choice}>
          <input type="radio" name={`${id}-interval`} checked={whole} onChange={() => setWhole(true)} />
          <span>Whole recording</span>
        </label>
        <div className={styles.choice}>
          <input
            id={`${id}-range`}
            type="radio"
            name={`${id}-interval`}
            aria-label="From start to end in seconds, clipped to each recording"
            checked={!whole}
            onChange={() => setWhole(false)}
          />
          <span className={styles.range}>
            <label htmlFor={`${id}-range`}>From</label>
            {(["start", "end"] as const).map((field) => (
              <span key={field} className={styles.range}>
                {field === "end" && <span aria-hidden>to</span>}
                <span className={styles.unitInput}>
                  <input
                    aria-label={field === "start" ? "Start in seconds" : "End in seconds"}
                    inputMode="decimal"
                    value={range[field]}
                    aria-invalid={rangeError ? true : undefined}
                    // Out of the tab order until the range is chosen, which Tab to Start leaves alone; a click on
                    // the field chooses it.
                    aria-disabled={whole || undefined}
                    readOnly={whole}
                    tabIndex={whole ? -1 : undefined}
                    onPointerDown={() => setWhole(false)}
                    onChange={(event) => setRange({ ...range, [field]: event.target.value })}
                  />
                  <span aria-hidden>s</span>
                </span>
              </span>
            ))}
          </span>
        </div>
        <p className={styles.note}>An interval past a recording's end stops at it, with a warning.</p>
      </fieldset>
      {reason && (
        <p id={`${id}-reason`} className={styles.reason} data-appear>
          {reason}
        </p>
      )}
      {/* Focusable while it cannot start, which lets its reason be heard. */}
      <button
        type="button"
        className={`${controls.primary} ${styles.start}`}
        aria-disabled={reason ? true : undefined}
        aria-describedby={reason ? `${id}-reason` : undefined}
        onClick={start}
      >
        <Play aria-hidden />
        Start
      </button>
    </div>
  );
}

/**
 * The batch of this page on folder `root` (a local folder's name or a dataset's id): how far it is while it runs, then
 * how it ended. As the batch ends, the line that replaces the progress takes focus that the removed Cancel left on the
 * page, and none from elsewhere.
 */
export function BatchProgressView({ root }: { root: string }) {
  const batch = useStore((s) => s.batch);
  const record = useStore((s) => s.batches.find((b) => b.id === s.batch?.id));
  const bar = useRef<HTMLProgressElement>(null);
  const percent = useRef<HTMLSpanElement>(null);
  const ended = useRef<HTMLParagraphElement>(null);
  const running = useRef(false);
  useRunPercent(percent, bar);
  const recording = recordingOf(batch);
  useLayoutEffect(() => {
    const dropped = document.activeElement === document.body || document.activeElement === null;
    if (running.current && !recording && dropped) ended.current?.focus({ preventScroll: true });
    running.current = recording !== undefined;
  }, [recording]);
  if (!batch || batch.root !== root) return null;
  const marks = Object.values(batch.marks);
  const done = marks.filter((m) => m === "done").length;
  const failed = marks.filter((m) => m === "failed").length;
  if (!recording) {
    const outcome = !record
      ? "Batch ended."
      : record.status === "complete"
        ? `Batch finished: ${batchOutcome(record)}.`
        : `Batch stopped: ${batchOutcome(record).toLowerCase()}.`;
    return (
      <p key="ended" className={styles.ended} tabIndex={-1} data-appear ref={ended}>
        <Check aria-hidden />
        <span>{outcome} The results are in the history.</span>
      </p>
    );
  }
  return (
    <section key="running" aria-label="Batch progress" className={styles.progress} data-appear>
      <div className={styles.line}>
        <b>{recording}</b>
        <button type="button" className={controls.button} data-batch-cancel onClick={cancelBatch}>
          Cancel
        </button>
      </div>
      <p className={styles.file} title={batch.name}>
        {batch.name}
      </p>
      <div className={styles.line}>
        <progress ref={bar} aria-label="Current recording" max={100} value={0} />
        <span ref={percent} className={styles.percent} />
      </div>
      <p className={styles.note}>
        {done} finished, {failed} failed
      </p>
    </section>
  );
}
