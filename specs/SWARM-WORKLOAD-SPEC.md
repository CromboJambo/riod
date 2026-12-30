# rIOd Swarm Workload: 4-slot SmolSwarm-9B server + allocate-on-task-assignment

Status: Implemented (verified 2026-12-30, repo-consolidation digest t_6c824a5e; impl per ROADMAP 07af0cc) — swarm server profile in riod services registry + Phase 2 allocate-on-task-assignment gap
Scope: New service profile `smolswarm-9b-swarm` (4-slot) in riod `services.rs`; conductor→riod allocate-on-task-assignment for swarm workloads
Prerequisites: Phase 0-2 complete (broker, GPU slot management, heartbeats); conductor deployed on jambo:8091; SmolSwarm-9B GGUF Q8_0 available

## §0 Problem Statement

SmolSwarm-9B is a Qwen3.5-9B fine-tuned for multi-agent math collaboration, with thinking disabled. The HF model card specifies a 4-slot local llama-server config for running a swarm:

```
llama-server -hf HuggingFaceSwarms/SmolSwarm-9B-GGUF:Q8_0 --alias smolswarm-9b --jinja --no-mmproj \
  -ngl 999 -fa on -ctk q8_0 -ctv q8_0 -c 262144 -np 4 --ctx-checkpoints 4 \
  --host 127.0.0.1 --port 8080
```

This is a 4-concurrent-agent-slot inference server (Q8_0, 9.53 GB, context up to 262,144 tokens, quantized KV cache `q8_0`). For fleet use, riod must register this as a service profile and exercise the Phase 2 gap: the conductor currently calls `resources.available` but not `resources.allocate` on task assignment. A swarm workload (4 slots) is the test case that exercises allocate-on-task-assignment.

## §1 Design Principles

1. **Service profile as declarative registry.** riod's `services.rs` already has `DEFAULT_SERVICE_PROFILES` (TOML format: `name`, `purpose`, `description`, `[resources]` `gpu_count`/`ram_mb`/`cpu_percent`/`ttl_secs`, `[command]` `binary`/`args`). The swarm profile extends this registry with a 4-slot server profile, matching the existing format.

2. **allocate-on-task-assignment closes the Phase 2 gap.** When the conductor assigns a swarm task, it must call `resources.allocate` (not just `resources.available`) to reserve GPU slots for the 4 concurrent agent slots. This is the Phase 2 gap the swarm workload exercises.

3. **Heartbeat per slot.** Each of the 4 agent slots gets a `resources.heartbeat` to extend its allocation TTL. The swarm server's 4 slots are tracked individually in riod's broker.

4. **Coordinates, doesn't own lifecycle.** dinit starts/stops the llama-server process; riod allocates resources (GPU slots, RAM, TTL) only. The conductor never directly allocates — it sends requests to riod instances.

5. **Append-only ledger.** All swarm allocation events (registration, slot allocation, heartbeats, release) are logged to the local riod ledger (JSONL) and reported to the conductor for fleet-wide auditability.

## §2 Service profile (TOML, matching services.rs format)

New service profile `smolswarm-9b-swarm`, added to `DEFAULT_SERVICE_PROFILES` in `riod/src/services.rs`:

```toml
name = "smolswarm-9b-swarm"
purpose = "inference"
description = "SmolSwarm-9B 4-slot multi-agent math server via llama.cpp"

[resources]
gpu_count = 1
ram_mb = 12288        # 4 slots × ~3 GB each (Q8_0 9.53 GB + KV cache q8_0)
cpu_percent = 90
ttl_secs = 3600

[command]
binary = "/home/crombo/.unsloth/llama.cpp/llama-server"
args = [
    "-hf", "HuggingFaceSwarms/SmolSwarm-9B-GGUF:Q8_0",
    "--alias", "smolswarm-9b",
    "--jinja",
    "--no-mmproj",
    "-ngl", "999",
    "-fa", "on",
    "-ctk", "q8_0",
    "-ctv", "q8_0",
    "-c", "262144",
    "-np", "4",
    "--ctx-checkpoints", "4",
    "--host", "127.0.0.1",
    "--port", "8080",
]
```

This matches the existing `llama-server-flint` profile format (TOML with `name`/`purpose`/`description`/`[resources]`/`[command]`). The `gpu_count = 1` reflects a single GPU running 4 concurrent slots (the `-np 4` parallel slots share one GPU). `ram_mb = 12288` is a draft estimate (4 slots × ~3 GB); confirm against actual VRAM/RAM usage.

## §3 allocate-on-task-assignment (Phase 2 gap)

### 3.1 The gap

The conductor currently calls `resources.available` (check without allocating) but not `resources.allocate` (request GPU/RAM with TTL) on task assignment. For a swarm workload, this means the conductor can see available resources but cannot reserve the 4 slots it needs. The swarm workload is the test case that exercises allocate-on-task-assignment.

### 3.2 Conductor→riod allocate flow

When the conductor assigns a swarm task (4 slots), it sends an `AllocationRequest` to the target riod's `resources.allocate`:

```json
// POST resources.allocate (via riod-client Unix socket or HTTP)
{
  "client_id": "conductor-swarm-run-abc123",
  "purpose": "swarm-inference",
  "gpu_slots": 4,          // 4 concurrent agent slots
  "vram_request_mb": 12288,
  "ram_request_mb": 4096,
  "duration_secs": 3600,
  "run_id": "run-abc123"
}
```

Response: `Allocation` with 4 slot IDs, each with a TTL. The conductor then calls `resources.heartbeat` per slot to extend each TTL.

### 3.3 Heartbeat per slot

Each of the 4 slots gets a `resources.heartbeat` (`{id, client_id}` → new expiry). The conductor heartbeats each slot individually, so riod's broker tracks 4 separate allocations. When a slot's TTL expires, it's released; when the run ends (`swarm_finish`), all 4 slots are released via `resources.release`.

## §4 Riod-side logic

### 4.1 Broker slot management

riod's `broker.rs` (GPU slot management) must handle 4 concurrent slots per service. The existing broker handles single-slot allocations; the swarm workload requires 4-slot allocation. The broker tracks each slot individually (4 allocation IDs, 4 TTLs).

### 4.2 Service registry integration

The `smolswarm-9b-swarm` profile is written by `riod init` to `/etc/riod/services/` (services_dir default). The profile is keyed by service name. riod's `services.rs` `default_service_profiles()` returns the profile as (name, toml_content) pairs.

### 4.3 Ledger integration

All swarm events are logged to the local riod ledger (JSONL, append-only):
- `service_registered` (smolswarm-9b-swarm)
- `allocation_granted` (4 slots)
- `heartbeat_extended` (per slot)
- `allocation_released` (swarm_finish)

These are reported to the conductor for fleet-wide auditability (mirrors riod fleet spec's report-then-request pattern).

## §5 Implementation phases

### Phase 2a: Service profile registration

1. Add `smolswarm-9b-swarm` profile to `DEFAULT_SERVICE_PROFILES` in `services.rs`.
2. Verify TOML parses (unit test: `default_service_profiles_parse` extends to 2 profiles).
3. `riod init` writes the profile to `/etc/riod/services/`.

### Phase 2b: 4-slot broker allocation

1. Extend `broker.rs` to handle 4-slot allocation (4 allocation IDs, 4 TTLs).
2. Add `resources.allocate` with `gpu_slots` param (4 slots).
3. Unit tests: 4-slot allocation, slot TTL tracking.

### Phase 2c: allocate-on-task-assignment + heartbeat

1. Conductor calls `resources.allocate` on swarm task assignment (closes Phase 2 gap).
2. Conductor calls `resources.heartbeat` per slot.
3. Integration test: conductor assigns swarm task → riod allocates 4 slots → heartbeat per slot.

### Phase 2d: swarm_finish release

1. Conductor calls `resources.release` on each slot when run ends.
2. E2E test: full swarm run on ftw3 (conductor → riod → board persists).

## §6 Testing strategy

### 6.1 Unit tests

- `smolswarm-9b-swarm` profile TOML parse (extends `default_service_profiles_parse`)
- 4-slot broker allocation (4 allocation IDs, 4 TTLs)
- `resources.allocate` with `gpu_slots` param
- slot TTL tracking

### 6.2 Integration tests

- Conductor assigns swarm task → riod allocates 4 slots
- Heartbeat per slot (4 separate allocations)
- `swarm_finish` releases all 4 slots via `resources.release`
- Ledger logs all swarm events (append-only JSONL)

### 6.3 Manual fleet test (ftw3)

1. Deploy riod with `smolswarm-9b-swarm` profile on ftw3.
2. Verify 4-slot allocation appears in `resources.list`.
3. Submit a swarm task to conductor → routed to ftw3 → 4 slots allocated.
4. Verify heartbeat per slot extends TTL.
5. End run (`swarm_finish`) → verify all 4 slots released.

## §7 Open questions

1. **VRAM/RAM estimate (UNVERIFIED):** `ram_mb = 12288` is a draft estimate (4 slots × ~3 GB). Confirm against actual VRAM/RAM usage of the 4-slot server. The Q8_0 file is 9.53 GB; KV cache `q8_0` adds per-slot overhead. Do not invent exact numbers — measure.

2. **4-slot GPU sharing:** `-np 4` runs 4 concurrent slots on one GPU. Does riod's broker track 4 separate GPU slot allocations, or 1 GPU slot with 4 sub-allocations? Current design: 4 separate allocation IDs (each slot gets its own TTL). Confirm against broker implementation.

3. **ftw3 GPU capacity:** ftw3 has strata :8090 (qwen4-35b-a3b-compact 128k) and coder-1.5B :8081. Does ftw3 have enough GPU capacity for a 4-slot SmolSwarm-9B server? Confirm against ftw3 hardware inventory (riod registration payload).

## Appendix A: Relationship to riod services.rs

riod's `services.rs` has `DEFAULT_SERVICE_PROFILES` with one profile (`llama-server-flint`). This spec extends the registry with `smolswarm-9b-swarm` (4-slot), matching the existing TOML format (`name`/`purpose`/`description`/`[resources]`/`[command]`). The profile is written by `riod init` to `/etc/riod/services/`.

## Appendix B: Relationship to crabjar-conductor

The conductor assigns swarm tasks and drives the run. This spec's allocate-on-task-assignment closes the conductor→riod gap: the conductor must call `resources.allocate` (not just `resources.available`) on swarm task assignment. See crabjar `SWARM-BOARD-SPEC.md` (board layer) and riod `SWARM-FTW3-E2E-SPEC.md` (E2E validation).

## Appendix C: SmolSwarm-9B GGUF facts (from HF page)

- Qwen3.5-9B fine-tuned for multi-agent math, thinking disabled.
- 4-slot config: `-np 4 --ctx-checkpoints 4 -c 262144 -fa on -ctk q8_0 -ctv q8_0 --jinja --no-mmproj -ngl 999 --port 8080`.
- Quants: Q4_K_M 5.68 GB (smallest), Q8_0 9.53 GB, BF16 17.92 GB (reference). 8 quantizations + mmproj + imatrix.
- Sampling: temp 1.0, top-p 1.0, top-k 40. Context up to 262,144 tokens.
- Calibration: 421,641 tokens (209,122 swarm transcripts from aops-math-sft clean_relaxed_collab + 212,519 general text).
- License Apache-2.0.

## Appendix D: Constraints (per riod AGENTS.md)

- API-first: JSON-RPC socket API is the contract; breaking changes need care.
- Append-only ledger: all events immutable once written; reconciliation over mutation.
- Coordinates, doesn't own lifecycle: dinit handles start/stop; riod allocates resources only.
- Per-machine authority: each machine runs its own riod; fleet coordination is separate (Phase 3+).
- Design principles: observe, allocate, authorize by purpose; never own process lifecycle.