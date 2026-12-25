//! How AMD's GPUs find memory. Two hubs translate addresses, one for the graphics engine and one
//! for all else, each with 16 address spaces: number 0 is the driver's and reaches video memory
//! as it is, the others have page tables of four levels. An address space of a program gets one
//! of the 15 when it has work.

use super::registers::{Block, Generation, HubRegisters, Pause, Register, Registers};
use super::window::LOCAL_PAGE;
use crate::gpu::render::radix::{Entries, Level};
use crate::io::RegisterIo;
use eggos_gpu_abi::{access, amd};

/// The address spaces that a hub knows, with the driver's own.
pub const SPACES: usize = 16;
/// Programs' addresses: below the hole in the middle, and without the first pages.
pub const ADDRESS_START: u64 = 1 << 21;
pub const ADDRESS_END: u64 = 1 << 47;

const VALID: u64 = 1;
const IN_MACHINE: u64 = 1 << 1;
const SNOOPS: u64 = 1 << 2;
const EXECUTE: u64 = 1 << 4;
const READ: u64 = 1 << 5;
const WRITE: u64 = 1 << 6;
const RUN_SHIFT: u32 = 7;
const NOTHING: u64 = 1 << 51;
const NOTHING_TWELVE: u64 = 1 << 56;
const IS_PAGE: u64 = 1 << 54;
const IS_PAGE_TWELVE: u64 = 1 << 63;
const IS_COMPRESSED_TWELVE: u64 = 1 << 58;
/// Memory that no cache of the GPU keeps past a flush.
const UNCACHED: u64 = 3;
const LARGE_PAGE_RUN: u64 = 9;

/// The entries of the page tables of a generation.
#[derive(Debug, Clone, Copy)]
pub struct PageEntries {
    pub generation: Generation,
    /// Where video memory is for the page tables.
    pub video_offset: u64,
}

impl PageEntries {
    /// What names a table, also the first one.
    pub fn table_entry(&self, physical: u64) -> u64 {
        match physical & LOCAL_PAGE {
            0 => physical | VALID | IN_MACHINE | SNOOPS,
            _ => ((physical & !LOCAL_PAGE) + self.video_offset) | VALID,
        }
    }

    fn kept(&self, kind: u64) -> u64 {
        match self.generation {
            Generation::Nine => kind << 57,
            Generation::Twelve => kind << 54,
            _ => kind << 48,
        }
    }
}

impl Entries for PageEntries {
    const LEVELS: &'static [Level] = &[
        Level {
            shift: 39,
            bits: 9,
            maps: false,
        },
        Level {
            shift: 30,
            bits: 9,
            maps: false,
        },
        Level {
            shift: 21,
            bits: 9,
            maps: true,
        },
        Level {
            shift: 12,
            bits: 9,
            maps: true,
        },
    ];

    fn table(&self, _level: usize, physical: u64) -> u64 {
        self.table_entry(physical)
    }

    fn page(&self, level: usize, start: Option<(u64, bool)>, wanted: u32) -> u64 {
        let is_twelve = self.generation == Generation::Twelve;
        let is_large = level + 1 < Self::LEVELS.len();
        let mut entry = match (is_twelve, is_large) {
            (true, _) => IS_PAGE_TWELVE,
            (false, true) => IS_PAGE,
            (false, false) => 0,
        };
        if is_large {
            entry |= LARGE_PAGE_RUN << RUN_SHIFT;
        }
        let Some((start, is_local)) = start else {
            let nothing = if is_twelve { NOTHING_TWELVE } else { NOTHING };
            return entry | nothing | IN_MACHINE | SNOOPS;
        };
        entry |= VALID;
        entry |= match is_local {
            true => start + self.video_offset,
            false => start | IN_MACHINE | SNOOPS,
        };
        for (asked, bit) in [
            (access::READ, READ),
            (access::WRITE, WRITE),
            (access::EXECUTE, EXECUTE),
        ] {
            if wanted & asked != 0 {
                entry |= bit;
            }
        }
        if wanted & access::COHERENT != 0 {
            entry |= self.kept(UNCACHED);
        }
        if is_twelve && wanted >> access::KIND_SHIFT & amd::KIND_COMPRESSED != 0 {
            entry |= IS_COMPRESSED_TWELVE;
        }
        entry
    }
}

/// One of the two hubs.
#[derive(Debug, Clone, Copy)]
pub struct Hub {
    block: Block,
    places: HubRegisters,
    generation: Generation,
}

/// Where video memory is, for the hubs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoPlace {
    /// Its first address without an address space.
    pub start: u64,
    pub bytes: u64,
    /// Where it is for the page tables.
    pub offset: u64,
}

const LOCATION_SHIFT: u32 = 24;
const LOCATION_MASK: u32 = 0xFF_FFFF;
const APERTURE_SHIFT: u32 = 18;
const ENGINES: u32 = 18;
/// The invalidation engine that is the driver's.
const ENGINE: u32 = 17;
const FLUSH_US: u32 = 100_000;
const SEMAPHORE_US: u32 = 100;
const WHOLE_RANGE: u64 = 0x1F_FFFF_FFFF;

impl Hub {
    pub fn new(block: Block, places: HubRegisters, generation: Generation) -> Self {
        Self {
            block,
            places,
            generation,
        }
    }

    /// Where the machine's firmware put video memory.
    pub fn video<R: RegisterIo>(&self, registers: &Registers<R>, bytes: u64) -> VideoPlace {
        let read = |register| {
            u64::from(registers.read(self.block, register) & LOCATION_MASK) << LOCATION_SHIFT
        };
        VideoPlace {
            start: read(self.places.start),
            bytes,
            offset: read(self.places.offset),
        }
    }

    /// Sets the hub up without any address space of a program in it.
    pub fn start<R: RegisterIo>(
        &self,
        registers: &Registers<R>,
        video: VideoPlace,
        fallback: u64,
        machine_fallback: u64,
        is_in_processor: bool,
    ) {
        let places = &self.places;
        let write = |register, value| registers.write(self.block, register, value);
        let write_wide = |register, value| registers.write_wide(self.block, register, value);
        let change = |register, mask, value| registers.change(self.block, register, mask, value);
        let last = video.start + video.bytes - 1;
        let units = |address: u64| (address >> LOCATION_SHIFT) as u32;
        if registers.read(self.block, places.start) & LOCATION_MASK != units(video.start) {
            write(places.start, units(video.start));
            write(places.top, units(last));
            write(places.offset, units(video.offset));
        }
        write(places.agp, 0);
        write(places.agp.after(1), LOCATION_MASK);
        write(places.agp.after(2), 0);
        let reaches_past = u32::from(self.generation == Generation::Nine && is_in_processor);
        write(places.aperture, (video.start >> APERTURE_SHIFT) as u32);
        let end = (last >> APERTURE_SHIFT) as u32 + reaches_past;
        write(places.aperture.after(1), end);
        let page = (fallback - video.start + video.offset) >> 12;
        write_wide(places.fallback, page);

        const ON: u32 = 1;
        const APERTURE_ONLY: u32 = 3 << 3;
        const UNMAPPED_PASSES: u32 = 1 << 5;
        const HAS_DRIVER: u32 = 1 << 6;
        const UNCACHED: u32 = 3 << 11;
        const FROM_MACHINE: u32 = 1 << 13;
        let mut first = ON | APERTURE_ONLY | HAS_DRIVER | UNCACHED;
        if self.generation == Generation::Nine {
            first |= FROM_MACHINE;
        }
        let first_mask = first | UNMAPPED_PASSES | 0xF << 7 | 7 << 11;
        change(places.first_level, first_mask, first);

        const RUNS: u32 = 1 << 1;
        const TAGS: u32 = 1 << 8;
        const FALLS_BACK_TO_MACHINE: u32 = 1 << 11;
        const CLASSIFIES: u32 = 1 << 18;
        const IDENTITY_MASK: u32 = 0x7F << 19;
        const IDENTITY: u32 = 1 << 19;
        let second = match self.generation {
            Generation::Nine => ON | RUNS | IDENTITY,
            _ => ON | FALLS_BACK_TO_MACHINE | IDENTITY,
        };
        let second_mask = ON | RUNS | TAGS | FALLS_BACK_TO_MACHINE | CLASSIFIES | IDENTITY_MASK;
        change(places.second_level, second_mask, second);
        write(places.second_level.after(1), 0b11);
        const BANKS: u32 = 9;
        const LARGE_RUNS: u32 = 6 << 15;
        const WAYS: u32 = 1 << 31 | 1 << 20;
        write(places.second_level.after(2), WAYS | LARGE_RUNS | BANKS);
        write(places.second_level_fourth, 1);
        if let Some(fifth) = places.second_level_fifth {
            const SMALL_RUNS: u32 = 0x1F;
            change(fifth, SMALL_RUNS, 0);
        }

        write_wide(places.identity, 0xF_FFFF_FFFF);
        write_wide(places.identity.after(2), 0);
        write_wide(places.identity.after(4), 0);

        const FAULTS_FALL_BACK: u32 = 0x7FF << 2;
        change(places.faults, FAULTS_FALL_BACK, FAULTS_FALL_BACK);
        const RETRIES_MOVED: u32 = 1 << 18;
        change(places.faults.after(1), RETRIES_MOVED, RETRIES_MOVED);
        let fault_page = match self.generation {
            Generation::Twelve => 8,
            _ => 7,
        };
        write_wide(places.faults.after(fault_page), machine_fallback >> 12);

        const DEPTH: u32 = 3 << 1;
        const EVERY_FAULT: u32 = 0x3FFF;
        let faults_from = match self.generation {
            Generation::Twelve => 10,
            _ => 9,
        };
        for space in 1..SPACES as u32 {
            let control = ON | DEPTH | EVERY_FAULT << faults_from;
            write(places.contexts.after(space), control);
            let place = |list: Register| list.after(space * places.address_words);
            write_wide(place(places.starts), 0);
            write_wide(place(places.ends), 0xF_FFFF_FFFF);
            write_wide(place(places.roots), 0);
        }
        for engine in 0..ENGINES {
            let range = places.ranges.after(engine * places.address_words);
            write_wide(range, WHOLE_RANGE);
        }
    }

    /// Has an address space start from a first table.
    pub fn set_root<R: RegisterIo>(&self, registers: &Registers<R>, space: u32, root: u64) {
        let place = self.places.roots.after(space * self.places.address_words);
        registers.write_wide(self.block, place, root);
    }

    /// Forgets all translations of an address space; whether the hub answered.
    pub fn flush<R: RegisterIo>(
        &self,
        registers: &Registers<R>,
        space: u32,
        pause: &mut dyn Pause,
    ) -> bool {
        let own = |list: Register| list.after(ENGINE * self.places.engine_words);
        let is_shared = self.block == Block::MemoryHub;
        if is_shared {
            let semaphore = own(self.places.semaphores);
            registers.wait(self.block, semaphore, SEMAPHORE_US, pause, |word| {
                word & 1 != 0
            });
        }
        const EVERY_LEVEL: u32 = 0x1F;
        let levels = match self.generation {
            Generation::Nine => EVERY_LEVEL << 18,
            _ => EVERY_LEVEL << 19,
        };
        registers.write(self.block, own(self.places.requests), levels | 1 << space);
        let answers = own(self.places.answers);
        let is_done = |word: u32| word & 1 << space != 0;
        let is_flushed = registers.wait(self.block, answers, FLUSH_US, pause, is_done);
        if is_shared {
            registers.write(self.block, own(self.places.semaphores), 0);
        }
        is_flushed
    }

    /// Lets the hub report the next fault.
    pub fn clear_fault<R: RegisterIo>(&self, registers: &Registers<R>) {
        registers.read(self.block, self.places.fault_status);
        registers.change(self.block, self.places.faults, 1, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::super::registers::Blocks;
    use super::*;
    use crate::io::fake::FakeRegs;

    struct NoPause;
    impl Pause for NoPause {
        fn microseconds(&mut self, _: u32) {}
    }

    fn entries(generation: Generation) -> PageEntries {
        PageEntries {
            generation,
            video_offset: 0x4000_0000,
        }
    }

    #[test]
    fn pages_say_where_they_are_and_what_is_allowed() {
        let local = Some((0x20_0000, true));
        let every = access::READ | access::WRITE | access::EXECUTE;
        assert_eq!(
            entries(Generation::Ten).page(2, local, every),
            0x4020_0000 | 1 << 54 | 9 << 7 | 0b111_0001
        );
        assert_eq!(
            entries(Generation::Eleven).page(3, Some((0x7000, false)), access::READ),
            0x7000 | 0b10_0111
        );
        let coherent = access::READ | access::COHERENT;
        assert_eq!(
            entries(Generation::Nine).page(3, Some((0x7000, false)), coherent),
            0x7000 | 0b10_0111 | 3 << 57
        );
        let compressed = access::READ | amd::KIND_COMPRESSED << access::KIND_SHIFT;
        assert_eq!(
            entries(Generation::Twelve).page(3, local, compressed),
            0x4020_0000 | 1 << 63 | 1 << 58 | 0b10_0001
        );
    }

    #[test]
    fn what_has_no_memory_is_not_valid_but_known() {
        let nothing = entries(Generation::TenThree).page(3, None, 0);
        assert_eq!(nothing, 1 << 51 | 0b110);
        let nothing = entries(Generation::Twelve).page(3, None, 0);
        assert_eq!(nothing, 1 << 63 | 1 << 56 | 0b110);
    }

    #[test]
    fn tables_are_in_either_memory() {
        let entries = entries(Generation::Ten);
        assert_eq!(entries.table_entry(0x5000), 0x5007);
        assert_eq!(entries.table_entry(0x5000 | LOCAL_PAGE), 0x4000_5001);
    }

    #[test]
    fn a_flush_waits_for_the_answer_of_its_space() {
        let blocks = Blocks::known(0x687F).unwrap();
        let registers = Registers::new(FakeRegs::default(), 1 << 20, blocks);
        let places = HubRegisters::shared((9, 0, 0));
        let hub = Hub::new(Block::MemoryHub, places, Generation::Nine);
        let place = |register: Register| (0x1_A000 + register.0 as usize) * 4;
        let semaphore = place(Register(0x6D1 + 17, 0));
        let answer = place(Register(0x6F5 + 17, 0));
        registers.io.script_reads(semaphore, &[1]);
        registers.io.script_reads(answer, &[0, 1 << 4, 1 << 5]);
        assert!(hub.flush(&registers, 5, &mut NoPause));
        assert_eq!(
            registers.io.writes(),
            [
                (place(Register(0x6E3 + 17, 0)), 0x1F << 18 | 1 << 5),
                (semaphore, 0)
            ]
        );
    }
}
