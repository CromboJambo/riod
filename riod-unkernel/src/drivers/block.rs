//! Block device driver for unkernel WASM VMs.
//!
//! Implements the `wasm_driver_block_*` imports that provide disk I/O to the guest kernel.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use wasmtime::Linker;
use crate::drivers::DriverState;
use crate::error::{Result, UnkernelError};

/// Block request operations (matching unkernel kernel definitions).
const OP_READ: u32 = 0;
const OP_WRITE: u32 = 1;
const OP_FLUSH: u32 = 2;

/// Block size in bytes.
const BLOCK_SIZE: u32 = 512;

/// A block device backed by a file on the host filesystem.
pub struct BlockDevice {
    pub dev_id: u32,
    pub path: PathBuf,
    pub size: u64,
    pub read_only: bool,
    file: Mutex<Option<File>>,
}

impl BlockDevice {
    pub fn open(path: &PathBuf, dev_id: u32, read_only: bool) -> Result<Self> {
        let size = std::fs::metadata(path)?.len();
        Ok(Self {
            dev_id,
            path: path.clone(),
            size,
            read_only,
            file: Mutex::new(None),
        })
    }

    fn with_file<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut File) -> std::io::Result<R>,
    {
        let mut guard = self.file.lock().unwrap();
        if guard.is_none() {
            let file = if self.read_only {
                File::open(&self.path)?
            } else {
                OpenOptions::new().read(true).write(true).open(&self.path)?
            };
            *guard = Some(file);
        }
        Ok(f(guard.as_mut().unwrap())?)
    }

    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        self.with_file(|file| {
            file.seek(SeekFrom::Start(offset))?;
            file.read(buf)
        })
    }

    pub fn write_at(&self, offset: u64, buf: &[u8]) -> Result<usize> {
        if self.read_only {
            return Err(UnkernelError::InvalidParam("read-only device".into()));
        }
        self.with_file(|file| {
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(buf)?;
            Ok(buf.len())
        })
    }

    pub fn flush(&self) -> Result<()> {
        self.with_file(|file| {
            file.sync_all()?;
            Ok(())
        })
    }
}

/// Completed block request (for the reap queue).
#[derive(Debug)]
pub struct CompletedRequest {
    pub req_id: u64,
    pub status: i32,
    pub bytes: u64,
}

/// Block driver managing multiple devices and a request queue.
pub struct BlockDriver {
    devices: Mutex<Vec<Arc<BlockDevice>>>,
    completed: Mutex<VecDeque<CompletedRequest>>,
    next_req_id: Mutex<u64>,
}

impl BlockDriver {
    pub fn new() -> Self {
        Self {
            devices: Mutex::new(Vec::new()),
            completed: Mutex::new(VecDeque::new()),
            next_req_id: Mutex::new(1),
        }
    }

    /// Add a block device to the driver.
    pub fn add_device(&self, path: &PathBuf, read_only: bool) -> Result<u32> {
        let mut devices = self.devices.lock().unwrap();
        let dev_id = devices.len() as u32;
        let dev = Arc::new(BlockDevice::open(path, dev_id, read_only)?);
        tracing::info!("Registered block device {} at {} ({} bytes)", dev_id, path.display(), dev.size);
        devices.push(dev);
        Ok(dev_id)
    }

    fn get_device(&self, dev_id: u32) -> Option<Arc<BlockDevice>> {
        let devices = self.devices.lock().unwrap();
        devices.get(dev_id as usize).cloned()
    }
}

impl Default for BlockDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// Register block driver imports with the wasmtime linker.
pub fn register_imports(linker: &mut Linker<DriverState>) -> Result<()> {
    // wasm_driver_block_info(dev, info_ptr) -> i32
    linker.func_wrap("unkernel", "wasm_driver_block_info", 
        |mut caller: wasmtime::Caller<'_, DriverState>, dev: u32, info_ptr: u32| -> i32 {
            let device = match caller.data().block.get_device(dev) {
                Some(d) => d,
                None => return -19, // ENODEV
            };
            
            let mut bytes = [0u8; 16];
            bytes[0..8].copy_from_slice(&device.size.to_le_bytes());
            bytes[8..12].copy_from_slice(&(if device.read_only { 1u32 } else { 0u32 }).to_le_bytes());
            bytes[12..16].copy_from_slice(&BLOCK_SIZE.to_le_bytes());
            
            let mem = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                Some(m) => m,
                None => return -22, // EINVAL
            };
            
            // Use raw pointer to avoid borrow conflicts
            let ptr = mem.data_ptr(&caller);
            if ptr.is_null() {
                return -22;
            }
            unsafe {
                let dst = ptr.add(info_ptr as usize) as *mut u8;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            }
            0
        }
    )?;

    // wasm_driver_block_submit(req_ptr) -> i32
    linker.func_wrap("unkernel", "wasm_driver_block_submit",
        |mut caller: wasmtime::Caller<'_, DriverState>, req_ptr: u32| -> i32 {
            let mem = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                Some(m) => m,
                None => return -22,
            };
            
            // Use raw pointer to avoid borrow conflicts
            let ptr = mem.data_ptr(&caller);
            if ptr.is_null() {
                return -22;
            }
            
            // Read request header (28 bytes)
            let mut hdr = [0u8; 28];
            unsafe {
                std::ptr::copy_nonoverlapping(ptr.add(req_ptr as usize), hdr.as_mut_ptr(), 28);
            }
            
            let dev = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
            let op = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
            let off_blocks = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
            let bytes = u64::from_le_bytes(hdr[16..24].try_into().unwrap());
            let nseg = u32::from_le_bytes(hdr[24..28].try_into().unwrap());
            
            let offset = off_blocks * BLOCK_SIZE as u64;
            
            let device = match caller.data().block.get_device(dev) {
                Some(d) => d,
                None => return -19, // ENODEV
            };
            
            if op != OP_FLUSH && offset + bytes > device.size {
                return -5; // EIO — out of bounds
            }
            
            let req_id = {
                let mut next = caller.data().block.next_req_id.lock().unwrap();
                let id = *next;
                *next += 1;
                id
            };
            
            match op {
                OP_READ => {
                    let mut seg_off = offset;
                    for i in 0..nseg {
                        let seg_ptr = (28 + 16 * i) as usize;
                        let mut seg_buf = [0u8; 16];
                        unsafe {
                            std::ptr::copy_nonoverlapping(ptr.add(req_ptr as usize + seg_ptr), seg_buf.as_mut_ptr(), 16);
                        }
                        let seg_addr = u64::from_le_bytes(seg_buf[0..8].try_into().unwrap());
                        let seg_len = u64::from_le_bytes(seg_buf[8..16].try_into().unwrap());
                        
                        let mut data = vec![0u8; seg_len as usize];
                        if let Err(e) = device.read_at(seg_off, &mut data) {
                            tracing::error!("Block read failed at {}: {}", seg_off, e);
                            return -5;
                        }
                        
                        unsafe {
                            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.add(seg_addr as usize), data.len());
                        }
                        seg_off += seg_len;
                    }
                }
                OP_WRITE => {
                    let mut seg_off = offset;
                    for i in 0..nseg {
                        let seg_ptr = (28 + 16 * i) as usize;
                        let mut seg_buf = [0u8; 16];
                        unsafe {
                            std::ptr::copy_nonoverlapping(ptr.add(req_ptr as usize + seg_ptr), seg_buf.as_mut_ptr(), 16);
                        }
                        let seg_addr = u64::from_le_bytes(seg_buf[0..8].try_into().unwrap());
                        let seg_len = u64::from_le_bytes(seg_buf[8..16].try_into().unwrap());
                        
                        let mut data = vec![0u8; seg_len as usize];
                        unsafe {
                            std::ptr::copy_nonoverlapping(ptr.add(seg_addr as usize), data.as_mut_ptr(), data.len());
                        }
                        
                        if let Err(e) = device.write_at(seg_off, &data) {
                            tracing::error!("Block write failed at {}: {}", seg_off, e);
                            return -5;
                        }
                        seg_off += seg_len;
                    }
                }
                OP_FLUSH => {
                    if let Err(e) = device.flush() {
                        tracing::error!("Block flush failed: {}", e);
                        return -5;
                    }
                }
                _ => return -22, // EINVAL — unknown op
            }
            
            caller.data().block.completed.lock().unwrap().push_back(CompletedRequest {
                req_id,
                status: 0,
                bytes,
            });
            
            0
        }
    )?;

    // wasm_driver_block_reap() -> u64 (pointer to completed request or 0)
    linker.func_wrap("unkernel", "wasm_driver_block_reap",
        |mut caller: wasmtime::Caller<'_, DriverState>| -> u64 {
            let req = {
                let mut completed = caller.data().block.completed.lock().unwrap();
                completed.pop_front()
            };
            
            match req {
                Some(req) => {
                    let mut buf = [0u8; 20];
                    buf[0..8].copy_from_slice(&req.req_id.to_le_bytes());
                    buf[8..12].copy_from_slice(&req.status.to_le_bytes());
                    buf[12..20].copy_from_slice(&req.bytes.to_le_bytes());

                    let mem = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                        Some(m) => m,
                        None => return 0,
                    };

                    const COMPLETION_ADDR: usize = 0x3FFF_0000;
                    let ptr = mem.data_ptr(&caller);
                    if ptr.is_null() {
                        return 0;
                    }
                    unsafe {
                        std::ptr::copy_nonoverlapping(buf.as_ptr(), ptr.add(COMPLETION_ADDR), buf.len());
                    }
                    COMPLETION_ADDR as u64
                }
                None => 0,
            }
        }
    )?;

    Ok(())
}
