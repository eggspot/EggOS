//! How Intel's GPUs find memory. One table is the driver's, for what the engines use
//! themselves: contexts, rings and the numbers they write. Every program has page tables of its
//! own in four levels, or five since Xe2, whose empty places lead to a page of its own that
//! nobody reads. How memory is cached is said by numbers, in the pages and in the shaders'
//! messages, that name entries of two small tables, which are filled here.

use super::chips::Chip;
use super::registers::Registers;
use crate::gpu::render::radix::{Entries, Level};
use crate::gpu::render::{Page, Pages, RenderError};
use crate::io::RegisterIo;
use alloc::vec::Vec;
use eggos_gpu_abi::{access, intel as facts};

/// Marks a physical address that is a place in the GPU's own memory.
pub const LOCAL_PAGE: u64 = 1 << 63;
const PAGE_BYTES: u64 = 4096;

const PRESENT: u64 = 1;
const WRITES: u64 = 1 << 1;
const KIND_LOW: [u64; 2] = [1 << 3, 1 << 4];
const IS_LARGE: u64 = 1 << 7;
const IS_RUN_OF_16: u64 = 1 << 8;
const IS_NULL: u64 = 1 << 9;
const ALLOWS_ATOMICS: u64 = 1 << 10;
const IS_LOCAL: u64 = 1 << 11;

/// The entries of a program's page tables.
#[derive(Debug, Clone, Copy)]
pub struct PageEntries {
    version: u32,
    reads_only: bool,
    /// The kind of memory, by its place in the table of kinds of pages.
    kind: u64,
    /// What entries without memory are, by level.
    empty: [u64; 4],
}

impl PageEntries {
    /// The entries for a new address space, with the pages for its empty places, which go back
    /// when it closes.
    pub fn new(chip: &Chip, pages: &mut dyn Pages) -> Result<(Self, Vec<Page>), RenderError> {
        let mut own = Self {
            version: chip.version,
            reads_only: chip.has_read_only_pages(),
            kind: page_kind(chip),
            empty: [0; 4],
        };
        let mut taken: Vec<Page> = Vec::new();
        let last = own.empty.len() - 1;
        for level in (0..=last).rev() {
            let is_null = chip.has_null_pages() && level > 0;
            if is_null {
                let large = if level < last { IS_LARGE } else { 0 };
                own.empty[level] = own.kind_bits() | PRESENT | WRITES | IS_NULL | large;
                continue;
            }
            let Some(page) = pages.take(PAGE_BYTES) else {
                for page in taken {
                    pages.give_back(page);
                }
                return Err(RenderError::OutOfMemory);
            };
            taken.push(page);
            if level == last {
                own.empty[level] = own.leaf(page.physical);
                continue;
            }
            for entry in 0..512 {
                page.write(entry, own.empty[level + 1]);
            }
            pages.write_back(&page);
            own.empty[level] = own.table_entry(page.physical);
        }
        Ok((own, taken))
    }

    fn kind_bits(&self) -> u64 {
        (0..2)
            .filter(|bit| self.kind >> bit & 1 != 0)
            .fold(0, |all, bit| all | KIND_LOW[bit as usize])
    }

    fn leaf(&self, physical: u64) -> u64 {
        let local = if physical & LOCAL_PAGE != 0 {
            IS_LOCAL
        } else {
            0
        };
        physical & !LOCAL_PAGE | local | self.kind_bits() | PRESENT | WRITES
    }

    /// What names a table.
    pub fn table_entry(&self, physical: u64) -> u64 {
        physical & !LOCAL_PAGE | self.kind_bits() | PRESENT | WRITES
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
        let Some((start, is_local)) = start else {
            return self.empty[level];
        };
        let is_large = level + 1 < Self::LEVELS.len();
        let mut entry = start | self.kind_bits() | PRESENT;
        if wanted & access::WRITE != 0 || !self.reads_only {
            entry |= WRITES;
        }
        if is_large {
            entry |= IS_LARGE;
        }
        if is_local {
            entry |= IS_LOCAL;
            if self.version >= 1255 && !is_large {
                entry |= IS_RUN_OF_16;
            }
            if self.version >= 2000 {
                entry |= ALLOWS_ATOMICS;
            }
        }
        entry
    }

    fn nothing(&self, level: usize) -> u64 {
        self.empty[level]
    }
}

/// The kind that pages have: cached, and in step with the processor.
const fn page_kind(chip: &Chip) -> u64 {
    match chip.version {
        ..1270 => 0,
        ..2000 => 3,
        _ => 2,
    }
}

/// The least page of a program: the GPU's own memory comes in 64 KB since Alchemist.
pub const fn least_page(chip: &Chip) -> u32 {
    if chip.has_local_memory() && chip.version >= 1255 {
        64 << 10
    } else {
        4096
    }
}

/// An entry of the driver's table.
pub fn global_entry(chip: &Chip, physical: u64) -> u64 {
    const LOCAL: u64 = 1 << 1;
    let kind = match chip.version {
        ..1270 => 0,
        _ => page_kind(chip) << 52,
    };
    let local = if physical & LOCAL_PAGE != 0 { LOCAL } else { 0 };
    physical & !LOCAL_PAGE | PRESENT | local | kind
}

/// Has the engines see what was written to the driver's table.
pub fn flush_global<R: RegisterIo>(registers: &Registers<R>, last: usize) {
    const FLUSH: usize = 0x10_1008;
    registers.read(last);
    registers.write(FLUSH, 1);
    registers.read(FLUSH);
}

/// How the pages' kinds cache, by generation.
const PAGES_NINE: [u32; 8] = [0x07, 0x09, 0x03, 0x00, 0x0B, 0x1B, 0x2B, 0x3B];
const PAGES_SMALL_NINE: [u32; 8] = [0x40, 0, 0, 0, 0x40, 0x40, 0x40, 0x40];
const PAGES_TWELVE: [u32; 8] = [3, 1, 2, 0, 3, 3, 3, 3];
const PAGES_METEOR_LAKE: [u32; 5] = [0, 1 << 2, 3 << 2, 2, 3];

/// A kind of page of Xe2: what the third and fourth level caches do, whether it is compressed
/// and how it keeps in step with the processor.
const fn xe2(keeps_level: bool, is_compressed: bool, third: u32, fourth: u32, step: u32) -> u32 {
    (keeps_level as u32) << 10 | (is_compressed as u32) << 9 | third << 4 | fourth << 2 | step
}

const PAGES_XE2: [u32; 16] = [
    xe2(false, false, 0, 3, 0),
    xe2(false, false, 0, 3, 2),
    xe2(false, false, 0, 3, 3),
    xe2(false, false, 3, 3, 0),
    xe2(false, false, 3, 0, 2),
    xe2(false, false, 3, 3, 2),
    xe2(true, false, 1, 3, 0),
    xe2(false, false, 3, 0, 3),
    xe2(false, false, 3, 0, 0),
    xe2(false, true, 0, 3, 0),
    xe2(false, true, 3, 0, 0),
    xe2(true, true, 1, 3, 0),
    xe2(false, true, 3, 3, 0),
    xe2(false, false, 0, 0, 0),
    xe2(false, true, 0, 0, 0),
    xe2(true, true, 1, 1, 0),
];
/// The kinds of the walks for devices' and for page tables themselves.
const XE2_TRANSLATIONS: u32 = xe2(false, false, 0, 3, 3);
const XE2_TABLES: u32 = xe2(false, false, 0, 3, 0);

/// Fills the table of the pages' kinds.
fn start_page_kinds<R: RegisterIo>(registers: &Registers<R>, chip: &Chip) {
    const OLD: usize = 0x40E0;
    const NEW: usize = 0x4800;
    const MORE: usize = 0x4848;
    const TRANSLATIONS: usize = 0x47FC;
    const TABLES: usize = 0x4820;
    let fill = |start: usize, kinds: &[u32]| {
        for (place, &kind) in kinds.iter().enumerate() {
            registers.write(start + place * 4, kind);
        }
    };
    match chip.version {
        ..1100 => {
            let kinds = match chip.family.is_small_nine() {
                true => PAGES_SMALL_NINE,
                false => PAGES_NINE,
            };
            for (place, four) in kinds.chunks(4).enumerate() {
                let word = four.iter().rev().fold(0, |word, kind| word << 8 | kind);
                registers.write(OLD + place * 4, word);
            }
        }
        ..1200 => fill(OLD, &PAGES_NINE),
        ..1270 => fill(NEW, &PAGES_TWELVE),
        ..2000 => fill(NEW, &PAGES_METEOR_LAKE),
        _ => {
            let (first, rest) = PAGES_XE2.split_at(8);
            fill(NEW, first);
            fill(MORE, rest);
            registers.write(TRANSLATIONS, XE2_TRANSLATIONS);
            if chip.has_local_memory() {
                registers.write(TABLES, XE2_TABLES);
            }
        }
    }
}

/// An entry of the table that shaders' messages name: its place, what the processor's cache
/// does and what the GPU's third level does.
type Kind = (u32, u32, u32);

const NOT_CACHED: u32 = 1 << 4;
const CACHED: u32 = 3 << 4;
const GOES_ON: u32 = 1 << 6;
const LOOKS_UP: u32 = 1 << 7;
/// The processor's cache: not used, used, and as the page says.
const NOT_SHARED: u32 = 0x05;
const SHARED: u32 = 0x37;
const BY_PAGE: u32 = 1 << 8;
const FOURTH_NOT: u32 = 3 << 2;
const FOURTH_THROUGH: u32 = 1 << 2;

const KINDS_NINE: &[Kind] = &[
    (2, 0x3B, CACHED),
    (0, 0x09, NOT_CACHED),
    (1, 0x30, CACHED),
    (63, SHARED, NOT_CACHED),
];
const KINDS_SMALL_NINE: &[Kind] = &[(2, 0x39, CACHED), (0, 0x09, NOT_CACHED), (1, 0x30, CACHED)];
const KINDS_ELEVEN: &[Kind] = &[
    (2, SHARED, CACHED),
    (0, NOT_SHARED, NOT_CACHED),
    (1, 0, CACHED),
    (3, NOT_SHARED, NOT_CACHED),
    (4, NOT_SHARED, CACHED),
    (5, SHARED, NOT_CACHED),
    (62, SHARED, NOT_CACHED),
    (63, SHARED, NOT_CACHED),
];
const KINDS_TWELVE: &[Kind] = &[
    (2, SHARED, CACHED),
    (3, NOT_SHARED, NOT_CACHED),
    (4, NOT_SHARED, CACHED),
    (5, SHARED, NOT_CACHED),
    (49, NOT_SHARED, CACHED),
    (50, SHARED, NOT_CACHED),
    (51, NOT_SHARED, NOT_CACHED),
    (60, SHARED, NOT_CACHED),
    (61, NOT_SHARED, CACHED),
    (62, SHARED, NOT_CACHED),
    (63, SHARED, NOT_CACHED),
];
const KINDS_IRIS_XE_MAX: &[Kind] = &[
    (5, 0, CACHED),
    (1, 0, NOT_CACHED),
    (49, 0, NOT_CACHED),
    (60, 0, NOT_CACHED),
    (61, 0, NOT_CACHED),
    (62, 0, NOT_CACHED),
    (63, 0, NOT_CACHED),
];
const KINDS_ALCHEMIST: &[Kind] = &[
    (3, 0, CACHED | LOOKS_UP),
    (0, 0, NOT_CACHED | LOOKS_UP),
    (1, 0, NOT_CACHED | GOES_ON | LOOKS_UP),
    (2, 0, NOT_CACHED | GOES_ON),
];
const KINDS_METEOR_LAKE: &[Kind] = &[
    (1, BY_PAGE, CACHED | LOOKS_UP),
    (0, 0, CACHED | LOOKS_UP),
    (2, BY_PAGE, NOT_CACHED | LOOKS_UP),
    (3, BY_PAGE | FOURTH_NOT, NOT_CACHED | LOOKS_UP),
    (4, BY_PAGE, NOT_CACHED | GOES_ON | LOOKS_UP),
    (5, BY_PAGE | FOURTH_NOT, NOT_CACHED | GOES_ON | LOOKS_UP),
    (6, BY_PAGE, NOT_CACHED),
    (7, BY_PAGE | FOURTH_NOT, NOT_CACHED),
    (8, BY_PAGE, NOT_CACHED | GOES_ON),
    (9, BY_PAGE | FOURTH_NOT, NOT_CACHED | GOES_ON),
    (14, BY_PAGE | FOURTH_THROUGH, CACHED | LOOKS_UP),
    (15, BY_PAGE, NOT_CACHED | GOES_ON),
];
/// Xe2 says both in one word.
const KINDS_XE2: &[Kind] = &[
    (4, BY_PAGE, 0),
    (0, FOURTH_NOT, 0),
    (1, BY_PAGE | FOURTH_NOT, 0),
    (2, BY_PAGE | 3 << 4, 0),
    (3, BY_PAGE | 3 << 4 | FOURTH_NOT, 0),
];

/// The table of a chip, whose first entry stands for all places that it doesn't name, and how
/// many places there are.
fn kinds(chip: &Chip) -> (&'static [Kind], u32) {
    match chip.version {
        ..1100 if chip.family.is_small_nine() => (KINDS_SMALL_NINE, 64),
        ..1100 => (KINDS_NINE, 64),
        ..1200 => (KINDS_ELEVEN, 64),
        ..1210 => (KINDS_TWELVE, 64),
        ..1255 => (KINDS_IRIS_XE_MAX, 64),
        ..1270 => (KINDS_ALCHEMIST, 64),
        ..2000 => (KINDS_METEOR_LAKE, 16),
        _ => (KINDS_XE2, 16),
    }
}

/// The places in that table for memory that is cached, isn't, and is shown on a screen.
pub const fn kinds_for_programs(chip: &Chip) -> [u32; 3] {
    match chip.version {
        ..1100 => [2, 0, 1],
        ..1200 => [2, 3, 1],
        ..1210 => [2, 3, 61],
        ..1255 => [5, 1, 5],
        ..1270 => [3, 1, 3],
        ..2000 => [1, 5, 14],
        _ => [1, 3, 1],
    }
}

/// The place of the kind that the copy engine takes for clearing.
pub const fn kind_for_copies(chip: &Chip) -> u32 {
    match chip.version {
        ..1100 => 0,
        1210..1270 => 1,
        1270..2000 => 9,
        _ => 3,
    }
}

/// Fills the table that shaders' messages name. The old chips have one for each engine, which
/// a reset of the engine takes away.
pub fn start_message_kinds<R: RegisterIo>(registers: &Registers<R>, chip: &Chip) {
    const FOR_ALL: usize = 0x4000;
    const FOR_DRAWING: usize = 0xC800;
    const FOR_COPIES: usize = 0xCC00;
    const THIRD_LEVEL: usize = 0xB020;
    let (own, places) = kinds(chip);
    let kind = |place: u32| {
        let found = own.iter().find(|(number, _, _)| *number == place);
        found.unwrap_or(&own[0])
    };
    let starts: &[usize] = match chip.version {
        ..1200 => &[FOR_DRAWING, FOR_COPIES],
        1210..1270 => &[],
        _ => &[FOR_ALL],
    };
    for place in 0..places {
        for start in starts {
            registers.write(start + place as usize * 4, kind(place).1);
        }
    }
    if chip.version < 2000 {
        for pair in 0..places / 2 {
            let word = kind(2 * pair).2 | kind(2 * pair + 1).2 << 16;
            registers.write(THIRD_LEVEL + pair as usize * 4, word);
        }
    }
}

pub fn start_kinds<R: RegisterIo>(registers: &Registers<R>, chip: &Chip) {
    start_page_kinds(registers, chip);
    start_message_kinds(registers, chip);
}

/// Says to programs how memory is cached.
pub fn describe(chip: &Chip, own: &mut [u32]) {
    let [cached, uncached, screen] = kinds_for_programs(chip);
    own[facts::CACHED_KIND] = cached;
    own[facts::UNCACHED_KIND] = uncached;
    own[facts::SCREEN_KIND] = screen;
}

/// The bytes of the GPU's own memory that the driver keeps for itself.
pub const OWN_BYTES: u64 = 96 << 20;

/// The driver's part of the GPU's own memory: page tables from its start on, and larger blocks
/// from its end.
#[derive(Debug)]
pub struct Shelf {
    /// Where the processor reaches it.
    pointer: *mut u8,
    start: u64,
    tables_end: u64,
    blocks_start: u64,
    free_tables: Vec<u64>,
    free_blocks: Vec<u64>,
}

// SAFETY: it names memory that belongs to one driver, which the kernel calls from one thread.
unsafe impl Send for Shelf {}

/// The size of all larger blocks.
const BLOCK_BYTES: u64 = 128 << 10;

impl Shelf {
    /// The part that starts at `start`, a multiple of 2 MB, and that `pointer` reaches.
    pub fn new(pointer: *mut u8, start: u64) -> Self {
        Self {
            pointer,
            start,
            tables_end: 0,
            blocks_start: OWN_BYTES,
            free_tables: Vec::new(),
            free_blocks: Vec::new(),
        }
    }

    fn page(&self, at: u64, bytes: u64) -> Page {
        assert!(at + bytes <= OWN_BYTES);
        Page {
            physical: self.start + at | LOCAL_PAGE,
            // SAFETY: the assertion keeps it inside the part, which is mapped for good.
            pointer: unsafe { self.pointer.add(at as usize) },
            bytes,
        }
    }
}

/// Where the driver takes its pages: from the GPU's own memory where it has some, or from the
/// machine's.
pub struct OwnPages<'a> {
    pub shelf: Option<&'a mut Shelf>,
    pub machine: &'a mut dyn Pages,
}

impl Pages for OwnPages<'_> {
    fn take(&mut self, bytes: u64) -> Option<Page> {
        let Some(shelf) = &mut self.shelf else {
            return self.machine.take(bytes);
        };
        let at = if bytes <= PAGE_BYTES {
            shelf.free_tables.pop().or_else(|| {
                let at = shelf.tables_end;
                let has_room = at + PAGE_BYTES <= shelf.blocks_start;
                shelf.tables_end += if has_room { PAGE_BYTES } else { 0 };
                has_room.then_some(at)
            })
        } else {
            assert!(bytes <= BLOCK_BYTES);
            shelf.free_blocks.pop().or_else(|| {
                let at = shelf.blocks_start.checked_sub(BLOCK_BYTES)?;
                let has_room = at >= shelf.tables_end;
                shelf.blocks_start = if has_room { at } else { shelf.blocks_start };
                has_room.then_some(at)
            })
        }?;
        let bytes = if bytes <= PAGE_BYTES {
            PAGE_BYTES
        } else {
            BLOCK_BYTES
        };
        let page = shelf.page(at, bytes);
        for word in 0..bytes / 8 {
            page.write(word as usize, 0);
        }
        Some(page)
    }

    fn give_back(&mut self, page: Page) {
        match &mut self.shelf {
            Some(shelf) if page.physical & LOCAL_PAGE != 0 => {
                let at = (page.physical & !LOCAL_PAGE) - shelf.start;
                match page.bytes {
                    PAGE_BYTES => shelf.free_tables.push(at),
                    _ => shelf.free_blocks.push(at),
                }
            }
            _ => self.machine.give_back(page),
        }
    }

    fn write_back(&mut self, page: &Page) {
        if page.physical & LOCAL_PAGE == 0 {
            self.machine.write_back(page);
        }
    }
}

/// Where the GPU's own memory ends for programs: what is behind belongs to the compression, the
/// firmware and the driver's table.
pub fn local_end<R: RegisterIo>(registers: &Registers<R>, chip: &Chip) -> u64 {
    const RANGE: usize = 0x4900;
    const COMPRESSION: usize = 0x4910;
    const COMPRESSION_XE2: usize = 0x8800;
    const NODES: usize = 0x9118;
    const FIRMWARE: usize = 0x10_80C0;
    const TABLE: usize = 0x10_8100;
    const MEGABYTE: u64 = 1 << 20;
    let whole = |address: u64| address & !(MEGABYTE - 1);
    let mut end = whole(registers.read_wide(TABLE));
    let firmware = whole(registers.read_wide(FIRMWARE));
    if firmware != 0 {
        end = end.min(firmware);
    }
    if chip.version >= 1255 {
        let gigabytes = u64::from(registers.read_one(RANGE) >> 8 & 0x7F);
        end = end.min(gigabytes << 30);
    }
    let compression = match chip.version {
        ..1255 => end,
        ..2000 => u64::from(registers.read_one(COMPRESSION) >> 8) * (64 << 10),
        _ => {
            let low = registers.read_one(COMPRESSION_XE2);
            let high = registers.read_one(COMPRESSION_XE2 + 4) & 0xFF;
            let nodes = (registers.read(NODES) >> 16).count_ones();
            (u64::from(high) << 32 | u64::from(low & !0x3F)) * u64::from(nodes)
        }
    };
    end.min(whole(compression))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::render::radix::tests::TestPages;

    #[test]
    fn empty_places_lead_to_a_page_of_the_space() {
        let mut pages = TestPages::default();
        let chip = Chip::of(0x1912).unwrap();
        let (entries, taken) = PageEntries::new(&chip, &mut pages).unwrap();
        assert_eq!(taken.len(), 4);
        let bits = PRESENT | WRITES;
        assert_eq!(entries.nothing(3), taken[0].physical | bits);
        assert_eq!(entries.nothing(0), taken[3].physical | bits);
        assert_eq!(taken[1].read(511), entries.nothing(3));
        assert_eq!(taken[3].read(7), entries.nothing(1));
        for page in taken {
            pages.give_back(page);
        }
    }

    #[test]
    fn newer_chips_have_entries_that_mean_nothing() {
        let mut pages = TestPages::default();
        let chip = Chip::of(0xE20B).unwrap();
        let (entries, taken) = PageEntries::new(&chip, &mut pages).unwrap();
        assert_eq!(taken.len(), 1);
        let bits = PRESENT | WRITES | KIND_LOW[1];
        assert_eq!(entries.nothing(3), bits | IS_NULL);
        assert_eq!(entries.nothing(2), bits | IS_NULL | IS_LARGE);
        let all = access::READ | access::WRITE;
        let local = bits | IS_LOCAL | ALLOWS_ATOMICS;
        let page = entries.page(3, Some((0x1_0000, true)), all);
        assert_eq!(page, 0x1_0000 | local | IS_RUN_OF_16);
        let large = entries.page(2, Some((0x20_0000, true)), access::READ);
        assert_eq!(large, 0x20_0000 | local & !WRITES | IS_LARGE);
        pages.give_back(taken[0]);
    }

    #[test]
    fn the_shelf_gives_tables_and_blocks_from_both_ends() {
        let mut memory = alloc::vec![0u64; (OWN_BYTES / 8) as usize];
        let mut shelf = Shelf::new(memory.as_mut_ptr().cast(), 0x20_0000);
        let mut machine = TestPages::default();
        let mut own = OwnPages {
            shelf: Some(&mut shelf),
            machine: &mut machine,
        };
        let table = own.take(4096).unwrap();
        let block = own.take(80 << 10).unwrap();
        assert_eq!(table.physical, 0x20_0000 | LOCAL_PAGE);
        let end = 0x20_0000 + OWN_BYTES;
        assert_eq!(block.physical, end - BLOCK_BYTES | LOCAL_PAGE);
        own.give_back(table);
        own.give_back(block);
        assert_eq!(own.take(4096).unwrap().physical, table.physical);
        assert_eq!(own.take(1 << 17).unwrap().physical, block.physical);
        assert!(machine.taken.is_empty());
    }
}
