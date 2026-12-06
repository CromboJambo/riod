//! VM lifecycle management for unkernel WASM VMs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use wasi_common::sync::WasiCtxBuilder;
use wasmtime::{Config, Engine, Linker, Module, Store};
use crate::drivers::{self, DriverState};
use crate::error::{Result, UnkernelError};

/// Configuration for creating a new VM.
#[derive(Debug, Clone)]
pub struct VmConfig {
    pub kernel_path: PathBuf,
    pub disk_path: Option<PathBuf>,
    pub memory_mib: u32,
    pub kernel_args: Vec<String>,
    pub preopen_dir: Option<PathBuf>,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            kernel_path: PathBuf::from("unkernel.wasm"),
            disk_path: None,
            memory_mib: 512,
            kernel_args: vec![],
            preopen_dir: None,
        }
    }
}

/// A running unkernel WASM VM.
pub struct UnkernelVm {
    pub id: uuid::Uuid,
    pub config: VmConfig,
    /// Shared driver state (accessible for console output, vsock I/O, etc.)
    pub driver_state: DriverState,
    store: Option<Store<DriverState>>,
    started: bool,
    destroyed: bool,
}

impl UnkernelVm {
    /// Create a new VM from configuration. Does not start it yet.
    pub fn create(config: VmConfig) -> Result<Self> {
        let mut driver_state = DriverState::new()?;
        
        // Set up WASI context with kernel args
        if let Some(dir) = &config.preopen_dir {
            if dir.exists() {
                // Note: WasiCtxBuilder doesn't support preopened_dir in sync mode easily.
                // We'll handle this via the wasi context directly if needed.
                tracing::warn!("preopen_dir not yet supported in sync WASI mode");
            }
        }
        
        if let Some(disk_path) = &config.disk_path {
            if disk_path.exists() {
                driver_state.block.add_device(disk_path, false)?;
            } else {
                tracing::warn!("Disk path {} does not exist", disk_path.display());
            }
        }
        
        let id = uuid::Uuid::new_v4();
        Ok(Self {
            id,
            config,
            driver_state,
            store: None,
            started: false,
            destroyed: false,
        })
    }

    /// Start the VM (boot the Linux kernel).
    pub fn start(&mut self) -> Result<()> {
        if self.started || self.destroyed {
            return Err(UnkernelError::VmNotRunning);
        }
        
        tracing::info!("Starting unkernel VM {} with {} MiB memory", self.id, self.config.memory_mib);
        
        let mut config = Config::default();
        config.wasm_memory64(true);
        config.wasm_simd(true);
        config.cranelift_opt_level(wasmtime::OptLevel::SpeedAndSize);
        
        let engine = Engine::new(&config)?;
        
        // Move driver_state into the store
        let mut store = Store::new(&engine, self.driver_state.clone());
        
        let module = Module::from_file(&engine, &self.config.kernel_path)
            .map_err(|e| UnkernelError::BootFailed(format!("Failed to load kernel WASM: {}", e)))?;
        
        let mut linker = Linker::<DriverState>::new(&engine);
        
        // Add WASI imports — closure extracts WasiCtx from DriverState
        wasi_common::sync::add_to_linker(&mut linker, |state| &mut state.wasi)?;
        
        // Add unkernel custom imports
        drivers::build_unkernel_imports(&mut linker)?;
        
        tracing::info!("Instantiating VM {}...", self.id);
        let instance = linker.instantiate(&mut store, &module)
            .map_err(|e| UnkernelError::BootFailed(format!("Failed to instantiate kernel: {}", e)))?;
        
        let start_func = instance.get_typed_func::<(), ()>(&mut store, "_start")
            .or_else(|_| instance.get_typed_func::<(), ()>(&mut store, "start"));
        
        match start_func {
            Ok(func) => {
                tracing::info!("Booting Linux kernel in WASM...");
                if let Err(e) = func.call(&mut store, ()) {
                    return Err(UnkernelError::BootFailed(format!("Kernel boot failed: {:?}", e)));
                }
            }
            Err(_) => {
                return Err(UnkernelError::BootFailed("No _start or start function found".into()));
            }
        }
        
        self.store = Some(store);
        self.started = true;
        tracing::info!("VM {} started successfully", self.id);
        Ok(())
    }

    /// Execute a command in the guest and return output.
    pub fn exec(&mut self, command: &str) -> Result<String> {
        if !self.started || self.destroyed {
            return Err(UnkernelError::VmNotRunning);
        }
        
        let cmd = format!("{}
", command);
        self.driver_state.console.inject_input(cmd.as_bytes());
        
        tracing::warn!("exec() not fully implemented yet — use vsock for structured commands");
        Ok(String::new())
    }

    /// Get VM statistics.
    pub fn stats(&self) -> Result<VmStats> {
        if self.destroyed {
            return Err(UnkernelError::VmNotFound);
        }
        Ok(VmStats {
            id: self.id,
            running: self.started && !self.destroyed,
            vsock_rx_packets: 0,
            vsock_tx_packets: 0,
        })
    }

    /// Destroy the VM and release resources.
    pub fn destroy(&mut self) -> Result<()> {
        if self.destroyed {
            return Ok(());
        }
        
        tracing::info!("Destroying VM {}", self.id);
        self.started = false;
        self.destroyed = true;
        self.store = None; // Drop store, releasing WASM memory
        Ok(())
    }
}

/// VM statistics.
#[derive(Debug, Clone)]
pub struct VmStats {
    pub id: uuid::Uuid,
    pub running: bool,
    pub vsock_rx_packets: u64,
    pub vsock_tx_packets: u64,
}
