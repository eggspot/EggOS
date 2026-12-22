//! What the desktop is drawn into while its last screen's connector has no sink (#231): memory
//! nobody sees, so the output can be turned off and the next screen plugged in takes its place.

use super::{Mode, Rect, Scanout};
use crate::devices::Deadline;
use alloc::vec::Vec;

/// A scanout no screen shows.
pub struct Blank {
    mode: Mode,
    pixels: Vec<u32>,
}

impl Blank {
    /// One of `mode`'s size; `None` without memory for it.
    pub fn new(mode: Mode) -> Option<Self> {
        let count = mode.width as usize * mode.height as usize;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(count).ok()?;
        pixels.resize(count, 0);
        Some(Self { mode, pixels })
    }
}

impl Scanout for Blank {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn pixels(&mut self) -> &mut [u32] {
        &mut self.pixels
    }

    fn flush(&mut self, rects: &[Rect], _: &mut Deadline) -> Result<usize, &'static str> {
        Ok(rects.len())
    }
}
