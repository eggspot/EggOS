//! Memory that a list of commands needs only while it runs: blocks for steps, entries of tables,
//! and what steps leave for each other.

use crate::driver::{Driver, GpuError, Memory, MemoryPlace};
use crate::system::Lock;
use alloc::sync::Arc;
use alloc::vec::Vec;

const CHUNK_BYTES: u64 = 1 << 20;
const PLACES: usize = 3;

const fn place_number(place: MemoryPlace) -> usize {
    match place {
        MemoryPlace::Upload | MemoryPlace::Readback => 0,
        MemoryPlace::Local | MemoryPlace::LocalMapped => 1,
        MemoryPlace::Tables => 2,
    }
}

/// Chunks of memory that nothing uses now, for programs' memory, the GPU's own and tables.
#[derive(Debug)]
pub(crate) struct ScratchPool {
    driver: Arc<dyn Driver>,
    free: Lock<[Vec<Memory>; PLACES]>,
}

impl ScratchPool {
    pub(crate) fn new(driver: Arc<dyn Driver>) -> Self {
        Self {
            driver,
            free: Lock::new([const { Vec::new() }; PLACES]),
        }
    }

    fn take(&self, place: MemoryPlace, bytes: u64) -> Result<Memory, GpuError> {
        let known = self.free.with(|free| {
            let own = &mut free[place_number(place)];
            let best = (0..own.len())
                .filter(|&number| own[number].bytes >= bytes)
                .min_by_key(|&number| own[number].bytes)?;
            Some(own.swap_remove(best))
        });
        match known {
            Some(memory) => Ok(memory),
            None => {
                let bytes = bytes.next_multiple_of(CHUNK_BYTES);
                self.driver.allocate(bytes, place)
            }
        }
    }

    fn give_back(&self, memory: Memory) {
        self.free
            .with(|free| free[place_number(memory.place)].push(memory));
    }
}

impl Drop for ScratchPool {
    fn drop(&mut self) {
        let free = self.free.with(core::mem::take);
        for memory in free.iter().flatten() {
            self.driver.free(memory);
        }
    }
}

/// A piece of a chunk.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Piece {
    memory: Memory,
    offset: u64,
    pub bytes: u64,
}

impl Piece {
    pub(crate) const fn address(&self) -> u64 {
        self.memory.address + self.offset
    }

    pub(crate) fn write(&self, offset: u64, bytes: &[u8]) {
        self.memory.write(self.offset + offset, bytes);
    }

    pub(crate) fn write_word(&self, offset: u32, word: u32) {
        self.write(offset.into(), &word.to_le_bytes());
    }

    pub(crate) fn write_address(&self, offset: u32, address: u64) {
        self.write(offset.into(), &address.to_le_bytes());
    }
}

/// The scratch memory of one list; it goes back to the pool when the list is dropped, which is
/// after the GPU has run it.
#[derive(Debug)]
pub(crate) struct Scratch {
    pool: Arc<ScratchPool>,
    chunks: Vec<Memory>,
    /// The chunk that pieces come from now, and how much of it is taken.
    open: [Option<(Memory, u64)>; PLACES],
}

impl Scratch {
    pub(crate) fn new(pool: Arc<ScratchPool>) -> Self {
        Self {
            pool,
            chunks: Vec::new(),
            open: [None; PLACES],
        }
    }

    pub(crate) fn piece(
        &mut self,
        place: MemoryPlace,
        bytes: u64,
        alignment: u64,
    ) -> Result<Piece, GpuError> {
        let open = &mut self.open[place_number(place)];
        if let Some((memory, taken)) = open {
            let offset = taken.next_multiple_of(alignment);
            if offset + bytes <= memory.bytes {
                *taken = offset + bytes;
                return Ok(Piece {
                    memory: *memory,
                    offset,
                    bytes,
                });
            }
        }
        let memory = self.pool.take(place, bytes)?;
        self.chunks.push(memory);
        if bytes < memory.bytes {
            *open = Some((memory, bytes));
        }
        Ok(Piece {
            memory,
            offset: 0,
            bytes,
        })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for memory in self.chunks.drain(..) {
            self.pool.give_back(memory);
        }
    }
}
