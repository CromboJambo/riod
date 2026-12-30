# rIOd Swarm End-to-End Validation on ftw3 (conductor → riod → board persists)

Status: Implemented (verified 2026-12-30, repo-consolidation digest t_6c824a5e; impl per ROADMAP 07af0cc) — E2E validation run tying crabjar-conductor + riod + board together on ftw3
Scope: End-to-end swarm run: conductor assigns, riod allocates GPU, heartbeat per slot, board persists to ledger
Prerequisites: crabjar `SWARM-BOARD-SPEC.md` (board layer) complete; riod `SWARM-WORKLOAD-SPEC.md` (4-slot profile + allocate-on-task-assignment) complete; conductor deployed on jambo:8091; riod deployed on ftw3 with `smolswarm-9b-swarm` profile

## §0 Problem Statement

This is the integration validation that ties the three swarm specs together: crabjar-conductor's board layer (spec 1), riod's 4-slot server profile + allocate-on-task-assignment (spec 2), and the end-to-end run on ftw3 (this spec). The run exercises the full conductor→riod→board integration:

1. Conductor assigns a swarm task (4 slots) to ftw3.
2. riod on ftw3 allocates GPU slots (4 concurrent agent slots) via `resources.allocate`.
3. Heartbeat per slot extends each allocation TTL.
4. Board messages persist to SQLite (conductor) + riod ledger (ftw3).
5. `swarm_finish` releases all 4 slots via `resources.release`.

This validates that the conductor (crabjar) and riod (ftw3) integrate correctly for swarm workloads, and that the board layer persists across the run.

## §1 Design Principles

1. **Conductor as coordinator, not executor.** The conductor knows what to run and where (ftw3), but riod on ftw3 handles local allocation, slot management, and enforcement. The conductor never directly allocates — it sends requests to riod. (Mirrors riod fleet spec's "conductor as coordinator" principle.)

2. **ftw3 as the riod-managed target.** ftw3 is the machine that runs the swarm server. riod on ftw3 owns local resources; the conductor maintains a view of fleet state for routing. (ftw3 facts: strata :8090 qwen4-35b-a3b-compact 128k, coder-1.5B :8081.)

3. **Board persistence across the run.** Board messages persist to conductor SQLite (`board_messages` table) AND to riod ledger (JSONL, append-only). The board survives across sessions; the ledger provides fleet-wide auditability.

4. **allocate-on-task-assignment closes the gap.** The conductor calls `resources.allocate` (not just `resources.available`) on swarm task assignment. This is the Phase 2 gap the run exercises. (See riod SWARM-WORKLOAD-SPEC §3.)

5. **swarm_finish releases slots.** When the run ends (verifier sign-off), the conductor calls `resources.release` on each of the 4 slots. All slots are released; the run terminates cleanly.

## §2 E2E run flow

```
┌────────────────────────────┐    ┌────────────────────────────┐
│  crabjar-conductor         │    │  riod (ftw3)               │
│  (jambo:8091)              │    │  (/run/riod.sock)          │
│  ┌─────────┐               │    │  ┌─────────┐               │
│  │ Board   │               │    │  │ Broker  │               │
│  │ Store   │               │    │  │ 4 slots │               │
│  └────┬────┘               │    │  └────┬────┘               │
└───────┼────────────────────┘    └───────┼────────────────────┘
        │                                 │
   1. assign swarm task (4 slots)         │
        │                                 │
   2. resources.allocate → 4 slots        │
        │                                 │
   3. heartbeat per slot → extend TTL     │
        │                                 │
   4. board persists → SQLite + ledger    │
        │                                 │
   5. swarm_finish → resources.release    │
```

### 2.1 Run steps

| Step | Action | Primitive |
|------|--------|-----------|
| 1 | Conductor assigns swarm task (4 slots) to ftw3 | `assign_task` + `resources.allocate` |
| 2 | riod on ftw3 allocates 4 GPU slots | `resources.allocate` (4 slot IDs, 4 TTLs) |
| 3 | Conductor heartbeats each slot | `resources.heartbeat` per slot (4 separate allocations) |
| 4 | Board messages persist | conductor SQLite `board_messages` + riod ledger JSONL |
| 5 | Run ends (`swarm_finish`) | verifier sign-off → `resources.release` on all 4 slots |

### 2.2 Allocation request (conductor → riod)

```json
// resources.allocate (via riod-client Unix socket or HTTP)
{
  "client_id": "conductor-swarm-run-abc123",
  "purpose": "swarm-inference",
  "gpu_slots": 4,
  "vram_request_mb": 12288,
  "ram_request_mb": 4096,
  "duration_secs": 3600,
  "run_id": "run-abc123"
}
```

Response: `Allocation` with 4 slot IDs, each with a TTL.

### 2.3 Heartbeat per slot

```json
// resources.heartbeat (per slot)
{
  "id": "slot-1",
  "client_id": "conductor-swarm-run-abc123"
}
// → new expiry (extends TTL)
```

Each of the 4 slots gets a heartbeat. riod's broker tracks 4 separate allocations (4 IDs, 4 TTLs).

### 2.4 Board persistence

Board messages persist to two stores:
- **conductor SQLite**: `board_messages` table (run_id-scoped, append-only).
- **riod ledger (ftw3)**: JSONL append-only (`/var/log/riod/events.jsonl`).

The board survives across sessions (SQLite); the ledger provides fleet-wide auditability (JSONL). Both are reconcilable (append-only, no mutation).

### 2.5 swarm_finish release

```json
// resources.release (per slot, on swarm_finish)
{
  "id": "slot-1",
  "client_id": "conductor-swarm-run-abc123"
}
// → message (slot released)
```

All 4 slots released on `swarm_finish` (verifier sign-off). The run terminates cleanly.

## §3 ftw3 specifics

### 3.1 ftw3 hardware (from fleet memory)

- strata :8090 (qwen4-35b-a3b-compact 128k, Bearer auth)
- coder-1.5B :8081 (key root-only)
- riod-managed machine target for the swarm run.

Confirm ftw3 GPU capacity for a 4-slot SmolSwarm-9B server (UNVERIFIED — measure against ftw3 hardware inventory). The Q8_0 file is 9.53 GB; 4 concurrent slots share one GPU.

### 3.2 riod deployment on ftw3

- riod deployed with `smolswarm-9b-swarm` profile (from SWARM-WORKLOAD-SPEC).
- `--conductor-url` set to jambo:8091 (conductor endpoint).
- `--fleet-node-id` = "ftw3".
- Socket: `/run/riod.sock`. Ledger: `/var/log/riod/events.jsonl`.

### 3.3 Conductor deployment on jambo:8091

- Conductor deployed with board layer (from SWARM-BOARD-SPEC).
- `board_messages` table in SQLite `StateStore`.
- conductor→riod allocate flow (closes Phase 2 gap).

## §4 Validation steps (manual fleet test)

1. Deploy riod with `smolswarm-9b-swarm` profile on ftw3 (`--conductor-url` jambo:8091).
2. Deploy conductor with board layer on jambo:8091.
3. Verify ftw3 appears in `/api/fleet/status` (conductor fleet registry).
4. Submit a swarm task (4 slots) to conductor → routed to ftw3.
5. Verify riod on ftw3 allocates 4 slots (`resources.list` shows 4 allocation IDs).
6. Verify heartbeat per slot extends TTL (4 separate allocations).
7. Verify board messages persist (conductor SQLite + riod ledger JSONL).
8. End run (`swarm_finish`) → verify all 4 slots released (`resources.release`).
9. Verify ledger logs all swarm events (append-only JSONL): `service_registered`, `allocation_granted`, `heartbeat_extended`, `allocation_released`.

## §5 Success criteria

The run succeeds when:
1. Conductor assigns swarm task → riod on ftw3 allocates 4 slots (allocate-on-task-assignment closes Phase 2 gap).
2. Heartbeat per slot extends each TTL (4 separate allocations tracked by broker).
3. Board messages persist to conductor SQLite + riod ledger (both append-only, reconcilable).
4. `swarm_finish` releases all 4 slots cleanly (no leaked allocations).
5. Ledger logs all swarm events (fleet-wide auditability).

## §6 Failure handling

| Scenario | Behavior |
|----------|----------|
| Conductor unreachable | riod on ftw3 continues locally; reports queued and discarded on failure. |
| ftw3 goes offline during run | conductor marks ftw3 offline after timeout; slot allocations are lost (local riod is gone); conductor reroutes. |
| ftw3 comes back online | re-registers with conductor; in-progress swarm work is local-only (conductor doesn't track it). |
| Slot TTL expires mid-run | conductor heartbeats to extend; if heartbeat fails, slot is released. |
| Duplicate routing (two swarm tasks to ftw3) | riod's local broker handles capacity — second task gets rejected if no room (4-slot limit). |

## §7 Implementation phases

### Phase E2E-a: Conductor board layer + fleet registration

1. Conductor board layer complete (SWARM-BOARD-SPEC Phase A-C).
2. Conductor fleet registry: ftw3 registered via `/api/fleet/register`.
3. Verify ftw3 appears in `/api/fleet/status`.

### Phase E2E-b: riod 4-slot profile + allocate

1. riod `smolswarm-9b-swarm` profile registered (SWARM-WORKLOAD-SPEC Phase 2a).
2. riod broker handles 4-slot allocation (Phase 2b).
3. Conductor calls `resources.allocate` on swarm task assignment (Phase 2c, closes gap).

### Phase E2E-c: Heartbeat + board persistence

1. Conductor heartbeats per slot (4 separate allocations).
2. Board messages persist to conductor SQLite + riod ledger.
3. Integration test: full swarm run end-to-end.

### Phase E2E-d: swarm_finish release + validation

1. `swarm_finish` releases all 4 slots via `resources.release`.
2. Manual fleet test on ftw3 (validation steps §4).
3. Verify success criteria (§5).

## §8 Open questions

1. **ftw3 GPU capacity (UNVERIFIED):** Does ftw3 have enough GPU capacity for a 4-slot SmolSwarm-9B server? Confirm against ftw3 hardware inventory (riod registration payload). The Q8_0 file is 9.53 GB; 4 concurrent slots share one GPU. Do not invent exact numbers — measure.

2. **Board persistence scope:** Does the board persist per-machine (ftw3 SQLite) or fleet-wide (conductor aggregation)? Current design: per-`run_id`, per-machine. Fleet-wide board would require conductor-side aggregation (see riod fleet spec).

3. **Wire format (UNVERIFIED):** conductor→riod allocate/heartbeat/release wire format needs confirmation against riod-client (`types.rs`) and conductor API (`api.rs`). The README/AGENTS.md give API shape but not exact wire fields. Do not invent wire fields.

4. **Authentication:** conductor↔riod communication over TLS? Current home-lab: plain HTTP on trusted LAN (acceptable for now). Add TLS later if needed (mirrors riod fleet spec §9 open question).

## Appendix A: Relationship to the three swarm specs

This spec is the tie-together that validates:
- crabjar `SWARM-BOARD-SPEC.md` (board layer in conductor)
- riod `SWARM-WORKLOAD-SPEC.md` (4-slot server profile + allocate-on-task-assignment)
- this E2E run on ftw3 (conductor → riod → board persists)

The run exercises the full conductor→riod→board integration and validates that the three specs work together.

## Appendix B: Relationship to riod fleet spec

This spec extends the riod fleet coordination pattern (`FLEET_COORDINATION_SPEC.md`) for swarm workloads. The conductor→riod integrate pattern (report-then-request, coordinator-not-executor) is reused; the swarm workload (4-slot server) is the new test case.

## Appendix C: ftw3 fleet facts (from memory)

- strata :8090 (qwen4-35b-a3b-compact 128k, Bearer auth)
- coder-1.5B :8081 (key root-only)
- riod-managed machine target for the swarm run.
- conductor endpoint: jambo:8091 (conductor URL).

## Appendix D: Constraints

- crabjar git remote: `git@github.com:CromboJambo/crabjar.git` — never switch.
- riod API-first: JSON-RPC socket API is the contract; breaking changes need care.
- riod append-only ledger: all events immutable once written.
- riod coordinates, doesn't own lifecycle: dinit handles start/stop; riod allocates resources only.