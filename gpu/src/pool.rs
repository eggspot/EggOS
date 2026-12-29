//! States that tables name by a number: each is kept once, by what it says, in a window of the
//! range of 4 GB. Those of an image go when the memory under it does.

use crate::driver::{GpuError, Memory, MemoryPlace};
use crate::near::Near;
use crate::system::Lock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

const CHUNK_BYTES: u64 = 2 << 20;

#[derive(Debug)]
struct Known<const WORDS: usize> {
    /// By the address of what each is about, so that a range of memory names those in it.
    numbers: BTreeMap<(u64, [u32; WORDS]), u32>,
    free: Vec<u32>,
    /// How many numbers were ever given.
    taken: u32,
    chunks: Vec<Memory>,
}

/// States of so many words.
#[derive(Debug)]
pub(crate) struct Pool<const WORDS: usize> {
    near: Arc<Near>,
    place: MemoryPlace,
    window: u64,
    /// The bytes from one to the next, and how many there can be.
    stride: u64,
    most: u32,
    known: Lock<Known<WORDS>>,
}

impl<const WORDS: usize> Pool<WORDS> {
    /// Number zero is `first`: it stands for nothing, and for all when there is no more room.
    pub(crate) fn new(
        near: &Arc<Near>,
        place: MemoryPlace,
        (stride, most): (u64, u32),
        first: &[u32; WORDS],
    ) -> Result<Self, GpuError> {
        let bytes = stride * u64::from(most);
        let own = Self {
            near: Arc::clone(near),
            place,
            window: near.window(bytes, bytes.next_power_of_two())?,
            stride,
            most,
            known: Lock::new(Known {
                numbers: BTreeMap::new(),
                free: Vec::new(),
                taken: 0,
                chunks: Vec::new(),
            }),
        };
        own.name(0, first);
        match own.known.with(|known| known.chunks.is_empty()) {
            true => Err(GpuError::OutOfMemory),
            false => Ok(own),
        }
    }

    pub(crate) const fn window(&self) -> u64 {
        self.window
    }

    fn bytes(&self) -> u64 {
        self.stride * u64::from(self.most)
    }

    /// The number of a state about what lies at `address`, or zero for states about no memory.
    pub(crate) fn name(&self, address: u64, words: &[u32; WORDS]) -> u32 {
        self.known.with(|known| {
            if let Some(&number) = known.numbers.get(&(address, *words)) {
                return number;
            }
            let reused = known.free.pop();
            let number = reused.unwrap_or(known.taken);
            if number >= self.most {
                return 0;
            }
            let offset = u64::from(number) * self.stride;
            let chunk = (offset / CHUNK_BYTES) as usize;
            if chunk == known.chunks.len() {
                let start = chunk as u64 * CHUNK_BYTES;
                let bytes = CHUNK_BYTES.min(self.bytes() - start);
                match self.near.fill(self.window + start, bytes, self.place) {
                    Ok(memory) => known.chunks.push(memory),
                    Err(_) => return 0,
                }
            }
            if reused.is_none() {
                known.taken += 1;
            }
            for (place, word) in (0..).zip(words) {
                let at = offset % CHUNK_BYTES + place * 4;
                known.chunks[chunk].write(at, &word.to_le_bytes());
            }
            known.numbers.insert((address, *words), number);
            number
        })
    }

    /// Gives up the states about memory that is gone.
    pub(crate) fn forget(&self, address: u64, bytes: u64) {
        let start = (address, [0; WORDS]);
        let end = (address.saturating_add(bytes), [0; WORDS]);
        self.known.with(|known| {
            let gone: Vec<(u64, [u32; WORDS])> = known
                .numbers
                .range(start..end)
                .filter(|(_, number)| **number != 0)
                .map(|(key, _)| *key)
                .collect();
            for key in gone {
                if let Some(number) = known.numbers.remove(&key) {
                    known.free.push(number);
                }
            }
        });
    }
}

impl<const WORDS: usize> Drop for Pool<WORDS> {
    fn drop(&mut self) {
        for memory in self.known.with(|known| core::mem::take(&mut known.chunks)) {
            self.near.empty(&memory);
        }
        self.near.give_back(self.window, self.bytes());
    }
}
