// Basic DDA flavors (ST, CT, DE, CD, SY) on browser WebGPU using the exact same 47-bit fixed-point integer shader
// (`packages/dda-rs/src/engine/gpu_sums.wgsl`) that native `wgpu` runs. Each workgroup computes one dot product
// into 20 u32 accumulator words, so compiler fast-math (e.g. Metal/Safari) cannot erase precision, and `dda-rs`
// assembles and solves the small normal-equations systems in f64 with CPU SVD fallback.
import type { GpuBlockPlan } from "./types";

type BufferPool = {
  params: GPUBuffer;
  data?: GPUBuffer;
  dataSize: number;
  pairs?: GPUBuffer;
  pairsSize: number;
  out?: GPUBuffer;
  outSize: number;
  readback?: GPUBuffer;
  readbackSize: number;
  bindGroup?: GPUBindGroup;
};

type Gpu = { device: GPUDevice; pipeline: GPUComputePipeline; maxGroups: number; pool: BufferPool };
let gpu: Promise<Gpu | null> | undefined;
let available: Promise<boolean> | undefined;

function destroyPool(pool: BufferPool) {
  pool.params.destroy();
  pool.data?.destroy();
  pool.pairs?.destroy();
  pool.out?.destroy();
  pool.readback?.destroy();
}

/** This worker's GPU device and compiled `gpu_sums.wgsl` pipeline; `null` without WebGPU or an adapter. */
function connect(shader: string): Promise<Gpu | null> {
  gpu ??= (async () => {
    const adapter = await navigator.gpu?.requestAdapter({ powerPreference: "high-performance" });
    if (!adapter) return null;
    const device = await adapter.requestDevice({
      requiredLimits: {
        maxStorageBufferBindingSize: adapter.limits.maxStorageBufferBindingSize,
        maxBufferSize: adapter.limits.maxBufferSize,
      },
    });
    const pipeline = await device.createComputePipelineAsync({
      layout: "auto",
      compute: { module: device.createShaderModule({ code: shader }), entryPoint: "main" },
    });
    const pool: BufferPool = {
      params: device.createBuffer({
        size: 16,
        usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
      }),
      dataSize: 0,
      pairsSize: 0,
      outSize: 0,
      readbackSize: 0,
    };
    // A lost device (a driver reset) is asked for again by the next block.
    void device.lost.then(() => {
      destroyPool(pool);
      gpu = undefined;
    });
    return { device, pipeline, maxGroups: device.limits.maxComputeWorkgroupsPerDimension, pool };
  })().catch(() => null);
  return gpu;
}

/** Whether this browser offers a WebGPU adapter without allocating a device on the UI thread. */
export function gpuAvailable(): Promise<boolean> {
  available ??= (async () =>
    (await navigator.gpu?.requestAdapter({ powerPreference: "high-performance" })) != null)().catch(
    () => false,
  );
  return available;
}

function align4(bytes: number): number {
  return Math.max(16, Math.ceil(bytes / 4) * 4);
}

/**
 * Runs `gpu_sums.wgsl` on `plan` and its packed `[lo, hi]` fixed-point `data` words, returning 20 `u32`
 * accumulator words per window-pair, or `null` when the GPU cannot run the block (no adapter or over buffer/dispatch
 * limits). Reuses pooled GPU buffers across blocks to avoid per-block allocation stalls.
 */
export async function gpuSums(
  shader: string,
  plan: GpuBlockPlan,
  data: Uint32Array<ArrayBuffer>,
): Promise<Uint32Array | null> {
  const found = await connect(shader);
  const pairCount = plan.pairs.length / 2;
  const count = plan.windows * pairCount;
  if (!found || count === 0) return null;
  const { device, pipeline, maxGroups, pool } = found;
  const x = Math.min(count, maxGroups);
  const y = Math.ceil(count / x);
  if (y > maxGroups) return null;

  const pairs = new Uint32Array(plan.pairs);
  const dataBytes = align4(data.byteLength);
  const pairsBytes = align4(pairs.byteLength);
  const outBytes = align4(count * 20 * 4);
  const maxBinding = Math.min(device.limits.maxStorageBufferBindingSize, device.limits.maxBufferSize);
  if (dataBytes > maxBinding || pairsBytes > maxBinding || outBytes > maxBinding) return null;

  let resized = false;
  const storage = GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST;
  if (!pool.data || pool.dataSize < dataBytes) {
    pool.data?.destroy();
    pool.data = device.createBuffer({ size: dataBytes, usage: storage });
    pool.dataSize = dataBytes;
    resized = true;
  }
  if (!pool.pairs || pool.pairsSize < pairsBytes) {
    pool.pairs?.destroy();
    pool.pairs = device.createBuffer({ size: pairsBytes, usage: storage });
    pool.pairsSize = pairsBytes;
    resized = true;
  }
  if (!pool.out || pool.outSize < outBytes) {
    pool.out?.destroy();
    pool.out = device.createBuffer({
      size: outBytes,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC,
    });
    pool.outSize = outBytes;
    resized = true;
  }
  if (!pool.readback || pool.readbackSize < outBytes) {
    pool.readback?.destroy();
    pool.readback = device.createBuffer({
      size: outBytes,
      usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST,
    });
    pool.readbackSize = outBytes;
  }
  if (resized || !pool.bindGroup) {
    pool.bindGroup = device.createBindGroup({
      layout: pipeline.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: { buffer: pool.params } },
        { binding: 1, resource: { buffer: pool.data } },
        { binding: 2, resource: { buffer: pool.pairs } },
        { binding: 3, resource: { buffer: pool.out } },
      ],
    });
  }

  const params = new Uint32Array([plan.rows, plan.vectors, plan.windows, pairCount]);
  device.queue.writeBuffer(pool.params, 0, params);
  device.queue.writeBuffer(pool.data, 0, data);
  device.queue.writeBuffer(pool.pairs, 0, pairs);

  const encoder = device.createCommandEncoder();
  const pass = encoder.beginComputePass();
  pass.setPipeline(pipeline);
  pass.setBindGroup(0, pool.bindGroup);
  pass.dispatchWorkgroups(x, y, 1);
  pass.end();
  encoder.copyBufferToBuffer(pool.out, 0, pool.readback, 0, count * 20 * 4);
  device.queue.submit([encoder.finish()]);
  await pool.readback.mapAsync(GPUMapMode.READ, 0, count * 20 * 4);
  try {
    return new Uint32Array(pool.readback.getMappedRange(0, count * 20 * 4).slice(0));
  } finally {
    pool.readback.unmap();
  }
}
