# riod-unkernel-sidecar

Node.js daemon managing [unkernel](https://github.com/pithings/unkernel) WASM-Linux VM instances for riod workload isolation.

## What It Does

- Listens on a Unix socket for JSON-RPC 2.0 requests from riod
- Creates/destroys unkernel VMs (real Linux kernel in WebAssembly)
- Executes commands inside VMs with timeout control
- Tracks VM lifecycle and resource usage

## Quick Start

```bash
cd unkernel-sidecar
npm install

# Start the sidecar
node src/main.js --socket /run/riod-unkernel.sock --data-dir /var/lib/riod/unkernel

# Test it
node src/test-rpc.mjs /run/riod-unkernel.sock
```

## JSON-RPC API

### sidecar.ping
Returns sidecar status.
```json
{"method": "sidecar.ping", "params": {}}
// → {"status": "ok", "version": "0.1.0", "pid": 12345}
```

### vm.create
Create a new unkernel VM instance.
```json
{
  "method": "vm.create",
  "params": {
    "workload_id": "dream-task-abc123",
    "distro": "alpine",
    "memory_mib": 512,
    "cpus": 2,
    "mounts": {
      "/mnt/input": {"type": "host", "path": "/data/input", "readOnly": true}
    }
  }
}
// → {"id": "vm-0001", "status": "running", "workload_id": "dream-task-abc123"}
```

### vm.exec
Execute a command inside a VM.
```json
{
  "method": "vm.exec",
  "params": {
    "vm_id": "vm-0001",
    "command": "/opt/dream/run.sh",
    "args": [],
    "env": {"DREAM_TASK_ID": "abc123"},
    "timeout_secs": 1800
  }
}
// → {"exit_code": 0, "stdout": "...", "stderr": "", "duration_ms": 45230}
```

### vm.stats
Get VM resource usage.
```json
{"method": "vm.stats", "params": {"vm_id": "vm-0001"}}
// → {"id": "vm-0001", "state": "running", "uptime_secs": 45, ...}
```

### vm.list
List all running VMs.
```json
{"method": "vm.list", "params": {}}
// → {"vms": [{"id": "vm-0001", "workload_id": "...", "state": "running", ...}]}
```

### vm.destroy
Destroy a VM.
```json
{"method": "vm.destroy", "params": {"vm_id": "vm-0001", "keep_disk": false}}
// → {"status": "destroyed", "id": "vm-0001"}
```

## Deployment

As a dinit service:
```ini
# /etc/dinit.d/riod-unkernel-sidecar
command /usr/bin/node /opt/riod/unkernel-sidecar/src/main.js --socket /run/riod-unkernel.sock --data-dir /var/lib/riod/unkernel
user crombo
group crombo
```

## Requirements

- Node.js >= 20
- unkernel npm package (installed via `npm install`)
- Unix socket support (Linux/macOS)
