//! Memory for what the driver itself writes: shaders' code, commands, and the tables and
//! constants that go with them. All that shaders reach by half an address lies in one range of
//! 4 GB, in which the program's own tables get their places too.

use crate::driver::{GpuError, Memory, MemoryPlace};
use crate::kernel::{Addresses, Kernel};
use crate::system::Lock;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::access;

const RANGE: u64 = 1 << 32;
const PAGE: u64 = 4096;
const LARGE_PAGE: u64 = 2 << 20;

/// The range of 4 GB.
#[derive(Debug)]
pub(super) struct Near {
    kernel: Arc<Kernel>,
    addresses: Lock<Addresses>,
    start: u64,
}

impl Near {
    pub(super) fn new(kernel: Arc<Kernel>) -> Result<Self, GpuError> {
        let start = kernel.reserve(RANGE, RANGE)?;
        Ok(Self {
            kernel,
            addresses: Lock::new(Addresses::of(start, start + RANGE)),
            start,
        })
    }

    /// The high half of every address in it.
    pub(super) fn high(&self) -> u32 {
        (self.start >> 32) as u32
    }

    pub(super) fn holds(&self, address: u64) -> bool {
        (self.start..self.start + RANGE).contains(&address)
    }

    pub(super) fn allocate(&self, bytes: u64, place: MemoryPlace) -> Result<Memory, GpuError> {
        let mut memory = self.kernel.create_memory(bytes, place)?;
        let alignment = if memory.bytes >= LARGE_PAGE {
            LARGE_PAGE
        } else {
            PAGE
        };
        let taken = self
            .addresses
            .with(|addresses| addresses.take(memory.bytes, alignment));
        let bound = taken.ok_or(GpuError::OutOfMemory).and_then(|address| {
            let access = access::READ | access::WRITE | access::EXECUTE;
            self.kernel
                .bind(address, memory.bytes, memory.handle, 0, access)
                .map(|()| address)
                .inspect_err(|_| {
                    self.addresses
                        .with(|addresses| addresses.give_back(address, memory.bytes));
                })
        });
        match bound {
            Ok(address) => {
                memory.address = address;
                Ok(memory)
            }
            Err(error) => {
                self.kernel.free_unplaced(&memory);
                Err(error)
            }
        }
    }

    pub(super) fn free(&self, memory: &Memory) {
        let _ = self.kernel.bind(memory.address, memory.bytes, 0, 0, 0);
        self.addresses
            .with(|addresses| addresses.give_back(memory.address, memory.bytes));
        self.kernel.free_unplaced(memory);
    }
}

impl Drop for Near {
    fn drop(&mut self) {
        self.kernel.release(self.start, RANGE);
    }
}

#[derive(Debug)]
struct Chunk {
    memory: Memory,
    free: Addresses,
}

/// Chunks of near memory from which pieces are cut.
#[derive(Debug)]
pub(super) struct Heap {
    near: Arc<Near>,
    place: MemoryPlace,
    chunk_bytes: u64,
    chunks: Lock<Vec<Chunk>>,
}

/// A piece, which goes back when it is dropped.
#[derive(Debug)]
pub(super) struct Piece {
    heap: Arc<Heap>,
    memory: Memory,
    pub address: u64,
    pub bytes: u64,
}

impl Heap {
    pub(super) fn new(near: Arc<Near>, place: MemoryPlace, chunk_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            near,
            place,
            chunk_bytes,
            chunks: Lock::new(Vec::new()),
        })
    }

    pub(super) fn piece(self: &Arc<Self>, bytes: u64, alignment: u64) -> Result<Piece, GpuError> {
        let bytes = bytes.max(1).next_multiple_of(alignment);
        let cut = |chunk: &mut Chunk| {
            let address = chunk.free.take(bytes, alignment)?;
            Some((chunk.memory, address))
        };
        let known = self.chunks.with(|chunks| chunks.iter_mut().find_map(cut));
        let (memory, address) = match known {
            Some(found) => found,
            None => {
                let own = bytes.max(self.chunk_bytes);
                let memory = self.near.allocate(own, self.place)?;
                let mut chunk = Chunk {
                    memory,
                    free: Addresses::of(memory.address, memory.address + memory.bytes),
                };
                let found = cut(&mut chunk).ok_or(GpuError::OutOfMemory)?;
                self.chunks.with(|chunks| chunks.push(chunk));
                found
            }
        };
        Ok(Piece {
            heap: Arc::clone(self),
            memory,
            address,
            bytes,
        })
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        for chunk in self.chunks.with(core::mem::take) {
            self.near.free(&chunk.memory);
        }
    }
}

impl Piece {
    pub(super) fn write(&self, offset: u64, bytes: &[u8]) {
        debug_assert!(offset + bytes.len() as u64 <= self.bytes);
        let start = self.address - self.memory.address;
        self.memory.write(start + offset, bytes);
    }

    pub(super) fn write_words(&self, offset: u64, words: &[u32]) {
        for (place, word) in (0..).zip(words) {
            self.write(offset + place * 4, &word.to_le_bytes());
        }
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        self.heap.chunks.with(|chunks| {
            let own = chunks
                .iter_mut()
                .find(|chunk| chunk.memory.address == self.memory.address);
            if let Some(chunk) = own {
                chunk.free.give_back(self.address, self.bytes);
            }
        });
    }
}
