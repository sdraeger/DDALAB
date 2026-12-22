pub mod blocks;
pub mod ccd_stats;
pub mod classify;
#[cfg(not(target_arch = "wasm32"))]
pub mod cli;
pub mod detect;
pub mod document;
pub mod engine;
pub mod group;
pub mod error;
pub mod io;
pub mod landscape;
#[cfg(not(target_arch = "wasm32"))]
pub mod lsl;
pub mod preprocessing;
pub mod profiling;
pub mod quality;
pub mod tiles;
pub mod types;
pub mod variants;

/// The dda-rs version, as result documents record it.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The WGSL shader shared by native `wgpu` (`--device gpu`) and browser WebGPU.
pub const GPU_SUMS_WGSL: &str = include_str!("engine/gpu_sums.wgsl");

pub use ccd_stats::*;
pub use engine::{
    available_cuda_devices, available_gpu_devices, inspect_ccd_conditioning_sets_on_matrix,
    profile_ccd_conditioning_subsets_on_matrix, run_request_on_device, run_request_on_matrix,
    CcdConditioningInspection, CcdConditioningSubsetProfile, ComputeDevice, CudaDeviceInfo,
    GpuDeviceInfo, PureRustProgress,
};
pub use error::{DDAError, Result};
#[cfg(not(target_arch = "wasm32"))]
pub use io::FileSource;
pub use io::{BlockCache, ByteSource, FileSet, MemorySource};
pub use types::*;
pub use variants::*;
