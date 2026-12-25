//! A context is what an engine keeps of a queue while others have it: the registers it starts
//! with, where its page tables are and its ring. Each queue has one. The engine loads it, runs
//! the ring from where it stopped to its end and saves it again.

use super::chips::Chip;
use super::engines::{EngineKind, base};
use super::packets;
use crate::gpu::render::Page;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// Where a context and its ring lie in the driver's table, from the start of their place.
pub const PLACE_BYTES: u64 = 256 << 10;
pub const IMAGE_BYTES: u64 = 128 << 10;
pub const RING_BYTES: u32 = 32 << 10;
const RING_START: u64 = IMAGE_BYTES;

/// The registers start on the image's second page.
const REGISTERS_START: usize = 1024;
const LOAD: u32 = 0x22 << 23;
const WAITS: u32 = 1 << 12;
const IS_RELATIVE: u32 = 1 << 19;
const END: u32 = 0x0A << 23;

/// One of the image's lists of registers: the word it starts at, whether each write is waited
/// for, and the registers by their distance from the engine's first.
type List = (usize, bool, &'static [u32]);

const FIRST_NINE: &[u32] = &[
    0x244, 0x34, 0x30, 0x38, 0x3C, 0x168, 0x140, 0x110, 0x11C, 0x114, 0x118, 0x1C0, 0x1C4, 0x1C8,
];
const FIRST_ELEVEN: &[u32] = &[
    0x244, 0x34, 0x30, 0x38, 0x3C, 0x168, 0x140, 0x110, 0x11C, 0x114, 0x118, 0x1C0, 0x1C4, 0x1C8,
    0x180,
];
const FIRST_TWELVE: &[u32] = &[
    0x244, 0x34, 0x30, 0x38, 0x3C, 0x168, 0x140, 0x110, 0x1C0, 0x1C4, 0x1C8, 0x180, 0x2B4,
];
const FIRST_ALCHEMIST: &[u32] = &[
    0x244, 0x34, 0x30, 0x38, 0x3C, 0x168, 0x140, 0x110, 0x1C0, 0x1C4, 0x1C8, 0x180, 0x2B4, 0x120,
    0x124,
];
const TABLES: &[u32] = &[
    0x3A8, 0x28C, 0x288, 0x284, 0x280, 0x27C, 0x278, 0x274, 0x270,
];
const TABLES_XE2: &[u32] = &[
    0x3A8, 0x3AC, 0x108, 0x284, 0x280, 0x27C, 0x278, 0x274, 0x270,
];
const POWER: &[u32] = &[0xC8];
const COPY_CONTROL: &[u32] = &[0x200];
const COPY_CONTROL_XE2: &[u32] = &[0x200, 0x204];
const PREEMPTION: &[u32] = &[0x1B0, 0x5A8, 0x5AC];
const PREEMPTION_LATER: &[u32] = &[0x5A8, 0x5AC];
const ELEVEN_THIRD: &[u32] = &[0x1B0];

const FIRST_PLACE: usize = 0x01;
const TABLES_PLACE: usize = 0x21;
const THIRD_PLACE: usize = 0x34;
const LATER_THIRD_PLACE: usize = 0x36;
const POWER_PLACE: usize = 0x41;

/// The words of values that the driver sets.
const CONTROL: usize = 0x03;
const HEAD: usize = 0x05;
const TAIL: usize = 0x07;
const START: usize = 0x09;
const RING_CONTROL: usize = 0x0B;
const SPACE_NUMBER: usize = 0x2F;
const TABLES_HIGH: usize = 0x31;
const TABLES_LOW: usize = 0x33;
const POWER_VALUE: usize = 0x43;

fn lists(chip: &Chip, kind: EngineKind) -> Vec<List> {
    let first = match chip.version {
        ..1100 => FIRST_NINE,
        ..1200 if kind == EngineKind::Drawing => FIRST_ELEVEN,
        ..1200 => FIRST_NINE,
        ..1255 => FIRST_TWELVE,
        _ => FIRST_ALCHEMIST,
    };
    let tables = if chip.version >= 2000 {
        TABLES_XE2
    } else {
        TABLES
    };
    let mut all = Vec::from([(FIRST_PLACE, true, first), (TABLES_PLACE, true, tables)]);
    match (kind, chip.version) {
        (EngineKind::Drawing, version) => {
            match version {
                ..1100 => {}
                ..1200 => all.push((THIRD_PLACE, true, ELEVEN_THIRD)),
                ..1270 => all.push((THIRD_PLACE, true, PREEMPTION)),
                _ => all.push((LATER_THIRD_PLACE, true, PREEMPTION_LATER)),
            }
            all.push((POWER_PLACE, false, POWER));
        }
        (EngineKind::Copy, ..1200) => all.push((POWER_PLACE, true, COPY_CONTROL)),
        (EngineKind::Copy, 2000..) => all.push((POWER_PLACE, true, COPY_CONTROL_XE2)),
        _ => {}
    }
    all
}

/// What a context starts with, besides its ring.
#[derive(Debug, Clone, Copy)]
pub struct Beginning {
    /// The first of its page tables, as the engine takes it, and its address space's number.
    pub tables: u64,
    pub space: u32,
    /// The request for the engine's power.
    pub power: u32,
}

/// A submission that isn't known to be done: its number and where its words start.
#[derive(Debug, Clone, Copy)]
struct Sent {
    number: u64,
    start: u32,
}

/// A queue's context and ring.
#[derive(Debug)]
pub struct Context {
    pub image: Page,
    pub ring: Page,
    kind: EngineKind,
    chip: Chip,
    /// Its number, by which the engine tells contexts apart, and its place in the driver's table.
    number: u32,
    place: u64,
    beginning: Beginning,
    sent: VecDeque<Sent>,
    /// The end of the last submission, and the same after a few words that do nothing: the
    /// engine hangs when it is given a context again whose ring it has just finished.
    tail: u32,
    padded_tail: u32,
    loaded_tail: Option<u32>,
}

/// The most words that a submission may have.
pub const MOST_WORDS: usize = (RING_BYTES / 4) as usize / 2 - 16;

impl Context {
    pub fn new(
        chip: Chip,
        kind: EngineKind,
        number: u32,
        place: u64,
        beginning: Beginning,
        (image, ring): (Page, Page),
    ) -> Self {
        let mut own = Self {
            image,
            ring,
            kind,
            chip,
            number,
            place,
            beginning,
            sent: VecDeque::new(),
            tail: 0,
            padded_tail: 0,
            loaded_tail: None,
        };
        own.write_image(0);
        own
    }

    fn set(&self, word: usize, value: u32) {
        self.image.write32(REGISTERS_START + word, value);
    }

    /// Writes the image as that of a context that never ran, whose ring goes on at `head`.
    fn write_image(&mut self, head: u32) {
        const VALID: u32 = 1;
        const STARTS_FRESH: u32 = 1;
        const WITHOUT_STREAMER: u32 = 1 << 1;
        const SAVES: u32 = 1 << 2;
        const WAITS_FOR_SWITCH: u32 = 1 << 3;
        const PAGE_WORDS: usize = 1024;
        for word in 0..PAGE_WORDS / 2 {
            self.image.write(word, 0);
            self.image.write(REGISTERS_START / 2 + word, 0);
        }
        let first = base(self.kind);
        let relative = if self.chip.version >= 1100 {
            IS_RELATIVE
        } else {
            0
        };
        let mut end = 0;
        for (start, waits, registers) in lists(&self.chip, self.kind) {
            let count = registers.len();
            let waits = if waits { WAITS } else { 0 };
            self.set(start, LOAD | relative | waits | (2 * count as u32 - 1));
            for (place, register) in registers.iter().enumerate() {
                self.set(start + 1 + 2 * place, first as u32 + register);
            }
            end = start + 1 + 2 * count;
        }
        self.set(end, END | u32::from(self.chip.version >= 1100));

        let mut control = (WAITS_FOR_SWITCH | STARTS_FRESH) * (1 << 16 | 1);
        if self.chip.version < 1100 {
            control |= (WITHOUT_STREAMER | SAVES) << 16;
        }
        self.set(CONTROL, control);
        self.set(HEAD, head);
        self.set(TAIL, head);
        self.set(START, (self.place + RING_START) as u32);
        self.set(RING_CONTROL, RING_BYTES - 4096 | VALID);
        self.set(TABLES_HIGH, (self.beginning.tables >> 32) as u32);
        self.set(TABLES_LOW, self.beginning.tables as u32);
        if self.chip.version >= 2000 {
            self.set(SPACE_NUMBER, self.beginning.space);
        }
        if self.kind == EngineKind::Drawing {
            self.set(POWER_VALUE, self.beginning.power);
        }
        self.loaded_tail = None;
    }

    /// Whether the ring has room for so many words, when submissions up to `done` are done.
    pub fn has_room(&mut self, words: usize, done: u64) -> bool {
        const KEPT: u32 = 64;
        while self.sent.front().is_some_and(|sent| sent.number <= done) {
            self.sent.pop_front();
        }
        let Some(first) = self.sent.front() else {
            return words <= MOST_WORDS;
        };
        let used = self.padded_tail.wrapping_sub(first.start) % RING_BYTES;
        let to_end = RING_BYTES - self.padded_tail;
        let needed = words as u32 * 4 + KEPT;
        let padding = if needed > to_end { to_end } else { 0 };
        used + padding + needed < RING_BYTES
    }

    /// Puts the words of submission `number` into the ring.
    pub fn put(&mut self, number: u64, mut words: Vec<u32>) {
        const PAD_WORDS: usize = 2;
        if !words.len().is_multiple_of(2) {
            words.push(packets::NOTHING);
        }
        let mut at = self.padded_tail / 4;
        let all = (words.len() + PAD_WORDS) as u32;
        if at + all > RING_BYTES / 4 {
            for word in at..RING_BYTES / 4 {
                self.ring.write32(word as usize, packets::NOTHING);
            }
            at = 0;
        }
        let start = at * 4;
        for word in words.into_iter().chain([packets::NOTHING; PAD_WORDS]) {
            self.ring.write32(at as usize, word);
            at += 1;
        }
        self.sent.push_back(Sent { number, start });
        self.tail = (at - PAD_WORDS as u32) * 4;
        self.padded_tail = at * 4 % RING_BYTES;
    }

    /// Whether the engine doesn't know of all that is in the ring.
    pub fn has_news(&self) -> bool {
        ![Some(self.tail), Some(self.padded_tail)].contains(&self.loaded_tail)
    }

    /// Makes the image ready to be loaded; the words that name it to the engine.
    pub fn descriptor(&mut self) -> u64 {
        const VALID: u64 = 1;
        const LOADS_ALWAYS: u64 = 1 << 2;
        const LONG_ADDRESSES: u64 = 3 << 3;
        const HAS_OWN_TABLES: u64 = 1 << 8;
        let mut flags = VALID | LONG_ADDRESSES | HAS_OWN_TABLES;
        let tail = if self.loaded_tail == Some(self.tail) {
            self.padded_tail
        } else {
            if self.loaded_tail == Some(self.padded_tail) {
                flags |= LOADS_ALWAYS;
            }
            self.tail
        };
        self.set(TAIL, tail);
        self.loaded_tail = Some(tail);
        let number = u64::from(self.number);
        let name = match (self.chip.version, self.kind) {
            (1255.., _) => number << 39,
            (1100.., EngineKind::Copy) => number << 37 | 3 << 61,
            _ => number << 37,
        };
        self.place | flags | name
    }

    /// Starts the context over after a reset of its engine: without what `done` names and what
    /// came before.
    pub fn start_over(&mut self, done: u64) {
        while self.sent.front().is_some_and(|sent| sent.number <= done) {
            self.sent.pop_front();
        }
        let head = self
            .sent
            .front()
            .map_or(self.padded_tail, |sent| sent.start);
        self.write_image(head);
        if self.sent.is_empty() {
            self.tail = self.padded_tail;
        }
    }

    pub fn number(&self) -> u32 {
        self.number
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::render::Pages;
    use crate::gpu::render::radix::tests::TestPages;

    fn context(device: u16, kind: EngineKind, pages: &mut TestPages) -> Context {
        let memory = (
            pages.take(IMAGE_BYTES).unwrap(),
            pages.take(RING_BYTES.into()).unwrap(),
        );
        let beginning = Beginning {
            tables: 0x12_3456_7000,
            space: 5,
            power: 0x8000_0088,
        };
        let chip = Chip::of(device).unwrap();
        Context::new(chip, kind, 9, 0x24_0000, beginning, memory)
    }

    fn give_back(context: Context, mut pages: TestPages) {
        pages.give_back(context.image);
        pages.give_back(context.ring);
        assert!(pages.taken.is_empty());
    }

    #[test]
    fn every_value_stands_after_its_register() {
        for device in [0x1912, 0x8A52, 0x9A49, 0x56A0, 0x7D55, 0xE20B] {
            let mut pages = TestPages::default();
            let own = context(device, EngineKind::Drawing, &mut pages);
            let word = |at: usize| own.image.read32(REGISTERS_START + at);
            for (value, register) in [
                (CONTROL, 0x2244),
                (HEAD, 0x2034),
                (TAIL, 0x2030),
                (START, 0x2038),
                (RING_CONTROL, 0x203C),
                (TABLES_HIGH, 0x2274),
                (TABLES_LOW, 0x2270),
                (POWER_VALUE, 0x20C8),
                (SPACE_NUMBER, 0x2278),
            ] {
                assert_eq!(word(value - 1), register, "{device:x}");
            }
            assert_eq!(word(TABLES_HIGH), 0x12);
            assert_eq!(word(TABLES_LOW), 0x3456_7000);
            assert_eq!(word(START), 0x26_0000);
            assert_eq!(word(RING_CONTROL), 0x7001);
            give_back(own, pages);
        }
    }

    #[test]
    fn a_finished_ring_is_never_given_twice_the_same() {
        let mut pages = TestPages::default();
        let mut own = context(0x9A49, EngineKind::Compute, &mut pages);
        own.put(1, alloc::vec![1, 2, 3]);
        assert!(own.has_news());
        let tail = |own: &Context| own.image.read32(REGISTERS_START + TAIL);
        let first = own.descriptor();
        assert_eq!(first, 0x24_0000 | 0x119 | 9 << 37);
        assert_eq!(tail(&own), 16);
        assert!(!own.has_news());
        assert_eq!(own.descriptor(), first);
        assert_eq!(tail(&own), 24);
        assert_eq!(own.descriptor(), first | 4);
        assert_eq!(tail(&own), 16);
        give_back(own, pages);
    }

    #[test]
    fn the_ring_goes_round_and_starts_over_at_what_isnt_done() {
        let mut pages = TestPages::default();
        let mut own = context(0x1912, EngineKind::Drawing, &mut pages);
        let words = alloc::vec![7; 3000];
        for number in 1..=2 {
            assert!(own.has_room(words.len(), 0));
            own.put(number, words.clone());
        }
        assert!(!own.has_room(2000, 0));
        assert!(own.has_room(2000, 1));
        own.put(3, alloc::vec![7; 2000]);
        assert_eq!(own.tail, 2000 * 4);
        own.start_over(2);
        assert_eq!(own.image.read32(REGISTERS_START + HEAD), 0);
        own.start_over(3);
        assert_eq!(own.image.read32(REGISTERS_START + HEAD), 2002 * 4);
        give_back(own, pages);
    }
}
