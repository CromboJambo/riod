# riod × unkernel: WASM-Native Workload Isolation (Phase 3.7)

Status: Implemented (verified 2026-12-30, repo-consolidation digest t_6c824a5e; impl per ROADMAP 07af0cc) — running supervised workloads inside unkernel instances for kernel-level isolation without KVM/Podman
Scope: New `isolation` module in riod, unkernel SDK integration via Node.js sidecar
Prerequisites: Phase 0-3 complete, crabjar-conductor deployed

## §0 Problem Statement

riod currently isolates workloads using Linux cgroups v2. This works but has limitations:

1. **Shared kernel**: All workloads share the host kernel. A kernel exploit in one workload affects all.
2. **Permission requirements**: riod needs `CAP_SYS_ADMIN` or equivalent for cgroup operations, namespace creation, and resource enforcement.
3. **No cross-architecture portability**: Workloads must be compiled for the host architecture (x86_64 on ftw3, aarch64 on sovnode).
4. **Fleet heterogeneity**: Each node needs its own riod binary and configuration tuned to local hardware.

**unkernel changes the calculus**: It's a real Linux kernel compiled to WebAssembly with:
- Real cgroups, namespaces, ext4, TCP/IP (compiled code, not emulated)
- ~70µs syscall overhead (vs 1.2ms under qemu-system)
- Runs in Node.js or any browser
- 9 MiB guest memory per CPU
- MIT-licensed SDK

This spec defines how riod uses unkernel as a **workload isolation layer** for dream tasks and supervised processes.

## §1 Design Principles

1. **unkernel supplements, doesn't replace, cgroups.** Foreground workloads (user sessions, system services) stay on the host with cgroup enforcement. Dream tasks and experimental/supervised workloads can opt into unkernel isolation for stronger boundaries.

2. **Node.js sidecar pattern.** unkernel runs in Node.js (not directly in Rust). riod communicates with a local `unkernel-sidecar` process over Unix socket JSON-RPC — the same protocol riod already uses for clients.

3. **Real Linux inside.** Workloads get a full Alpine/Debian Linux environment with real cgroups, namespaces, and package management (`apk add`). No WASI porting required — unmodified aarch64 Linux binaries run via kwemu.

4. **Fleet uniformity.** Since unkernel always runs aarch64 user programs (regardless of host architecture), the same workload image works on x86_64 and ARM nodes. This eliminates per-architecture build matrices for dream workloads.

5. **Local autonomy preserved.** Like fleet coordination (Phase 3.6), unkernel isolation is opt-in. riod operates fully standalone without it.

## §2 Architecture

```
┌─────────────────────────────────────────────────────────────┐
│  Host Node (ftw3, x86_64)                                    │
│  ┌──────────────────┐    Unix socket JSON-RPC               │
│  │  riod daemon     │◄──────────────────────────────────┐   │
│  │  (existing)      │                                   │   │
│  │  - cgroup mgmt   │  ┌─────────────────────────────┐  │   │
│  │  - dream sched   │  │  unkernel-sidecar (Node.js)  │  │   │
│  │  - fleet client  │  │  ┌───────────────────────┐  │  │   │
│  └──────────────────┘  │  │  unkernel.wasm         │  │  │   │
│                        │  │  ┌─────────────────┐  │  │  │   │
│  Host workloads        │  │  │  Alpine Linux    │  │  │  │   │
│  (cgroup-isolated)     │  │  │  (aarch64/kwemu)  │  │  │  │   │
│                        │  │  │  ┌─────────────┐ │  │  │  │   │
│                        │  │  │  │ dream task  │ │  │  │  │   │
│                        │  │  │  │ workload    │ │  │  │  │   │
│                        │  │  │  └─────────────┘ │  │  │  │   │
│                        │  │  └─────────────────┘  │  │  │   │
│                        │  └───────────────────────┘  │  │   │
│                        └─────────────────────────────┘  │   │
│                                                         │   │
│  Network: directBackend() or wispBackend()              │   │
│  Disks: ext4 images in /var/lib/riod/unkernel/          │   │
│  IPC: vsock streams between riod and guest              │   │
└─────────────────────────────────────────────────────────┘
```

### 2.1 Roles

| Component | Responsibility |
|-----------|---------------|
| **riod daemon** | Decides which workloads get unkernel isolation; allocates resources; monitors via sidecar API |
| **unkernel-sidecar** | Node.js process managing unkernel VM instances; exposes JSON-RPC over Unix socket |
| **unkernel.wasm** | Real Linux kernel in WASM; runs aarch64 workload binaries via kwemu |
| **Workload** | Unmodified aarch64 Linux binary (or script) running inside the unkernel guest |

### 2.2 Why Node.js Sidecar (Not Rust Directly)

The unkernel SDK is TypeScript/JavaScript. Options:

1. **Node.js sidecar** (chosen): Separate process, JSON-RPC over Unix socket. Clean isolation, can be restarted independently, matches riod's existing client protocol.
2. **Rust WASM runtime**: Embed wasmtime/wasmer in riod and call unkernel.wasm directly. Complex — unkernel expects a JS host with specific APIs (streams, workers, etc.).
3. **Deno/Bun sidecar**: Same as Node.js but different runtime. Node.js is already available on all fleet nodes.

**Decision**: Node.js sidecar (`unkernel-sidecar`) as a separate daemon managed by riod (or dinit/systemd). Communicates via Unix socket at `/run/riod-unkernel.sock` using the same JSON-RPC 2.0 format as riod's existing API.

## §3 Sidecar API

The sidecar exposes these methods over Unix socket JSON-RPC:

### 3.1 VM Lifecycle

```json
// Create a new unkernel instance for a workload
{
  "method": "vm.create",
  "params": {
    "workload_id": "dream-task-abc123",
    "distro": "alpine",
    "memory_mib": 512,
    "cpus": 2,
    "disks": [
      {"type": "data", "path": "/var/lib/riod/unkernel/dream-task-abc123.img", "size_mib": 1024}
    ],
    "mounts": {
      "/mnt/input": {"type": "host", "path": "/data/dream-input/abc123", "readOnly": true},
      "/mnt/output": {"type": "host", "path": "/data/dream-output/abc123", "readOnly": false}
    },
    "network": {"type": "direct"}  // or "wisp" or "none"
  }
}

// Response
{
  "id": "vm-xyz789",
  "status": "running",
  "vsock_ports": [5000],
  "stats_endpoint": "/run/riod-unkernel-vms/vm-xyz789.sock"
}
```

```json
// Execute a command in the VM (for workloads that are scripts)
{
  "method": "vm.exec",
  "params": {
    "vm_id": "vm-xyz789",
    "command": ["/opt/dream/run.sh"],
    "env": {"DREAM_TASK_ID": "abc123", "INPUT_DIR": "/mnt/input"},
    "timeout_secs": 1800
  }
}

// Response (streams output, resolves on exit)
{
  "exit_code": 0,
  "stdout": "...",
  "stderr": "...",
  "duration_ms": 45230
}
```

```json
// Destroy VM and clean up resources
{"method": "vm.destroy", "params": {"vm_id": "vm-xyz789", "keep_disk": true}}
```

### 3.2 Monitoring

```json
// Get VM resource usage (for riod's observer loop)
{
  "method": "vm.stats",
  "params": {"vm_id": "vm-xyz789"}
}

// Response
{
  "cpu_seconds": 12.4,
  "memory_rss_mib": 256,
  "disk_read_mib": 32,
  "disk_write_mib": 128,
  "network_rx_mib": 4,
  "network_tx_mib": 1,
  "uptime_secs": 45
}
```

### 3.3 Fleet Operations

```json
// List all running VMs (for riod's status reporting)
{"method": "vm.list"}

// Response
{
  "vms": [
    {"id": "vm-xyz789", "workload_id": "dream-task-abc123", "state": "running", "age_secs": 45},
    {"id": "vm-uvw456", "workload_id": "supervised-job-def789", "state": "idle", "age_secs": 300}
  ]
}
```

## §4 Riod Integration

### 4.1 New Module: `src/isolation.rs`

```rust
/// Workload isolation via unkernel sidecar.
pub struct UnkernelIsolator {
    sidecar_socket: PathBuf,
    client: UnixJsonRpcClient,
}

impl UnkernelIsolator {
    pub fn new(sidecar_socket: PathBuf) -> Self;
    
    /// Check if sidecar is running and healthy.
    pub async fn ping(&self) -> Result<bool, IsolationError>;
    
    /// Create an isolated environment for a workload.
    pub async fn create_vm(&self, config: &VmConfig) -> Result<VmHandle, IsolationError>;
    
    /// Execute a workload in its VM.
    pub async fn exec(&self, vm_id: &str, cmd: &[String], env: &[(String, String)]) -> Result<ExecResult, IsolationError>;
    
    /// Get resource usage for accounting.
    pub async fn stats(&self, vm_id: &str) -> Result<VmStats, IsolationError>;
    
    /// Destroy VM (cleanup on workload completion).
    pub async fn destroy(&self, vm_id: &str, keep_disk: bool) -> Result<(), IsolationError>;
}
```

### 4.2 Allocation Decision Logic

When a dream task or supervised job is allocated, riod decides the isolation method:

```rust
enum IsolationMethod {
    Cgroup,      // Default: existing cgroup v2 enforcement
    Unkernel,    // WASM-isolated via unkernel sidecar
    None,        // No isolation (trusted local workloads)
}

fn select_isolation(workload: &WorkloadRequest) -> IsolationMethod {
    if workload.trusted && workload.local_only {
        return IsolationMethod::None;
    }
    
    if workload.requires_gpu || workload.requires_drivers {
        // unkernel can't do GPU passthrough yet
        return IsolationMethod::Cgroup;
    }
    
    if workload.isolation_level >= IsolationLevel::Strong {
        return IsolationMethod::Unkernel;
    }
    
    IsolationMethod::Cgroup
}
```

**Decision criteria for unkernel isolation**:
- Workload is CPU-only (no GPU/DRM requirements)
- Workload is aarch64-compatible (or can run under kwemu emulation)
- Workload benefits from strong isolation (untrusted code, experimental features)
- Sidecar is available and healthy

### 4.3 Resource Accounting Integration

unkernel VMs report their own resource usage (`vm.stats`). riod integrates this into its existing accounting:

```rust
// In the observer loop:
if let Some(isolator) = &state.isolator {
    if isolator.ping().await? {
        for vm in isolator.list_vms().await? {
            let stats = isolator.stats(&vm.id).await?;
            // Add to node's total resource usage
            state.accounting.add_virtual_usage(
                &vm.workload_id,
                ResourceUsage {
                    cpu_seconds: stats.cpu_seconds,
                    memory_mib: stats.memory_rss_mib,
                    disk_io_mib: stats.disk_read_mib + stats.disk_write_mib,
                }
            );
        }
    }
}
```

This means unkernel workloads count against the node's total capacity in fleet status reports — the conductor sees accurate utilization.

### 4.4 Configuration

New CLI flags for `riod daemon`:

```
--unkernel-sidecar <SOCKET>   # Path to sidecar Unix socket (default: /run/riod-unkernel.sock)
--unkernel-data-dir <PATH>    # Where VM disk images are stored (default: /var/lib/riod/unkernel)
--unkernel-default-mem <MIB>  # Default memory per VM (default: 512)
--unkernel-default-cpus <N>   # Default CPUs per VM (default: 2)
```

Isolation is **disabled** unless `--unkernel-sidecar` points to a running sidecar.

## §5 Sidecar Implementation

The sidecar is a Node.js application (TypeScript) that:

1. Listens on a Unix socket for JSON-RPC requests from riod
2. Manages a pool of unkernel VM instances
3. Handles disk image creation/cleanup
4. Reports its own health to riod

```typescript
// unkernel-sidecar/src/main.ts
import { createServer } from 'net';
import { createKernel, fetchDistro, openDisk } from 'unkernel';

const vms = new Map<string, VMInstance>();

async function handleRequest(req: JsonRpcRequest): Promise<JsonRpcResponse> {
  switch (req.method) {
    case 'vm.create': return createVm(req.params);
    case 'vm.exec': return execInVm(req.params);
    case 'vm.stats': return getVmStats(req.params);
    case 'vm.destroy': return destroyVm(req.params);
    case 'vm.list': return listVms();
    default: throw new JsonRpcError(-32601, 'Method not found');
  }
}

async function createVm(params: CreateVmParams): Promise<CreateVmResponse> {
  const distro = await fetchDistro(params.distro);
  const vm = await createKernel({
    distro,
    memoryMib: params.memory_mib,
    cpus: params.cpus,
    disks: params.disks.map(d => openDisk(d.path)),
    mounts: buildMounts(params.mounts),
    net: params.network.type === 'direct' ? directBackend() : undefined,
  });
  
  vms.set(vm.id, { vm, workloadId: params.workload_id, createdAt: Date.now() });
  return { id: vm.id, status: 'running', vsock_ports: [5000] };
}
```

**Deployment**: The sidecar runs as a dinit service (or systemd unit) on each node:

```ini
# /etc/dinit.d/riod-unkernel-sidecar
command /usr/bin/node /opt/riod/unkernel-sidecar/dist/main.js --socket /run/riod-unkernel.sock
user crombo
group crombo
```

## §6 Fleet Coordination Integration

### 6.1 Cross-Architecture Workloads

Since unkernel runs aarch64 user programs on any host architecture:

- **Build once**: Compile dream workloads for aarch64 Linux
- **Run anywhere**: Same binary works on ftw3 (x86_64), lappy (x86_64), sovnode (aarch64)
- **No emulation penalty on native ARM**: On aarch64 hosts, kwemu can potentially run code natively or with minimal translation

This eliminates the per-architecture build matrix for dream workloads. The conductor can route any CPU-only dream task to any node with an available unkernel sidecar.

### 6.2 Conductor Routing Extensions

The fleet routing algorithm (Phase 3.6) gains a new constraint:

```json
// POST /api/dream/route
{
  "task_type": "analysis",
  "requirements": {
    "cpu_cores": 4,
    "ram_mib": 4096,
    "isolation": "unkernel"  // New: requires unkernel-capable node
  }
}
```

The conductor only routes to nodes that report `unkernel_available: true` in their status updates.

### 6.3 Status Reporting

Riod's fleet status update includes unkernel capacity:

```json
{
  "node_id": "ftw3",
  "capacity": {
    "gpu_slots_free": 1,
    "ram_mib_free": 16384,
    "cpu_cores_free": 8.0,
    "unkernel_vms_running": 2,
    "unkernel_vms_max": 8,
    "unkernel_memory_mib_used": 1024
  }
}
```

## §7 Performance Expectations

Based on unkernel's published benchmarks (measured 2026-11-14/18):

| Operation | unkernel | Native | qemu-system |
|-----------|----------|--------|-------------|
| Syscall (getppid) | ~170 ns | ~110 ns | ~1.7 µs |
| fork + exit + wait | ~60 µs | ~70 µs | ~1.2 ms |
| 64-byte read | ~170 ns | ~160 ns | — |
| AES-128-GCM (JIT) | ~100 MB/s | ~500 MB/s+ | — |
| SHA-256 (JIT) | ~160 MB/s | ~800 MB/s+ | — |
| `apk search` (CPU-heavy) | ~0.8 s | ~0.1 s | — |

**Implications for riod workloads**:
- **I/O-bound tasks** (data processing, API calls, file operations): Near-native performance. Syscall overhead is negligible.
- **CPU-bound tasks** (training, heavy computation): 5-10x slower than native. Use cgroup isolation on host instead.
- **Crypto/SSL**: JIT handles AES/SHA well enough for TLS connections from within the guest.

**Rule of thumb**: If a workload is >70% CPU-bound, keep it on the host with cgroups. If it's I/O-bound or needs strong isolation, use unkernel.

## §8 Implementation Phases

### Phase 3.7a: Sidecar Prototype (2 weeks)

1. Build `unkernel-sidecar` Node.js app with basic JSON-RPC API
2. Implement `vm.create`, `vm.exec`, `vm.destroy`
3. Test: create Alpine VM, run a shell command, verify output
4. Deploy as dinit service on ftw3
5. **Acceptance**: `riod-client` can trigger a sidecar RPC and get a response

### Phase 3.7b: Riod Integration (2 weeks)

1. Add `src/isolation.rs` with `UnkernelIsolator`
2. Integrate with dream scheduler: mark eligible tasks for unkernel isolation
3. Resource accounting: VM usage counts toward node capacity
4. **Acceptance**: Dream task runs inside unkernel VM, resources tracked correctly

### Phase 3.7c: Fleet Coordination (2 weeks)

1. Conductor routing respects `isolation: "unkernel"` constraint
2. Status reporting includes unkernel capacity
3. Cross-architecture test: same aarch64 workload runs on ftw3 (x86_64) and sovnode (aarch64)
4. **Acceptance**: Conductor routes an unkernel-isolated task to the correct node type

### Phase 3.7d: Production Hardening (ongoing)

1. VM lifecycle management (cleanup on riod restart, disk image GC)
2. Security review (vsock access control, mount permissions)
3. Monitoring/alerting (VM health, resource limits)
4. Documentation for workload authors (how to package aarch64 Linux workloads)

## §9 Risks & Mitigations

| Risk | Likelihood | Impact | Mitigation |
|------|-----------|--------|------------|
| unkernel is young (created 2026-11-12) | High | Medium | Treat as experimental; pin SDK version; cgroup fallback always available |
| aarch64 emulation overhead for CPU-heavy tasks | Certain | Low | Only route I/O-bound or isolation-critical tasks to unkernel; CPU-heavy stays on host |
| Node.js sidecar is an additional dependency | Medium | Low | Sidecar is optional (riod works without it); Node.js already on all fleet nodes |
| Disk image management complexity | Medium | Medium | Use ext4 images with fixed sizes; automatic cleanup on VM destroy; monitor /var/lib/riod disk usage |
| Security: untrusted code in guest could escape WASM? | Low | High | WASM sandbox + Linux kernel inside = two layers. Guest has no direct host access except through explicit mounts/vsock. Review unkernel's attack surface before running truly untrusted code. |
| GPU workloads can't use unkernel | Certain (for now) | Low | GPU workloads stay on host with cgroups; unkernel is for CPU-only isolation |

## §10 Open Questions

1. **GPU passthrough to unkernel**: Can we pass `/dev/dri` into the guest? Currently no — WASM can't do direct GPU DMA. This limits unkernel to CPU workloads until that changes.

2. **Persistent VMs vs ephemeral**: Should long-running supervised jobs get persistent VMs (survive restarts), or should everything be ephemeral (create/destroy per task)? Current design: ephemeral with optional `keep_disk: true` for stateful workloads.

3. **Workload packaging format**: How do workload authors package their aarch64 Linux binaries? Options: OCI container images (extract rootfs), tarballs, or a dedicated format. Leaning toward tarball + manifest.json for simplicity.

4. **Integration with crabjar**: Should crabjar's agent execution also use unkernel isolation? Potentially — agents running untrusted code could get their own unkernel VMs. Out of scope for this spec but worth noting.

5. **Cost accounting**: How do we charge for unkernel-VM time in the ledger? Same as regular allocations (CPU-seconds, RAM-MiB-seconds) with an `isolation: unkernel` tag for reporting.

## §11 Licensing

- **unkernel SDK**: MIT (`LICENSE-MIT`). Kernel is GPL-2.0 (Linux) but we use pre-built wasm — no source distribution concerns.
- **Sidecar code**: Our code, same license as riod.
- **Workloads**: Unaffected — they're standard aarch64 Linux binaries with their own licenses.

## Related Specs

- [FLEET_COORDINATION_SPEC.md](./FLEET_COORDINATION_SPEC.md) — Phase 3.6 fleet routing (this extends it)
- [SPEC.md](../SPEC.md) — Core riod architecture and cgroup management
- [chitin Subspec 07](../../chitin/specs/subspecs/07-unkernel-integration.md) — unkernel as chitin's control surface (complementary use case)
