//! Memory in which shaders keep what doesn't fit in registers: a list that needs some borrows it
//! for as long as it lives, so that lists on different queues don't write over each other.

use crate::driver::{GpuError, Memory, MemoryPlace};
use crate::kernel::Kernel;
use crate::system::Lock;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::access;

#[derive(Debug)]
pub(super) struct ScratchMemory {
    kernel: Arc<Kernel>,
    free: Lock<Vec<Memory>>,
}

/// Scratch memory that goes back when it is dropped.
#[derive(Debug)]
pub(super) struct HeldScratch {
    memory: Memory,
    owner: Arc<ScratchMemory>,
}

impl HeldScratch {
    pub(super) fn address(&self) -> u64 {
        self.memory.address
    }
}

impl Drop for HeldScratch {
    fn drop(&mut self) {
        self.owner.free.with(|free| free.push(self.memory));
    }
}

impl ScratchMemory {
    pub(super) fn new(kernel: Arc<Kernel>) -> Arc<Self> {
        Arc::new(Self {
            kernel,
            free: Lock::new(Vec::new()),
        })
    }

    /// The smallest that is free and large enough, or new memory. What is too small goes, since
    /// the next list will want as much as this one.
    pub(super) fn take(self: &Arc<Self>, bytes: u64) -> Result<HeldScratch, GpuError> {
        let (known, small) = self.free.with(|free| {
            let best = (0..free.len())
                .filter(|&number| free[number].bytes >= bytes)
                .min_by_key(|&number| free[number].bytes);
            match best {
                Some(best) => (Some(free.swap_remove(best)), Vec::new()),
                None => (None, core::mem::take(free)),
            }
        });
        for memory in small {
            self.kernel.free(&memory);
        }
        let memory = match known {
            Some(memory) => memory,
            None => {
                let access = access::READ | access::WRITE;
                self.kernel.allocate(bytes, MemoryPlace::Local, access)?
            }
        };
        Ok(HeldScratch {
            memory,
            owner: Arc::clone(self),
        })
    }
}

impl Drop for ScratchMemory {
    fn drop(&mut self) {
        for memory in self.free.with(core::mem::take) {
            self.kernel.free(&memory);
        }
    }
}
