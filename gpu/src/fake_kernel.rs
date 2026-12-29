//! A kernel for tests that only hands out memory and remembers what is mapped where.

use crate::system::{File, NOT_THERE, System, SystemError};
use eggos_gpu_abi::{Argument, Bind, Commands, CreateMemory, CreateQueue, Info, Submit};
use std::collections::{BTreeMap as Map, HashMap};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(crate) struct Shared {
    memory: HashMap<u32, Vec<u64>>,
    /// What is mapped, by the GPU's address: the bytes, the memory and where in it.
    mapped: Map<u64, (u64, u32, u64)>,
    pub submitted: Vec<Commands>,
    next: u32,
}

pub(crate) struct FakeKernel {
    info: Info,
    pub shared: Mutex<Shared>,
}

impl core::fmt::Debug for FakeKernel {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("FakeKernel")
    }
}

impl FakeKernel {
    pub(crate) fn new(info: Info) -> Arc<Self> {
        Arc::new(Self {
            info,
            shared: Mutex::new(Shared {
                next: 10,
                ..Shared::default()
            }),
        })
    }

    pub(crate) fn word(&self, address: u64) -> u32 {
        let shared = self.shared.lock().unwrap();
        let (start, (bytes, handle, offset)) = shared.mapped.range(..=address).next_back().unwrap();
        assert!(address < start + bytes, "{address:#x} isn't mapped");
        let at = (address - start + offset) as usize;
        let own = shared.memory[handle][at / 8];
        (own >> (8 * (at % 8))) as u32
    }
}

impl System for FakeKernel {
    fn open(&self, _path: &str) -> Result<File, SystemError> {
        Ok(File(3))
    }

    fn close(&self, _file: File) {}

    unsafe fn control(&self, _file: File, call: u32, argument: *mut u8) -> Result<(), SystemError> {
        let mut shared = self.shared.lock().unwrap();
        shared.next += 1;
        let next = shared.next;
        // SAFETY: the caller hands the structure that the call names, borrowed until this returns.
        unsafe {
            match call {
                Info::CALL => argument.cast::<Info>().write(self.info),
                CreateMemory::CALL => {
                    let own = &mut *argument.cast::<CreateMemory>();
                    let words = own.bytes.div_ceil(8) as usize;
                    shared.memory.insert(next, vec![0; words]);
                    own.handle = next;
                    own.map_offset = match own.placement {
                        eggos_gpu_abi::placement::LOCAL => u64::MAX,
                        _ => u64::from(next) << 40,
                    };
                }
                Bind::CALL => {
                    let own = &*argument.cast::<Bind>();
                    match own.handle {
                        0 => shared.mapped.remove(&own.address),
                        handle => shared
                            .mapped
                            .insert(own.address, (own.bytes, handle, own.offset)),
                    };
                }
                CreateQueue::CALL => (*argument.cast::<CreateQueue>()).handle = next,
                Submit::CALL => {
                    let own = &*argument.cast::<Submit>();
                    let commands = own.commands as *const Commands;
                    let commands =
                        core::slice::from_raw_parts(commands, own.command_count as usize);
                    shared.submitted.extend_from_slice(commands);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn map(&self, _file: File, offset: u64, _bytes: usize) -> Result<*mut u8, SystemError> {
        let mut shared = self.shared.lock().unwrap();
        let own = shared.memory.get_mut(&((offset >> 40) as u32));
        own.map(|own| own.as_mut_ptr().cast()).ok_or(NOT_THERE)
    }

    unsafe fn unmap(&self, _start: *mut u8, _bytes: usize) {}

    fn names(&self, _directory: &str) -> Vec<String> {
        Vec::new()
    }

    fn read_file(&self, _path: &str) -> Result<Vec<u8>, SystemError> {
        Err(NOT_THERE)
    }

    fn write_file(&self, _path: &str, _bytes: &[u8]) -> Result<(), SystemError> {
        Ok(())
    }

    fn remove_file(&self, _path: &str) {}

    fn cache_directory(&self) -> Option<String> {
        None
    }

    fn now(&self) -> u64 {
        0
    }

    fn wait(&self, _word: &AtomicU32, _expected: u32, _deadline: Option<u64>) {}

    fn wake(&self, _word: &AtomicU32) {}

    fn start_thread(&self, _work: Box<dyn FnOnce() + Send>) -> Result<(), SystemError> {
        Err(NOT_THERE)
    }

    fn processors(&self) -> usize {
        1
    }
}
