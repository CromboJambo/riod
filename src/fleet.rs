// riod fleet coordination client (Phase 3.6)
// Handles registration, status reporting, and deregistration with crabjar-conductor.
// Design: conductor as coordinator, not executor — riod still owns local allocation.

use crate::observe::{GpuInfo, ResourceSnapshot};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use thiserror::Error;

/// Errors from fleet coordination operations.
#[derive(Debug, Error)]
pub enum FleetError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Conductor returned error {code}: {message}")]
    ConductorError { code: u16, message: String },
    #[error("Not registered with conductor")]
    NotRegistered,
    #[error("Invalid conductor URL: {0}")]
    InvalidUrl(String),
}

/// Hardware inventory reported at registration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareInventory {
    pub gpus: Vec<GpuRegistration>,
    pub total_ram_mb: u64,
    pub cpu_cores: usize,
}

/// GPU info for registration (static hardware description).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuRegistration {
    pub index: u32,
    pub name: String,
    pub vram_mb: u64,
}

impl From<&GpuInfo> for GpuRegistration {
    fn from(gpu: &GpuInfo) -> Self {
        Self {
            index: gpu.index,
            name: gpu.name.clone(),
            vram_mb: gpu.vram_total_mb,
        }
    }
}

/// Dream configuration reported at registration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DreamConfigReport {
    pub enabled: bool,
    pub idle_threshold_mins: u64,
    pub max_cycle_duration_mins: u64,
    pub cooldown_mins: u64,
}

/// Payload sent to POST /api/fleet/register.
#[derive(Debug, Clone, Serialize)]
pub struct RegistrationPayload {
    pub node_id: String,
    pub hostname: String,
    pub riod_version: String,
    pub socket_path: String,
    pub hardware: HardwareInventory,
    pub dream_config: DreamConfigReport,
    pub last_seen: DateTime<Utc>,
}

/// Current capacity for fleet status reporting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCapacity {
    pub gpu_slots_free: usize,
    pub gpu_mem_mib_free: u64,
    pub ram_mib_free: u64,
    pub cpu_cores_free: f32,
}

/// Payload sent to PUT /api/fleet/{node_id}/status (periodic).
#[derive(Debug, Clone, Serialize)]
pub struct FleetStatus {
    pub node_id: String,
    pub timestamp: DateTime<Utc>,
    pub state: String, // "idle" | "active" | "dreaming"
    pub current_dream_cycle_id: Option<String>,
    pub capacity: FleetCapacity,
    pub active_allocations: usize,
    pub dream_allocations: usize,
}

/// Response from conductor for registration.
#[derive(Debug, Clone, Deserialize)]
pub struct RegistrationResponse {
    pub success: bool,
    #[serde(default)]
    pub message: String,
}

/// Fleet coordination client.
/// Handles registration, status reporting, and deregistration with crabjar-conductor.
pub struct FleetClient {
    conductor_url: String,
    node_id: String,
    http_client: reqwest::Client,
    report_interval: Duration,
    registered: bool,
}

impl FleetClient {
    /// Create a new fleet client.
    pub fn new(conductor_url: String, node_id: String) -> Self {
        let conductor_url = conductor_url.trim_end_matches('/').to_string();
        Self {
            http_client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
            report_interval: Duration::from_secs(60),
            registered: false,
            conductor_url,
            node_id,
        }
    }

    /// Set the status report interval.
    pub fn with_report_interval(mut self, interval: Duration) -> Self {
        self.report_interval = interval;
        self
    }

    /// Get the node ID.
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// Get the report interval.
    pub fn report_interval(&self) -> Duration {
        self.report_interval
    }

    /// Check if this client is registered with the conductor.
    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// Register this riod instance with the conductor.
    pub async fn register(&mut self, payload: &RegistrationPayload) -> Result<(), FleetError> {
        let url = format!("{}/api/fleet/register", self.conductor_url);
        tracing::info!(
            node_id = %self.node_id,
            conductor = %self.conductor_url,
            "registering with fleet conductor"
        );

        let resp = self.http_client.post(&url).json(payload).send().await?;
        let status = resp.status();

        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(FleetError::ConductorError {
                code: status.as_u16(),
                message: body,
            });
        }

        let reg_resp: RegistrationResponse = resp.json().await?;
        if !reg_resp.success {
            return Err(FleetError::ConductorError {
                code: 0,
                message: reg_resp.message,
            });
        }

        self.registered = true;
        tracing::info!(node_id = %self.node_id, "registered with fleet conductor");
        Ok(())
    }

    /// Send periodic status update to the conductor.
    pub async fn report_status(&self, status: &FleetStatus) -> Result<(), FleetError> {
        if !self.registered {
            return Err(FleetError::NotRegistered);
        }

        let url = format!("{}/api/fleet/{}/status", self.conductor_url, self.node_id);
        let resp = self.http_client.put(&url).json(status).send().await?;
        let status_code = resp.status();

        if !status_code.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(FleetError::ConductorError {
                code: status_code.as_u16(),
                message: body,
            });
        }

        Ok(())
    }

    /// Deregister from the conductor (clean shutdown).
    pub async fn deregister(&mut self) -> Result<(), FleetError> {
        if !self.registered {
            return Ok(());
        }

        let url = format!("{}/api/fleet/{}", self.conductor_url, self.node_id);
        tracing::info!(node_id = %self.node_id, "deregistering from fleet conductor");

        match self.http_client.delete(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                self.registered = false;
                tracing::info!(node_id = %self.node_id, "deregistered from fleet conductor");
                Ok(())
            }
            Ok(resp) => Err(FleetError::ConductorError {
                code: resp.status().as_u16(),
                message: resp.text().await.unwrap_or_default(),
            }),
            Err(e) => {
                tracing::warn!(error = %e, "failed to deregister from conductor (best-effort)");
                self.registered = false;
                Ok(()) // Deregistration is best-effort on shutdown
            }
        }
    }

    /// Check if the conductor is reachable.
    pub async fn ping(&self) -> bool {
        let url = format!("{}/api/fleet/status", self.conductor_url);
        match self.http_client.get(&url).send().await {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }
}

/// Compute fleet capacity from a resource snapshot and allocation counts.
pub fn compute_fleet_capacity(
    snapshot: &ResourceSnapshot,
    _active_allocations: usize,
    dream_allocations: usize,
) -> FleetCapacity {
    let gpu_slots_free = snapshot.gpus.len().saturating_sub(dream_allocations);
    let gpu_mem_mib_free: u64 = snapshot
        .gpus
        .iter()
        .map(|g| g.vram_total_mb.saturating_sub(g.vram_used_mb))
        .sum();
    let ram_mib_free = snapshot.ram_total_mb.saturating_sub(snapshot.ram_used_mb);
    let cpu_cores_free = 0.0; // CPU core count not tracked in snapshot yet

    FleetCapacity {
        gpu_slots_free,
        gpu_mem_mib_free,
        ram_mib_free,
        cpu_cores_free,
    }
}
