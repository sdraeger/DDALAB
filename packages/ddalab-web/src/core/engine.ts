// The engine as UI code sees it: the only module UI code imports for engine access. Workers do the work; this
// module owns them. A wasm instance that trapped (a Rust panic) is unusable: the engine replaces its worker and
// opens the recordings it held again, and the request that trapped fails with the trap's message. Replacements
// that never get a reply (the worker script does not load) stop after a few, with the engine unavailable.
// A DDA run gets a pool of workers of its own, which end with it: a trap or a failed worker fails the run.
import type { ResultTile } from "../render/resultPyramid";
import { compileWasm } from "./compileWasm";
import type { Filter } from "./filter";
import type { FolderFile, KeptRecord } from "./imports";
import type {
  Annotations,
  AnnotationsReply,
  AnnotationsRequest,
  DdaReply,
  DdaRequest,
  HashReply,
  HashRequest,
  IoEvent,
  IoReply,
  IoRequest,
  IoResults,
  MemoryReply,
  MemoryRequest,
  ResultArray,
  ScanState,
  Tile,
} from "./protocol";
import { type AnalysisHandle, MAX_BLOCK_MB, runAnalysis } from "./scheduler";
import { isScanned } from "./sources";
import type { SyntheticSpec } from "./synthetic";
import { CACHE_MB, TileCache } from "./tileCache";
import type {
  Block,
  BlockChunks,
  ClassifyReport,
  ClassifyRequest,
  DDARequest,
  DelayLandscapeRequest,
  DelayLandscapeResult,
  DetectConfig,
  DetectReport,
  EngineVersion,
  ManifestExtras,
  Metadata,
  PreviewResult,
  QualityConfig,
  QualityReport,
  RecordingInfo,
  Reference,
  ResultDocument,
} from "./types";

/**
 * Where a recording streamed from OpenNeuro comes from: its dataset, snapshot and path there, which its results cite
 * by `citation`, the dataset's reference in OpenNeuro's own form (features/openneuro/api.ts).
 */
export interface DatasetSource {
  id: string;
  tag: string;
  path: string;
  name: string;
  doi: string;
  license: string;
  citation: string;
}

/** Where a recording's files come from, and the reference its analysis channels are derived with. */
export type RecordingInput = (
  | { kind: "files"; files: File[]; primary: string }
  | {
      kind: "url";
      files: { name: string; url: string; size: number }[];
      primary: string;
      dataset?: DatasetSource;
    }
  | { kind: "synthetic"; spec: SyntheticSpec }
) & { reference?: Reference }; // synthetic: dev and e2e builds only

export interface Engine {
  version(): Promise<EngineVersion>;
  /**
   * `analysis_channels` are the indices into `info.channels` of the display channels: `raw` returns these and DDA
   * requests index this list. A recording already open (same fingerprint) is not opened again: its id comes back,
   * with `duplicate`: closing it is for the open that made it. `scan` false leaves out the overview scan (a batch's
   * open); an open of the same recording to view it starts the scan.
   */
  open(
    input: RecordingInput,
    options?: { scan?: boolean },
  ): Promise<{
    id: string;
    info: RecordingInfo;
    fingerprint: string;
    analysis_channels: number[];
    duplicate?: boolean;
  }>;
  /** A recording a run reads stays open in the engine, its hash going on, until the run ends. */
  close(id: string): void;
  /**
   * Opens recording `id` again with `reference` (none: the recorded channels): its channels, tiles and scan change,
   * its id, fingerprint, hashes and annotations stay. Runs started after it read the referenced channels.
   */
  reference(
    id: string,
    reference: Reference | undefined,
  ): Promise<{ info: RecordingInfo; analysis_channels: number[] }>;
  /**
   * Tile `index` of pyramid `level`, or `null` while the scan has not reached it and building it from the file
   * would take too long. The bytes are shared with the tile cache: copy them to transfer them.
   */
  tile(id: string, level: number, index: number): Promise<Tile | null>;
  /** All display channels, row-major; when `filter` is given, IIR filtering runs in the IO worker. */
  raw(id: string, row0: number, rows: number, filter?: Filter): Promise<Float32Array>;
  /** The editable metadata of recording `id`. */
  metadata(id: string): Promise<Metadata>;
  /** The files of the copy of recording `id` with `metadata` (which `metadata` gave, edited); the originals stay. */
  editCopy(id: string, metadata: Metadata): Promise<{ name: string; blob: Blob }[]>;
  /**
   * The full annotation list. An EDF+ takes a pass over the whole file, which a worker of its own makes: the
   * answer comes late and nothing else waits for it. Remote recordings above 1 GiB keep the list the open read; for
   * an EDF+ a warning says its own list is not read.
   */
  annotations(id: string): Promise<Annotations>;
  /** Calls `listener` with the current scan state at once and with every change after. */
  onScan(id: string, listener: (state: ScanState) => void): () => void;
  /**
   * The SHA-256 of each input file once all are known; fewer when the hash failed or the recording closed. Local files
   * are hashed from their open on; a URL recording from the first call of this or of `run`.
   */
  hashes(id: string): Promise<Record<string, string>>;
  /** The SHA-256 of each of `files`, by name, read by the hash worker without opening them; rejects when it fails. */
  digests(files: File[]): Promise<Record<string, string>>;
  /**
   * What a run of `request` takes: its windows, its blocks, the workers it runs on and the block budget in MiB.
   * Rejects with the core's message when the core refuses the request.
   */
  plan(
    id: string,
    request: DDARequest,
  ): Promise<{ windows: number; blocks: number; workers: number; budgetMb: number }>;
  /**
   * Runs `request` on a pool of DDA workers; each block's arrays are written to OPFS as it finishes (resultStore.ts).
   * `done` resolves once the manifest is written and the result is complete; a failed or canceled run leaves no
   * files. The result id is the handle's id.
   */
  run(id: string, request: DDARequest, options?: { gpu?: boolean }): Promise<AnalysisHandle>;
  /**
   * Computes a fast, in-memory viewport DDA preview without writing OPFS files or history records.
   * Passing `signal` aborts a stale preview cleanly; `stopPreview()` releases the reusable worker when closed.
   */
  preview(
    id: string,
    request: DDARequest,
    options?: { gpu?: boolean; signal?: AbortSignal },
  ): Promise<PreviewResult>;
  /** Releases the lazily spawned live-preview worker when the lens is turned off. */
  stopPreview(): void;
  /** Runs DDA structure selection & LDA classification on labeled spans of `id` in an isolated worker. */
  classify(id: string, request: ClassifyRequest, signal?: AbortSignal): Promise<ClassifyReport>;
  /** Evaluates line-noise and saturation/flatline window quality rules on `id` using the warm worker. */
  quality(id: string, config: QualityConfig, signal?: AbortSignal): Promise<QualityReport>;
  /** Sweeps `(tau1, tau2)` ST fit error over a span of `id` using the warm worker. */
  delayLandscape(
    id: string,
    request: DelayLandscapeRequest,
    signal?: AbortSignal,
  ): Promise<DelayLandscapeResult>;
  /** Runs strictly causal regime-shift / seizure-onset detection on `id` using the warm worker. */
  detectTransitions(id: string, config: DetectConfig, signal?: AbortSignal): Promise<DetectReport>;
  /** Deletes the files of results a reload or a crash left unfinished; their ids. */
  sweepInterrupted(): Promise<string[]>;
  /** The manifest of a complete result. */
  resultManifest(resultId: string): Promise<ResultDocument>;
  /** The size and row ranges of one array of a complete result; the first request builds its pyramid. */
  resultArray(resultId: string, variant: string, array: ResultTile["array"]): Promise<ResultArray>;
  /** Tile `index` of pyramid `level` of one array of a complete result. */
  resultTile(
    resultId: string,
    variant: string,
    array: ResultTile["array"],
    level: number,
    index: number,
  ): Promise<ResultTile>;
  /** Deletes the files of a result once no tab builds its pyramids or writes it (resultStore.ts). */
  deleteResult(resultId: string): Promise<void>;
  /** The JSON result document of a stored result (exporters.ts), built in the IO worker. */
  exportDocument(resultId: string): Promise<Blob>;
  /** One variant's Q values as CSV (exporters.ts), built in the IO worker. */
  exportCsv(resultId: string, variant: string): Promise<Blob>;
  /** Stores and records a result the CLI wrote (imports.ts), or one of an opened project with its `kept` record; its id. */
  importResult(input: File | FolderFile[], kept?: KeptRecord): Promise<string>;
  /**
   * Stores and records an opened project's results, counted with the `batches` it would add (imports.ts
   * `importResults`); each one's id or why it was not added.
   */
  importResults(
    results: { input: FolderFile[]; kept: KeptRecord }[],
    batches: unknown[],
  ): Promise<({ id: string } | { error: string })[]>;
  /** What the open recording `id` was opened from; `undefined` once it closed. */
  input(id: string): RecordingInput | undefined;
}

/** What dev and e2e builds add for tests. */
export type DevEngine = Omit<Engine, "run"> & {
  /** A run whose handle also sums the wasm memory its DDA workers last reported, in bytes. */
  run(
    id: string,
    request: DDARequest,
    options?: { gpu?: boolean },
  ): Promise<AnalysisHandle & { wasmBytes(): number }>;
  trap(): Promise<void>;
  quota(bytes: number): Promise<void>;
  /** Bytes of wasm memory of each running worker. */
  wasmBytes(): Promise<Record<"io" | "hash" | "annotations", number>>;
};

/** Replacements allowed in a row, none of which got a reply. */
const MAX_REPLACEMENTS = 3;

/** The engine failed, and the request with it: it may be sent again once the engine has a worker. */
export class EngineStopped extends Error {}

const cancelled = () => new DOMException("The run was canceled", "AbortError");

/** Bytes of a text recording per DDA worker: each parses the whole file. */
const TEXT_BYTES_PER_WORKER = 512 * 2 ** 20;

/**
 * The spec's contract on JS plus wasm memory (1.5 GB), the base of its sizing rule (290 MB) and the margin the pool
 * leaves under the contract for what the rule does not model (50 MB), in MiB.
 */
const CONTRACT_MIB = 1.5e9 / 2 ** 20;
const BASE_MIB = 290e6 / 2 ** 20;
const MARGIN_MIB = 50e6 / 2 ** 20;
/** The app's caches at their budgets, which fill whether or not a run goes on: the annotation worker's file cache too. */
const CACHES_MIB =
  CACHE_MB.tiles + CACHE_MB.raw + CACHE_MB.resultTiles + CACHE_MB.ioFiles + CACHE_MB.workerFiles;

/**
 * The DDA workers of a run on `channels` channels with `cores` logical cores: as many as the memory contract allows,
 * between 1 and every core but one. The spec's sizing rule, measured in Plan 1 (docs/superpowers/specs/
 * 2026-10-24-ddalab-web-design.md, "Analysis streams window blocks"), gives the memory of a pool:
 *   RSS ≈ 290 MB + workers × (8 + 1.04·budget + 0.23·channels + cache) MiB
 * with budget the block budget (at most MAX_BLOCK_MB) and cache a DDA worker's file cache. The app's caches at their
 * budgets and a margin come on top: workers = floor((1.5 GB - 290 MB - caches - 50 MB) / per-worker MiB).
 */
export function ddaPoolSize(cores: number, channels: number): number {
  const perWorkerMib = 8 + 1.04 * MAX_BLOCK_MB + 0.23 * channels + CACHE_MB.workerFiles;
  const fits = Math.floor((CONTRACT_MIB - BASE_MIB - CACHES_MIB - MARGIN_MIB) / perWorkerMib);
  return Math.max(1, Math.min(cores - 1, fits));
}

/** The most DDA workers a run on this device takes (one channel). */
export const ddaWorkers = () => ddaPoolSize(navigator.hardwareConcurrency, 1);

/** The workers of a run: `ddaPoolSize` for its channels, and one per 512 MiB of a text recording. */
function poolSize(input: RecordingInput, info: RecordingInfo, request: DDARequest): number {
  const channels = request.channels?.length ?? info.channels.length;
  const fits = ddaPoolSize(navigator.hardwareConcurrency, channels);
  if (input.kind === "synthetic" || (info.format !== "CSV" && info.format !== "ASCII")) return fits;
  const bytes = input.files.find((file) => file.name === input.primary)?.size ?? 0;
  return Math.min(fits, Math.max(1, Math.floor(TEXT_BYTES_PER_WORKER / bytes)));
}

/** Lazily compiles `ddalab.wasm` once on the main thread so every DDA worker instantiates without re-compiling. */
let sharedWasm: Promise<WebAssembly.Module | undefined> | undefined;
function getSharedWasm(): Promise<WebAssembly.Module | undefined> {
  if (!sharedWasm) {
    sharedWasm =
      typeof fetch === "function" && typeof WebAssembly?.compile === "function"
        ? compileWasm(new URL("./ddalab.wasm", import.meta.url).href).catch(() => undefined)
        : Promise.resolve(undefined);
  }
  return sharedWasm;
}

/** The DDA workers of one run, started as blocks need them; `stop` ends them and what they were asked. */
function ddaPool(input: RecordingInput, request: DDARequest, gpu = false, wasmModule?: WebAssembly.Module) {
  const idle: Worker[] = [];
  const seeded = new WeakSet<Worker>();
  /** A block of the run summed on the GPU. */
  let usedGpu = false;
  const asked = new Map<Worker, (error: Error) => void>();
  let stopped = false;
  /** The wasm memory each worker last reported, in bytes (dev and e2e builds). */
  const memory = new Map<Worker, number>();
  const drop = (worker: Worker) => {
    worker.terminate();
    asked.delete(worker);
  };
  const ask = <T>(task: { block: Block } | { extras: ManifestExtras }) =>
    new Promise<T>((resolve, reject) => {
      if (stopped) return reject(cancelled());
      const worker =
        idle.pop() ?? new Worker(new URL("../workers/dda.worker.ts", import.meta.url), { type: "module" });
      asked.set(worker, reject);
      worker.onmessage = ({ data }: MessageEvent<DdaReply>) => {
        if ("error" in data) {
          reject(new Error(data.error));
          if (data.trapped) return drop(worker);
        } else {
          if ((import.meta.env.DEV || import.meta.env.MODE === "e2e") && data.wasmBytes !== undefined)
            memory.set(worker, data.wasmBytes);
          usedGpu ||= data.gpu === true;
          resolve(data.ok as T);
        }
        asked.delete(worker);
        idle.push(worker);
      };
      worker.onerror = (event) => {
        reject(new Error(event.message || "A DDA worker stopped"));
        drop(worker);
      };
      const moduleOnce = wasmModule && !seeded.has(worker) ? { wasmModule } : {};
      if (wasmModule) seeded.add(worker);
      worker.postMessage({ input, request, gpu, ...task, ...moduleOnce } satisfies DdaRequest);
    });
  return {
    memory,
    usedGpu: () => usedGpu,
    block: (block: Block) => ask<BlockChunks>({ block }),
    manifest: (extras: ManifestExtras) => ask<ResultDocument>({ extras }),
    stop() {
      stopped = true;
      for (const [worker, reject] of asked) {
        reject(cancelled());
        worker.terminate();
      }
      for (const worker of idle) worker.terminate();
      asked.clear();
      idle.length = 0;
    },
  };
}

interface Tracked {
  fingerprint: string;
  /** The reference the recording is open with: its tiles are those of the fingerprint under it. */
  reference?: Reference;
  info: RecordingInfo;
  scan: ScanState;
  sha256: Record<string, string>;
  hashed: Record<string, number>;
  hashError?: string;
  /** The hash worker has been asked for its files' digests. */
  hashing: boolean;
}

const stateOf = ({ scan, sha256, hashed, hashError }: Tracked): ScanState => ({
  ...scan,
  sha256,
  hashed,
  error: scan.error ?? hashError,
  hashError,
});

export function createEngine(): Engine {
  /** What a replacement worker opens again, under the ids the UI already holds, and the ones opened without a scan. */
  const held = new Map<string, RecordingInput>();
  const unscanned = new Set<string>();
  const pending = new Map<
    number,
    {
      resolve(value: unknown): void;
      reject(error: Error): void;
      request: IoRequest;
      /** Sent by `replace` itself (reopening and the probe): the next `replace` sends its own again. */
      restoring: boolean;
    }
  >();
  const listeners = new Map<string, Set<(state: ScanState) => void>>();
  /** The scan as the IO worker reports it and the hashes the hash worker has finished, by recording. */
  const scans = new Map<string, Tracked>();
  // Tiles by recording content: another recording of the same file shares them, and they outlive a close.
  const cache = new TileCache();
  const requested = new Map<string, Promise<Tile | null>>();
  let worker: Worker;
  let hasher: Worker | undefined;
  let annotator: Worker | undefined;
  const annotating = new Map<number, { resolve(found: Annotations): void; reject(error: Error): void }>();
  let serial = 0;
  /** Workers that have sent a message: their script loaded. */
  const loaded = new WeakSet<Worker>();
  /** Replacements since a worker last answered a request. */
  let failures = 0;
  /** Set when the engine gave up: every request fails with it. */
  let unavailable: Error | undefined;

  /** Called when a recording's hashes change or it closes. */
  const hashWaits = new Set<() => void>();
  /** Runs under way by recording: a run keeps its recording's files and hash in the engine until it ends. */
  const runs = new Map<string, number>();
  /** Recordings closed during a run of theirs, closed in the engine when their last run ends. */
  const closing = new Set<string>();

  /**
   * A reply finds its request by the serial `n`: the worker answers queued requests in order, and the ones it runs
   * beside the queue (exports, imports, deletes) when they end. `transfer` moves buffers of the request to it.
   */
  const call = <T extends IoRequest["type"]>(
    request: Extract<IoRequest, { type: T }>,
    restoring = false,
    transfer: Transferable[] = [],
  ) =>
    new Promise<IoResults[T]>((resolve, reject) => {
      if (unavailable) return reject(unavailable);
      pending.set(++serial, { resolve: resolve as (value: unknown) => void, reject, request, restoring });
      worker.postMessage({ n: serial, ...request }, transfer);
    });

  function replace(failed: Worker, message: string, culprit?: number) {
    if (failed !== worker) return;
    failed.terminate();
    const waiting = [...pending];
    pending.clear();
    if (++failures > MAX_REPLACEMENTS) {
      unavailable = new EngineStopped(`The engine could not start: ${message}`);
      for (const [, { reject }] of waiting) reject(unavailable);
      return;
    }
    start();
    // These come before any later request. One that fails for its own reason (its file is gone) is forgotten and
    // reported; one cut short by another restart is opened again by that restart.
    for (const [id, input] of held) {
      call({ type: "open", id, input, scan: !unscanned.has(id) }, true).catch((error: Error) => {
        if (error instanceof EngineStopped) return;
        held.delete(id);
        const entry = scans.get(id);
        if (!entry) return;
        entry.scan = {
          ...entry.scan,
          error: `The recording could not be opened again after the engine restarted: ${error.message}`,
        };
        publish(id);
      });
    }
    // Answers from the replacement are what end the count of failed replacements.
    call({ type: "version" }, true).catch(() => {});
    for (const [n, entry] of waiting) {
      if (entry.restoring) {
        // The calls above reopen every held recording once: these would open them a second time.
        entry.reject(new EngineStopped("The engine restarted; try again"));
      } else if (!loaded.has(failed)) {
        // The worker never ran it: the replacement does.
        pending.set(n, entry);
        worker.postMessage({ n, ...entry.request });
      } else {
        const own = n === culprit || culprit === undefined;
        entry.reject(
          new EngineStopped(
            own ? `The engine stopped unexpectedly: ${message}` : "The engine restarted; try again",
          ),
        );
      }
    }
  }

  function publish(id: string) {
    const entry = scans.get(id);
    if (entry) for (const listener of listeners.get(id) ?? []) listener(stateOf(entry));
    for (const wait of [...hashWaits]) wait();
  }

  /** Asks the hash worker for the digests of the recording `id`'s files, once. */
  function startHash(id: string) {
    const entry = scans.get(id);
    const input = held.get(id);
    if (!entry || !input || entry.hashing) return;
    entry.hashing = true;
    hash({ type: "hash", id, input, names: entry.info.input_files });
  }

  /**
   * The SHA-256 of each input file once all are known, the hash worker failed, or the recording closed. Rejects with
   * the abort reason once `signal` aborts, and stops waiting. A recording not hashed yet (one read from a URL) is
   * hashed now.
   */
  function inputHashes(id: string, signal: AbortSignal) {
    return new Promise<Record<string, string>>((resolve, reject) => {
      const entry = scans.get(id);
      const input = held.get(id);
      if (signal.aborted) return reject(signal.reason);
      if (!entry || !input || !isScanned(input)) return resolve(entry?.sha256 ?? {});
      startHash(id);
      const stop = () => {
        hashWaits.delete(check);
        signal.removeEventListener("abort", abort);
      };
      const check = () => {
        const waiting = !entry.hashError && entry.info.input_files.some((name) => !entry.sha256[name]);
        if (waiting && scans.get(id) === entry) return;
        stop();
        resolve(entry.sha256);
      };
      const abort = () => {
        stop();
        reject(signal.reason);
      };
      signal.addEventListener("abort", abort);
      hashWaits.add(check);
      check();
    });
  }

  /** The recording `id` as it was opened. */
  function opened(id: string) {
    const input = held.get(id);
    const entry = scans.get(id);
    if (!input || !entry) throw new Error(`no open recording ${id}`);
    return { input, info: entry.info };
  }

  /** Digests asked of files that no open recording holds (`digests`), by request id. */
  const checks = new Map<
    string,
    { names: number; found: Record<string, string>; done(result: Record<string, string> | Error): void }
  >();

  /** The SHA-256 of each of `files` (by name) from the hash worker, without opening them as a recording. */
  function digests(files: File[]) {
    return new Promise<Record<string, string>>((resolve, reject) => {
      const id = crypto.randomUUID();
      const names = files.map((f) => f.name);
      checks.set(id, {
        names: names.length,
        found: {},
        done(result) {
          checks.delete(id);
          if (result instanceof Error) reject(result);
          else resolve(result);
        },
      });
      hash({ type: "hash", id, input: { kind: "files", files, primary: names[0] }, names });
    });
  }

  /** Started with the first recording: it loads a second copy of the wasm. */
  function hash(request: HashRequest) {
    if (!hasher) {
      const started = new Worker(new URL("../workers/hash.worker.ts", import.meta.url), { type: "module" });
      hasher = started;
      started.onmessage = ({ data }: MessageEvent<HashReply>) => {
        const check = checks.get(data.id);
        if (check) {
          if ("error" in data) check.done(new Error(data.error));
          else if ("sha256" in data) check.found[data.name] = data.sha256;
          if (Object.keys(check.found).length === check.names) check.done(check.found);
          return;
        }
        const entry = scans.get(data.id);
        if (!entry) return;
        if ("error" in data) entry.hashError = `The hash could not be computed: ${data.error}`;
        else if ("bytes" in data)
          entry.hashed = { ...entry.hashed, [data.name]: data.hashedBytes / data.bytes };
        else entry.sha256 = { ...entry.sha256, [data.name]: data.sha256 };
        publish(data.id);
      };
      // A worker that failed answers nothing more: every recording it was asked to hash says so, and the next hash
      // starts another. A recording not asked yet (a URL one) is asked of that one.
      started.onerror = (event) => {
        if (hasher !== started) return;
        hasher = undefined;
        started.terminate();
        for (const check of [...checks.values()]) {
          check.done(new Error(event.message || "the hash worker stopped"));
        }
        for (const [id, entry] of scans) {
          if (!entry.hashing || entry.info.input_files.every((name) => entry.sha256[name])) continue;
          entry.hashError = `The hash could not be computed: ${event.message || "the hash worker stopped"}`;
          publish(id);
        }
      };
    }
    hasher.postMessage(request);
  }

  /** Started with the first request: it loads a third copy of the wasm. A trapped or failed worker is replaced. */
  function annotate(input: RecordingInput) {
    if (!annotator) {
      const started = new Worker(new URL("../workers/annotations.worker.ts", import.meta.url), {
        type: "module",
      });
      annotator = started;
      const lose = (error: Error) => {
        if (annotator !== started) return;
        annotator = undefined;
        started.terminate();
        for (const { reject } of annotating.values()) reject(error);
        annotating.clear();
      };
      started.onmessage = ({ data }: MessageEvent<AnnotationsReply>) => {
        const waiting = annotating.get(data.n);
        annotating.delete(data.n);
        if ("error" in data) {
          waiting?.reject(new Error(data.error));
          if (data.trapped) lose(new Error("The annotation reader stopped; try again"));
        } else waiting?.resolve(data.ok);
      };
      started.onerror = (event) => lose(new Error(event.message || "The annotation reader stopped"));
    }
    return new Promise<Annotations>((resolve, reject) => {
      annotating.set(++serial, { resolve, reject });
      annotator?.postMessage({ n: serial, input } satisfies AnnotationsRequest);
    });
  }

  function start() {
    const started = new Worker(new URL("../workers/io.worker.ts", import.meta.url), { type: "module" });
    worker = started;
    started.onmessage = ({ data }: MessageEvent<IoReply | IoEvent>) => {
      loaded.add(started);
      if ("event" in data) {
        const entry = scans.get(data.id);
        if (entry) entry.scan = data.state;
        publish(data.id);
        return;
      }
      if ("error" in data && data.trapped) return replace(started, data.error, data.n);
      const request = pending.get(data.n);
      pending.delete(data.n);
      if (!request) return;
      if ("error" in data) request.reject(new Error(data.error));
      else {
        failures = 0;
        request.resolve(data.ok);
      }
    };
    started.onerror = (event) => replace(started, event.message || "The engine stopped");
  }
  start();

  let previewWorker: Worker | undefined;
  let previewSeeded = false;
  let previewChain = Promise.resolve();
  const stopPreview = () => {
    previewWorker?.terminate();
    previewWorker = undefined;
    previewSeeded = false;
  };
  const runWarm = <T>(
    id: string,
    build: (
      input: RecordingInput,
      info: RecordingInfo,
      inputKey: string,
      wasmModule?: WebAssembly.Module,
    ) => DdaRequest,
    signal?: AbortSignal,
  ): Promise<T> => {
    const { input, info } = opened(id);
    const entry = scans.get(id);
    const inputKey = `${entry?.fingerprint ?? id}:${JSON.stringify(entry?.reference ?? null)}`;
    const runOne = async () => {
      const wasmModule = previewSeeded ? undefined : await getSharedWasm();
      return new Promise<T>((resolve, reject) => {
        if (signal?.aborted) return reject(cancelled());
        if (!previewWorker) {
          previewWorker = new Worker(new URL("../workers/dda.worker.ts", import.meta.url), {
            type: "module",
          });
          previewSeeded = false;
        }
        const worker = previewWorker;
        const onAbort = () => {
          stopPreview();
          reject(cancelled());
        };
        signal?.addEventListener("abort", onAbort, { once: true });
        worker.onmessage = ({ data }: MessageEvent<DdaReply>) => {
          signal?.removeEventListener("abort", onAbort);
          if ("error" in data) {
            if (data.trapped) stopPreview();
            reject(new Error(data.error));
          } else {
            resolve(data.ok as T);
          }
        };
        worker.onerror = (event) => {
          signal?.removeEventListener("abort", onAbort);
          stopPreview();
          reject(new Error(event.message || "The interactive worker stopped"));
        };
        const mod = wasmModule && !previewSeeded ? wasmModule : undefined;
        if (mod) previewSeeded = true;
        worker.postMessage(build(input, info, inputKey, mod));
      });
    };
    const next = previewChain.then(runOne, runOne);
    previewChain = next.then(
      () => {},
      () => {},
    );
    return next;
  };
  const preview = (
    id: string,
    request: DDARequest,
    options?: { gpu?: boolean; signal?: AbortSignal },
  ): Promise<PreviewResult> =>
    runWarm<PreviewResult>(
      id,
      (input, info, inputKey, wasmModule) => ({
        input,
        inputKey,
        preview: true,
        request,
        rateHz: info.sample_rate_hz,
        gpu: options?.gpu,
        ...(wasmModule ? { wasmModule } : {}),
      }),
      options?.signal,
    );
  const quality = (id: string, config: QualityConfig, signal?: AbortSignal): Promise<QualityReport> =>
    runWarm<QualityReport>(
      id,
      (input, _info, inputKey, wasmModule) => ({
        input,
        inputKey,
        quality: config,
        ...(wasmModule ? { wasmModule } : {}),
      }),
      signal,
    );
  const delayLandscape = (
    id: string,
    request: DelayLandscapeRequest,
    signal?: AbortSignal,
  ): Promise<DelayLandscapeResult> =>
    runWarm<DelayLandscapeResult>(
      id,
      (input, _info, inputKey, wasmModule) => ({
        input,
        inputKey,
        landscape: request,
        ...(wasmModule ? { wasmModule } : {}),
      }),
      signal,
    );
  const detectTransitions = (id: string, config: DetectConfig, signal?: AbortSignal): Promise<DetectReport> =>
    runWarm<DetectReport>(
      id,
      (input, _info, inputKey, wasmModule) => ({
        input,
        inputKey,
        detect: config,
        ...(wasmModule ? { wasmModule } : {}),
      }),
      signal,
    );
  const classify = (id: string, request: ClassifyRequest, signal?: AbortSignal): Promise<ClassifyReport> => {
    const { input } = opened(id);
    return getSharedWasm().then(
      (wasmModule) =>
        new Promise<ClassifyReport>((resolve, reject) => {
          if (signal?.aborted) return reject(cancelled());
          const worker = new Worker(new URL("../workers/dda.worker.ts", import.meta.url), {
            type: "module",
          });
          const done = () => {
            signal?.removeEventListener("abort", onAbort);
            worker.terminate();
          };
          const onAbort = () => {
            done();
            reject(cancelled());
          };
          signal?.addEventListener("abort", onAbort, { once: true });
          worker.onmessage = ({ data }: MessageEvent<DdaReply>) => {
            done();
            if ("error" in data) reject(new Error(data.error));
            else resolve(data.ok as ClassifyReport);
          };
          worker.onerror = (event) => {
            done();
            reject(new Error(event.message || "The classification worker stopped"));
          };
          worker.postMessage({
            input,
            classify: request,
            ...(wasmModule ? { wasmModule } : {}),
          } satisfies DdaRequest);
        }),
    );
  };

  const engine: Engine = {
    version: () => call({ type: "version" }),
    async open(input, options) {
      const id = crypto.randomUUID();
      const scan = options?.scan ?? true;
      const { duplicateOf, ...opened } = await call({ type: "open", id, input, scan });
      if (duplicateOf) {
        // Closed during a run and opened again before it ended: the recording is shown again and stays open.
        closing.delete(duplicateOf);
        if (scan) unscanned.delete(duplicateOf);
        return { id: duplicateOf, ...opened, duplicate: true };
      }
      held.set(id, input);
      if (!scan) unscanned.add(id);
      const { info, fingerprint } = opened;
      scans.set(id, {
        fingerprint,
        reference: input.reference,
        info,
        scan: { scannedRows: 0, totalRows: info.sample_count },
        sha256: {},
        hashed: {},
        hashing: false,
      });
      // Local files are hashed at once, which costs only CPU; a URL recording when a run needs its digests, as
      // hashing downloads it whole.
      if (isScanned(input) && input.kind !== "url") startHash(id);
      return { id, ...opened };
    },
    close(id) {
      listeners.delete(id);
      // A run of the recording goes on with its files and its hash; the engine closes it when the run ends.
      if (runs.get(id)) return void closing.add(id);
      held.delete(id);
      unscanned.delete(id);
      scans.delete(id);
      for (const wait of [...hashWaits]) wait();
      hasher?.postMessage({ type: "cancel", id } satisfies HashRequest);
      call({ type: "close", id }).catch(() => {});
    },
    async reference(id, reference) {
      const input = held.get(id);
      const entry = scans.get(id);
      if (!input || !entry) throw new Error(`no open recording ${id}`);
      const next: RecordingInput = { ...input, reference };
      // Tiles asked for from here on are keyed by the new reference: the IO worker answers them after it switched.
      const before = entry.reference;
      entry.reference = reference;
      const opened = await call({ type: "reference", id, input: next }).catch((error: Error) => {
        entry.reference = before;
        throw error;
      });
      held.set(id, next);
      Object.assign(entry, {
        info: opened.info,
        scan: { scannedRows: 0, totalRows: opened.info.sample_count },
      });
      publish(id);
      return opened;
    },
    tile(id, level, index) {
      const entry = scans.get(id);
      if (!entry) return Promise.reject(new Error(`no open recording ${id}`));
      const reference = entry.reference ? `~${JSON.stringify(entry.reference)}` : "";
      const key = `${entry.fingerprint}${reference}/${level}/${index}`;
      const hit = cache.get(key);
      if (hit) return Promise.resolve(hit);
      const inFlight =
        requested.get(key) ??
        call({ type: "tile", id, level, index })
          .then((tile) => {
            if (tile) cache.set(key, tile); // `null` changes as the scan goes on
            return tile;
          })
          .finally(() => requested.delete(key));
      requested.set(key, inFlight);
      return inFlight;
    },
    raw: (id, row0, rows, filter) => call({ type: "raw", id, row0, rows, ...(filter && { filter }) }),
    metadata: (id) => call({ type: "metadata", id }),
    editCopy: (id, metadata) => call({ type: "editCopy", id, metadata }),
    annotations(id) {
      const input = held.get(id);
      const info = scans.get(id)?.info;
      if (!input || !info) return Promise.reject(new Error(`no open recording ${id}`));
      if (!isScanned(input)) {
        // The open read every list but an EDF+ one, which needs the pass over the whole file.
        const skipped = "EDF+ annotations are not read from recordings above 1 GiB opened from a URL.";
        return Promise.resolve({
          annotations: info.annotations,
          warnings: info.format === "EDF+" ? [skipped] : [],
          skipped: true,
        });
      }
      return annotate(input);
    },
    hashes: (id) => inputHashes(id, new AbortController().signal),
    digests,
    onScan(id, listener) {
      const set = listeners.get(id) ?? new Set();
      listeners.set(id, set.add(listener));
      const entry = scans.get(id);
      if (entry) listener(stateOf(entry));
      return () => void set.delete(listener);
    },
    async plan(id, request) {
      const { input, info } = opened(id);
      const workers = poolSize(input, info, request);
      const plan = await call({ type: "plan", id, request, workers });
      return { windows: plan.windows, blocks: plan.blocks.length, workers, budgetMb: plan.budgetMb };
    },
    async run(id, request, options) {
      const { input, info } = opened(id);
      const workers = poolSize(input, info, request);
      const plan = await call({ type: "plan", id, request, workers });
      const resultId = crypto.randomUUID();
      const discard = () => call({ type: "discardResult", resultId }).catch(() => {});
      await call({ type: "createResult", resultId, layout: plan.layout }).catch(async (error) => {
        await discard();
        throw error;
      });
      const wasmModule = await getSharedWasm();
      const pool = ddaPool(input, request, options?.gpu, wasmModule);
      // The run holds its recording: closed meanwhile, it stays open in the engine and its hash goes on.
      runs.set(id, (runs.get(id) ?? 0) + 1);
      if (isScanned(input)) startHash(id);
      // Cancel also ends the wait for the input hashes, which may outlast the last block by minutes.
      const cancelling = new AbortController();
      const scheduled = runAnalysis({
        id: resultId,
        plan,
        workers,
        dispatch: pool.block,
        write: (chunks) =>
          call(
            { type: "writeChunks", resultId, chunks },
            false,
            chunks.chunks.map((chunk) => chunk.bytes),
          ),
      });
      const done = scheduled.done
        .then(async () => {
          const extras: ManifestExtras = {
            id: resultId,
            created_at_iso: new Date().toISOString(),
            input_sha256: await inputHashes(id, cancelling.signal),
            windows: plan.windows,
            ...(pool.usedGpu() ? { compute_device: "webgpu" } : {}),
          };
          await call({ type: "finishResult", resultId, manifest: await pool.manifest(extras) });
          return { resultId };
        })
        .catch(async (error: Error) => {
          await discard();
          throw error;
        })
        .finally(() => {
          pool.stop();
          const left = (runs.get(id) ?? 1) - 1;
          if (left > 0) return void runs.set(id, left);
          runs.delete(id);
          if (closing.delete(id)) engine.close(id);
        });
      const handle = {
        ...scheduled,
        done,
        cancel() {
          pool.stop();
          scheduled.cancel();
          cancelling.abort(cancelled());
        },
      };
      return import.meta.env.DEV || import.meta.env.MODE === "e2e"
        ? Object.assign(handle, { wasmBytes: () => [...pool.memory.values()].reduce((a, b) => a + b, 0) })
        : handle;
    },
    preview,
    stopPreview,
    classify,
    quality,
    delayLandscape,
    detectTransitions,
    sweepInterrupted: () => call({ type: "sweepResults" }),
    resultManifest: (resultId) => call({ type: "resultManifest", resultId }),
    resultArray: (resultId, variant, array) => call({ type: "resultArray", resultId, variant, array }),
    resultTile: (resultId, variant, array, level, index) =>
      call({ type: "resultTile", resultId, variant, array, level, index }),
    deleteResult: (resultId) => call({ type: "deleteResult", resultId }),
    exportDocument: (resultId) => call({ type: "exportDocument", resultId }),
    exportCsv: (resultId, variant) => call({ type: "exportCsv", resultId, variant }),
    importResult: (input, kept) => call({ type: "importResult", input, kept }),
    importResults: (results, batches) => call({ type: "importResults", results, batches }),
    input: (id) => held.get(id),
  };
  return import.meta.env.DEV || import.meta.env.MODE === "e2e"
    ? Object.assign(engine, {
        trap: () => call({ type: "trap" }),
        quota: (bytes: number) => call({ type: "quota", bytes }),
        async wasmBytes() {
          const ask = (target: Worker | undefined) =>
            new Promise<number>((resolve) => {
              if (!target) return resolve(0);
              const answer = ({ data }: MessageEvent) => {
                if (!(data && typeof data === "object" && "wasmBytes" in data)) return;
                target.removeEventListener("message", answer);
                resolve((data as MemoryReply).wasmBytes);
              };
              target.addEventListener("message", answer);
              target.postMessage({ type: "memory" } satisfies MemoryRequest);
            });
          const [io, hash, annotations] = await Promise.all([
            call({ type: "memory" }),
            ask(hasher),
            ask(annotator),
          ]);
          return { io, hash, annotations };
        },
      })
    : engine;
}
