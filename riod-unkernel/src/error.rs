//! Error types for riod-unkernel.

use thiserror::Error;

/// Errors that can occur when managing unkernel WASM VMs.
#[derive(Debug, Error)]
pub enum UnkernelError {
    /// Wasmtime runtime error.
    #[error("wasmtime error: {0}")]
    Wasm(#[from] wasmtime::Error),

    /// WASI context error.
    #[error("WASI error: {0}")]
    Wasi(#[from] wasi_common::Error),

    /// WASI string array error (from WasiCtxBuilder).
    #[error("WASI string array error: {0}")]
    StringArray(#[from] wasi_common::StringArrayError),

    /// VM not found.
    #[error("VM not found")]
    VmNotFound,

    /// VM is not running.
    #[error("VM is not running")]
    VmNotRunning,

    /// Failed to boot the VM.
    #[error("boot failed: {0}")]
    BootFailed(String),

    /// Command execution failed in the guest.
    #[error("command failed with exit code {code}: {stderr}")]
    CommandFailed {
        code: i32,
        stderr: String,
    },

    /// Operation timed out.
    #[error("operation timed out after {0:?}")]
    Timeout(std::time::Duration),

    /// Standard I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Invalid parameter provided.
    #[error("invalid parameter: {0}")]
    InvalidParam(String),

    /// Resource limit exceeded.
    #[error("resource limit exceeded: {0}")]
    ResourceLimit(String),
}

/// Convenience Result type for riod-unkernel operations.
pub type Result<T> = std::result::Result<T, UnkernelError>;
