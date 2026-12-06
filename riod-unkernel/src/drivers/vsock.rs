//! vsock driver for unkernel WASM VMs.
//!
//! Implements AF_VSOCK byte-stream IPC between the host (riod) and guest kernel.

use std::collections::VecDeque;
use std::sync::Mutex;
use wasmtime::Linker;
use crate::drivers::DriverState;
use crate::error::Result;

/// Standard AF_VSOCK packet header size (44 bytes as used by unkernel).
const VSOCK_HDR_SIZE: usize = 44;

/// vsock driver managing a packet queue for host<->guest communication.
pub struct VsockDriver {
    pub rx_queue: Mutex<VecDeque<Vec<u8>>>,
    pub tx_queue: Mutex<VecDeque<Vec<u8>>>,
    pub guest_cid: Mutex<u32>,
    pub enabled: bool,
}

impl VsockDriver {
    pub fn new() -> Self {
        Self {
            rx_queue: Mutex::new(VecDeque::new()),
            tx_queue: Mutex::new(VecDeque::new()),
            guest_cid: Mutex::new(0),
            enabled: true,
        }
    }

    pub fn send_to_guest(&self, packet: Vec<u8>) {
        let mut tx = self.tx_queue.lock().unwrap();
        tx.push_back(packet);
    }

    pub fn recv_from_guest(&self) -> Option<Vec<u8>> {
        let mut rx = self.rx_queue.lock().unwrap();
        rx.pop_front()
    }

    pub fn has_rx_data(&self) -> bool {
        !self.rx_queue.lock().unwrap().is_empty()
    }
}

impl Default for VsockDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// Register vsock imports with the wasmtime linker.
pub fn register_imports(linker: &mut Linker<DriverState>) -> Result<()> {
    // wasm_driver_vsock_init(guest_cid, rx_max) -> i32
    linker.func_wrap("unkernel", "wasm_driver_vsock_init",
        |caller: wasmtime::Caller<'_, DriverState>, guest_cid: u32, _rx_max: u32| -> i32 {
            if !caller.data().vsock.enabled {
                return -19; // ENODEV
            }
            *caller.data().vsock.guest_cid.lock().unwrap() = guest_cid;
            tracing::info!("Guest vsock initialized with CID {}", guest_cid);
            0
        }
    )?;

    // wasm_driver_vsock_send(hdr_ptr, data_ptr, len) -> i32
    linker.func_wrap("unkernel", "wasm_driver_vsock_send",
        |mut caller: wasmtime::Caller<'_, DriverState>, hdr_ptr: u32, data_ptr: u32, len: u32| -> i32 {
            let n = len as usize;
            let mut pkt = vec![0u8; VSOCK_HDR_SIZE + n];
            
            let mem = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                Some(m) => m,
                None => return -22,
            };
            
            // Use raw pointer to avoid borrow conflicts
            let ptr = mem.data_ptr(&caller);
            if ptr.is_null() {
                return -22;
            }
            
            unsafe {
                std::ptr::copy_nonoverlapping(ptr.add(hdr_ptr as usize), pkt.as_mut_ptr(), VSOCK_HDR_SIZE);
                if n > 0 {
                    std::ptr::copy_nonoverlapping(ptr.add(data_ptr as usize), pkt.as_mut_ptr().add(VSOCK_HDR_SIZE), n);
                }
            }

            caller.data().vsock.rx_queue.lock().unwrap().push_back(pkt);
            0
        }
    )?;

    // wasm_driver_vsock_keep(guest_port, host_port) -> i32
    linker.func_wrap("unkernel", "wasm_driver_vsock_keep",
        |_caller: wasmtime::Caller<'_, DriverState>, _guest_port: u32, _host_port: u32| -> i32 {
            0
        }
    )?;

    // wasm_driver_vsock_rx_len() -> u32
    linker.func_wrap("unkernel", "wasm_driver_vsock_rx_len",
        |caller: wasmtime::Caller<'_, DriverState>| -> u32 {
            let tx = caller.data().vsock.tx_queue.lock().unwrap();
            if let Some(first) = tx.front() {
                first.len() as u32
            } else {
                0
            }
        }
    )?;

    // wasm_driver_vsock_recv(buf_ptr, max) -> i32
    linker.func_wrap("unkernel", "wasm_driver_vsock_recv",
        |mut caller: wasmtime::Caller<'_, DriverState>, buf_ptr: u32, max: u32| -> i32 {
            let (chunk, full) = {
                let tx = caller.data().vsock.tx_queue.lock().unwrap();
                match tx.front() {
                    Some(pkt) => {
                        let n = std::cmp::min(pkt.len(), max as usize);
                        if n == 0 {
                            return 0;
                        }
                        let chunk = pkt[..n].to_vec();
                        let full = n >= pkt.len();
                        (chunk, full)
                    }
                    None => return 0, // No data available
                }
            };

            let mem = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                Some(m) => m,
                None => return 0,
            };
            
            // Use raw pointer to avoid borrow conflicts
            let ptr = mem.data_ptr(&caller);
            if ptr.is_null() {
                return 0;
            }
            
            unsafe {
                std::ptr::copy_nonoverlapping(chunk.as_ptr(), ptr.add(buf_ptr as usize), chunk.len());
            }

            // Remove the consumed data from the queue
            {
                let mut tx = caller.data().vsock.tx_queue.lock().unwrap();
                if full {
                    tx.pop_front();
                } else {
                    if let Some(pkt) = tx.front_mut() {
                        *pkt = chunk[chunk.len()..].to_vec();
                    }
                }
            }

            chunk.len() as i32
        }
    )?;

    Ok(())
}
