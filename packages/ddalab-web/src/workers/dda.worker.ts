// A DDA worker: one wasm instance that runs blocks of windows of a run. It opens the recording itself, from the same
// files or URLs as the IO worker, with an 8 MiB file cache; a text recording is parsed here whole, which is why the
// engine gives a large one fewer workers. The engine starts a pool of these for one run and stops them after it.
import { type Core, instantiateCore } from "../core/abi";
import { compileWasm } from "../core/compileWasm";
import wasmUrl from "../core/ddalab.wasm?url";
import type { DdaReply, DdaRequest } from "../core/protocol";
import { openRequestOf, type Part, partsOf, readSource } from "../core/sources";
import { CACHE_MB } from "../core/tileCache";
import type { Block, DDARequest, PreviewResult } from "../core/types";
import { gpuSums } from "../core/webgpu";
import { messageOf } from "../core/words";

/** The files of the recording: file id `n` is `parts[n - 1]`. */
let parts: Part[] = [];
let corePromise: Promise<Core> | undefined;
function getCore(wasmModule?: WebAssembly.Module): Promise<Core> {
  if (!corePromise) {
    const mod = wasmModule ? Promise.resolve(wasmModule) : compileWasm(wasmUrl);
    corePromise = mod.then((module) =>
      instantiateCore(module, (fileId, offset, dst) => readSource(parts[fileId - 1].source, offset, dst)),
    );
  }
  return corePromise;
}
/** The recording of this worker's run, opened with its first request (or reopened when `inputKey` changes). */
let handle: number | undefined;
let openedKey: string | undefined;
let cachedShader: string | undefined;

// After a trap the instance is unusable; the engine fails the run and stops this worker.
let stopped = false;
self.addEventListener("message", async ({ data }: MessageEvent<DdaRequest>) => {
  const { input } = data;
  try {
    if (stopped) throw new WebAssembly.RuntimeError("The engine stopped after an earlier error");
    const engine = await getCore(data.wasmModule);
    const nextKey = "inputKey" in data ? data.inputKey : undefined;
    if (handle !== undefined && nextKey !== undefined && nextKey !== openedKey) {
      engine.close(handle);
      handle = undefined;
    }
    if (handle === undefined) {
      parts = partsOf(input);
      const fileIds = parts.map((_, i) => i + 1);
      handle = engine.open(openRequestOf(input, parts, fileIds), { cacheMb: CACHE_MB.workerFiles }).handle;
      openedKey = nextKey;
    }
    if ("classify" in data) {
      self.postMessage({ ok: engine.classify(handle, data.classify) } satisfies DdaReply);
    } else if ("quality" in data) {
      self.postMessage({ ok: engine.quality(handle, data.quality) } satisfies DdaReply);
    } else if ("landscape" in data) {
      self.postMessage({ ok: engine.delayLandscape(handle, data.landscape) } satisfies DdaReply);
    } else if ("detect" in data) {
      self.postMessage({ ok: engine.detectTransitions(handle, data.detect) } satisfies DdaReply);
    } else if ("preview" in data) {
      const started = performance.now();
      const plan = engine.plan(handle, data.request, 32);
      const variant = data.request.algorithm_selection.enabled_variants[0] ?? "ST";
      const qIndex = plan.layout.arrays.findIndex((a) => a.path === `${variant}/q.npy`);
      const errIndex = plan.layout.arrays.findIndex((a) => a.path === `${variant}/fit_error.npy`);
      if (qIndex < 0 || plan.windows === 0) {
        const empty: PreviewResult = {
          variant,
          rows: 0,
          windows: 0,
          q: new Float32Array(0),
          fitError: null,
          t0: data.request.time_range.start / Math.max(1, data.rateHz),
          t1: data.request.time_range.end / Math.max(1, data.rateHz),
          elapsedMs: performance.now() - started,
        };
        self.postMessage({ ok: empty } satisfies DdaReply);
        return;
      }
      const [windows, rows] = plan.layout.arrays[qIndex].shape;
      const q = new Float32Array(rows * windows);
      const fitError = errIndex >= 0 ? new Float32Array(rows * windows) : null;
      let usedGpu = false;
      for (const block of plan.blocks) {
        const gpu = data.gpu ? await onGpu(engine, handle, data.request, block) : null;
        if (gpu) usedGpu = true;
        const result = gpu ?? engine.runBlock(handle, data.request, block);
        const bw = block.w1 - block.w0;
        for (const chunk of result.chunks) {
          if (chunk.array !== qIndex && chunk.array !== errIndex) continue;
          const dst = chunk.array === qIndex ? q : fitError;
          if (!dst) continue;
          const f64 = new Float64Array(chunk.bytes);
          for (let w = 0; w < bw; w++) {
            const globalW = block.w0 + w;
            for (let r = 0; r < rows; r++) {
              dst[r * windows + globalW] = f64[w * rows + r];
            }
          }
        }
      }
      const wl = data.request.window_parameters.window_length;
      const ws = data.request.window_parameters.window_step;
      const firstCenter = (data.request.time_range.start + wl / 2) / Math.max(1, data.rateHz);
      const lastCenter =
        (data.request.time_range.start + (windows - 1) * ws + wl / 2) / Math.max(1, data.rateHz);
      const ok: PreviewResult = {
        variant,
        rows,
        windows,
        q,
        fitError,
        t0: firstCenter,
        t1: Math.max(firstCenter, lastCenter),
        elapsedMs: performance.now() - started,
      };
      const transfer: Transferable[] = [q.buffer];
      if (fitError) transfer.push(fitError.buffer);
      self.postMessage({ ok, gpu: usedGpu } satisfies DdaReply, { transfer });
    } else if ("extras" in data) {
      self.postMessage({ ok: engine.manifest(handle, data.request, data.extras) } satisfies DdaReply);
    } else {
      const gpu = data.gpu ? await onGpu(engine, handle, data.request, data.block) : null;
      const ok = gpu ?? engine.runBlock(handle, data.request, data.block);
      // Dev and e2e builds report the instance's memory with each block (e2e/bench.spec.ts).
      const memory =
        import.meta.env.DEV || import.meta.env.MODE === "e2e" ? { wasmBytes: engine.memoryBytes() } : {};
      self.postMessage({ ok, gpu: gpu !== null, ...memory } satisfies DdaReply, {
        transfer: ok.chunks.map((chunk) => chunk.bytes),
      });
    }
  } catch (error) {
    stopped ||= error instanceof WebAssembly.RuntimeError;
    self.postMessage({
      error: messageOf(error),
      trapped: error instanceof WebAssembly.RuntimeError,
    } satisfies DdaReply);
  }
});

/** The block's chunks from exact integer sums on WebGPU; `null` when it falls back to the CPU. */
async function onGpu(engine: Core, handle: number, request: DDARequest, block: Block) {
  const prepared = engine.gpuPrepare(handle, request, block);
  if (!prepared) return null;
  let finished = false;
  try {
    cachedShader ??= engine.gpuShader();
    const words = await gpuSums(cachedShader, prepared.plan, prepared.data).catch(() => null);
    if (!words) return null;
    finished = true;
    return engine.gpuFinish(prepared.jobId, words);
  } finally {
    if (!finished) engine.gpuDrop(prepared.jobId);
  }
}
