//! The states that tables name. The GPU finds a surface only in a range of 64 MB, so states are
//! kept once each, by what they say, and those of a surface go when the memory under it does.

use super::entries::{SAMPLER_WORDS, SURFACE_WORDS};
use crate::driver::{GpuError, Memory, MemoryPlace};
use crate::near::Near;
use crate::system::Lock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

const WINDOW_BYTES: u64 = 64 << 20;
const CHUNK_BYTES: u64 = 2 << 20;
const SURFACE_BYTES: u64 = SURFACE_WORDS as u64 * 4;
const BORDER_BYTES: u64 = 64;
const SAMPLER_BYTES: u64 = 32;
const MOST_BORDERS: u64 = 1 << 14;
const MOST_SAMPLERS: u64 = 1 << 16;

type SurfaceWords = [u32; SURFACE_WORDS];

#[derive(Debug, Default)]
struct Known {
    borders: BTreeMap<[u32; 4], u32>,
    samplers: BTreeMap<[u32; SAMPLER_WORDS], u32>,
    /// By what is under each, so that a range of memory names those that go with it.
    surfaces: BTreeMap<(u64, SurfaceWords), u32>,
    free: Vec<u32>,
    /// How many places for surfaces were ever taken; the first stays empty.
    taken: u32,
    chunks: Vec<Memory>,
}

#[derive(Debug)]
pub(super) struct States {
    near: Arc<Near>,
    place: MemoryPlace,
    borders: Memory,
    samplers: Memory,
    window: u64,
    known: Lock<Known>,
}

fn write(memory: &Memory, offset: u64, words: &[u32]) {
    for (place, word) in (0..).zip(words) {
        memory.write(offset + place * 4, &word.to_le_bytes());
    }
}

impl States {
    /// The first memory of the range: older GPUs find colours only in its first 16 MB.
    pub(super) fn new(near: &Arc<Near>, place: MemoryPlace) -> Result<Self, GpuError> {
        let borders = near.allocate(MOST_BORDERS * BORDER_BYTES, place)?;
        let samplers = near
            .allocate(MOST_SAMPLERS * SAMPLER_BYTES, place)
            .inspect_err(|_| near.free(&borders))?;
        let window = near.window(WINDOW_BYTES, WINDOW_BYTES).inspect_err(|_| {
            near.free(&borders);
            near.free(&samplers);
        })?;
        let own = Self {
            near: Arc::clone(near),
            place,
            borders,
            samplers,
            window,
            known: Lock::new(Known::default()),
        };
        own.surface(0, &[0; SURFACE_WORDS]);
        match own.known.with(|known| known.chunks.is_empty()) {
            true => Err(GpuError::OutOfMemory),
            false => Ok(own),
        }
    }

    /// Where surfaces are found from.
    pub(super) const fn window(&self) -> u64 {
        self.window
    }

    /// Where a colour beyond an image's sides is, from the start of the range.
    pub(super) fn border(&self, colour: [u32; 4]) -> u32 {
        self.known.with(|known| {
            let next = known.borders.len() as u64;
            let offset = match known.borders.get(&colour) {
                Some(&offset) => offset,
                None if next == MOST_BORDERS => 0,
                None => {
                    let offset = (next * BORDER_BYTES) as u32;
                    write(&self.borders, offset.into(), &colour);
                    known.borders.insert(colour, offset);
                    offset
                }
            };
            (self.borders.address - self.near.start()) as u32 + offset
        })
    }

    /// Where a sampler is, the same way.
    pub(super) fn sampler(&self, words: [u32; SAMPLER_WORDS]) -> u32 {
        self.known.with(|known| {
            let next = known.samplers.len() as u64;
            let offset = match known.samplers.get(&words) {
                Some(&offset) => offset,
                None if next == MOST_SAMPLERS => 0,
                None => {
                    let offset = (next * SAMPLER_BYTES) as u32;
                    write(&self.samplers, offset.into(), &words);
                    known.samplers.insert(words, offset);
                    offset
                }
            };
            (self.samplers.address - self.near.start()) as u32 + offset
        })
    }

    /// Where the state of a surface at `address` is in the window; zero, where nothing is, when
    /// there is no room.
    pub(super) fn surface(&self, address: u64, words: &SurfaceWords) -> u32 {
        self.known.with(|known| {
            if let Some(&offset) = known.surfaces.get(&(address, *words)) {
                return offset;
            }
            let place = match known.free.pop() {
                Some(offset) => u64::from(offset),
                None => u64::from(known.taken) * SURFACE_BYTES,
            };
            let chunk = (place / CHUNK_BYTES) as usize;
            if place >= WINDOW_BYTES {
                return 0;
            }
            if chunk == known.chunks.len() {
                let start = self.window + chunk as u64 * CHUNK_BYTES;
                match self.near.fill(start, CHUNK_BYTES, self.place) {
                    Ok(memory) => known.chunks.push(memory),
                    Err(_) => return 0,
                }
            }
            if place == u64::from(known.taken) * SURFACE_BYTES {
                known.taken += 1;
            }
            write(&known.chunks[chunk], place % CHUNK_BYTES, words);
            known.surfaces.insert((address, *words), place as u32);
            place as u32
        })
    }

    /// Gives up the states of what lay in memory that is gone.
    pub(super) fn forget(&self, address: u64, bytes: u64) {
        let start = (address, [0; SURFACE_WORDS]);
        let end = (address.saturating_add(bytes), [0; SURFACE_WORDS]);
        self.known.with(|known| {
            let gone: Vec<(u64, SurfaceWords)> = known
                .surfaces
                .range(start..end)
                .filter(|(_, offset)| **offset != 0)
                .map(|(key, _)| *key)
                .collect();
            for key in gone {
                if let Some(offset) = known.surfaces.remove(&key) {
                    known.free.push(offset);
                }
            }
        });
    }
}

impl Drop for States {
    fn drop(&mut self) {
        for memory in self.known.with(core::mem::take).chunks {
            self.near.empty(&memory);
        }
        self.near.give_back(self.window, WINDOW_BYTES);
        self.near.free(&self.samplers);
        self.near.free(&self.borders);
    }
}
