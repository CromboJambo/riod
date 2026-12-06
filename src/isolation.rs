//! Unkernel workload isolation client (Phase 3.7).
//!
//! Communicates with the riod-unkernel-sidecar daemon over Unix socket
//! using JSON-RPC 2.0. Provides VM lifecycle management for untrusted
//! or I/O-bound workloads that need stronger isolation than cgroups alone.
//!
//! Architecture:
//!   riod (Rust) ──Unix socket──► sidecar (Node.js) ──WASM──► Linux kernel
//!
//! The sidecar manages the actual unkernel VMs. This module is a thin
//! client that translates riod's isolation decisions into sidecar RPC calls.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Error types for the unkernel isolation client.
#[derive(Debug, Error)]
pub enum IsolationError {
    #[error("failed to connect to sidecar at {0}: {1}")]
    ConnectFailed(String, String),

    #[error("sidecar RPC error (code {code}): {message}")]
    RpcError { code: i32, message: String },

    #[error("sidecar not responding")]
    NoResponse,

    #[error("IO error communicating with sidecar: {0}")]
    Io(String),

    #[error("JSON serialization error: {0}")]
    Json(String),

    #[error("VM not found: {0}")]
   VmNotFound(String),
}

/// Configuration for the unkernel isolation client.
#[derive(Debug, Clone)]
pub struct UnkernelConfig {
    /// Path to the sidecar's Unix socket.
    pub socket_path: PathBuf,
    /// Default distro for new VMs.
    pub default_distro: String,
    /// Default memory allocation per VM in MiB.
    pub default_memory_mib: u32,
    /// Default CPU count per VM.
    pub default_cpus: u8,
    /// Default execution timeout in seconds.
    pub default_timeout_secs: u64,
}

impl Default for UnkernelConfig {
    fn default() -> Self {
        Self {
            socket_path: PathBuf::from("/run/riod-unkernel.sock"),
            default_distro: "alpine".to_string(),
            default_memory_mib: 512,
            default_cpus: 2,
            default_timeout_secs: 1800,
        }
    }
}

/// Result of executing a command inside an unkernel VM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

/// Information about a running unkernel VM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnkernelVmInfo {
    pub id: String,
    pub workload_id: String,
    pub state: String,
    pub age_secs: u64,
    pub distro: String,
    pub memory_mib: u32,
    pub cpus: u8,
}

/// Statistics for a running unkernel VM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnkernelVmStats {
    pub id: String,
    pub workload_id: String,
    pub state: String,
    pub uptime_secs: u64,
    pub memory_mib_requested: u32,
    pub cpus_requested: u8,
}

/// Client for the riod-unkernel-sidecar daemon.
///
/// Each method opens a new Unix socket connection, sends a JSON-RPC request,
/// and waits for the response. This is simple and robust — no connection
/// pooling needed at current scale.
pub struct UnkernelClient {
    config: UnkernelConfig,
    request_id: AtomicU64,
}

impl UnkernelClient {
    /// Create a new client with the given configuration.
    pub fn new(config: UnkernelConfig) -> Self {
        Self {
            config,
            request_id: AtomicU64::new(0),
        }
    }

    /// Create a client with default configuration.
    pub fn default() -> Self {
        Self::new(UnkernelConfig::default())
    }

    /// Generate the next unique request ID.
    fn next_id(&self) -> u64 {
        self.request_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Send a JSON-RPC request to the sidecar and return the result.
    async fn rpc_call(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, IsolationError> {
        let id = self.next_id();
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params.unwrap_or(Value::Null),
        });

        let socket_path = self.config.socket_path.to_string_lossy().to_string();
        let mut stream = UnixStream::connect(&socket_path)
            .await
            .map_err(|e| IsolationError::ConnectFailed(socket_path.clone(), e.to_string()))?;

        let request_line = format!("{}\n", request);
        stream
            .write_all(request_line.as_bytes())
            .await
            .map_err(|e| IsolationError::Io(e.to_string()))?;

        // Read response
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .await
            .map_err(|e| IsolationError::Io(e.to_string()))?;

        if line.trim().is_empty() {
            return Err(IsolationError::NoResponse);
        }

        let response: serde_json::Value =
            serde_json::from_str(line.trim()).map_err(|e| IsolationError::Json(e.to_string()))?;

        // Check for RPC error
        if let Some(error) = response.get("error") {
            let code = error.get("code").and_then(|c| c.as_i64()).unwrap_or(-1) as i32;
            let message = error
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown error")
                .to_string();
            return Err(IsolationError::RpcError { code, message });
        }

        Ok(response.get("result").cloned().unwrap_or(serde_json::Value::Null))
    }

    /// Check if the sidecar is reachable.
    pub async fn ping(&self) -> Result<bool, IsolationError> {
        let result = self.rpc_call("sidecar.ping", None).await?;
        Ok(result.get("status").and_then(|s| s.as_str()) == Some("ok"))
    }

    /// Create a new unkernel VM instance for a workload.
    pub async fn create_vm(
        &self,
        workload_id: &str,
        options: Option<CreateVmOptions>,
    ) -> Result<String, IsolationError> {
        let opts = options.unwrap_or_default();
        let params = serde_json::json!({
            "workload_id": workload_id,
            "distro": opts.distro.unwrap_or_else(|| self.config.default_distro.clone()),
            "memory_mib": opts.memory_mib.unwrap_or(self.config.default_memory_mib),
            "cpus": opts.cpus.unwrap_or(self.config.default_cpus),
            "mounts": opts.mounts,
        });

        let result = self.rpc_call("vm.create", Some(params)).await?;
        let vm_id = result
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| IsolationError::Json("missing vm id in response".into()))?;

        tracing::info!(vm_id = %vm_id, workload_id = %workload_id, "Created unkernel VM");
        Ok(vm_id.to_string())
    }

    /// Execute a command inside an unkernel VM.
    pub async fn exec(
        &self,
        vm_id: &str,
        command: &str,
        args: &[String],
        options: Option<ExecOptions>,
    ) -> Result<ExecResult, IsolationError> {
        let opts = options.unwrap_or_default();
        let params = serde_json::json!({
            "vm_id": vm_id,
            "command": command,
            "args": args,
            "env": opts.env,
            "timeout_secs": opts.timeout_secs.unwrap_or(self.config.default_timeout_secs),
        });

        let result = self.rpc_call("vm.exec", Some(params)).await?;

        Ok(ExecResult {
            exit_code: result.get("exit_code").and_then(|v| v.as_i64()).unwrap_or(1) as i32,
            stdout: result.get("stdout").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            stderr: result.get("stderr").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            duration_ms: result.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0),
        })
    }

    /// Get statistics for a running VM.
    pub async fn stats(&self, vm_id: &str) -> Result<UnkernelVmStats, IsolationError> {
        let params = serde_json::json!({"vm_id": vm_id});
        let result = self.rpc_call("vm.stats", Some(params)).await?;

        Ok(UnkernelVmStats {
            id: result.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            workload_id: result
                .get("workload_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            state: result.get("state").and_then(|v| v.as_str()).unwrap_or("unknown").to_string(),
            uptime_secs: result.get("uptime_secs").and_then(|v| v.as_u64()).unwrap_or(0),
            memory_mib_requested: result
                .get("memory_mib_requested")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            cpus_requested: result.get("cpus_requested").and_then(|v| v.as_u64()).unwrap_or(0) as u8,
        })
    }

    /// List all running VMs.
    pub async fn list_vms(&self) -> Result<Vec<UnkernelVmInfo>, IsolationError> {
        let result = self.rpc_call("vm.list", None).await?;

        let vms_array = result
            .get("vms")
            .and_then(|v| v.as_array())
            .ok_or_else(|| IsolationError::Json("missing vms array in response".into()))?;

        let mut vms = Vec::new();
        for vm_val in vms_array {
            if let Some(vm) = serde_json::from_value::<UnkernelVmInfo>(vm_val.clone()).ok() {
                vms.push(vm);
            }
        }
        Ok(vms)
    }

    /// Destroy a VM.
    pub async fn destroy_vm(&self, vm_id: &str, keep_disk: bool) -> Result<(), IsolationError> {
        let params = serde_json::json!({
            "vm_id": vm_id,
            "keep_disk": keep_disk,
        });

        self.rpc_call("vm.destroy", Some(params)).await?;
        tracing::info!(vm_id = %vm_id, keep_disk = keep_disk, "Destroyed unkernel VM");
        Ok(())
    }
}

/// Options for creating a new VM.
#[derive(Debug, Clone, Default)]
pub struct CreateVmOptions {
    /// Linux distribution (default: from config).
    pub distro: Option<String>,
    /// Memory allocation in MiB (default: from config).
    pub memory_mib: Option<u32>,
    /// CPU count (default: from config).
    pub cpus: Option<u8>,
    /// Host filesystem mounts.
    pub mounts: Option<serde_json::Value>,
}

/// Options for executing a command in a VM.
#[derive(Debug, Clone, Default)]
pub struct ExecOptions {
    /// Environment variables to set before execution.
    pub env: Option<std::collections::HashMap<String, String>>,
    /// Execution timeout in seconds (default: from config).
    pub timeout_secs: Option<u64>,
}

/// Isolation decision for a workload.
pub enum IsolationDecision {
    /// Run on host with cgroup limits (CPU-heavy, trusted workloads).
    HostCgroups,
    /// Run in an unkernel VM (I/O-bound or untrusted workloads).
    UnkernelVm,
}

/// Determine the appropriate isolation strategy for a workload.
pub fn decide_isolation(
    cpu_bound: bool,
    io_bound: bool,
    trusted_code: bool,
) -> IsolationDecision {
    if !trusted_code || io_bound {
        IsolationDecision::UnkernelVm
    } else if cpu_bound {
        // CPU-heavy workloads benefit from native execution
        IsolationDecision::HostCgroups
    } else {
        // Default: cgroups for simplicity
        IsolationDecision::HostCgroups
    }
}


