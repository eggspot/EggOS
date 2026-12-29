//! How NVIDIA's GPUs from Turing to Ada find memory: page tables of five levels, whose fourth
//! has two words for each entry, one for a page of 2 MB and one for a table of 4 KB pages.

use crate::gpu::render::radix::{Entries, Level};
use crate::gpu::render::{Pause, RenderError};
use crate::io::RegisterIo;
use eggos_gpu_abi::access;

/// Programs' addresses. The engines that read commands reach 40 bits, and the last part of
/// those is the driver's own.
pub const ADDRESS_START: u64 = 1 << 21;
pub const ADDRESS_END: u64 = 0xF0_0000_0000;

/// Marks a mapping that only the GPU's own units reach, not what programs run.
pub const FOR_THE_GPU: u32 = 1 << 16;

const VALID: u64 = 1;
const IN_MACHINE: u64 = 2 << 1;
/// Kept in step with the processors; without `VALID`, a page that reads zeros.
const VOLATILE: u64 = 1 << 3;
const PRIVILEGED: u64 = 1 << 5;
const READ_ONLY: u64 = 1 << 6;
const ADDRESS_SHIFT: u32 = 4;
const KIND_SHIFT: u32 = 56;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageEntries;

impl Entries for PageEntries {
    const LEVELS: &'static [Level] = &[
        Level {
            shift: 47,
            bits: 2,
            maps: false,
        },
        Level {
            shift: 38,
            bits: 9,
            maps: false,
        },
        Level {
            shift: 29,
            bits: 9,
            maps: false,
        },
        Level {
            shift: 21,
            bits: 8,
            maps: true,
        },
        Level {
            shift: 12,
            bits: 9,
            maps: true,
        },
    ];

    fn table(&self, _level: usize, physical: u64) -> u64 {
        physical >> ADDRESS_SHIFT | IN_MACHINE | VOLATILE
    }

    fn page(&self, _level: usize, start: Option<(u64, bool)>, wanted: u32) -> u64 {
        let Some((start, is_local)) = start else {
            return VOLATILE;
        };
        let place = match is_local {
            true => 0,
            false => IN_MACHINE | VOLATILE,
        };
        let mut entry = start >> ADDRESS_SHIFT | place | VALID;
        if wanted & access::WRITE == 0 {
            entry |= READ_ONLY;
        }
        if wanted & FOR_THE_GPU != 0 {
            entry |= PRIVILEGED;
        }
        entry | u64::from(wanted >> access::KIND_SHIFT) << KIND_SHIFT
    }

    fn is_double(level: usize) -> bool {
        const LARGE_PAGES: usize = 3;
        level == LARGE_PAGES
    }
}

/// Which tables a flush is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flushed {
    /// Those of the root at a physical address of the machine's.
    Space(u64),
    /// Those that the processors reach the GPU's memory by, too.
    Everything,
}

/// Has the GPU forget what it knows of page tables.
///
/// # Errors
/// When it doesn't say that it did.
pub fn flush(
    registers: &impl RegisterIo,
    pause: &mut dyn Pause,
    flushed: Flushed,
) -> Result<(), RenderError> {
    const ROOT_LOW: usize = 0xB8_30A0;
    const ROOT_HIGH: usize = 0xB8_30A4;
    const START: usize = 0xB8_30B0;
    const ROOT_IN_MACHINE: u32 = 1 << 1;
    const EVERY_ADDRESS: u32 = 1;
    const EVERY_ROOT: u32 = 1 << 1;
    const FOR_PROCESSORS: u32 = 1 << 2;
    const RUNS: u32 = 1 << 31;
    const MOST_US: u32 = 2_000_000;
    const STEP_US: u32 = 2;
    let (root, how) = match flushed {
        Flushed::Space(root) => (root, EVERY_ADDRESS),
        Flushed::Everything => (0, EVERY_ADDRESS | EVERY_ROOT | FOR_PROCESSORS),
    };
    registers.write32(ROOT_LOW, (root >> 8) as u32 | ROOT_IN_MACHINE);
    registers.write32(ROOT_HIGH, (root >> 40) as u32);
    registers.write32(START, RUNS | how);
    for _ in 0..MOST_US / STEP_US {
        if registers.read32(START) & RUNS == 0 {
            return Ok(());
        }
        pause.microseconds(STEP_US);
    }
    Err(RenderError::Lost)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::render::Piece;
    use crate::gpu::render::radix::Tables;
    use crate::gpu::render::radix::tests::TestPages;

    #[test]
    fn pages_say_where_they_are_and_of_which_kind() {
        let kind = 6 << access::KIND_SHIFT;
        let local = PageEntries.page(4, Some((0x1234_5000, true)), access::WRITE | kind);
        assert_eq!(local, 6 << 56 | 0x123_4500 | 1);
        let machine = PageEntries.page(4, Some((0x1000, false)), access::READ);
        assert_eq!(machine, 0x100 | 0b1000 | 0b101 | 1 << 6);
        assert_eq!(PageEntries.page(3, None, 0), 0b1000);
    }

    #[test]
    fn a_large_page_and_a_table_have_words_of_their_own() {
        let mut pages = TestPages::default();
        let mut tables = Tables::new(PageEntries, &mut pages).unwrap();
        let piece = |start, bytes| Piece {
            start,
            bytes,
            is_local: true,
        };
        let address = 0x40_0000;
        let whole = [piece(0x80_0000, 0x20_0000)];
        tables
            .bind(address, &whole, access::WRITE, &mut pages)
            .unwrap();
        let path = tables.path(address, 4, &mut pages).unwrap();
        let word = |table: u64, place: usize| {
            // SAFETY: the tests' pages are at their physical addresses.
            unsafe { *(table as *const u64).add(place) }
        };
        assert_eq!([4, 5].map(|place| word(path[3], place)), [0x8_0000 | 1, 0]);
        let small = [piece(0x3000, 0x1000)];
        tables
            .bind(address, &small, access::WRITE, &mut pages)
            .unwrap();
        let below = tables.path(address, 5, &mut pages).unwrap()[4];
        let named = PageEntries.table(3, below);
        assert_eq!([4, 5].map(|place| word(path[3], place)), [0, named]);
        assert_eq!(word(below, 0), 0x300 | 1);
        assert_eq!(word(below, 1), 0x8_0100 | 1);
        tables.close(&mut pages);
        assert!(pages.taken.is_empty());
    }
}
