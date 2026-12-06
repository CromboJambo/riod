//! Integration test for the unkernel isolation client.
//!
//! Requires a running riod-unkernel-sidecar at /tmp/riod-unkernel.sock:
//!   cd unkernel-sidecar && node src/main.js --socket /tmp/riod-unkernel.sock

use riod::isolation::{UnkernelClient, UnkernelConfig};
use std::path::PathBuf;

#[ignore = "requires running unkernel-sidecar at /tmp/riod-unkernel.sock"]
#[tokio::test]
async fn test_ping() {
    let config = UnkernelConfig {
        socket_path: PathBuf::from("/tmp/riod-unkernel.sock"),
        ..Default::default()
    };
    let client = UnkernelClient::new(config);

    let ok = client.ping().await.expect("ping failed");
    assert!(ok, "sidecar should respond to ping");
}

#[ignore = "requires running unkernel-sidecar at /tmp/riod-unkernel.sock"]
#[tokio::test]
async fn test_vm_lifecycle() {
    let config = UnkernelConfig {
        socket_path: PathBuf::from("/tmp/riod-unkernel.sock"),
        default_memory_mib: 256,
        default_cpus: 1,
        ..Default::default()
    };
    let client = UnkernelClient::new(config);

    // Create VM
    let vm_id = client
        .create_vm("test-rust-client", None)
        .await
        .expect("vm.create failed");
    println!("Created VM: {}", vm_id);

    // Wait for boot (VM needs time to initialize)
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;

    // Exec command
    let result = client
        .exec(&vm_id, "uname", &["-a".to_string()], None)
        .await
        .expect("vm.exec failed");
    println!("uname -a stdout: '{}'", result.stdout.trim());
    println!("uname -a stderr: '{}'", result.stderr.trim());
    assert_eq!(result.exit_code, 0, "uname failed with stderr: {}", result.stderr);
    assert!(result.stdout.contains("Linux"));

    // List VMs
    let vms = client.list_vms().await.expect("vm.list failed");
    assert!(!vms.is_empty(), "should have at least one VM");
    println!("Running VMs: {}", vms.len());

    // Stats
    let stats = client.stats(&vm_id).await.expect("vm.stats failed");
    println!("VM stats: uptime={}s", stats.uptime_secs);
    assert_eq!(stats.state, "running");

    // Destroy
    client.destroy_vm(&vm_id, false).await.expect("vm.destroy failed");
    println!("Destroyed VM: {}", vm_id);

    // Verify destroyed
    let vms_after = client.list_vms().await.expect("vm.list failed");
    assert!(vms_after.is_empty(), "no VMs should remain");
}
