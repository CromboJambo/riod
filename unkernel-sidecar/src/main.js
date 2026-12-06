#!/usr/bin/env node
/**
 * riod-unkernel-sidecar
 *
 * Node.js daemon managing unkernel WASM-Linux VM instances for riod.
 * Exposes JSON-RPC 2.0 over a Unix socket.
 *
 * Usage: node src/main.js --socket /run/riod-unkernel.sock [--data-dir /var/lib/riod/unkernel]
 */

import { createServer } from "net";
import { parseArgs } from "util";
import { mkdirSync, existsSync } from "fs";
import { join, dirname } from "path";
import { fileURLToPath } from "url";

// VM registry: id -> { vm, workloadId, createdAt, config }
const vms = new Map();
let vmCounter = 0;

// Parse CLI args
const { values } = parseArgs({
  options: {
    socket: { type: "string", default: "/run/riod-unkernel.sock" },
    "data-dir": { type: "string", default: "/var/lib/riod/unkernel" },
    verbose: { type: "boolean", short: "v", default: false },
  },
});

const SOCKET_PATH = values.socket;
const DATA_DIR = values["data-dir"];
const VERBOSE = values.verbose;

function log(...args) {
  if (VERBOSE) console.log("[sidecar]", ...args);
}

// Ensure data directory exists
if (!existsSync(DATA_DIR)) {
  mkdirSync(DATA_DIR, { recursive: true });
  log(`Created data dir: ${DATA_DIR}`);
}

// Remove stale socket
try {
  if (existsSync(SOCKET_PATH)) {
    // Check if something is listening
    const test = createServer();
    test.listen(SOCKET_PATH, () => {
      test.close(() => {
        log(`Stale socket removed: ${SOCKET_PATH}`);
        startServer();
      });
    }).on("error", () => {
      // Socket is in use — either we're double-starting or another instance
      console.error(`[sidecar] ERROR: Socket ${SOCKET_PATH} already in use`);
      process.exit(1);
    });
  } else {
    startServer();
  }
} catch (e) {
  console.error("[sidecar] Failed to check socket:", e.message);
  process.exit(1);
}

function startServer() {
  const server = createServer((socket) => handleConnection(socket));
  
  server.listen(SOCKET_PATH, () => {
    console.log(`[sidecar] Listening on ${SOCKET_PATH}`);
    console.log(`[sidecar] Data dir: ${DATA_DIR}`);
    console.log(`[sidecar] PID: ${process.pid}`);
  });

  server.on("error", (err) => {
    console.error("[sidecar] Server error:", err.message);
    process.exit(1);
  });
}

// Handle a single JSON-RPC connection
function handleConnection(socket) {
  log(`Client connected from ${socket.remoteAddress}`);
  let buffer = "";

  socket.on("data", (chunk) => {
    buffer += chunk.toString();
    // Process complete JSON-RPC requests (one per line for simplicity)
    while (buffer.includes("\n")) {
      const idx = buffer.indexOf("\n");
      const line = buffer.slice(0, idx).trim();
      buffer = buffer.slice(idx + 1);
      if (!line) continue;
      try {
        const req = JSON.parse(line);
        handleRequest(req).then((res) => {
          socket.write(JSON.stringify(res) + "\n");
        }).catch((err) => {
          log(`Error handling request: ${err.message}`);
          socket.write(JSON.stringify({
            jsonrpc: "2.0",
            id: req.id ?? null,
            error: { code: -32603, message: err.message }
          }) + "\n");
        });
      } catch (e) {
        socket.write(JSON.stringify({
          jsonrpc: "2.0",
          id: null,
          error: { code: -32700, message: `Parse error: ${e.message}` }
        }) + "\n");
      }
    }
  });

  socket.on("close", () => log("Client disconnected"));
  socket.on("error", (err) => log(`Socket error: ${err.message}`));
}

// JSON-RPC request handler
async function handleRequest(req) {
  const { method, params = {}, id } = req;
  
  try {
    let result;
    switch (method) {
      case "sidecar.ping":
        result = { status: "ok", version: "0.1.0", pid: process.pid };
        break;
      case "vm.create":
        result = await createVm(params);
        break;
      case "vm.exec":
        result = await execInVm(params);
        break;
      case "vm.stats":
        result = await getVmStats(params);
        break;
      case "vm.list":
        result = await listVms();
        break;
      case "vm.destroy":
        result = await destroyVm(params);
        break;
      default:
        throw new RpcError(-32601, `Method not found: ${method}`);
    }
    return { jsonrpc: "2.0", id, result };
  } catch (err) {
    if (err instanceof RpcError) {
      return { jsonrpc: "2.0", id, error: { code: err.code, message: err.message } };
    }
    throw err;
  }
}

// VM lifecycle methods
async function createVm(params) {
  const { workload_id, distro = "alpine", memory_mib = 512, cpus = 2, mounts = {} } = params;
  
  if (!workload_id) throw new RpcError(-32602, "Missing required param: workload_id");

  log(`Creating VM for workload ${workload_id} (distro=${distro}, mem=${memory_mib}MiB, cpus=${cpus})`);
  
  const { createKernel, fetchDistro } = await import("unkernel");
  const distroPath = await fetchDistro(distro);
  log(`Distro ready: ${distroPath}`);

  // Build mounts config
  let mountConfig = {};
  if (mounts && typeof mounts === "object") {
    for (const [guestPath, hostConfig] of Object.entries(mounts)) {
      if (hostConfig.type === "host" && hostConfig.path) {
        const { nodeFs } = await import("unkernel/node");
        mountConfig[guestPath] = nodeFs(hostConfig.path);
        log(`Mount: ${guestPath} <- ${hostConfig.path} (ro=${hostConfig.readOnly ?? false})`);
      }
    }
  }

  const vm = await createKernel({
    distro: distroPath,
    memoryMib: memory_mib,
    cpus,
    mounts: mountConfig,
  });

  const vmId = `vm-${String(++vmCounter).padStart(4, "0")}`;
  vms.set(vmId, {
    vm,
    workloadId: workload_id,
    createdAt: Date.now(),
    config: { distro, memory_mib, cpus, mounts },
  });

  log(`VM created: ${vmId} for workload ${workload_id}`);
  return {
    id: vmId,
    status: "running",
    workload_id,
    vsock_ports: [5000],
  };
}

async function execInVm(params) {
  const { vm_id, command, args = [], env = null, timeout_secs = 300 } = params;
  const envVars = env || {};
  
  if (!vm_id || !command) throw new RpcError(-32602, "Missing required params: vm_id, command");
  const entry = vms.get(vm_id);
  if (!entry) throw new RpcError(-32004, `VM not found: ${vm_id}`);

  log(`Exec in ${vm_id}: ${command} ${args.join(" ")}`);
  
  const t0 = Date.now();
  try {
    // Set env vars if provided
    if (Object.keys(envVars).length > 0) {
      const envCmd = Object.entries(envVars)
        .map(([k, v]) => `export ${k}='${v.replace(/'/g, "'\\''")}'`)
        .join("; ");
      await entry.vm.exec("sh", ["-c", envCmd]);
    }

    const timeout = setTimeout(() => {
      throw new RpcError(-32005, `Execution timed out after ${timeout_secs}s`);
    }, timeout_secs * 1000);

    const result = await entry.vm.exec(command, args);
    clearTimeout(timeout);

    return {
      exit_code: result.exitCode,
      stdout: result.stdout,
      stderr: result.stderr,
      duration_ms: Date.now() - t0,
    };
  } catch (err) {
    if (err instanceof RpcError) throw err;
    return {
      exit_code: 1,
      stdout: "",
      stderr: err.message,
      duration_ms: Date.now() - t0,
    };
  }
}

async function getVmStats(params) {
  const { vm_id } = params;
  if (!vm_id) throw new RpcError(-32602, "Missing required param: vm_id");
  const entry = vms.get(vm_id);
  if (!entry) throw new RpcError(-32004, `VM not found: ${vm_id}`);

  // Basic stats from what we know
  return {
    id: vm_id,
    workload_id: entry.workloadId,
    state: "running",
    uptime_secs: Math.floor((Date.now() - entry.createdAt) / 1000),
    memory_mib_requested: entry.config.memory_mib,
    cpus_requested: entry.config.cpus,
    // Real resource usage would come from the VM's /proc if we could query it
    // For now, report what we can
  };
}

async function listVms() {
  const list = [];
  for (const [id, entry] of vms) {
    list.push({
      id,
      workload_id: entry.workloadId,
      state: "running",
      age_secs: Math.floor((Date.now() - entry.createdAt) / 1000),
      distro: entry.config.distro,
      memory_mib: entry.config.memory_mib,
      cpus: entry.config.cpus,
    });
  }
  return { vms: list };
}

async function destroyVm(params) {
  const { vm_id, keep_disk = false } = params;
  if (!vm_id) throw new RpcError(-32602, "Missing required param: vm_id");
  const entry = vms.get(vm_id);
  if (!entry) throw new RpcError(-32004, `VM not found: ${vm_id}`);

  log(`Destroying VM: ${vm_id} (keep_disk=${keep_disk})`);
  try {
    entry.vm.stop();
  } catch (e) {
    log(`Error stopping VM ${vm_id}: ${e.message}`);
  }
  vms.delete(vm_id);
  return { status: "destroyed", id: vm_id };
}

// Graceful shutdown
process.on("SIGTERM", () => {
  console.log("[sidecar] SIGTERM received, shutting down...");
  for (const [id] of vms) {
    try { vms.get(id).vm.stop(); } catch {}
  }
  process.exit(0);
});

process.on("SIGINT", () => {
  console.log("[sidecar] SIGINT received, shutting down...");
  for (const [id] of vms) {
    try { vms.get(id).vm.stop(); } catch {}
  }
  process.exit(0);
});

// RPC error helper
class RpcError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}
