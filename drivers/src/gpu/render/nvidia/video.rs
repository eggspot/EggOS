//! The driver's own parts of the GPU's memory: one that the processor reaches, for what each
//! channel is made of, and one that it needn't, for the state of what draws.

use super::rm::{ENDS_BYTES, INSTANCE_BYTES};
use alloc::collections::BTreeMap;

/// The channels that the driver has room for; number 0 is never used.
pub const CHANNELS: u32 = 512;
const ENDS_AT: u64 = CHANNELS as u64 * INSTANCE_BYTES;
/// The bytes of the part that the processor reaches.
pub const OWN_BYTES: u64 = 4 << 20;
const _: () = assert!(ENDS_AT + CHANNELS as u64 * ENDS_BYTES <= OWN_BYTES);

/// The part that the processor reaches.
#[derive(Debug)]
pub struct Window {
    pointer: *mut u8,
    start: u64,
}

// SAFETY: it only names mapped memory of the GPU's, which no one but its owner uses.
unsafe impl Send for Window {}

impl Window {
    /// `pointer` is where the processor reaches [`OWN_BYTES`] bytes from `start` on.
    pub const fn new(pointer: *mut u8, start: u64) -> Self {
        Self { pointer, start }
    }

    /// Where the page is that is a channel.
    pub fn instance(&self, channel: u32) -> u64 {
        self.start + u64::from(channel) * INSTANCE_BYTES
    }

    /// Where the ends of a channel's list are kept.
    pub fn ends(&self, channel: u32) -> u64 {
        self.start + ENDS_AT + u64::from(channel) * ENDS_BYTES
    }

    fn write(&self, at: u64, word: u32) {
        assert!(at.is_multiple_of(4) && at < OWN_BYTES);
        // SAFETY: the word is inside the part, which is mapped for as long as the driver runs.
        unsafe {
            self.pointer
                .add(at as usize)
                .cast::<u32>()
                .write_volatile(word)
        };
    }

    /// Fills all that a channel is made of with zeros.
    pub fn clear(&self, channel: u32) {
        for (start, bytes) in [
            (self.instance(channel), INSTANCE_BYTES),
            (self.ends(channel), ENDS_BYTES),
        ] {
            for at in (0..bytes).step_by(4) {
                self.write(start - self.start + at, 0);
            }
        }
    }

    /// Says up to where a channel's list is filled.
    pub fn set_end(&self, channel: u32, end: u32) {
        const FILLED_TO: u64 = 0x8C;
        self.write(self.ends(channel) - self.start + FILLED_TO, end);
    }
}

/// Runs of memory that are free, by where they start.
#[derive(Debug, Default)]
pub struct Free {
    runs: BTreeMap<u64, u64>,
}

impl Free {
    pub fn of(start: u64, end: u64) -> Self {
        let mut own = Self::default();
        if start < end {
            own.runs.insert(start, end - start);
        }
        own
    }

    /// The first run of so many bytes at a multiple of `alignment`.
    pub fn take(&mut self, bytes: u64, alignment: u64) -> Option<u64> {
        let (run, whole, start) = self.runs.iter().find_map(|(&run, &whole)| {
            let start = run.checked_next_multiple_of(alignment)?;
            let end = start.checked_add(bytes)?;
            (end <= run + whole).then_some((run, whole, start))
        })?;
        self.runs.remove(&run);
        if start > run {
            self.runs.insert(run, start - run);
        }
        let after = run + whole - (start + bytes);
        if after > 0 {
            self.runs.insert(start + bytes, after);
        }
        Some(start)
    }

    pub fn give_back(&mut self, mut start: u64, mut bytes: u64) {
        if let Some(after) = self.runs.remove(&(start + bytes)) {
            bytes += after;
        }
        let before = self.runs.range(..start).next_back();
        if let Some((&run, &whole)) = before
            && run + whole == start
        {
            start = run;
            bytes += whole;
        }
        self.runs.insert(start, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_runs_join_again() {
        let mut free = Free::of(0x1000, 0x10_0000);
        let first = free.take(0x3000, 0x1000).unwrap();
        let second = free.take(0x1_0000, 0x1_0000).unwrap();
        assert_eq!((first, second), (0x1000, 0x1_0000));
        assert_eq!(free.take(0x10_0000, 0x1000), None);
        assert_eq!(free.take(0x2000, 0x1000), Some(0x4000));
        free.give_back(first, 0x3000);
        free.give_back(second, 0x1_0000);
        free.give_back(0x4000, 0x2000);
        assert_eq!(free.runs, BTreeMap::from([(0x1000, 0x10_0000 - 0x1000)]));
    }
}
