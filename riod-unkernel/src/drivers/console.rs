//! Console driver for unkernel WASM VMs.
//!
//! Captures guest console output and provides input injection for command execution.

use std::sync::Mutex;
use wasmtime::Linker;
use crate::drivers::DriverState;
use crate::error::Result;

/// Console driver that captures output and allows input injection.
pub struct ConsoleDriver {
    pub output: Mutex<Vec<u8>>,
    pub input_buffer: Mutex<Vec<u8>>,
    pub ready: bool,
}

impl ConsoleDriver {
    pub fn new() -> Self {
        Self {
            output: Mutex::new(Vec::new()),
            input_buffer: Mutex::new(Vec::new()),
            ready: false,
        }
    }

    /// Take all captured console output (clears the buffer).
    pub fn take_output(&self) -> Vec<u8> {
        let mut out = self.output.lock().unwrap();
        std::mem::take(&mut *out)
    }

    /// Inject input bytes into the console (for command execution).
    pub fn inject_input(&self, data: &[u8]) {
        let mut buf = self.input_buffer.lock().unwrap();
        buf.extend_from_slice(data);
    }

    /// Get current console size.
    pub fn size(&self) -> (u16, u16) {
        (80, 24)
    }
}

impl Default for ConsoleDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// Register console imports with the wasmtime linker.
pub fn register_imports(linker: &mut Linker<DriverState>) -> Result<()> {
    // wasm_driver_console_write(buf_ptr, len) -> i32
    // Guest writes to console — we capture it
    linker.func_wrap("unkernel", "wasm_driver_console_write",
        |mut caller: wasmtime::Caller<'_, DriverState>, buf_ptr: u32, len: u32| -> i32 {
            let n = len as usize;
            if n == 0 {
                return 0;
            }

            let mem = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                Some(m) => m,
                None => return -22,
            };
            
            // Use raw pointer to avoid borrow conflicts
            let ptr = mem.data_ptr(&caller);
            if ptr.is_null() {
                return -22;
            }
            
            let mut data = vec![0u8; n];
            unsafe {
                std::ptr::copy_nonoverlapping(ptr.add(buf_ptr as usize), data.as_mut_ptr(), n);
            }

            // Capture output
            caller.data().console.output.lock().unwrap().extend_from_slice(&data);
            
            // Also log at trace level for debugging
            tracing::trace!(target: "unkernel.console", "{}", String::from_utf8_lossy(&data));
            
            0
        }
    )?;

    // wasm_driver_console_read(buf_ptr, max) -> i32
    // Guest reads from console — we provide injected input
    linker.func_wrap("unkernel", "wasm_driver_console_read",
        |mut caller: wasmtime::Caller<'_, DriverState>, buf_ptr: u32, max: u32| -> i32 {
            let data = {
                let mut input = caller.data().console.input_buffer.lock().unwrap();
                if input.is_empty() {
                    return 0; // No data available
                }
                let n = std::cmp::min(input.len(), max as usize);
                let chunk = input[..n].to_vec();
                input.drain(..n);
                (chunk, n)
            };
            
            let (chunk, n) = data;

            let mem = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                Some(m) => m,
                None => return 0,
            };
            
            // Use raw pointer to avoid borrow conflicts
            let ptr = mem.data_ptr(&caller);
            if ptr.is_null() {
                return 0;
            }
            
            unsafe {
                std::ptr::copy_nonoverlapping(chunk.as_ptr(), ptr.add(buf_ptr as usize), n);
            }

            n as i32
        }
    )?;

    // wasm_driver_console_ready() -> u32
    linker.func_wrap("unkernel", "wasm_driver_console_ready",
        |caller: wasmtime::Caller<'_, DriverState>| -> u32 {
            if !caller.data().console.input_buffer.lock().unwrap().is_empty() {
                1
            } else {
                0
            }
        }
    )?;

    Ok(())
}
