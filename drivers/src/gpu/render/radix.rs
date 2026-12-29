//! Page tables in levels, as most GPUs have them: each level takes some bits of the address and
//! names the next, and an entry above the last can stand for a large page itself.

use super::{Page, Pages, Piece, RenderError};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// One level of a table: the first of its bits of the address, and how many.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub shift: u32,
    pub bits: u32,
    /// Whether an entry can stand for a page of all that is below it.
    pub maps: bool,
}

/// How a GPU writes the entries.
pub trait Entries {
    /// The levels from the root on; the last maps pages.
    const LEVELS: &'static [Level];

    /// The entry that names the table at a physical address, in level `level`.
    fn table(&self, level: usize, physical: u64) -> u64;
    /// The entry that maps a page, or nothing but zeros where `start` is none.
    fn page(&self, level: usize, start: Option<(u64, bool)>, access: u32) -> u64;
    /// The entry without anything.
    fn nothing(&self, _level: usize) -> u64 {
        0
    }
    /// Whether an entry of a level has two words, the first for a large page and the second for
    /// a table.
    fn is_double(_level: usize) -> bool {
        false
    }
}

/// The tables of an address space.
#[derive(Debug)]
pub struct Tables<E> {
    entries: E,
    root: Page,
    /// Every table below the root by its physical address.
    below: BTreeMap<u64, Page>,
    /// Which table each entry of a table names: by the table's address and the entry's place.
    names: BTreeMap<(u64, usize), u64>,
    /// What each entry that stands for a large page maps, for when a part of it changes.
    large: BTreeMap<(u64, usize), (Mapping, u32)>,
}

fn place(level: Level, address: u64) -> usize {
    (address >> level.shift) as usize & ((1 << level.bits) - 1)
}

/// How many words a table of a level has.
fn words<E: Entries>(level: usize) -> usize {
    (1 + usize::from(E::is_double(level))) << E::LEVELS[level].bits
}

fn table_bytes<E: Entries>(level: usize) -> u64 {
    (words::<E>(level) as u64 * 8).max(4096)
}

impl<E: Entries> Tables<E> {
    /// Empty tables.
    ///
    /// # Errors
    /// Without memory for the root.
    pub fn new(entries: E, pages: &mut dyn Pages) -> Result<Self, RenderError> {
        let root = pages
            .take(table_bytes::<E>(0))
            .ok_or(RenderError::OutOfMemory)?;
        let own = Self {
            entries,
            root,
            below: BTreeMap::new(),
            names: BTreeMap::new(),
            large: BTreeMap::new(),
        };
        own.clear(&own.root, 0, pages);
        Ok(own)
    }

    pub fn root(&self) -> u64 {
        self.root.physical
    }

    pub fn entries(&self) -> &E {
        &self.entries
    }

    fn clear(&self, table: &Page, level: usize, pages: &mut dyn Pages) {
        let nothing = self.entries.nothing(level);
        if nothing != 0 {
            for word in 0..words::<E>(level) {
                table.write(word, nothing);
            }
        }
        pages.write_back(table);
    }

    /// The table of level `level` for an address, made where it isn't there.
    fn table_for(
        &mut self,
        level: usize,
        address: u64,
        pages: &mut dyn Pages,
    ) -> Result<Page, RenderError> {
        let mut table = self.root;
        for above in 0..level {
            let entry = place(E::LEVELS[above], address);
            let name = (table.physical, entry);
            let known = self.names.get(&name).and_then(|next| self.below.get(next));
            table = match known {
                Some(&next) => next,
                None => {
                    let next = pages
                        .take(table_bytes::<E>(above + 1))
                        .ok_or(RenderError::OutOfMemory)?;
                    self.clear(&next, above + 1, pages);
                    self.below.insert(next.physical, next);
                    self.names.insert(name, next.physical);
                    if let Some((mut kind, access)) = self.large.remove(&name) {
                        let below = E::LEVELS[above + 1];
                        for entry in 0..1usize << below.bits {
                            let own = kind.take_first(1 << below.shift);
                            self.put(&next, above + 1, entry, own, access);
                        }
                        pages.write_back(&next);
                    }
                    self.name(&table, above, entry, next.physical);
                    pages.write_back(&table);
                    next
                }
            };
        }
        Ok(table)
    }

    /// The highest level whose page fits at an address for so many bytes of memory at `start`.
    fn level_for(&self, address: u64, bytes: u64, start: Option<u64>) -> usize {
        let last = E::LEVELS.len() - 1;
        (0..last)
            .find(|&number| {
                let level = E::LEVELS[number];
                let page = 1u64 << level.shift;
                level.maps
                    && bytes >= page
                    && address.is_multiple_of(page)
                    && start.is_none_or(|start| start.is_multiple_of(page))
            })
            .unwrap_or(last)
    }

    /// Writes one entry.
    fn put(&mut self, table: &Page, level: usize, entry: usize, kind: Mapping, access: u32) {
        if level + 1 < E::LEVELS.len() {
            let name = (table.physical, entry);
            match kind {
                Mapping::Nothing => self.large.remove(&name),
                _ => self.large.insert(name, (kind, access)),
            };
        }
        let word = match kind {
            Mapping::Memory(start, is_local) => {
                self.entries.page(level, Some((start, is_local)), access)
            }
            Mapping::Zeros => self.entries.page(level, None, access),
            Mapping::Nothing => self.entries.nothing(level),
        };
        match E::is_double(level) {
            true => {
                table.write(2 * entry + 1, 0);
                table.write(2 * entry, word);
            }
            false => table.write(entry, word),
        }
    }

    /// Has an entry name the table below it.
    fn name(&self, table: &Page, level: usize, entry: usize, physical: u64) {
        let word = self.entries.table(level, physical);
        match E::is_double(level) {
            true => {
                table.write(2 * entry + 1, word);
                table.write(2 * entry, 0);
            }
            false => table.write(entry, word),
        }
    }

    /// The physical addresses of the first `count` tables on the way to an address, made where
    /// they aren't there.
    ///
    /// # Errors
    /// Without memory for them.
    pub fn path(
        &mut self,
        address: u64,
        count: usize,
        pages: &mut dyn Pages,
    ) -> Result<Vec<u64>, RenderError> {
        (0..count)
            .map(|level| Ok(self.table_for(level, address, pages)?.physical))
            .collect()
    }

    /// Writes the entries for a range: what `start` says, zeros that can be read, or nothing.
    fn write(
        &mut self,
        mut address: u64,
        mut bytes: u64,
        mut kind: Mapping,
        access: u32,
        pages: &mut dyn Pages,
    ) -> Result<(), RenderError> {
        let least = 1u64 << E::LEVELS[E::LEVELS.len() - 1].shift;
        if !address.is_multiple_of(least) || !bytes.is_multiple_of(least) {
            return Err(RenderError::Invalid);
        }
        while bytes > 0 {
            let start = match kind {
                Mapping::Memory(start, _) => Some(start),
                _ => None,
            };
            let level = self.level_for(address, bytes, start);
            let own = E::LEVELS[level];
            let page = 1u64 << own.shift;
            let table = self.table_for(level, address, pages)?;
            let first = place(own, address);
            let count = ((bytes / page) as usize).min((1 << own.bits) - first);
            for entry in first..first + count {
                if let Some(old) = self.names.remove(&(table.physical, entry)) {
                    self.free_below(old, pages);
                }
                let own = kind.take_first(page);
                self.put(&table, level, entry, own, access);
            }
            pages.write_back(&table);
            address += count as u64 * page;
            bytes -= count as u64 * page;
        }
        Ok(())
    }

    /// Gives a table that a large page has replaced back, and all below it.
    fn free_below(&mut self, table: u64, pages: &mut dyn Pages) {
        let named: Vec<(u64, usize)> = self
            .names
            .range((table, 0)..=(table, usize::MAX))
            .map(|(name, _)| *name)
            .collect();
        for name in named {
            if let Some(next) = self.names.remove(&name) {
                self.free_below(next, pages);
            }
        }
        let whole: Vec<(u64, usize)> = self
            .large
            .range((table, 0)..=(table, usize::MAX))
            .map(|(name, _)| *name)
            .collect();
        for name in whole {
            self.large.remove(&name);
        }
        if let Some(page) = self.below.remove(&table) {
            pages.give_back(page);
        }
    }

    /// Maps pieces of memory one after another.
    ///
    /// # Errors
    /// Without memory for tables, or for places that are no whole pages.
    pub fn bind(
        &mut self,
        mut address: u64,
        pieces: &[Piece],
        access: u32,
        pages: &mut dyn Pages,
    ) -> Result<(), RenderError> {
        for piece in pieces {
            let kind = match access & eggos_gpu_abi::access::NOTHING {
                0 => Mapping::Memory(piece.start, piece.is_local),
                _ => Mapping::Zeros,
            };
            self.write(address, piece.bytes, kind, access, pages)?;
            address += piece.bytes;
        }
        Ok(())
    }

    /// Takes mappings away; the tables stay for the next.
    pub fn unbind(&mut self, address: u64, bytes: u64, pages: &mut dyn Pages) {
        let _ = self.write(address, bytes, Mapping::Nothing, 0, pages);
    }

    /// Gives all tables back.
    pub fn close(self, pages: &mut dyn Pages) {
        for page in self.below.into_values() {
            pages.give_back(page);
        }
        pages.give_back(self.root);
    }
}

#[derive(Debug, Clone, Copy)]
enum Mapping {
    /// From here on, in the GPU's own memory or not.
    Memory(u64, bool),
    Zeros,
    Nothing,
}

impl Mapping {
    /// What the first bytes of it are; it goes on after them.
    fn take_first(&mut self, bytes: u64) -> Self {
        let first = *self;
        if let Self::Memory(start, _) = self {
            *start += bytes;
        }
        first
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Pages of the test's own memory, whose physical addresses are their pointers.
    #[derive(Debug, Default)]
    pub(crate) struct TestPages {
        pub taken: BTreeMap<u64, core::alloc::Layout>,
    }

    impl Pages for TestPages {
        fn take(&mut self, bytes: u64) -> Option<Page> {
            let bytes = bytes.next_power_of_two();
            let layout =
                core::alloc::Layout::from_size_align(bytes as usize, bytes as usize).ok()?;
            // SAFETY: the layout has more than no bytes.
            let pointer = unsafe { alloc::alloc::alloc_zeroed(layout) };
            self.taken.insert(pointer as u64, layout);
            Some(Page {
                physical: pointer as u64,
                pointer,
                bytes,
            })
        }

        fn give_back(&mut self, page: Page) {
            let layout = self.taken.remove(&page.physical).expect("a page once");
            // SAFETY: `take` made it with this layout, and it is given back only once.
            unsafe { alloc::alloc::dealloc(page.pointer, layout) };
        }
    }

    #[derive(Debug)]
    struct Plain;

    const VALID: u64 = 1;
    const IS_PAGE: u64 = 2;

    impl Entries for Plain {
        const LEVELS: &'static [Level] = &[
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
            physical | VALID
        }

        fn page(&self, _level: usize, start: Option<(u64, bool)>, _access: u32) -> u64 {
            start.map_or(0, |(start, _)| start) | VALID | IS_PAGE
        }
    }

    fn walk(tables: &Tables<Plain>, address: u64) -> Option<(u64, usize)> {
        let mut table = tables.root;
        for (number, &level) in Plain::LEVELS.iter().enumerate() {
            let entry = table.read(place(level, address));
            if entry & VALID == 0 {
                return None;
            }
            if entry & IS_PAGE != 0 {
                let within = address & ((1 << level.shift) - 1);
                return Some(((entry & !0xFFF) + within, number));
            }
            table = tables.below[&(entry & !0xFFF)];
        }
        None
    }

    #[test]
    fn large_pages_are_used_where_they_fit() {
        let mut pages = TestPages::default();
        let mut tables = Tables::new(Plain, &mut pages).unwrap();
        let piece = |start: u64, bytes: u64| Piece {
            start,
            bytes,
            is_local: false,
        };
        let pieces = [piece(0x1000_0000, 0x40_0000), piece(0x5000, 0x3000)];
        tables.bind(0x4020_0000, &pieces, 0, &mut pages).unwrap();
        assert_eq!(walk(&tables, 0x4020_1234), Some((0x1000_1234, 1)));
        assert_eq!(walk(&tables, 0x4040_0000), Some((0x1020_0000, 1)));
        assert_eq!(walk(&tables, 0x4060_2001), Some((0x7001, 2)));
        assert_eq!(walk(&tables, 0x4060_3000), None);
        tables.unbind(0x4060_1000, 0x1000, &mut pages);
        assert_eq!(walk(&tables, 0x4060_1000), None);
        assert_eq!(walk(&tables, 0x4060_2000), Some((0x7000, 2)));
        let tables_before = pages.taken.len();
        let whole = [piece(0x2000_0000, 0x20_0000)];
        tables.bind(0x4060_0000, &whole, 0, &mut pages).unwrap();
        assert_eq!(walk(&tables, 0x4060_2000), Some((0x2000_2000, 1)));
        assert_eq!(pages.taken.len(), tables_before - 1);
        tables.unbind(0x4060_1000, 0x1000, &mut pages);
        assert_eq!(walk(&tables, 0x4060_0000), Some((0x2000_0000, 2)));
        assert_eq!(walk(&tables, 0x4060_1000), None);
        assert_eq!(walk(&tables, 0x407F_F000), Some((0x201F_F000, 2)));
        tables.bind(0x4060_0000, &whole, 0, &mut pages).unwrap();
        assert_eq!(walk(&tables, 0x4060_1000), Some((0x2000_1000, 1)));
        assert_eq!(pages.taken.len(), tables_before - 1);
        assert_eq!(
            tables.bind(0x4000_0800, &whole, 0, &mut pages),
            Err(RenderError::Invalid)
        );
        tables.close(&mut pages);
        assert!(pages.taken.is_empty());
    }
}
