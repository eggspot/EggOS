//! What the driver writes for a channel: a list of pieces of commands, and commands of its own
//! before and after those of programs. A channel reads its list by itself; the driver says up to
//! where it is filled.

use crate::gpu::render::{Page, RenderError};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// The memory of a channel for all this: its list, what ends each submission, the number of
/// submissions that are done, and what the driver runs itself.
pub const BLOCK_BYTES: u64 = 128 << 10;
/// How many pieces the list has.
pub const ENTRIES: u32 = 4096;
const TAILS: u64 = 1024;
const TAIL_BYTES: u64 = 64;
const TAILS_AT: u64 = ENTRIES as u64 * 8;
const DONE_AT: u64 = TAILS_AT + TAILS * TAIL_BYTES;
const FIRST_AT: u64 = DONE_AT + 64;
const OWN_AT: u64 = DONE_AT + 4096;
const OWN_WORDS: usize = ((BLOCK_BYTES - OWN_AT) / 4) as usize;
/// The words that a piece can have.
pub const MOST_WORDS: u32 = (1 << 21) - 1;

/// The places on a channel at which objects for the engines are.
pub const DRAWING_PLACE: u32 = 0;
pub const COMPUTE_PLACE: u32 = 1;
pub const COPY_PLACE: u32 = 4;

/// The word before `count` values for a method and those after it.
pub const fn method(place: u32, method: u32, count: u32) -> u32 {
    const INCREASING: u32 = 1 << 29;
    INCREASING | count << 16 | place << 13 | method >> 2
}

/// Says that all before it is done and visible: writes `value` to `address` and interrupts.
fn tail(address: u64, value: u64) -> [u32; 15] {
    const WAIT: u32 = 0x78;
    const FOR_ALL: u32 = 1;
    const MEMORY: u32 = 0x28;
    const WRITES_ARE_SEEN: u32 = 5 << 27;
    const WRITE: u32 = 0x5C;
    const RELEASE: u32 = 1;
    const AFTER_ALL: u32 = 1 << 20;
    const WIDE: u32 = 1 << 24;
    const INTERRUPT: u32 = 0x20;
    [
        method(0, WAIT, 1),
        FOR_ALL,
        method(0, MEMORY, 4),
        0,
        0,
        0,
        WRITES_ARE_SEEN,
        method(0, WRITE, 5),
        address as u32,
        (address >> 32) as u32,
        value as u32,
        (value >> 32) as u32,
        RELEASE | AFTER_ALL | WIDE,
        method(0, INTERRUPT, 1),
        0,
    ]
}

/// Commands that fill memory with zeros, on a channel that copies.
pub fn clear(words: &mut Vec<u32>, address: u64, bytes: u64) {
    const VALUE: u32 = 0x700;
    const TARGET: u32 = 0x408;
    const TARGET_PITCH: u32 = 0x414;
    const LAUNCH: u32 = 0x300;
    const FOUR_TIMES_THE_VALUE: u32 = 4 | 4 << 4 | 4 << 8 | 4 << 12;
    const OF_FOUR_BYTES: u32 = 3 << 16 | 3 << 20 | 3 << 24;
    const ELEMENT: u64 = 16;
    const LINE: u64 = 64 << 10;
    const MOST_LINES: u64 = 0x8000;
    const FILLS: u32 = 2 | 1 << 2 | 1 << 7 | 1 << 8 | 1 << 9 | 1 << 10;
    let own = |start, count| method(COPY_PLACE, start, count);
    let values = [own(VALUE, 1), 0, own(VALUE + 8, 1)];
    words.extend(values);
    words.push(FOUR_TIMES_THE_VALUE | OF_FOUR_BYTES);
    let mut done = 0;
    while done < bytes {
        let left = bytes - done;
        let (line, lines) = match left / LINE {
            0 => (left, 1),
            lines => (LINE, lines.min(MOST_LINES)),
        };
        let at = address + done;
        words.extend([own(TARGET, 2), (at >> 32) as u32, at as u32]);
        words.extend([own(TARGET_PITCH, 3), LINE as u32]);
        words.extend([(line / ELEMENT) as u32, lines as u32]);
        words.extend([own(LAUNCH, 1), FILLS]);
        done += line * lines;
    }
}

/// A channel's list with what the driver knows of it.
#[derive(Debug)]
pub struct Ring {
    pub block: Page,
    /// Where the channel has the block.
    address: u64,
    /// The words of the first piece, which names the engines' objects.
    first_words: u32,
    is_new: bool,
    end: u32,
    submitted: u64,
    /// What counts as done whatever the GPU has written.
    given_up: u64,
    /// The submissions that may not be done, with their pieces.
    waiting: VecDeque<(u64, u32)>,
}

impl Ring {
    /// `objects` are the classes of the engines' objects by their places.
    pub fn new(block: Page, address: u64, objects: &[(u32, u32)]) -> Self {
        const SET_OBJECT: u32 = 0;
        let mut words = Vec::with_capacity(objects.len() * 2);
        for &(place, class) in objects {
            words.extend([method(place, SET_OBJECT, 1), class]);
        }
        for (at, &word) in words.iter().enumerate() {
            block.write32(FIRST_AT as usize / 4 + at, word);
        }
        block.write(DONE_AT as usize / 8, 0);
        Self {
            block,
            address,
            first_words: words.len() as u32,
            is_new: true,
            end: 0,
            submitted: 0,
            given_up: 0,
            waiting: VecDeque::new(),
        }
    }

    /// Where the channel has the list.
    pub const fn list(&self) -> u64 {
        self.address
    }

    pub const fn submitted(&self) -> u64 {
        self.submitted
    }

    /// How many submissions are done.
    pub fn completed(&self) -> u64 {
        let written = self.block.read(DONE_AT as usize / 8);
        written.min(self.submitted).max(self.given_up)
    }

    pub fn is_idle(&self) -> bool {
        self.completed() >= self.submitted
    }

    /// Starts over for a new channel in the place of the old: what was submitted counts as
    /// done.
    pub fn start_over(&mut self) {
        self.given_up = self.submitted;
        self.block.write(DONE_AT as usize / 8, self.submitted);
        self.waiting.clear();
        self.end = 0;
        self.is_new = true;
    }

    /// Puts pieces of commands, each an address and its words, into the list as one
    /// submission. Gives the new end of the list.
    ///
    /// # Errors
    /// `Busy` while the list is full.
    pub fn put(
        &mut self,
        pieces: impl ExactSizeIterator<Item = (u64, u32)>,
    ) -> Result<u32, RenderError> {
        let done = self.completed();
        while self
            .waiting
            .front()
            .is_some_and(|&(value, _)| value <= done)
        {
            self.waiting.pop_front();
        }
        let used: u32 = self.waiting.iter().map(|&(_, count)| count).sum();
        let count = pieces.len() as u32 + 1 + u32::from(self.is_new);
        if count >= ENTRIES {
            return Err(RenderError::Invalid);
        }
        if used + count >= ENTRIES || self.waiting.len() as u64 + 1 >= TAILS {
            return Err(RenderError::Busy);
        }
        self.submitted += 1;
        let value = self.submitted;
        if core::mem::take(&mut self.is_new) {
            self.add(self.address + FIRST_AT, self.first_words);
        }
        for (address, words) in pieces {
            self.add(address, words);
        }
        let at = TAILS_AT + value % TAILS * TAIL_BYTES;
        let words = tail(self.address + DONE_AT, value);
        for (place, &word) in words.iter().enumerate() {
            self.block.write32(at as usize / 4 + place, word);
        }
        self.add(self.address + at, words.len() as u32);
        self.waiting.push_back((value, count));
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        Ok(self.end)
    }

    fn add(&mut self, address: u64, words: u32) {
        const WORDS_SHIFT: u32 = 42;
        let entry = address | u64::from(words) << WORDS_SHIFT;
        self.block.write(self.end as usize, entry);
        self.end = (self.end + 1) % ENTRIES;
    }

    /// Submits words of the driver's own; nothing else of its own may be under way.
    ///
    /// # Errors
    /// `Invalid` for too many words, `Busy` while others are under way.
    pub fn put_own(&mut self, words: &[u32]) -> Result<u32, RenderError> {
        if words.len() > OWN_WORDS {
            return Err(RenderError::Invalid);
        }
        if !self.is_idle() {
            return Err(RenderError::Busy);
        }
        for (place, &word) in words.iter().enumerate() {
            self.block.write32(OWN_AT as usize / 4 + place, word);
        }
        let piece = (self.address + OWN_AT, words.len() as u32);
        let has_words = usize::from(!words.is_empty());
        self.put([piece][..has_words].iter().copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::render::Pages;
    use crate::gpu::render::radix::tests::TestPages;

    const ADDRESS: u64 = 0xF1_0000_0000;

    fn done(ring: &Ring, value: u64) {
        ring.block.write(DONE_AT as usize / 8, value);
    }

    #[test]
    fn a_submission_is_its_pieces_and_a_tail() {
        let mut pages = TestPages::default();
        let block = pages.take(BLOCK_BYTES).unwrap();
        let mut ring = Ring::new(block, ADDRESS, &[(COPY_PLACE, 0xC5B5)]);
        assert_eq!(ring.put([(0x20_0000, 16)].into_iter()), Ok(3));
        assert_eq!(block.read(0), ADDRESS + FIRST_AT | 2 << 42);
        assert_eq!(block.read(1), 0x20_0000 | 16 << 42);
        let tail_at = TAILS_AT + TAIL_BYTES;
        assert_eq!(block.read(2), ADDRESS + tail_at | 15 << 42);
        assert_eq!(block.read32(FIRST_AT as usize / 4), 0x2001_8000);
        assert_eq!(block.read32(tail_at as usize / 4 + 10), 1);
        assert_eq!((ring.completed(), ring.is_idle()), (0, false));
        done(&ring, 1);
        assert!(ring.is_idle());
        assert_eq!(ring.put(core::iter::empty()), Ok(4));
        pages.give_back(block);
    }

    #[test]
    fn a_full_list_waits() {
        let mut pages = TestPages::default();
        let block = pages.take(BLOCK_BYTES).unwrap();
        let mut ring = Ring::new(block, ADDRESS, &[]);
        let many = || (0..1000_u32).map(|at| (0x20_0000 + u64::from(at) * 4, 1));
        for _ in 0..4 {
            ring.put(many()).unwrap();
        }
        assert_eq!(ring.put(many()), Err(RenderError::Busy));
        assert_eq!(ring.submitted(), 4);
        done(&ring, 1);
        assert_eq!(ring.put(many()), Ok((1 + 5 * 1001) % ENTRIES));
        ring.start_over();
        assert_eq!((ring.completed(), ring.put(many())), (5, Ok(1002)));
        let mut few = Ring::new(block, ADDRESS, &[]);
        for _ in 1..TAILS {
            few.put(core::iter::empty()).unwrap();
        }
        let next = few.put(core::iter::empty());
        assert_eq!(next, Err(RenderError::Busy));
        pages.give_back(block);
    }

    #[test]
    fn zeros_reach_all_bytes_in_lines() {
        let mut words = Vec::new();
        clear(&mut words, 0x40_0000_0000, 0x2_1000);
        let launches: Vec<&[u32]> = words[4..].chunks(9).collect();
        assert_eq!(launches.len(), 2);
        assert_eq!(launches[0][1..3], [0x40, 0]);
        assert_eq!(launches[0][4..7], [0x1_0000, 0x1000, 2]);
        assert_eq!(launches[1][1..3], [0x40, 0x2_0000]);
        assert_eq!(launches[1][5..7], [0x100, 1]);
    }
}
