//! What the driver itself writes to the rings: calls of programs' commands in their address
//! space, flushes before them, and the number that says they are done. The command processors take
//! one kind of packets, the copy engine another.

use super::registers::Generation;
use alloc::vec::Vec;

const NOTHING: u32 = 0x10;
const CONTROL_CONTEXT: u32 = 0x28;
const CALL: u32 = 0x3F;
const SIGNAL: u32 = 0x49;
const FLUSH: u32 = 0x58;
const SWITCH_BUFFER: u32 = 0x8B;

/// The most words that a call can have.
pub const MOST_CALLED: u32 = (1 << 20) - 1;

const fn header(operation: u32, words: u32) -> u32 {
    3 << 30 | (words - 1) << 16 | operation << 8
}

fn push(ring: &mut Vec<u32>, operation: u32, words: &[u32]) {
    ring.push(header(operation, words.len() as u32));
    ring.extend_from_slice(words);
}

const fn halves(value: u64) -> [u32; 2] {
    [value as u32, (value >> 32) as u32]
}

/// Has the state of drawing stay as the commands set it.
pub fn keep_context(ring: &mut Vec<u32>) {
    const LOADS_NOTHING: u32 = 1 << 31;
    push(ring, CONTROL_CONTEXT, &[LOADS_NOTHING, LOADS_NOTHING]);
}

/// Empties every cache before commands, which may use memory that others have written.
pub fn flush_caches(ring: &mut Vec<u32>, generation: Generation) {
    const POLL: u32 = 10;
    const EVERYTHING: [u32; 4] = [u32::MAX, 0xFF_FFFF, 0, 0];
    let [bytes_low, bytes_high, start_low, start_high] = EVERYTHING;
    if generation == Generation::Nine {
        const CODE: u32 = 1 << 29;
        const CONSTANTS: u32 = 1 << 27;
        const SECOND_LEVEL: u32 = 1 << 23 | 1 << 18;
        const FIRST_LEVEL: u32 = 1 << 22;
        let caches = CODE | CONSTANTS | SECOND_LEVEL | FIRST_LEVEL;
        let words = [caches, bytes_low, bytes_high, start_low, start_high, POLL];
        push(ring, FLUSH, &words);
        return;
    }
    const CODE: u32 = 1;
    const METADATA: u32 = 1 << 4 | 1 << 5;
    const CONSTANTS: u32 = 1 << 7;
    const VECTORS: u32 = 1 << 8;
    const ARRAY: u32 = 1 << 9;
    const SECOND_LEVEL: u32 = 1 << 14 | 1 << 15;
    let mut caches = CODE | CONSTANTS | VECTORS | SECOND_LEVEL;
    if generation < Generation::Twelve {
        caches |= METADATA | ARRAY;
    }
    let words = [
        0, bytes_low, bytes_high, start_low, start_high, POLL, caches,
    ];
    push(ring, FLUSH, &words);
}

/// Runs a program's commands in its address space.
pub fn call(ring: &mut Vec<u32>, address: u64, words: u32, space: u32, is_compute: bool) {
    const IS_VALID: u32 = 1 << 23;
    let [low, high] = halves(address);
    let valid = if is_compute { IS_VALID } else { 0 };
    push(ring, CALL, &[low, high, words | space << 24 | valid]);
}

/// Ends the constant engine's part of a frame, which older drawing rings wait for.
pub fn switch_buffer(ring: &mut Vec<u32>) {
    push(ring, SWITCH_BUFFER, &[0]);
}

/// Writes a number when all before is done and its caches are written back, and interrupts.
pub fn signal(ring: &mut Vec<u32>, generation: Generation, address: u64, value: u64) {
    const END_OF_ALL: u32 = 0x14 | 5 << 8;
    let caches = match generation {
        Generation::Nine => 1 << 15 | 1 << 16 | 1 << 17 | 1 << 21,
        Generation::Twelve => 1 << 21 | 1 << 22 | 3 << 25,
        _ => 1 << 12 | 1 << 13 | 1 << 21 | 1 << 22 | 3 << 25,
    };
    const WRITES_WIDE: u32 = 2 << 29;
    const INTERRUPTS: u32 = 2 << 24;
    let [address_low, address_high] = halves(address);
    let [low, high] = halves(value);
    let words = [
        END_OF_ALL | caches,
        WRITES_WIDE | INTERRUPTS,
        address_low,
        address_high,
        low,
        high,
        0,
    ];
    push(ring, SIGNAL, &words);
}

/// A packet that does nothing.
pub fn nothing(ring: &mut Vec<u32>) {
    push(ring, NOTHING, &[0]);
}

/// The copy engine's packets.
pub mod copy {
    use super::{Generation, halves};
    use alloc::vec::Vec;

    const CALL: u32 = 4;
    const SIGNAL: u32 = 5;
    const INTERRUPT: u32 = 6;
    const FILL: u32 = 11;
    const CALL_WORDS: usize = 6;
    const CALL_ENDS_AT: usize = 8;
    /// The most bytes that a fill can have.
    const MOST_FILLED: u64 = 1 << 22;

    /// Runs a program's commands. A call has to end at a multiple of 8 words of the ring, which
    /// `written` words are in.
    pub fn call(ring: &mut Vec<u32>, written: u64, address: u64, words: u32, space: u32) {
        while !(written as usize + ring.len() + CALL_WORDS).is_multiple_of(CALL_ENDS_AT) {
            ring.push(0);
        }
        let [low, high] = halves(address);
        ring.extend([CALL | space << 16, low, high, words, 0, 0]);
    }

    /// Writes a number when all before is done, and interrupts.
    pub fn signal(ring: &mut Vec<u32>, generation: Generation, address: u64, value: u64) {
        const UNCACHED: u32 = 3 << 16;
        let header = match generation {
            Generation::Nine => SIGNAL,
            _ => SIGNAL | UNCACHED,
        };
        for (word, place) in halves(value).into_iter().zip([address, address + 4]) {
            let [low, high] = halves(place);
            ring.extend([header, low, high, word]);
        }
        ring.extend([INTERRUPT, 0]);
    }

    /// Fills memory with zeros.
    pub fn clear(ring: &mut Vec<u32>, mut address: u64, mut bytes: u64) {
        while bytes > 0 {
            let own = bytes.min(MOST_FILLED);
            let [low, high] = halves(address);
            ring.extend([FILL, low, high, 0, own as u32 - 1]);
            address += own;
            bytes -= own;
        }
    }

    /// The words that a fill of so many bytes takes.
    pub fn clear_words(bytes: u64) -> u64 {
        bytes.div_ceil(MOST_FILLED) * 5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_say_how_long_they_are() {
        for generation in [Generation::Nine, Generation::Ten, Generation::Twelve] {
            let mut ring = Vec::new();
            keep_context(&mut ring);
            flush_caches(&mut ring, generation);
            call(&mut ring, 0x12_3456_7000, 64, 3, true);
            switch_buffer(&mut ring);
            signal(&mut ring, generation, 0x80_0000_0008, 5);
            nothing(&mut ring);
            let mut at = 0;
            let mut operations = Vec::new();
            while at < ring.len() {
                assert_eq!(ring[at] >> 30, 3);
                operations.push(ring[at] >> 8 & 0xFF);
                at += 2 + (ring[at] >> 16 & 0x3FFF) as usize;
            }
            assert_eq!(at, ring.len());
            assert_eq!(operations, [0x28, 0x58, 0x3F, 0x8B, 0x49, 0x10]);
        }
    }

    #[test]
    fn calls_have_the_space_and_the_words() {
        let mut ring = Vec::new();
        call(&mut ring, 0x12_3456_7000, 64, 3, true);
        assert_eq!(
            ring,
            [0xC002_3F00, 0x3456_7000, 0x12, 64 | 3 << 24 | 1 << 23]
        );
    }

    #[test]
    fn calls_of_the_copy_engine_end_at_eight_words() {
        for written in 0..16 {
            let mut ring = Vec::new();
            copy::call(&mut ring, written, 0x1000, 16, 2);
            assert_eq!((written as usize + ring.len()) % 8, 0);
            assert_eq!(ring[ring.len() - 6], 4 | 2 << 16);
        }
    }

    #[test]
    fn large_fills_are_cut() {
        let mut ring = Vec::new();
        copy::clear(&mut ring, 0x1000, (4 << 20) + 4096);
        assert_eq!(ring.len() as u64, copy::clear_words((4 << 20) + 4096));
        assert_eq!(ring[4], (4 << 20) - 1);
        assert_eq!(ring[5..], [11, 0x40_1000, 0, 0, 4095]);
    }
}
