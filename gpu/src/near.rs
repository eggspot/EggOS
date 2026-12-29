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
pub(crate) struct Near {
    kernel: Arc<Kernel>,
    addresses: Lock<Addresses>,
    start: u64,
}

impl Near {
    pub(crate) fn new(kernel: Arc<Kernel>) -> Result<Self, GpuError> {
        let start = kernel.reserve(RANGE, RANGE)?;
        Ok(Self {
            kernel,
            addresses: Lock::new(Addresses::of(start, start + RANGE)),
            start,
        })
    }

    pub(crate) fn start(&self) -> u64 {
        self.start
    }

    /// The high half of every address in it.
    pub(crate) fn high(&self) -> u32 {
        (self.start >> 32) as u32
    }

    pub(crate) fn holds(&self, address: u64) -> bool {
        (self.start..self.start + RANGE).contains(&address)
    }

    pub(crate) fn allocate(&self, bytes: u64, place: MemoryPlace) -> Result<Memory, GpuError> {
        let memory = self.kernel.create_memory(bytes, place)?;
        let alignment = if memory.bytes >= LARGE_PAGE {
            LARGE_PAGE
        } else {
            PAGE
        };
        let bytes = memory.bytes;
        let address = self
            .window(bytes, alignment)
            .inspect_err(|_| self.kernel.free_unplaced(&memory))?;
        self.put(memory, address)
            .inspect_err(|_| self.give_back(address, bytes))
    }

    /// Addresses in the range without memory.
    pub(crate) fn window(&self, bytes: u64, alignment: u64) -> Result<u64, GpuError> {
        self.addresses
            .with(|addresses| addresses.take(bytes, alignment))
            .ok_or(GpuError::OutOfMemory)
    }

    pub(crate) fn give_back(&self, address: u64, bytes: u64) {
        self.addresses
            .with(|addresses| addresses.give_back(address, bytes));
    }

    /// New memory at an address of a window.
    pub(crate) fn fill(
        &self,
        address: u64,
        bytes: u64,
        place: MemoryPlace,
    ) -> Result<Memory, GpuError> {
        let memory = self.kernel.create_memory(bytes, place)?;
        self.put(memory, address)
    }

    fn put(&self, mut memory: Memory, address: u64) -> Result<Memory, GpuError> {
        let access = access::READ | access::WRITE | access::EXECUTE;
        self.kernel
            .bind(address, memory.bytes, memory.handle, 0, access)
            .inspect_err(|_| self.kernel.free_unplaced(&memory))?;
        memory.address = address;
        Ok(memory)
    }

    /// Takes the memory out of a window that stays.
    pub(crate) fn empty(&self, memory: &Memory) {
        let _ = self.kernel.bind(memory.address, memory.bytes, 0, 0, 0);
        self.kernel.free_unplaced(memory);
    }

    pub(crate) fn free(&self, memory: &Memory) {
        self.empty(memory);
        self.give_back(memory.address, memory.bytes);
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
pub(crate) struct Heap {
    near: Arc<Near>,
    place: MemoryPlace,
    chunk_bytes: u64,
    chunks: Lock<Vec<Chunk>>,
}

/// A piece, which goes back when it is dropped.
#[derive(Debug)]
pub(crate) struct Piece {
    heap: Arc<Heap>,
    memory: Memory,
    pub address: u64,
    pub bytes: u64,
}

impl Heap {
    pub(crate) fn new(near: Arc<Near>, place: MemoryPlace, chunk_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            near,
            place,
            chunk_bytes,
            chunks: Lock::new(Vec::new()),
        })
    }

    pub(crate) fn piece(self: &Arc<Self>, bytes: u64, alignment: u64) -> Result<Piece, GpuError> {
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
    pub(crate) fn write(&self, offset: u64, bytes: &[u8]) {
        debug_assert!(offset + bytes.len() as u64 <= self.bytes);
        let start = self.address - self.memory.address;
        self.memory.write(start + offset, bytes);
    }

    pub(crate) fn write_words(&self, offset: u64, words: &[u32]) {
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

const LIST_DATA_BYTES: u64 = 64 << 10;
const LIST_DATA_ALIGNMENT: u64 = 64;

/// The memory that goes with a list of commands: what shaders and the engines read along with
/// it, one after another in pieces of a heap.
#[derive(Debug)]
pub(crate) struct ListMemory {
    heap: Arc<Heap>,
    pieces: Vec<Piece>,
    /// How much of the last piece is taken.
    taken: u64,
    alignment: u64,
}

impl ListMemory {
    pub(crate) fn new(heap: &Arc<Heap>) -> Self {
        Self::aligned(heap, LIST_DATA_ALIGNMENT)
    }

    /// Memory whose parts lie at multiples of `alignment`, a power of two up to a page.
    pub(crate) fn aligned(heap: &Arc<Heap>, alignment: u64) -> Self {
        Self {
            heap: Arc::clone(heap),
            pieces: Vec::new(),
            taken: 0,
            alignment,
        }
    }

    /// Room for a part: the piece, and where in it.
    fn room(&mut self, bytes: u64) -> Result<(&Piece, u64), GpuError> {
        let start = self.taken.next_multiple_of(self.alignment);
        let has_room = |piece: &Piece| start + bytes <= piece.bytes;
        let fits = self.pieces.last().is_some_and(has_room);
        let start = if fits { start } else { 0 };
        if !fits {
            let piece = self.heap.piece(bytes.max(LIST_DATA_BYTES), PAGE)?;
            self.pieces.push(piece);
        }
        self.taken = start + bytes;
        let last = self.pieces.last().ok_or(GpuError::OutOfMemory)?;
        Ok((last, start))
    }

    /// Puts bytes in memory; where the GPU has them.
    pub(crate) fn put(&mut self, bytes: &[u8]) -> Result<u64, GpuError> {
        let (piece, start) = self.room(bytes.len() as u64)?;
        piece.write(start, bytes);
        Ok(piece.address + start)
    }

    pub(crate) fn put_words(&mut self, words: &[u32]) -> Result<u64, GpuError> {
        let (piece, start) = self.room(words.len() as u64 * 4)?;
        piece.write_words(start, words);
        Ok(piece.address + start)
    }

    /// The pieces, to be kept for as long as the list.
    pub(crate) fn into_pieces(self) -> Vec<Piece> {
        self.pieces
    }
}
