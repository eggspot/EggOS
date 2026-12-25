//! The few commands that the driver itself puts around those of programs.

use super::chips::{Chip, Family};
use super::engines::EngineKind;
use super::memory::kind_for_copies;
use alloc::vec::Vec;

pub const NOTHING: u32 = 0;
const INTERRUPT: u32 = 0x02 << 23;
const CHECK: u32 = 0x05 << 23;
const SWITCHES: u32 = 0x08 << 23;
const CALL: u32 = 0x31 << 23 | 1;
const LOAD_REGISTERS: u32 = 0x22 << 23;
const FLUSH_COPIES: u32 = 0x26 << 23;
const FLUSH: u32 = 0x7A00_0004;

const IN_PROGRAM_TABLES: u32 = 1 << 8;
const KEEPS_FROM_READING_AHEAD: u32 = 1 << 8;

/// What a flush does, in its first word on the newer chips.
const DATA_PORT: u32 = 1 << 9;
const COMPRESSION: u32 = 1 << 13;
/// And in its second.
mod flush {
    pub const DEPTH: u32 = 1;
    pub const AT_SCOREBOARD: u32 = 1 << 1;
    pub const STATE: u32 = 1 << 2;
    pub const CONSTANTS: u32 = 1 << 3;
    pub const VERTICES: u32 = 1 << 4;
    pub const DATA: u32 = 1 << 5;
    pub const ENABLE: u32 = 1 << 7;
    pub const TEXTURES: u32 = 1 << 10;
    pub const CODE: u32 = 1 << 11;
    pub const TARGETS: u32 = 1 << 12;
    pub const DEPTH_STALL: u32 = 1 << 13;
    pub const WRITES_LONG: u32 = 1 << 14;
    pub const PIXEL_SYNC: u32 = 1 << 17;
    pub const TRANSLATIONS: u32 = 1 << 18;
    pub const STALL: u32 = 1 << 20;
    pub const IN_DRIVER_TABLE: u32 = 1 << 24;
    pub const THIRD_LEVEL: u32 = 1 << 27;
    pub const TILES: u32 = 1 << 28;
    pub const COMMANDS: u32 = 1 << 29;
    /// What the engine for compute shaders doesn't have.
    pub const OF_DRAWING: u32 =
        TARGETS | DEPTH | TILES | DEPTH_STALL | AT_SCOREBOARD | PIXEL_SYNC | VERTICES;
}

fn flush_words(words: &mut Vec<u32>, first: u32, flags: u32, address: u32, value: u64) {
    words.extend([
        FLUSH | first,
        flags,
        address,
        0,
        value as u32,
        (value >> 32) as u32,
    ]);
}

/// Alchemist and Meteor Lake lose the next flush without one before it.
fn needs_flush_before(chip: &Chip) -> bool {
    (1255..2000).contains(&chip.version)
}

/// Has an engine forget everything that it remembers of memory and of where it is. `scratch`
/// is where it may write in the driver's table.
pub fn forget(words: &mut Vec<u32>, chip: &Chip, kind: EngineKind, scratch: u32) {
    let is_new = chip.version >= 1200;
    if is_new {
        words.push(CHECK | KEEPS_FROM_READING_AHEAD | 1);
    }
    if kind == EngineKind::Copy {
        flush_copies(words, scratch, 0, true);
    } else {
        let marks = flush::WRITES_LONG | flush::IN_DRIVER_TABLE;
        if needs_flush_before(chip) && kind == EngineKind::Drawing {
            flush_words(words, 0, flush::DEPTH, 0, 0);
        }
        if chip.version < 1100 {
            flush_words(words, 0, 0, 0, 0);
        }
        let mut flags = flush::STALL
            | flush::TRANSLATIONS
            | flush::CODE
            | flush::TEXTURES
            | flush::VERTICES
            | flush::CONSTANTS
            | flush::STATE
            | marks;
        if chip.version >= 1100 {
            flags |= flush::COMMANDS;
        }
        if kind == EngineKind::Compute {
            flags &= !flush::OF_DRAWING;
        }
        flush_words(words, 0, flags, scratch, 0);
    }
    if is_new {
        words.push(CHECK | KEEPS_FROM_READING_AHEAD);
    }
}

fn flush_copies(words: &mut Vec<u32>, address: u32, value: u64, forgets: bool) {
    const FORGETS_TRANSLATIONS: u32 = 1 << 18;
    const WRITES: u32 = 1 << 14;
    const LONG: u32 = 3;
    const IN_DRIVER_TABLE: u32 = 1 << 2;
    let forgets = if forgets { FORGETS_TRANSLATIONS } else { 0 };
    words.extend([
        FLUSH_COPIES | WRITES | LONG | forgets,
        address | IN_DRIVER_TABLE,
        0,
        value as u32,
        (value >> 32) as u32,
    ]);
}

/// Loads registers, by where they are.
pub fn load_registers(words: &mut Vec<u32>, settings: &[(u32, u32)]) {
    const MOST: usize = 63;
    for some in settings.chunks(MOST) {
        words.push(LOAD_REGISTERS | (2 * some.len() as u32 - 1));
        words.extend(some.iter().flat_map(|&(register, value)| [register, value]));
    }
}

/// Lets another context come in between, or not.
pub fn allow_switches(words: &mut Vec<u32>, is_allowed: bool) {
    words.push(SWITCHES | u32::from(is_allowed));
}

/// Runs a program's commands, up to where they say that they end.
pub fn call(words: &mut Vec<u32>, address: u64) {
    words.extend([
        CALL | IN_PROGRAM_TABLES,
        address as u32,
        (address >> 32) as u32,
    ]);
}

/// Has everything arrive in memory, writes `value` to `address` in the driver's table and
/// says so to the processor.
pub fn signal(words: &mut Vec<u32>, chip: &Chip, kind: EngineKind, address: u32, value: u64) {
    if kind == EngineKind::Copy {
        flush_copies(words, address, value, false);
    } else {
        let mut first = 0;
        let mut flags = flush::STALL | flush::TARGETS | flush::DEPTH | flush::DATA | flush::ENABLE;
        if chip.version >= 1100 {
            flags |= flush::TILES;
        }
        if chip.version >= 1200 {
            first |= DATA_PORT;
            if chip.version < 1255 {
                flags |= flush::DEPTH_STALL;
            }
            if chip.version < 1270 {
                flags |= flush::THIRD_LEVEL;
            }
        }
        if matches!(chip.family, Family::MeteorLake | Family::ArrowLake) {
            first |= COMPRESSION;
        }
        if kind == EngineKind::Compute {
            flags &= !flush::OF_DRAWING;
        }
        if needs_flush_before(chip) && kind == EngineKind::Drawing {
            flush_words(words, 0, flush::DEPTH, 0, 0);
        }
        flush_words(words, first, flags, 0, 0);
        let marks = flush::STALL | flush::ENABLE | flush::WRITES_LONG | flush::IN_DRIVER_TABLE;
        flush_words(words, 0, marks, address, value);
    }
    words.push(INTERRUPT);
    allow_switches(words, true);
}

/// The most that one command clears.
pub const MOST_CLEARED: u64 = 64 << 20;

/// Fills a part of the GPU's own memory, whole pages of it, with zeros: a picture of 1024
/// pixels in each row.
pub fn clear(words: &mut Vec<u32>, chip: &Chip, address: u64, bytes: u64) {
    const FILL: u32 = 2 << 29 | 0x44 << 22 | 2 << 19;
    const ROW_BYTES: u32 = 4096;
    let length = if chip.version < 1255 { 11 } else { 16 };
    let kind = kind_for_copies(chip) << if chip.version >= 2000 { 24 } else { 22 };
    let rows = (bytes / u64::from(ROW_BYTES)) as u32;
    words.extend([
        FILL | (length - 2),
        kind | (ROW_BYTES - 1),
        0,
        rows << 16 | ROW_BYTES / 4,
        address as u32,
        (address >> 32) as u32,
    ]);
    words.extend((6..length).map(|_| 0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_writes_its_number_last() {
        let chip = Chip::of(0x9A49).unwrap();
        let mut words = Vec::new();
        signal(&mut words, &chip, EngineKind::Drawing, 0x1000, 7 << 32 | 9);
        assert_eq!(words.len(), 14);
        assert_eq!(words[..2], [0x7A00_0204, 0x1810_30A1]);
        assert_eq!(words[6..12], [0x7A00_0004, 0x0110_4080, 0x1000, 0, 9, 7]);
        assert_eq!(words[12..], [0x0100_0000, 0x0400_0001]);
    }

    #[test]
    fn the_copy_engine_has_its_own_words() {
        let chip = Chip::of(0xE20B).unwrap();
        let mut words = Vec::new();
        signal(&mut words, &chip, EngineKind::Copy, 0x2000, 5);
        assert_eq!(words[..5], [0x1300_4003, 0x2004, 0, 5, 0]);
        words.clear();
        clear(&mut words, &chip, 0x100_0020_0000, 1 << 20);
        assert_eq!(words.len(), 16);
        let start = [
            0x5110_000E,
            0x0300_0FFF,
            0,
            256 << 16 | 1024,
            0x20_0000,
            0x100,
        ];
        assert_eq!(words[..6], start);
    }
}
