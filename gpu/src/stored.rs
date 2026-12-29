//! What every driver needs to keep compiled shaders as bytes for the cache on disk.

use alloc::vec::Vec;
use eggos_shader_compiler::ir::DepthPromise;

/// Each promise about the depth, by the number that stands for it.
pub(crate) const PROMISES: [DepthPromise; 4] = [
    DepthPromise::Any,
    DepthPromise::Greater,
    DepthPromise::Less,
    DepthPromise::Unchanged,
];

/// Truths as the bits of a word, the first the lowest.
pub(crate) fn flags(all: &[bool]) -> u32 {
    all.iter().enumerate().fold(0, |mask, (place, &is_set)| {
        mask | u32::from(is_set) << place
    })
}

/// Takes words back out of bytes.
pub(crate) struct Reader<'a> {
    left: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) const fn of(bytes: &'a [u8]) -> Self {
        Self { left: bytes }
    }

    pub(crate) const fn is_at_end(&self) -> bool {
        self.left.is_empty()
    }

    pub(crate) fn word(&mut self) -> Option<u32> {
        let (first, left) = self.left.split_first_chunk::<4>()?;
        self.left = left;
        Some(u32::from_le_bytes(*first))
    }

    /// A count, then as many words.
    pub(crate) fn many(&mut self) -> Option<Vec<u32>> {
        let count = self.word()? as usize;
        if count > self.left.len() / 4 {
            return None;
        }
        (0..count).map(|_| self.word()).collect()
    }
}
