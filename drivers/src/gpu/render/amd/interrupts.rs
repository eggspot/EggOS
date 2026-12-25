//! The ring in which AMD's GPUs say what happened: 32 bytes for each interrupt, with the block
//! that it came from, what it was, and the address space it was about.

use super::registers::{Block, Register, Registers};
use super::window::{FALLBACK, INTERRUPT_RING, Window};
use crate::io::RegisterIo;
use alloc::vec::Vec;

const CONTROL: Register = Register(0x80, 0);
const WRITTEN_BACK_HIGH: Register = Register(0x85, 0);
const WRITTEN_BACK_LOW: Register = Register(0x86, 0);
const DOORBELL: Register = Register(0x87, 0);
const FLOOD: Register = Register(0xD5, 0);
const STORM_DELAY: Register = Register(0xF1, 0);
const BUS_CONTROL: Register = Register(0xF1, 2);
const BUS_FALLBACK: Register = Register(0xF2, 2);

const ENABLED: u32 = 1;
const WRITES_BACK: u32 = 1 << 8;
const FINDS_OVERFLOW: u32 = 1 << 16;
const INTERRUPTS: u32 = 1 << 17;
const SNOOPS: u32 = 1 << 20;
const ARMS_AGAIN: u32 = 1 << 21;
const WITHOUT_TABLES: u32 = 4 << 28;
const CLEARS_OVERFLOW: u32 = 1 << 31;
const PLACE_MASK: u32 = INTERRUPT_RING.bytes as u32 - 1 & !3;
const HAS_OVERFLOWN: u32 = 1;
const ENTRY_BYTES: u32 = 32;

const FROM_GRAPHICS: u32 = 0x0A;
const FROM_HUB: u32 = 0x12;
const FROM_COMMANDS: u32 = 0x14;
const FROM_GRAPHICS_HUB: u32 = 0x1B;
const BAD_OPERATION: u32 = 183;
const FORBIDDEN_REGISTER: u32 = 184;
const FORBIDDEN_INSTRUCTION: u32 = 185;

/// What an interrupt was about, where the driver has to do something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// An access outside of an address space, by the hub's number for the space.
    Fault {
        space: u32,
        address: u64,
        is_graphics: bool,
    },
    /// Commands that the processor doesn't take, on a ring by its processor and pipe.
    BadCommands { processor: u32, pipe: u32 },
}

/// The ring, as far as it has been read.
#[derive(Debug, Clone, Copy)]
pub struct Interrupts {
    window: Window,
    read: u32,
}

struct Places {
    base: Register,
    read: Register,
    written: Register,
}

fn places(version: (u8, u8, u8)) -> Places {
    match version.0 {
        7.. => Places {
            base: Register(0x83, 0),
            read: Register(0x81, 0),
            written: Register(0x82, 0),
        },
        _ => Places {
            base: Register(0x81, 0),
            read: Register(0x83, 0),
            written: Register(0x84, 0),
        },
    }
}

fn decode(words: [u32; 8]) -> Option<Event> {
    let [first, _, _, _, low, high, ..] = words;
    let (client, source) = (first & 0xFF, first >> 8 & 0xFF);
    let ring = first >> 16 & 0xFF;
    match (client, source) {
        (FROM_HUB | FROM_GRAPHICS | FROM_GRAPHICS_HUB, 0) => Some(Event::Fault {
            space: first >> 24 & 0xF,
            address: u64::from(low) << 12 | u64::from(high & 0xF) << 44,
            is_graphics: client != FROM_HUB,
        }),
        (FROM_COMMANDS, BAD_OPERATION | FORBIDDEN_REGISTER | FORBIDDEN_INSTRUCTION) => {
            Some(Event::BadCommands {
                processor: ring >> 2 & 3,
                pipe: ring & 3,
            })
        }
        _ => None,
    }
}

impl Interrupts {
    /// Has the GPU write its interrupts to the ring and send messages for them.
    pub fn start<R: RegisterIo>(registers: &Registers<R>, window: Window) -> Self {
        let block = Block::Interrupts;
        let version = registers.blocks.version(block);
        let places = places(version);
        registers.change(block, CONTROL, ENABLED | INTERRUPTS, 0);
        window.clear(INTERRUPT_RING);
        let fallback = window.address(FALLBACK, 0);
        registers.write(Block::Bus, BUS_FALLBACK, (fallback >> 8) as u32);
        const READS_FALLBACK_AND_SKIPS_CACHES: u32 = 1 | 1 << 3;
        registers.change(Block::Bus, BUS_CONTROL, READS_FALLBACK_AND_SKIPS_CACHES, 0);
        let address = window.address(INTERRUPT_RING, 0);
        registers.write_wide(block, places.base, address >> 8);
        let size = (INTERRUPT_RING.bytes / 4).ilog2() << 1;
        let control = WITHOUT_TABLES
            | CLEARS_OVERFLOW
            | FINDS_OVERFLOW
            | WRITES_BACK
            | SNOOPS
            | ARMS_AGAIN
            | size;
        registers.write(block, CONTROL, control);
        let written_back = window.address(super::window::POINTERS, INTERRUPTS_WRITTEN);
        registers.write(block, WRITTEN_BACK_LOW, written_back as u32);
        registers.write(
            block,
            WRITTEN_BACK_HIGH,
            (written_back >> 32) as u32 & 0xFFFF,
        );
        registers.write(block, places.written, 0);
        registers.write(block, places.read, 0);
        registers.write(block, DOORBELL, 0);
        if version.0 >= 6 {
            const LIMITS_FLOODS: u32 = 1 << 3;
            registers.change(block, FLOOD, LIMITS_FLOODS, LIMITS_FLOODS);
            registers.change(block, STORM_DELAY, 0xFFF, 3);
        }
        let running = control & !CLEARS_OVERFLOW | ENABLED | INTERRUPTS;
        registers.write(block, CONTROL, running);
        Self { window, read: 0 }
    }

    /// What happened since the last look.
    pub fn take<R: RegisterIo>(&mut self, registers: &Registers<R>) -> Vec<Event> {
        let block = Block::Interrupts;
        let places = places(registers.blocks.version(block));
        let written = registers.read(block, places.written);
        let end = written & PLACE_MASK & !(ENTRY_BYTES - 1);
        if written & HAS_OVERFLOWN != 0 {
            registers.change(block, CONTROL, CLEARS_OVERFLOW, CLEARS_OVERFLOW);
            registers.change(block, CONTROL, CLEARS_OVERFLOW, 0);
            registers.write(block, places.read, end);
            self.read = end;
        }
        let mut events = Vec::new();
        if self.read == end {
            return events;
        }
        while self.read != end {
            let start = u64::from(self.read / 4);
            let words =
                core::array::from_fn(|word| self.window.read(INTERRUPT_RING, start + word as u64));
            events.extend(decode(words));
            self.read = (self.read + ENTRY_BYTES) & PLACE_MASK;
        }
        registers.write(block, places.read, self.read);
        events
    }
}

/// Where in the list of pointers the ring's end is written, in bytes.
const INTERRUPTS_WRITTEN: u64 = 0xF00;

#[cfg(test)]
mod tests {
    use super::super::registers::Blocks;
    use super::super::window::OWN_BYTES;
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn entries_say_what_happened() {
        let fault = [0x0500_000A, 0, 0, 0, 0x1234_5678, 0x3, 0, 0];
        assert_eq!(
            decode(fault),
            Some(Event::Fault {
                space: 5,
                address: 0x3123_4567_8000,
                is_graphics: true
            })
        );
        let bad = [0x0009_B714, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            decode(bad),
            Some(Event::BadCommands {
                processor: 2,
                pipe: 1
            })
        );
        assert_eq!(decode([0x0000_B514, 0, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn the_ring_is_read_to_its_end_and_over_it() {
        let blocks = Blocks::known(0x687F).unwrap();
        let registers = Registers::new(FakeRegs::default(), 1 << 20, blocks);
        let mut memory = alloc::vec![0u64; OWN_BYTES as usize / 8];
        let window = Window {
            pointer: memory.as_mut_ptr().cast(),
            start: 0,
            video_start: 0,
        };
        let mut interrupts = Interrupts::start(&registers, window);
        let last = INTERRUPT_RING.bytes as u32 - ENTRY_BYTES;
        interrupts.read = last;
        window.write(INTERRUPT_RING, u64::from(last / 4), 0x0300_0012);
        window.write(INTERRUPT_RING, 0, 0x0400_001B);
        let written = (0x10A0 + 0x84) * 4;
        registers
            .io
            .script_reads(written, &[ENTRY_BYTES, ENTRY_BYTES]);
        let spaces: Vec<u32> = interrupts
            .take(&registers)
            .into_iter()
            .map(|event| match event {
                Event::Fault { space, .. } => space,
                Event::BadCommands { .. } => 0,
            })
            .collect();
        assert_eq!(spaces, [3, 4]);
        assert_eq!(interrupts.take(&registers), []);
    }
}
