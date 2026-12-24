//! Host driver implementations for unkernel WASM VMs.

pub mod block;
pub mod console;
pub mod vsock;
pub mod jit;

use std::sync::{Arc, Mutex};
use wasmtime_wasi::{p1::WasiP1Ctx, WasiCtxBuilder};
use crate::error::Result;

/// Shared state for all VM drivers. Accessible from host functions via Store data.
/// Not Clone: the VM moves this into the Store at start(); drivers are shared
/// via Arc inside the store's copy.
pub struct DriverState {
    pub block: Arc<block::BlockDriver>,
    pub console: Arc<console::ConsoleDriver>,
    pub vsock: Arc<vsock::VsockDriver>,
    pub jit: Arc<jit::JitDriver>,
    /// WASI preview1 context (moved into the Store at start()).
    pub wasi: WasiP1Ctx,
    /// Console size in (cols, rows) — 80x24 default for headless.
    pub console_size: Arc<Mutex<(u16, u16)>>,
}

impl DriverState {
    pub fn new() -> Result<Self> {
        let mut builder = WasiCtxBuilder::new();
        builder.args(&["/init"]);
        let wasi = builder.build_p1();
        Ok(Self {
            block: Arc::new(block::BlockDriver::new()),
            console: Arc::new(console::ConsoleDriver::new()),
            vsock: Arc::new(vsock::VsockDriver::new()),
            jit: Arc::new(jit::JitDriver::new()),
            wasi,
            console_size: Arc::new(Mutex::new((80, 24))),
        })
    }
}

/// Build the `unkernel` module imports and add them to the linker.
pub fn build_unkernel_imports(linker: &mut wasmtime::Linker<DriverState>) -> Result<()> {
    // Core functions
    linker.func_wrap("unkernel", "wasm_switch_to", |_caller: wasmtime::Caller<'_, DriverState>, _next_cpu: u32| -> i32 {
        std::thread::yield_now();
        0
    })?;
    
    linker.func_wrap("unkernel", "wasm_snapshot_point", |_caller: wasmtime::Caller<'_, DriverState>, _point: u32| -> i32 {
        0
    })?;
    
    linker.func_wrap("unkernel", "wasm_dump_stacktrace", |_caller: wasmtime::Caller<'_, DriverState>, _addr: u32| -> i32 {
        tracing::debug!("Guest requested stacktrace dump at addr {}", _addr);
        0
    })?;
    
    // Console
    linker.func_wrap("unkernel", "wasm_driver_console_size", |caller: wasmtime::Caller<'_, DriverState>| -> u32 {
        let state = caller.data();
        let size = state.console_size.lock().unwrap();
        (size.0 as u32) | ((size.1 as u32) << 16)
    })?;
    
    // Block device
    block::register_imports(linker)?;
    
    // vsock
    vsock::register_imports(linker)?;
    
    // JIT
    jit::register_imports(linker)?;
    
    // Stub drivers (headless — no display/sound/input/network/virtio/shm)
    register_stub_imports(linker)?;
    
    Ok(())
}

/// Register stub implementations for drivers not needed in headless mode.
fn register_stub_imports(linker: &mut wasmtime::Linker<DriverState>) -> Result<()> {
    // Display (framebuffer) — no-op, return ENODEV (-19)
    linker.func_wrap("unkernel", "wasm_driver_fb_init", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _mem: u32| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_fb_mode", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _mode: u32| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_fb_attach", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _mem: u32| -> i32 { -19 })?;
    
    // VirtIO — no-op
    linker.func_wrap("unkernel", "wasm_driver_virtio_init", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_virtio_features", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _idx: u32| -> u64 { 0 })?;
    linker.func_wrap("unkernel", "wasm_driver_virtio_set_features", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _features: u64| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_virtio_config", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _off: u32, _buf: u64, _len: u32, _extra: u32| -> () { })?;
    linker.func_wrap("unkernel", "wasm_driver_virtio_status", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _typ: u32| -> () { })?;
    linker.func_wrap("unkernel", "wasm_driver_virtio_queue_max", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _idx: u32| -> i32 { 0 })?;
    linker.func_wrap("unkernel", "wasm_driver_virtio_queue_set", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _idx: u32, _flags: u32, _addr: u64, _len: u64, _extra: u64| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_virtio_interrupt", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32| -> i32 { 0 })?;
    linker.func_wrap("unkernel", "wasm_driver_virtio_notify", |_c: wasmtime::Caller<'_, DriverState>, _dev: u32, _idx: u32| -> i32 { 0 })?;
    
    // Shared memory — no-op
    linker.func_wrap("unkernel", "wasm_driver_shm_init", |_c: wasmtime::Caller<'_, DriverState>| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_shm_request", |_c: wasmtime::Caller<'_, DriverState>, _id: u64, _size: u64| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_shm_reply", |_c: wasmtime::Caller<'_, DriverState>, _id: u64, _addr: u64| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_shm_detach", |_c: wasmtime::Caller<'_, DriverState>, _id: u64| -> i32 { 0 })?;
    linker.func_wrap("unkernel", "wasm_driver_shm_attach", |_c: wasmtime::Caller<'_, DriverState>, _id: u64| -> u64 { 0 })?;
    
    // Network — no-op (use vsock instead)
    linker.func_wrap("unkernel", "wasm_driver_net_init", |_c: wasmtime::Caller<'_, DriverState>| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_net_rx_len", |_c: wasmtime::Caller<'_, DriverState>| -> u32 { 0 })?;
    linker.func_wrap("unkernel", "wasm_driver_net_recv", |_c: wasmtime::Caller<'_, DriverState>, _buf: u32, _max: u32| -> i32 { 0 })?;
    linker.func_wrap("unkernel", "wasm_driver_net_send", |_c: wasmtime::Caller<'_, DriverState>, _buf: u32, _len: u32| -> i32 { -19 })?;
    
    // Input — no-op (headless)
    linker.func_wrap("unkernel", "wasm_driver_input_init", |_c: wasmtime::Caller<'_, DriverState>| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_input_read", |_c: wasmtime::Caller<'_, DriverState>, _buf: u32, _max: u32| -> i32 { 0 })?;
    linker.func_wrap("unkernel", "wasm_driver_input_state", |_c: wasmtime::Caller<'_, DriverState>| -> u32 { 0 })?;
    
    // Sound — no-op (headless)
    linker.func_wrap("unkernel", "wasm_driver_sound_init", |_c: wasmtime::Caller<'_, DriverState>| -> i32 { -19 })?;
    linker.func_wrap("unkernel", "wasm_driver_sound_event", |_c: wasmtime::Caller<'_, DriverState>, _event: u32| -> i32 { 0 })?;
    linker.func_wrap("unkernel", "wasm_driver_sound_write", |_c: wasmtime::Caller<'_, DriverState>, _buf: u32, _len: u32| -> i32 { -19 })?;
    
    Ok(())
}
