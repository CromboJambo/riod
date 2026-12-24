//! rIOd daemon entry point.
//!
//! Starts the resource observer loop and Unix socket server.
//! Designed to run under dinit supervision (no PID 1 responsibilities).

use chrono::Utc;
use clap::{Parser, Subcommand};
use riod::broker::ResourceBroker;
use riod::dream::{DreamConfig, DreamScheduler};
use riod::dream_tasks::DreamTaskRegistry;
use riod::fleet::{self, FleetClient};
use riod::guard_integration::GuardBridge;
use riod::isolation::UnkernelClient;
use riod::ledger::{EventLedger, LedgerConfig, LedgerEvent};
use riod::observe::{IdleDetector, ObserveConfig};
use riod::socket::{self};
use riod::state::ServerState;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::Arc;
use tokio::signal;

/// rIOd — System Resource Supervisor
#[derive(Parser, Debug)]
#[command(name = "riod", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the rIOd daemon (default)
    Daemon {
        /// Path to Unix socket for client API
        #[arg(long, default_value = "/run/riod.sock")]
        socket_path: PathBuf,

        /// Path to event ledger JSONL file
        #[arg(long, default_value = "/var/log/riod/events.jsonl")]
        ledger_path: PathBuf,

        /// Resource polling interval in seconds
        #[arg(long, default_value_t = 30)]
        poll_interval_s: u64,

        /// CPU usage threshold for idle detection (percent)
        #[arg(long, default_value_t = 5.0)]
        idle_cpu_percent: f32,

        /// GPU utilization threshold for idle detection (percent)
        #[arg(long, default_value_t = 10)]
        idle_gpu_percent: u8,

        /// Consecutive idle samples required to declare system idle
        #[arg(long, default_value_t = 20)]
        idle_sample_count: usize,

        /// Enable cgroup v2 enforcement for allocations (advisory if not set)
        #[arg(long)]
        cgroups: bool,

        /// Unix socket file permissions (octal, e.g. "777" or "660")
        #[arg(long, default_value = "777")]
        socket_perm: String,

        /// Path to TOML policy file for purpose-based authorization (Phase 2)
        #[arg(long)]
        policy_file: Option<PathBuf>,

        /// Enable dream cycles on sustained idle (Phase 3, default: off)
        #[arg(long)]
        dream_enabled: bool,

        /// Minimum sustained idle time before triggering a dream cycle in minutes (default: 120)
        #[arg(long, default_value_t = 120)]
        dream_idle_threshold_mins: u64,

        /// Maximum duration for a single dream cycle in minutes (default: 30)
        #[arg(long, default_value_t = 30)]
        dream_max_cycle_duration_mins: u64,

        /// Minimum interval between consecutive dream cycles in minutes (default: 240)
        #[arg(long, default_value_t = 240)]
        dream_cooldown_mins: u64,

        /// Path to unkernel-sidecar Unix socket for workload isolation (Phase 3.7).
        /// When set, riod will connect to the sidecar and route eligible workloads
        /// into isolated VMs. Default: /run/riod-unkernel.sock (disabled if not present).
        #[arg(long)]
        unkernel_sidecar: Option<PathBuf>,

        /// Conductor API URL for fleet coordination (Phase 3.6). Fleet features disabled unless set.
        /// Example: http://jambo:8091
        #[arg(long)]
        conductor_url: Option<String>,

        /// This node's identifier in the fleet (e.g., "ftw3", "lappy")
        #[arg(long, default_value = "local")]
        fleet_node_id: String,

        /// Fleet status report interval in seconds (default: 60)
        #[arg(long, default_value_t = 60)]
        fleet_report_interval_s: u64,
    },
    /// Generate default rIOd configuration files (/etc/riod)
    Init {
        /// Path to write the policy file (default: /etc/riod/policies.toml)
        #[arg(long)]
        policy: Option<PathBuf>,

        /// Directory to write service profiles into (default: /etc/riod/services)
        #[arg(long)]
        services_dir: Option<PathBuf>,
    },
    /// Query the event ledger directly (no daemon required)
    Ledger {
        #[command(subcommand)]
        action: LedgerAction,
    },
}

#[derive(Subcommand, Debug)]
enum LedgerAction {
    /// Show most recent N events
    Tail {
        /// Number of events to show
        #[arg(short, long, default_value_t = 20)]
        n: usize,
        /// Path to ledger file
        #[arg(long, default_value = "/var/log/riod/events.jsonl")]
        path: PathBuf,
    },
    /// Show ledger statistics
    Stats {
        /// Path to ledger file
        #[arg(long, default_value = "/var/log/riod/events.jsonl")]
        path: PathBuf,
    },
}

/// Daemon configuration (extracted from CLI args).
#[derive(Debug)]
struct DaemonConfig {
    socket_path: PathBuf,
    ledger_path: PathBuf,
    poll_interval_s: u64,
    idle_cpu_percent: f32,
    idle_gpu_percent: u8,
    idle_sample_count: usize,
    cgroups_enabled: bool,
    socket_perm: u32,
    policy_file: Option<PathBuf>,
    dream_enabled: bool,
    dream_idle_threshold_mins: u64,
    dream_max_cycle_duration_mins: u64,
    dream_cooldown_mins: u64,
    unkernel_sidecar: Option<PathBuf>,
    conductor_url: Option<String>,
    fleet_node_id: String,
    fleet_report_interval_s: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            socket_path: PathBuf::from("/run/riod.sock"),
            ledger_path: PathBuf::from("/var/log/riod/events.jsonl"),
            poll_interval_s: 30,
            idle_cpu_percent: 5.0,
            idle_gpu_percent: 10,
            idle_sample_count: 20,
            cgroups_enabled: false,
            socket_perm: 0o777,
            policy_file: Some(PathBuf::from("/etc/riod/policies.toml")),
            dream_enabled: false,
            dream_idle_threshold_mins: 120,
            dream_max_cycle_duration_mins: 30,
            dream_cooldown_mins: 240,
            unkernel_sidecar: None,
            conductor_url: None,
            fleet_node_id: "local".to_string(),
            fleet_report_interval_s: 60,
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize tracing (RUST_LOG=riod=debug for verbose)
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("riod=info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();

    match cli.command {
        Some(Command::Init {
            policy,
            services_dir,
        }) => {
            let policy_path = policy.unwrap_or_else(|| PathBuf::from("/etc/riod/policies.toml"));
            let services_dir = services_dir.unwrap_or_else(|| PathBuf::from("/etc/riod/services"));
            run_init(policy_path, services_dir)
        }
        Some(Command::Ledger { action }) => run_ledger_cli(action),
        Some(Command::Daemon {
            socket_path,
            ledger_path,
            poll_interval_s,
            idle_cpu_percent,
            idle_gpu_percent,
            idle_sample_count,
            cgroups,
            socket_perm,
            policy_file,
            dream_enabled,
            dream_idle_threshold_mins,
            dream_max_cycle_duration_mins,
            dream_cooldown_mins,
            unkernel_sidecar,
            conductor_url,
            fleet_node_id,
            fleet_report_interval_s,
        }) => {
            let socket_perm = u32::from_str_radix(&socket_perm, 8).unwrap_or(0o777);
            let config = DaemonConfig {
                socket_path,
                ledger_path,
                poll_interval_s,
                idle_cpu_percent,
                idle_gpu_percent,
                idle_sample_count,
                cgroups_enabled: cgroups,
                socket_perm,
                policy_file,
                dream_enabled,
                dream_idle_threshold_mins,
                dream_max_cycle_duration_mins,
                dream_cooldown_mins,
                unkernel_sidecar,
                conductor_url,
                fleet_node_id,
                fleet_report_interval_s,
            };
            run_daemon(config).await
        }
        None => run_daemon(DaemonConfig::default()).await,
    }
}

fn run_init(policy_path: PathBuf, services_dir: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = policy_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(&policy_path, riod::policy::DEFAULT_POLICY_TOML)?;
    std::fs::create_dir_all(&services_dir)?;
    for (name, content) in riod::services::default_service_profiles() {
        let path = services_dir.join(format!("{name}.toml"));
        std::fs::write(&path, content)?;
        println!("wrote {}", path.display());
    }
    println!("wrote {}", policy_path.display());
    Ok(())
}

fn run_ledger_cli(action: LedgerAction) -> Result<(), Box<dyn std::error::Error>> {
    match action {
        LedgerAction::Tail { n, path } => {
            let config = LedgerConfig {
                path: path.clone(),
                retention_days: 30,
            };
            let ledger = EventLedger::open(config)?;
            let events = ledger.tail(n)?;
            for event in &events {
                println!(
                    "{} {} {}",
                    event.timestamp.format("%Y-%m-%dT%H:%M:%SZ"),
                    event.id,
                    serde_json::to_string(&event.event)?
                );
            }
            Ok(())
        }
        LedgerAction::Stats { path } => {
            let config = LedgerConfig {
                path: path.clone(),
                retention_days: 30,
            };
            let ledger = EventLedger::open(config)?;
            let count = ledger.entry_count()?;
            println!("entries: {}", count);
            println!("path: {}", path.display());
            Ok(())
        }
    }
}

async fn run_daemon(config: DaemonConfig) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        git_sha = env!("RIOD_GIT_SHA"),
        build_date = env!("RIOD_BUILD_DATE"),
        socket = %config.socket_path.display(),
        ledger = %config.ledger_path.display(),
        poll_interval_s = config.poll_interval_s,
        "starting rIOd daemon"
    );

    // Initialize components
    let observe_config = ObserveConfig {
        idle_cpu_percent: config.idle_cpu_percent,
        idle_gpu_percent: config.idle_gpu_percent,
        idle_sample_count: config.idle_sample_count,
    };

    let mut detector = IdleDetector::new(observe_config);
    let ledger = EventLedger::open(LedgerConfig {
        path: config.ledger_path.clone(),
        retention_days: 30,
    })?;

    // Do an initial resource poll to get hardware inventory for the broker
    let initial_snapshot = detector.poll();
    let (gpus, total_ram_mb) = match &initial_snapshot {
        Ok(snap) => (snap.gpus.clone(), snap.ram_total_mb),
        Err(e) => {
            tracing::warn!(error = %e, "initial resource poll failed, broker will have empty inventory");
            (vec![], 0u64)
        }
    };
    let mut broker = ResourceBroker::new(gpus, total_ram_mb);
    if config.cgroups_enabled {
        tracing::info!("cgroup v2 enforcement enabled");
        broker.enable_cgroups();
    } else {
        tracing::info!("cgroup enforcement disabled (advisory mode)");
    }

    // Initialize policy engine (Phase 2)
    let mut policy_engine = riod::policy::PolicyEngine::new();
    if let Some(ref policy_path) = config.policy_file {
        match policy_engine.load_from_file(policy_path) {
            Ok(count) => tracing::info!(path = %policy_path.display(), count, "policy file loaded"),
            Err(e) => {
                tracing::warn!(error = %e, path = %policy_path.display(), "failed to load policy file, running without policies")
            }
        }
    } else {
        tracing::info!(
            "no policy file specified, intent declarations will be denied (no matching policy)"
        );
    }

    // Wrap in mutexes for shared access between observer loop and socket server
    let detector_mutex = std::sync::Mutex::new(detector);
    let ledger_mutex = std::sync::Mutex::new(ledger);
    let broker_mutex = std::sync::Mutex::new(broker);
    let policy_mutex = std::sync::Mutex::new(policy_engine);

    // Initialize dream scheduler (Phase 3)
    let dream_config = DreamConfig {
        enabled: config.dream_enabled,
        idle_threshold_mins: config.dream_idle_threshold_mins,
        max_cycle_duration_mins: config.dream_max_cycle_duration_mins,
        cooldown_mins: config.dream_cooldown_mins,
    };
    let dream_scheduler = DreamScheduler::new(dream_config);
    let dream_mutex = std::sync::Mutex::new(dream_scheduler);
    if config.dream_enabled {
        tracing::info!(
            threshold_mins = config.dream_idle_threshold_mins,
            max_cycle_mins = config.dream_max_cycle_duration_mins,
            cooldown_mins = config.dream_cooldown_mins,
            "dream scheduler enabled"
        );
    }

    // Initialize dream task registry (Phase 3)
    let dream_tasks = DreamTaskRegistry::new();
    let dream_tasks_mutex = std::sync::Mutex::new(dream_tasks);

    // Initialize unkernel isolation client (Phase 3.7)
    // Connection is lazy — the client connects on first RPC call.
    let isolation_client = match &config.unkernel_sidecar {
        Some(socket_path) => {
            if socket_path.exists() {
                let config = riod::isolation::UnkernelConfig {
                    socket_path: socket_path.clone(),
                    ..Default::default()
                };
                tracing::info!(
                    socket = %socket_path.display(),
                    "unkernel isolation client configured"
                );
                Some(UnkernelClient::new(config))
            } else {
                tracing::warn!(
                    socket = %socket_path.display(),
                    "unkernel sidecar socket not found, isolation disabled"
                );
                None
            }
        }
        None => {
            // Check default path
            let default_path = PathBuf::from("/run/riod-unkernel.sock");
            if default_path.exists() {
                let config = riod::isolation::UnkernelConfig {
                    socket_path: default_path.clone(),
                    ..Default::default()
                };
                tracing::info!("unkernel isolation client configured (default path)");
                Some(UnkernelClient::new(config))
            } else {
                None
            }
        }
    };

    // Initialize fleet coordination client (Phase 3.6)
    let fleet_client = match &config.conductor_url {
        Some(url) => {
            let mut client = FleetClient::new(
                url.clone(),
                config.fleet_node_id.clone(),
            )
            .with_report_interval(std::time::Duration::from_secs(config.fleet_report_interval_s));

            // Register with conductor (best-effort — daemon works standalone)
            let hostname = std::fs::read_to_string("/etc/hostname")
                .unwrap_or_else(|_| "unknown".to_string())
                .trim()
                .to_string();
            let registration = match &initial_snapshot {
                Ok(snap) => fleet::RegistrationPayload {
                    node_id: config.fleet_node_id.clone(),
                    hostname,
                    riod_version: env!("CARGO_PKG_VERSION").to_string(),
                    socket_path: config.socket_path.to_string_lossy().to_string(),
                    hardware: fleet::HardwareInventory {
                        gpus: snap.gpus.iter().map(fleet::GpuRegistration::from).collect(),
                        total_ram_mb: snap.ram_total_mb,
                        cpu_cores: 0, // Not tracked in snapshot yet
                    },
                    dream_config: fleet::DreamConfigReport {
                        enabled: config.dream_enabled,
                        idle_threshold_mins: config.dream_idle_threshold_mins,
                        max_cycle_duration_mins: config.dream_max_cycle_duration_mins,
                        cooldown_mins: config.dream_cooldown_mins,
                    },
                    last_seen: chrono::Utc::now(),
                },
                Err(_) => {
                    tracing::warn!("initial snapshot unavailable, registering with empty hardware inventory");
                    fleet::RegistrationPayload {
                        node_id: config.fleet_node_id.clone(),
                        hostname,
                        riod_version: env!("CARGO_PKG_VERSION").to_string(),
                        socket_path: config.socket_path.to_string_lossy().to_string(),
                        hardware: fleet::HardwareInventory { gpus: vec![], total_ram_mb: 0, cpu_cores: 0 },
                        dream_config: fleet::DreamConfigReport {
                            enabled: config.dream_enabled,
                            idle_threshold_mins: config.dream_idle_threshold_mins,
                            max_cycle_duration_mins: config.dream_max_cycle_duration_mins,
                            cooldown_mins: config.dream_cooldown_mins,
                        },
                        last_seen: chrono::Utc::now(),
                    }
                }
            };

            match client.register(&registration).await {
                Ok(()) => tracing::info!(conductor = %url, "registered with fleet conductor"),
                Err(e) => tracing::warn!(error = %e, conductor = %url, "failed to register with conductor (fleet features disabled, daemon continues standalone)"),
            }

            Some(std::sync::Arc::new(tokio::sync::Mutex::new(client)))
        }
        None => {
            tracing::info!("no conductor URL configured, fleet coordination disabled");
            None
        }
    };

    // Log daemon start event
    {
        let mut ledger = ledger_mutex.lock().unwrap();
        ledger.append(LedgerEvent::DaemonStarted {
            version: env!("CARGO_PKG_VERSION").to_string(),
            socket_path: config.socket_path.to_string_lossy().to_string(),
            ledger_path: config.ledger_path.to_string_lossy().to_string(),
            poll_interval_s: config.poll_interval_s,
        })?;
    }

    let started_at = Utc::now();
    let state = Arc::new(ServerState {
        detector: detector_mutex,
        ledger: ledger_mutex,
        broker: broker_mutex,
        policy_engine: policy_mutex,
        guard_bridge: Mutex::new(GuardBridge::new()),
        dream_scheduler: dream_mutex,
        dream_tasks: dream_tasks_mutex,
        isolation_client,
        fleet_client,
        started_at,
        poll_interval_s: config.poll_interval_s,
    });

    // Validate that registered handlers match the API contract (fail fast at startup)
    {
        let contract = riod::contract::ApiContract::current();
        let handlers = socket::supported_methods();
        let issues = contract.validate_handlers(&handlers);
        if !issues.is_empty() {
            for issue in &issues {
                tracing::error!("contract validation: {}", issue);
            }
            return Err(format!(
                "API contract validation failed with {} issue(s). \
                 Fix the mismatch between contract.rs and socket.rs handlers.",
                issues.len()
            )
            .into());
        }
        tracing::info!(
            methods = handlers.len(),
            version = %contract.version,
            "API contract validated: all handlers match declared methods"
        );
    }

    // Spawn the resource observer loop
    let observer_state = Arc::clone(&state);
    let poll_interval = config.poll_interval_s;
    let observer_handle = tokio::spawn(async move {
        run_observer_loop(observer_state, poll_interval).await;
    });

    // Spawn the stale allocation reclamation task (checks every 30s)
    let reclaim_state = Arc::clone(&state);
    let reclaim_handle = tokio::spawn(async move {
        run_reclaim_loop(reclaim_state).await;
    });

    // Spawn fleet status reporting loop (Phase 3.6)
    if state.fleet_client.is_some() {
        let fleet_state = Arc::clone(&state);
        let report_interval_s = config.fleet_report_interval_s;
        tokio::spawn(async move {
            run_fleet_report_loop(fleet_state, report_interval_s).await;
        });
    }

    // Spawn the socket server
    let socket_state = Arc::clone(&state);
    let socket_path_clone = config.socket_path.clone();
    let socket_perm = config.socket_perm;
    let socket_handle = tokio::spawn(async move {
        if let Err(e) = socket::serve(socket_path_clone, socket_perm, socket_state).await {
            tracing::error!(error = %e, "socket server failed");
        }
    });

    // Wait for shutdown signal (SIGTERM/SIGINT from dinit)
    shutdown_signal().await;

    tracing::info!("shutdown signal received, stopping daemon");

    // Log daemon stop event
    {
        let mut ledger = state.ledger.lock().unwrap();
        let _ = ledger.append(LedgerEvent::DaemonStopped {
            reason: "shutdown signal".to_string(),
        });
    }

    // Deregister from fleet conductor (best-effort)
    if let Some(fleet) = &state.fleet_client {
        let mut client = fleet.lock().await;
            let _ = client.deregister().await;
    }

    // Cancel background tasks
    observer_handle.abort();
    reclaim_handle.abort();
    socket_handle.abort();

    // Clean up socket file
    let _ = std::fs::remove_file(&config.socket_path);

    tracing::info!("riod daemon stopped");
    Ok(())
}

/// The resource observation loop. Polls resources at the configured interval
/// and logs snapshots to the event ledger.
async fn run_observer_loop(state: Arc<ServerState>, interval_s: u64) {
    let mut last_idle_state = false;

    loop {
        tokio::time::sleep(tokio::time::Duration::from_secs(interval_s)).await;

        // Poll resources (synchronous, short-lived lock)
        let snapshot_result = {
            let mut detector = state.detector.lock().unwrap();
            detector.poll()
        };

        match snapshot_result {
            Ok(snapshot) => {
                // Log resource snapshot to ledger
                {
                    let mut ledger = state.ledger.lock().unwrap();
                    if let Err(e) = ledger.append(LedgerEvent::ResourceSnapshot {
                        data: serde_json::to_value(&snapshot).unwrap_or_default(),
                    }) {
                        tracing::warn!(error = %e, "failed to log resource snapshot");
                    }
                }

                // Detect idle state transitions
                let is_idle = {
                    let detector = state.detector.lock().unwrap();
                    detector.is_system_idle
                };

                if is_idle != last_idle_state {
                    last_idle_state = is_idle;
                    let mut ledger = state.ledger.lock().unwrap();
                    if is_idle {
                        let idle_since = {
                            let detector = state.detector.lock().unwrap();
                            detector.idle_since.unwrap_or(Utc::now())
                        };
                        let gpu_utils: Vec<u8> = snapshot
                            .gpus
                            .iter()
                            .map(|g| g.utilization_percent)
                            .collect();
                        if let Err(e) = ledger.append(LedgerEvent::IdleDetected {
                            idle_since,
                            cpu_percent: snapshot.cpu_usage_percent,
                            gpu_utilization: gpu_utils,
                        }) {
                            tracing::warn!(error = %e, "failed to log idle detection");
                        }
                    } else {
                        if let Err(e) = ledger.append(LedgerEvent::IdleEnded {
                            idle_duration_secs: 0,
                            trigger: "activity resumed".to_string(),
                        }) {
                            tracing::warn!(error = %e, "failed to log idle end");
                        }
                    }
                }

                tracing::debug!(
                    cpu = snapshot.cpu_usage_percent,
                    ram_mb = snapshot.ram_used_mb,
                    gpus = snapshot.gpus.len(),
                    idle = is_idle,
                    "resource snapshot"
                );

                // Update dream scheduler (Phase 3)
                update_dream_scheduler(&state).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "resource polling failed");
            }
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => tracing::info!("received Ctrl+C"),
        _ = terminate => tracing::info!("received SIGTERM"),
    }
}

/// Background task that periodically reclaims expired/stale allocations
/// and tracks allocation activity based on observed GPU utilization.
async fn run_reclaim_loop(state: Arc<ServerState>) {
    let thresholds = riod::broker::AvailabilityThresholds::default();

    loop {
        tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;

        // Track allocation activity: update last_activity_at for allocations
        // whose GPUs show actual utilization above the idle threshold. This is
        // objective evidence of work, independent of client heartbeats.
        let snapshot = state.detector.lock().unwrap().latest_snapshot().cloned();
        if let Some(snap) = snapshot {
            let activity_updated = {
                let mut broker = state.broker.lock().unwrap();
                broker.update_allocation_activity(&snap, &thresholds)
            };
            if activity_updated > 0 {
                tracing::debug!(
                    count = activity_updated,
                    "updated allocation activity from observed GPU usage"
                );
            }
        }

        // Reclaim expired allocations (TTL elapsed without heartbeat)
        let reclaimed = {
            let mut broker = state.broker.lock().unwrap();
            let mut ledger = state.ledger.lock().unwrap();
            broker.reclaim_expired(&mut ledger)
        };

        if reclaimed > 0 {
            tracing::info!(count = reclaimed, "reclaimed stale allocations");
        }
    }
}

/// Update the dream scheduler with the current idle state.
/// Called after each resource poll in the observer loop.
async fn update_dream_scheduler(state: &Arc<ServerState>) {
    // Get current idle state and idle_since from detector
    let (is_idle, idle_since) = {
        let detector = state.detector.lock().unwrap();
        (detector.is_system_idle, detector.idle_since)
    };

    let now = Utc::now();

    // Update dream scheduler (may produce an event)
    let event = {
        let mut scheduler = state.dream_scheduler.lock().unwrap();
        scheduler.update(is_idle, idle_since, now)
    };

    // If the scheduler produced an event, log it to the ledger
    if let Some(event) = event {
        let data = serde_json::to_value(&event).unwrap_or_default();
        let mut ledger = state.ledger.lock().unwrap();
        match ledger.append(LedgerEvent::DreamEvent { data: data.clone() }) {
            Ok(entry) => {
                // Extract a short description for logging
                let event_type = serde_json::to_value(&event)
                    .ok()
                    .and_then(|v| v.get("event").and_then(|e| e.as_str()).map(String::from))
                    .unwrap_or_else(|| "unknown".to_string());
                tracing::info!(
                    event_id = %entry.id,
                    dream_event = %event_type,
                    "dream scheduler event"
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to log dream event");
            }
        }

        // Handle preemption: when a dream cycle ends (preempted or completed),
        // release all allocations tagged with that cycle ID.
        if let Some(cycle_id) = extract_cycle_id(&event) {
            let reclaimed = {
                let mut broker = state.broker.lock().unwrap();
                let mut ledger = state.ledger.lock().unwrap();
                broker.reclaim_dream_cycle(&cycle_id, &mut ledger)
            };
            if reclaimed > 0 {
                tracing::info!(
                    cycle_id = %cycle_id,
                    reclaimed,
                    "released dream cycle allocations"
                );
            }
        }
    }
}

/// Extract the cycle ID from a dream event that signals the end of a cycle.
/// Returns Some(cycle_id) for Preempted/Completed events, None otherwise.
fn extract_cycle_id(event: &riod::dream::DreamEvent) -> Option<String> {
    use riod::dream::DreamEvent;
    match event {
        DreamEvent::Completed { cycle_id, .. } | DreamEvent::Preempted { cycle_id, .. } => {
            cycle_id.clone()
        }
        _ => None,
    }
}

/// Background task that periodically reports fleet status to the conductor.
/// Sends current capacity and state every `interval_s` seconds.
async fn run_fleet_report_loop(state: Arc<ServerState>, interval_s: u64) {
    loop {
        tokio::time::sleep(tokio::time::Duration::from_secs(interval_s)).await;

        let fleet = match &state.fleet_client {
            Some(f) => f,
            None => continue, // Fleet coordination disabled
        };

        // Gather current state
        let snapshot = state.detector.lock().unwrap().latest_snapshot().cloned();
        let (capacity, active_allocations, dream_allocations) = match &snapshot {
            Some(snap) => {
                let broker = state.broker.lock().unwrap();
                let total_active = broker.allocations.len();
                let dream_count = broker
                    .allocations
                    .values()
                    .filter(|a| a.purpose == "dreaming")
                    .count();
                (
                    fleet::compute_fleet_capacity(snap, total_active, dream_count),
                    total_active,
                    dream_count,
                )
            }
            None => (fleet::FleetCapacity {
                gpu_slots_free: 0,
                gpu_mem_mib_free: 0,
                ram_mib_free: 0,
                cpu_cores_free: 0.0,
            }, 0, 0),
        };

        // Determine current state
        let is_idle = state.detector.lock().unwrap().is_system_idle;
        let current_dream_cycle_id = {
            let dream_state = state.dream_scheduler.lock().unwrap();
            dream_state.current_cycle_id().map(String::from)
        };

        let node_state = if current_dream_cycle_id.is_some() {
            "dreaming".to_string()
        } else if is_idle {
            "idle".to_string()
        } else {
            "active".to_string()
        };

        // Build and send status report
        let client = fleet.lock().await;

        if !client.is_registered() {
            continue;
        }

        let node_id = client.node_id().to_string();
        let status = fleet::FleetStatus {
            node_id: node_id.clone(),
            timestamp: chrono::Utc::now(),
            state: node_state,
            current_dream_cycle_id,
            capacity,
            active_allocations,
            dream_allocations,
        };

        match client.report_status(&status).await {
            Ok(()) => tracing::debug!(node = %node_id, "fleet status reported"),
            Err(e) => tracing::warn!(error = %e, node = %node_id, "failed to report fleet status"),
        }
    }
}
