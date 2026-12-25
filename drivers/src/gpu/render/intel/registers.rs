//! The registers of Intel's GPUs. Most parts exist several times, once for each slice, subslice
//! or cache bank, with registers at one address: a write goes to all of them, and a read has to
//! name one that works.

use super::chips::{CACHE_FUSE, CACHE_FUSE_XE, Chip, Shape};
use crate::gpu::render::Pause;
use crate::io::RegisterIo;

const SELECTOR: usize = 0xFDC;
const SELECTOR_XE: usize = 0xFD4;
/// Alchemist's own selectors for parts outside the slices, and what they name.
const FIXED_SELECTORS: [(usize, u32); 3] = [(0xFD0, 2 << 24), (0xFD8, 2 << 24), (0xFE0, 1 << 27)];
const WRITES_ALL: u32 = 1 << 31;

type Ranges = &'static [(usize, usize)];

const BANKS: Ranges = &[(0xB100, 0xB3FF)];
const ALCHEMIST_BANKS: Ranges = &[(0x8C80, 0x8CFF), (0xB100, 0xB3FF)];
const ALCHEMIST_MEMORY_SLICES: Ranges = &[(0xDD00, 0xDDFF), (0xE900, 0xFFFF)];
const ALCHEMIST_CACHE_NODES: Ranges = &[(0xB000, 0xB0FF), (0xD880, 0xD8FF)];
const METEOR_SINGLE: Ranges = &[
    (0xB00, 0xBFF),
    (0x1000, 0x1FFF),
    (0x4000, 0x48FF),
    (0x8700, 0x87FF),
    (0xB000, 0xB0FF),
    (0xC800, 0xCFFF),
    (0xD880, 0xD8FF),
    (0xDD00, 0xDDFF),
];
const XE2_SINGLE: Ranges = &[
    (0x4000, 0x4AFF),
    (0x8700, 0x887F),
    (0xB000, 0xB3FF),
    (0xC800, 0xCFFF),
    (0xD880, 0xD8FF),
    (0xDD00, 0xDDFF),
    (0xE900, 0xE97F),
    (0xF000, 0xFFFF),
];

fn is_in(ranges: Ranges, register: usize) -> bool {
    ranges
        .iter()
        .any(|&(first, last)| (first..=last).contains(&register))
}

/// Which of the parts that exist several times answer reads: a group and one in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Steering {
    subslice: (u32, u32),
    bank: (u32, u32),
    memory_slice: u32,
}

impl Steering {
    fn find<R: RegisterIo>(chip: &Chip, shape: &Shape, io: &R) -> Self {
        let fuse = io.read32(CACHE_FUSE);
        let first = |bits: u32| match bits {
            0 => 0,
            bits => bits.trailing_zeros(),
        };
        let memory_slice = first(fuse & 0xF);
        let subslice = shape.first(match chip.version {
            ..1100 => shape.slice_bits,
            ..1255 => 32,
            _ => 4,
        });
        let bank = match chip.version {
            ..1255 => (0, first(!fuse & 0xF)),
            ..1270 => (memory_slice * 2 & 7, 0),
            _ => {
                let has_first = io.read32(CACHE_FUSE_XE) >> 4 & 1 != 0;
                (memory_slice, if has_first { 0 } else { 2 })
            }
        };
        Self {
            subslice,
            bank,
            memory_slice,
        }
    }

    fn unit(&self, version: u32, register: usize) -> (u32, u32) {
        let slice = self.memory_slice;
        match version {
            ..1255 if is_in(BANKS, register) => self.bank,
            1255..1270 if is_in(ALCHEMIST_BANKS, register) => self.bank,
            1255..1270 if is_in(ALCHEMIST_MEMORY_SLICES, register) => (slice, 0),
            1255..1270 if is_in(ALCHEMIST_CACHE_NODES, register) => (slice << 1, 0),
            1270..2000 if is_in(METEOR_SINGLE, register) => (0, 0),
            1270..2000 if is_in(BANKS, register) => self.bank,
            2000.. if is_in(XE2_SINGLE, register) => (0, 0),
            _ => self.subslice,
        }
    }
}

/// The registers of a GPU.
#[derive(Debug)]
pub struct Registers<R> {
    pub io: R,
    version: u32,
    steering: Steering,
}

impl<R: RegisterIo> Registers<R> {
    pub fn new(io: R, chip: &Chip, shape: &Shape) -> Self {
        let steering = Steering::find(chip, shape, &io);
        Self {
            io,
            version: chip.version,
            steering,
        }
    }

    pub fn read(&self, register: usize) -> u32 {
        self.io.read32(register)
    }

    pub fn write(&self, register: usize, value: u32) {
        self.io.write32(register, value);
    }

    /// Two registers that hold a long number.
    pub fn read_wide(&self, register: usize) -> u64 {
        u64::from(self.read(register)) | u64::from(self.read(register + 4)) << 32
    }

    /// Changes only the bits of `mask`.
    pub fn change(&self, register: usize, mask: u32, value: u32) {
        self.write(register, self.read(register) & !mask | value & mask);
    }

    /// Sets bits of a register whose upper half says which bits a write is for.
    pub fn switch_on(&self, register: usize, bits: u32) {
        self.write(register, bits << 16 | bits);
    }

    pub fn switch_off(&self, register: usize, bits: u32) {
        self.write(register, bits << 16);
    }

    fn select(&self, unit: Option<(u32, u32)>) {
        let (group, one) = unit.unwrap_or(match self.version {
            ..1270 => self.steering.subslice,
            _ => (0, 0),
        });
        match self.version {
            ..1100 => self.write(SELECTOR, group << 26 | one << 24),
            ..1270 => self.write(SELECTOR, WRITES_ALL | group << 27 | one << 24),
            _ => self.write(SELECTOR_XE, WRITES_ALL | group << 8 | one),
        }
    }

    /// Has writes go to all parts that have a register, and reads to one that works.
    pub fn start_steering(&self) {
        self.select(None);
        if (1255..1270).contains(&self.version) {
            for (register, value) in FIXED_SELECTORS {
                const NAMES: u32 = 0x7F << 24;
                self.change(register, NAMES, value);
            }
        }
    }

    /// Reads a register that may exist several times.
    pub fn read_one(&self, register: usize) -> u32 {
        let unit = self.steering.unit(self.version, register);
        self.select(Some(unit));
        let value = self.read(register);
        self.select(None);
        value
    }

    /// Waits until a register is as it should be; whether it came to that.
    pub fn wait(
        &self,
        register: usize,
        microseconds: u32,
        pause: &mut dyn Pause,
        is_there: impl Fn(u32) -> bool,
    ) -> bool {
        const STEP_US: u32 = 5;
        for _ in 0..=microseconds / STEP_US {
            if is_there(self.read(register)) {
                return true;
            }
            pause.microseconds(STEP_US);
        }
        is_there(self.read(register))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_name_a_part_that_works() {
        let steering = Steering {
            subslice: (1, 2),
            bank: (6, 0),
            memory_slice: 3,
        };
        assert_eq!(steering.unit(900, 0xE4F0), (1, 2));
        assert_eq!(steering.unit(1255, 0xB158), (6, 0));
        assert_eq!(steering.unit(1255, 0xE90C), (3, 0));
        assert_eq!(steering.unit(1255, 0xB0B4), (6, 0));
        assert_eq!(steering.unit(1270, 0xCF2C), (0, 0));
        assert_eq!(steering.unit(2001, 0xB158), (0, 0));
        assert_eq!(steering.unit(2001, 0xE7C8), (1, 2));
    }
}
