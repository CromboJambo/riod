# rIOd — System Resource Supervisor

Per-machine daemon that observes resources, authorizes by purpose, and allocates GPU/CPU/RAM to clients. Coordinates but never owns process lifecycle (dinit starts/stops/restarts processes; rIOd manages what they're allowed to use).

**Version:** 0.1.1 | **License:** AGPL-3.0-or-later | **Status:** Phase 3 in progress

## What it does

- **Observes** CPU, RAM, and GPU utilization via `/proc` and `nvidia-smi`
- **Detects idle** state with configurable thresholds and sample windows
- **Authorizes** clients by purpose via declarative TOML policies + risk scoring
- **Approves** high-risk allocations from untrusted clients via human-in-the-loop guard
- **Allocates** resources to clients via Unix socket JSON-RPC API
- **Enforces** cgroup v2 memory/CPU limits (advisory mode)
- **Preempts** dormant allocations via utilization-aware activity tracking
- **Dreams** on idle compute: triggers background cognition cycles when system is idle
- **Ledgers** all events in an append-only JSONL log

## Architecture

```
┌─────────────────────────────────────────────────┐
│                  rIOd Daemon                    │
│                                                 │
│  ┌──────────┐  ┌──────────┐  ┌───────────────┐  │
│  │ Observer │→ │ Idle     │→ │ Resource      │  │
│  │ (poll)   │  │ Detector │  │ Broker        │  │
│  └──────────┘  └──────────┘  └───────┬───────┘  │
│                                      │          │
│  ┌──────────┐  ┌──────────┐   ┌─────▼─────┐     │ 
│  │ Ledger   │← │ Socket   │←──│ Policy    │     │
│  │ (JSONL)  │  │ Server   │   │ Engine    │     │
│  └──────────┘  └──────────┘   └─────┬─────┘     │
│                                     │           │
│  ┌──────────────┐  ┌────────────┐   │           │
│  │ Guard Bridge │←─│ Trust      │←──┘           │
│  │ (approvals)  │  │ Resolver   │               │
│  └──────────────┘  └────────────┘               │
│                                                 │
│  ┌──────────────┐                               │
│  │ Dream        │← Idle Detector                │
│  │ Scheduler    │                               │
│  └──────────────┘                               │
│                                                 │
│  Clients: crabjar, PESTI, herdr, any Rust app   │
│  via Unix socket JSON-RPC or riod-client crate  │
└─────────────────────────────────────────────────┘
```

## Quick Start

### Build

```bash
cargo build --release
```

### Run the daemon

```bash
./target/release/riod daemon \
    --socket-path /run/riod.sock \
    --ledger-path /var/log/riod/events.jsonl \
    --poll-interval-s 30 \
    --policy-file /etc/riod/policies.toml \
    --socket-perm 777
```

Key flags:
- `--policy-file` — TOML policy file for Phase 2 authorization (optional; without it, all intents are denied)
- `--socket-perm` — Unix socket permissions in octal (default `777`; restrict on multi-user systems)
- `--dream-enabled` — Enable the dream scheduler (Phase 3)

### Initialize /etc/riod defaults

```bash
sudo riod init
```

Writes the default policy to `/etc/riod/policies.toml` and service profiles to `/etc/riod/services/`. Idempotent — safe to re-run.

### Query system status

```bash
echo '{"jsonrpc":"2.0","method":"system.status","params":{},"id":1}' \
    | socat - UNIX-CONNECT:/run/riod.sock
```

### Use the client library

```rust
use riod_client::{RiodClient, AllocateRequest};

let client = RiodClient::default_connect()?;

// Check what's available
let avail = client.available_resources()?;
println!("Free GPUs: {:?}", avail.available_gpus);

// Declare intent before allocating (Phase 2)
let intent = client.declare_intent("my-app", "inference", 3600, 1, Some(4096), Some(50))?;
println!("Intent granted: {}", intent.id);

// Allocate resources with intent enforcement
let req = AllocateRequest::new("my-app", "inference")
    .with_gpu_count(1)
    .with_ram_mb(4096)
    .with_ttl(3600)
    .with_intent_id(&intent.id);
let alloc = client.allocate(&req)?;
println!("Got allocation: {}", alloc.id);

// Release when done
client.release(&alloc.id, "my-app")?;
```

See [`riod-client/README.md`](riod-client/README.md) for full API docs.

## JSON-RPC API

### System & Observation

| Method | Description |
|--------|-------------|
| `system.status` | Full system status: CPU, RAM, GPUs, idle state, uptime |
| `resources.snapshot` | Current resource readings only |
| `idle.state` | Idle detection state machine output |
| `ledger.tail` | Last N ledger events |
| `ledger.query` | Filtered ledger query (since/until/limit) |

### Resource Allocation

| Method | Description |
|--------|-------------|
| `resources.allocate` | Request GPU/RAM allocation with TTL. Accepts optional `intent_id` for Phase 2 enforcement. |
| `resources.release` | Release an allocation |
| `resources.heartbeat` | Extend allocation TTL |
| `resources.list` | List active allocations |
| `resources.available` | Check available resources without allocating (utilization-aware) |
| `resources.add_process` | Add a client PID to the allocation's cgroup |

### Phase 2: Policy & Authorization

| Method | Description |
|--------|-------------|
| `intent.declare` | Declare purpose before allocating. Returns granted/denied intent with ID and risk score. |
| `intent.status` | Query status of a declared intent (granted/consumed/pending-approval/denied). |
| `policy.list` | List loaded policies and their conditions. |
| `policy.reload` | Hot-reload policies from file without restart. |
| `resources.risk_assess` | Dry-run risk assessment for a resource request without declaring an intent. |

### Phase 2: Guard Approvals (Trust-Aware Authorization)

| Method | Description |
|--------|-------------|
| `guard.approvals_list` | List pending high-risk allocation approvals awaiting human decision. |
| `guard.approvals_approve` | Approve a pending allocation by ID. Updates intent status to Consumed. |
| `guard.approvals_reject` | Reject a pending allocation by ID. Updates intent status to Denied. |

### Phase 3: Dream Scheduler

| Method | Description |
|--------|-------------|
| `dream.status` | Query dream scheduler state machine, cycle count, and configuration. |

All responses include a `doubt` block: `assumptions`, `blind_spots`, `last_validation`, `stale_after`.

## Phase 2: Purpose-Based Authorization & Risk Scoring

Clients declare an **intent** before allocating resources. The policy engine evaluates the intent against declarative TOML policies and current system state (CPU/RAM/GPU utilization, idle duration, time of day), then grants or denies it.

### Risk scoring

Every intent declaration includes a quantitative risk assessment (0–100) computed across four weighted factors:

| Factor | Max points | What it measures |
|--------|-----------|-----------------|
| Resource intensity | 40 | Fraction of system GPU/RAM/CPU being requested |
| Duration | 20 | Requested TTL (longer = higher risk) |
| Purpose weight | 20 | Inherent risk of the purpose category |
| System load | 20 | Current CPU/RAM/GPU utilization at request time |

**Risk levels:** Low (0–30), Medium (31–60), High (61–80), Critical (81–100)

The risk score is:
- Attached to every intent (granted or denied) for audit trail
- Logged to the event ledger with `risk_score` and `risk_level` fields
- Available via dry-run through `resources.risk_assess` before committing to an allocation

### Trust-aware approval flow

High/Critical risk allocations from **untrusted clients** are queued for human approval instead of immediate allocation:

```
1. intent.declare {client_id, purpose, ...}  →  {status: "pending-approval", risk: {...}}
2. guard.approvals_list                       →  [{id: "app-...", intent_id: "...", risk_level: "High"}]
3. guard.approvals_approve {approval_id}      →  intent consumed, allocation proceeds
   OR
   guard.approvals_reject {approval_id}       →  intent denied
```

**Trusted clients** (resolved via `crabjar-guard`'s PID-based trust resolution) auto-approve even High/Critical risk allocations — no human in the loop.

### Flow (standard)

```
1. resources.risk_assess {gpu_count, ram_mb, cpu_percent, ttl_secs, purpose}  →  RiskScore (optional)
2. intent.declare {client_id, purpose, ...}  →  {id: "int-...", status: "granted", risk: {...}}
3. resources.allocate {..., intent_id: "int-..."}  →  allocation (intent consumed)
```

### Enforcement rules

- **With `intent_id`**: verified for existence, Granted status, client ownership, and expiry (300s TTL). Marked Consumed on successful allocation (one-shot).
- **Without `intent_id`**: allowed (backward compatible), but logged as a warning when policies are loaded.
- **No policy file**: all intents denied (safe default).

### Example policy file

```toml
[policy.inference-anytime]
purpose = "inference"
conditions = []
max_duration_s = 3600

[policy.training-during-idle]
purpose = "training"
conditions = [
    { type = "idle_duration", min_secs = 600 },
    { type = "gpu_utilization", max_percent = 20 },
    { type = "vram_free", min_percent = 50 },
]
max_duration_s = 86400
```

See [`examples/policies.toml`](examples/policies.toml) for a complete example with comments.

## Phase 3: Dream Scheduler (Background Cognition)

The dream scheduler monitors system idle state and triggers "dream cycles" after sustained inactivity. It manages the trigger lifecycle and emits ledger events that downstream consumers (crabjar, etc.) can act on.

### State machine

```
Idle → Armed → Triggered → Idle
  ↑       ↓         ↓
  └───────┴─────────┘ (activity resumes / cycle completes)
```

- **Idle**: System is active or dream mode is disabled.
- **Armed**: System has been idle; counting toward the trigger threshold.
- **Triggered**: Threshold reached; a dream cycle is in progress. Downstream consumers should begin background work.

### Configuration (CLI flags)

| Flag | Default | Description |
|------|---------|-------------|
| `--dream-enabled` | `false` | Enable the dream scheduler |
| `--dream-idle-threshold-mins` | `120` | Minutes of sustained idle before triggering |
| `--dream-max-cycle-duration-mins` | `30` | Maximum duration of a single dream cycle |
| `--dream-cooldown-mins` | `240` | Minimum minutes between consecutive dream cycles |

### Ledger events

Dream scheduler state changes are appended to the event ledger as `DreamEvent` entries with type: `armed`, `triggered`, `preempted`, or `completed`.

## Deployment

### dinit service (Artix Linux)

```bash
sudo cp riod.service /etc/dinit.d/riod
sudo mkdir -p /run/riod /var/log/riod
sudo dinitctl start riod
```

See [`riod.service`](riod.service) for the full unit file.

### systemd (Debian/Ubuntu/Fedora/etc.)

```ini
# /etc/systemd/system/riod.service
[Unit]
Description=rIOd System Resource Supervisor
After=network.target

[Service]
Type=simple
ExecStart=/usr/local/bin/riod daemon --socket-path /run/riod.sock --ledger-path /var/log/riod/events.jsonl --poll-interval-s 30
Restart=on-failure
RestartSec=5
User=root

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl enable riod
sudo systemctl start riod
```

### Policy file (optional)

Place a TOML policy file at `/etc/riod/policies.toml` and add `--policy-file /etc/riod/policies.toml` to the daemon command line. Without it, all intent declarations are denied (safe default).

Run `riod init` to generate the default policy and service profiles automatically.

Default paths:
- Socket: `/run/riod.sock`
- Ledger: `/var/log/riod/events.jsonl`
- Policy: `/etc/riod/policies.toml` (optional)
- Poll interval: 30s

## Development

```bash
cargo check          # fast type check
cargo test           # all tests (daemon + client library)
cargo clippy         # linting
cargo build --release # optimized binary
```

### Project structure

```
src/           Daemon implementation
  main.rs      CLI entry point, daemon loop
  observe.rs   CPU/RAM/GPU polling, idle detection
  broker.rs    Resource allocation engine
  cgroup.rs    cgroup v2 integration
  ledger.rs    Append-only JSONL event ledger
  socket.rs    Unix socket JSON-RPC server
  state.rs     Shared daemon state
  api_broker.rs Broker API handlers
  policy.rs    Phase 2 policy engine (intent-based authorization)
  risk.rs      Risk scoring engine (0-100 across 4 weighted factors)
  guard_integration.rs  crabjar-guard bridge (trust resolution + approvals)
  dream.rs     Phase 3 dream cycle scheduler (idle-triggered background cognition)

riod-client/   Client library crate
  src/client.rs    Typed sync + async client API
  src/transport.rs Unix socket JSON-RPC transport
  src/types.rs     Wire types matching daemon envelopes
  examples/        Usage examples

examples/      Sample configuration files
  policies.toml    Phase 2 policy file example

specs/         Design specifications
  DREAM_GYROSCOPIC_SCHEDULING_SPEC.md  Phase 3 dream scheduler spec
```

## Phases

| Phase | Scope | Status |
|-------|-------|--------|
| 0 | Observer: CPU/RAM/GPU polling, idle detection, ledger, socket API | ✅ Complete |
| 1 | Broker: allocation requests, GPU slot management, cgroup enforcement, heartbeats | ✅ Complete |
| — | Client library: typed sync/async Rust client crate | ✅ Complete |
| 2 | Policy: purpose-based authorization, intent → allocation enforcement | ✅ Complete |
| — | Risk scoring: 4-factor assessment, dry-run API, ledger audit trail | ✅ Complete |
| — | Guard integration: trust-aware approval for high-risk allocations | ✅ Complete |
| 3 | Dreaming: background cognition on idle compute | 🔄 In Progress (scheduler) |

See [`ROADMAP.md`](ROADMAP.md) for the full spec-driven development plan.

## Design Principles

1. **Coordinates, doesn't own lifecycle.** Dinit starts/stops/restarts processes. rIOd allocates resources and authorizes purpose only.
2. **API-first.** The JSON-RPC socket API is the contract. Breaking changes require versioning.
3. **Append-only ledger.** All events are immutable once written. Reconciliation over mutation.
4. **Per-machine authority.** Each machine runs its own rIOd. Fleet coordination is a separate concern.

## License

AGPL-3.0-or-later — see [LICENSE](LICENSE).

This is a network daemon with a client library. The AGPL copyleft applies to modifications of rIOd itself and any software that links against or communicates with the `riod-client` crate in a way that creates a combined work. Standalone clients that communicate over the JSON-RPC socket API are separate works (the "corresponding source" obligation is triggered by modification, not by network interaction alone — see AGPL Section 13).

## Related Projects

- [crabjar](https://github.com/CromboJambo/crabjar) — Agent orchestration framework (rIOd's primary client; provides `crabjar-guard` for trust-aware authorization)
- PESTI — Portable execution substrate for transformer inference
---

**Contact**: [projects@crombo.dev](mailto:projects@crombo.dev) · **Security**: [Private vulnerability reporting](https://github.com/CromboJambo/riod/security/advisories/new)
## Discussions

Discussions open when there is enough signal from users to justify the thread. If you have a use case that does not fit an issue, or want to explore a feature direction before committing to it, say so — that is how threads start.