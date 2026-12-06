//! JIT driver for unkernel WASM VMs.
//!
//! Implements the `kw_host_jit_*` imports that allow the guest kernel to use host JIT compilation.

use std::sync::{Arc, Mutex};
use wasmtime::Linker;
use crate::drivers::DriverState;
use crate::error::Result;

/// JIT driver (stub implementation — disabled by default).
pub struct JitDriver {
    pub enabled: bool,
}

impl JitDriver {
    pub fn new() -> Self {
        Self { enabled: false }
    }
}

impl Default for JitDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// Register JIT imports with the wasmtime linker.
pub fn register_imports(linker: &mut Linker<DriverState>) -> Result<()> {
    // kw_host_jit_caps() -> u32 (capability flags)
    linker.func_wrap("unkernel", "kw_host_jit_caps",
        |_caller: wasmtime::Caller<'_, DriverState>| -> u32 {
            0 // No JIT capabilities — use interpreter path
        }
    )?;

    // kw_host_jit_free(ptr)
    linker.func_wrap("unkernel", "kw_host_jit_free",
        |_caller: wasmtime::Caller<'_, DriverState>, _ptr: u64| -> i32 {
            0
        }
    )?;

    // kw_host_jit_compile(code_ptr, code_len) -> u64 (function pointer or 0)
    linker.func_wrap("unkernel", "kw_host_jit_compile",
        |_caller: wasmtime::Caller<'_, DriverState>, _code_ptr: u32, _code_len: u32| -> u64 {
            0 // JIT not available — guest will use interpreter path
        }
    )?;

    Ok(())
}
