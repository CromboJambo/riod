#!/usr/bin/env node
/**
 * Test client for riod-unkernel-sidecar.
 * Connects to the Unix socket and exercises the JSON-RPC API.
 */

import { createConnection } from "net";

const SOCKET_PATH = process.argv[2] || "/run/riod-unkernel.sock";

function rpc(method, params = {}) {
  return new Promise((resolve, reject) => {
    const socket = createConnection(SOCKET_PATH);
    let buffer = "";
    
    socket.on("connect", () => {
      const req = { jsonrpc: "2.0", id: Date.now(), method, params };
      socket.write(JSON.stringify(req) + "\n");
    });

    socket.on("data", (chunk) => {
      buffer += chunk.toString();
      if (buffer.includes("\n")) {
        const line = buffer.slice(0, buffer.indexOf("\n")).trim();
        try {
          resolve(JSON.parse(line));
        } catch (e) {
          reject(new Error(`Invalid JSON response: ${line}`));
        }
        socket.end();
      }
    });

    socket.on("error", reject);
    socket.on("close", () => {
      if (!buffer.includes("\n")) reject(new Error("Connection closed without response"));
    });
  });
}

async function main() {
  console.log(`Testing sidecar at ${SOCKET_PATH}\n`);

  // 1. Ping
  console.log("[1] sidecar.ping");
  const ping = await rpc("sidecar.ping");
  console.log("   ", JSON.stringify(ping.result));

  // 2. Create VM
  console.log("\n[2] vm.create (alpine, 256MiB, 1 cpu)");
  const create = await rpc("vm.create", {
    workload_id: "test-workload-001",
    distro: "alpine",
    memory_mib: 256,
    cpus: 1,
  });
  console.log("   ", JSON.stringify(create.result));
  const vmId = create.result.id;

  // Wait for VM to be ready
  await new Promise(r => setTimeout(r, 3000));

  // 3. Exec in VM
  console.log("\n[3] vm.exec: uname -a");
  const uname = await rpc("vm.exec", { vm_id: vmId, command: "uname", args: ["-a"] });
  console.log(`   exit=${uname.result.exit_code}: ${uname.result.stdout.trim()}`);

  console.log("\n[4] vm.exec: apk --version");
  const apk = await rpc("vm.exec", { vm_id: vmId, command: "apk", args: ["--version"] });
  console.log(`   exit=${apk.result.exit_code}: ${apk.result.stdout.trim()}`);

  // 5. List VMs
  console.log("\n[5] vm.list");
  const list = await rpc("vm.list");
  console.log("   ", JSON.stringify(list.result, null, 2));

  // 6. Stats
  console.log("\n[6] vm.stats");
  const stats = await rpc("vm.stats", { vm_id: vmId });
  console.log("   ", JSON.stringify(stats.result, null, 2));

  // 7. Destroy VM
  console.log(`\n[7] vm.destroy ${vmId}`);
  const destroy = await rpc("vm.destroy", { vm_id: vmId });
  console.log("   ", JSON.stringify(destroy.result));

  // 8. Verify destroyed
  console.log("\n[8] vm.list (after destroy)");
  const list2 = await rpc("vm.list");
  console.log(`   ${list2.result.vms.length} VMs remaining`);

  console.log("\n✅ All RPC tests passed.");
}

main().catch((err) => {
  console.error("❌ Test failed:", err.message);
  process.exit(1);
});
