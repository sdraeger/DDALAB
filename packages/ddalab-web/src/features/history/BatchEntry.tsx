// A batch in the history: when it ran, its settings and how it stands, opened to show its results (ordinary rows),
// the recordings that failed with their reasons, the combined export and, for a batch cut short, Resume. Resume reads
// the folder again through its handle where the browser kept one, else asks for the folder once more on the same
// button; a batch on an OpenNeuro snapshot walks its folder there again. Once the batch resumes, its row takes the
// focus the button had.

import BarChart3 from "lucide-react/dist/esm/icons/bar-chart-3.mjs";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right.mjs";
import Download from "lucide-react/dist/esm/icons/download.mjs";
import { type ChangeEvent, lazy, type ReactNode, Suspense, useId, useRef, useState } from "react";
import { exportBatch, reattach, resumeBatch } from "../../app/batch";
import { useDownload } from "../../app/download";
import { MiddleText } from "../../app/MiddleText";
import { type BatchRecord, batchOutcome, settingsLine } from "../../core/batch";
import type { FolderSource } from "../../core/folder";
import { messageOf } from "../../core/words";
import { showFolder, useStore } from "../../store/store";
import controls from "../../styles/controls.module.css";
import rail from "../library/LibraryRail.module.css";
import styles from "./History.module.css";
import { Time } from "./Time";

type DirectoryPicker = (options: { mode: "read" }) => Promise<FileSystemDirectoryHandle>;

const BatchSummary = lazy(() => import("./BatchSummary"));

const fileName = (path: string) => path.slice(path.lastIndexOf("/") + 1);

export function BatchEntry(props: {
  batch: BatchRecord;
  /** The rows of its results. */
  children: ReactNode;
}) {
  const { batch } = props;
  const id = useId();
  const [open, setOpen] = useState(false);
  const [summaryOpen, setSummaryOpen] = useState(false);
  const [choose, setChoose] = useState(false);
  // Why the resume did not go through.
  const [error, setError] = useState<string>();
  const download = useDownload();
  const exporting = download.busy;
  const [walking, setWalking] = useState(false);
  const busy = useStore((s) => s.batch?.status === "running" || s.run?.status === "running");
  const folderInput = useRef<HTMLInputElement>(null);
  const head = useRef<HTMLButtonElement>(null);
  const failures = batch.results.filter((r) => r.status === "error");
  const ok = batch.results.length - failures.length;
  const resumable = batch.status === "interrupted" || batch.status === "cancelled";
  const name = `${batch.form.variants.join(" ")} on ${batch.root || "a folder"}`;

  function save() {
    if (exporting) return;
    setError(undefined);
    void download.save(exportBatch(batch));
  }
  // The button goes once the batch runs again.
  const resumeOn = (source: FolderSource) => {
    setChoose(false);
    head.current?.focus();
    showFolder(source, batch.id);
  };
  async function resume() {
    setError(undefined);
    download.setError(null);
    if (batch.remote) return resumeRemote(batch.remote);
    const handle = await reattach(batch);
    if (handle) resumeOn({ kind: "handle", handle });
    else setChoose(true);
  }
  /** A batch on an OpenNeuro snapshot walks its folder again and goes on with what it has not run. */
  async function resumeRemote(remote: Required<BatchRecord>["remote"]) {
    setWalking(true);
    try {
      const { datasetInfo, walkRecordings } = await import("../openneuro/api");
      const info = await datasetInfo(batch.root, remote.tag).catch(() => undefined);
      const found = await walkRecordings(batch.root, remote.tag, remote, info);
      head.current?.focus();
      void resumeBatch(batch.id, found);
    } catch (failure) {
      setError(`${batch.root} could not be listed: ${messageOf(failure)}`);
    } finally {
      setWalking(false);
    }
  }
  function chosen(source: FolderSource, folder: string) {
    if (batch.root && folder !== batch.root) {
      return setError(`That folder is ${folder}. The batch ran on ${batch.root}.`);
    }
    resumeOn(source);
  }
  async function chooseFolder() {
    const pick = (window as { showDirectoryPicker?: DirectoryPicker }).showDirectoryPicker;
    if (!pick) return folderInput.current?.click();
    const handle = await pick({ mode: "read" }).catch(() => null); // null: the user closed the picker
    if (handle) chosen({ kind: "handle", handle }, handle.name);
  }
  const picked = (event: ChangeEvent<HTMLInputElement>) => {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    if (files.length > 0) chosen({ kind: "files", files }, files[0].webkitRelativePath.split("/")[0]);
  };

  return (
    <li data-appear>
      <button
        ref={head}
        type="button"
        className={rail.entry}
        aria-expanded={open}
        aria-controls={id}
        onClick={() => setOpen(!open)}
      >
        <span className={styles.batchName}>
          <ChevronRight aria-hidden className={styles.chevron} />
          <MiddleText file text={name} className={rail.entryName} />
        </span>
        <span className={`${rail.entryMeta} ${styles.indent}`}>
          <span className={failures.length > 0 ? styles.failed : undefined}>{batchOutcome(batch)}</span>
          <span className={rail.thin} aria-hidden />
          <Time at={batch.createdAt} />
        </span>
        <span className={styles.settingsLine}>Batch of {settingsLine(batch)}</span>
      </button>
      <div id={id} className={styles.batchBody} hidden={!open}>
        {ok > 0 && <ul aria-label={`Results of ${name}`}>{props.children}</ul>}
        {failures.length > 0 && (
          <ul aria-label="Failed recordings" className={styles.failures}>
            {failures.map((failure) => (
              <li key={failure.path} title={failure.path}>
                <span className={styles.fileName}>{fileName(failure.path)}</span>
                <span className={styles.failed}>{failure.error}</span>
              </li>
            ))}
          </ul>
        )}
        <div className={styles.actions}>
          {ok > 0 && (
            <>
              <button
                type="button"
                className={controls.button}
                aria-pressed={summaryOpen}
                onClick={() => setSummaryOpen((v) => !v)}
              >
                <BarChart3 aria-hidden />
                Cohort summary
              </button>
              {/* aria-disabled keeps the keyboard on it while a second click does nothing. */}
              <button
                type="button"
                className={controls.button}
                aria-disabled={exporting || undefined}
                aria-describedby={exporting ? `${id}-preparing` : undefined}
                onClick={save}
              >
                <Download aria-hidden />
                Export batch
              </button>
            </>
          )}
          {resumable && (
            // One button: its label and action follow the step, and focus stays on it.
            <button
              type="button"
              className={controls.button}
              disabled={busy}
              aria-disabled={walking || undefined}
              onClick={walking ? undefined : choose ? chooseFolder : resume}
            >
              {choose ? "Choose the folder again" : walking ? "Finding recordings" : "Resume"}
            </button>
          )}
        </div>
        {summaryOpen && ok > 0 && (
          <Suspense fallback={<p className={styles.note}>Loading cohort summary…</p>}>
            <BatchSummary batch={batch} />
          </Suspense>
        )}
        {choose && (
          <p className={styles.note}>
            Choose {batch.root || "the folder"} again to run its {batch.paths.length - batch.results.length}{" "}
            remaining recordings.
          </p>
        )}
        {exporting && (
          <p id={`${id}-preparing`} className={styles.note} aria-live="polite">
            Preparing the file
          </p>
        )}
        {(error ?? download.error) && (
          <p role="alert" className={styles.error}>
            {error ?? `The export failed: ${download.error}`}
          </p>
        )}
        <input
          ref={folderInput}
          type="file"
          hidden
          aria-label={`Folder of ${name}`}
          onChange={picked}
          {...{ webkitdirectory: "" }}
        />
      </div>
    </li>
  );
}
