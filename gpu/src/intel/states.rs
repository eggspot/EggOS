//! The states that tables name. The GPU finds a surface only in a range of 64 MB.

use super::entries::{SAMPLER_WORDS, SURFACE_WORDS};
use crate::driver::{GpuError, MemoryPlace};
use crate::near::Near;
use crate::pool::Pool;
use alloc::sync::Arc;

const SURFACE_BYTES: u64 = SURFACE_WORDS as u64 * 4;
const MOST_SURFACES: u32 = 1 << 20;
const BORDER_BYTES: u64 = 64;
const MOST_BORDERS: u32 = 1 << 14;
const SAMPLER_BYTES: u64 = 32;
const MOST_SAMPLERS: u32 = 1 << 16;

#[derive(Debug)]
pub(super) struct States {
    near: Arc<Near>,
    borders: Pool<4>,
    samplers: Pool<SAMPLER_WORDS>,
    surfaces: Pool<SURFACE_WORDS>,
}

impl States {
    /// The first memory of the range: older GPUs find colours only in its first 16 MB.
    pub(super) fn new(near: &Arc<Near>, place: MemoryPlace) -> Result<Self, GpuError> {
        let borders = Pool::new(near, place, (BORDER_BYTES, MOST_BORDERS), &[0; 4])?;
        let samplers = (SAMPLER_BYTES, MOST_SAMPLERS);
        let surfaces = (SURFACE_BYTES, MOST_SURFACES);
        Ok(Self {
            near: Arc::clone(near),
            borders,
            samplers: Pool::new(near, place, samplers, &[0; SAMPLER_WORDS])?,
            surfaces: Pool::new(near, place, surfaces, &[0; SURFACE_WORDS])?,
        })
    }

    /// Where surfaces are found from.
    pub(super) const fn window(&self) -> u64 {
        self.surfaces.window()
    }

    /// Where a colour beyond an image's sides is, from the start of the range.
    pub(super) fn border(&self, colour: [u32; 4]) -> u32 {
        let start = (self.borders.window() - self.near.start()) as u32;
        start + self.borders.name(0, &colour) * BORDER_BYTES as u32
    }

    /// Where a sampler is, the same way.
    pub(super) fn sampler(&self, words: [u32; SAMPLER_WORDS]) -> u32 {
        let start = (self.samplers.window() - self.near.start()) as u32;
        start + self.samplers.name(0, &words) * SAMPLER_BYTES as u32
    }

    /// Where the state of a surface at `address` is in the window; zero, where nothing is, when
    /// there is no room.
    pub(super) fn surface(&self, address: u64, words: &[u32; SURFACE_WORDS]) -> u32 {
        self.surfaces.name(address, words) * SURFACE_BYTES as u32
    }

    /// Gives up the states of what lay in memory that is gone.
    pub(super) fn forget(&self, address: u64, bytes: u64) {
        self.surfaces.forget(address, bytes);
    }
}
