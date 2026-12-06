//! riod-unkernel — Pure-Rust unkernel WASM VM runtime.
//!
//! Loads and runs unkernel.wasm (a Linux kernel compiled to WebAssembly) using wasmtime,
//! replacing the Node.js sidecar with a pure Rust implementation.

pub mod drivers;
pub mod error;
pub mod vm;

pub use error::{Result, UnkernelError};
pub use vm::{UnkernelVm, VmConfig};
