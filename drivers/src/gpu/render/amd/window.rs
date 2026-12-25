//! The driver's own part of video memory, which the processor reaches: rings, answers, firmware
//! on its way and the first page tables lie there, so nothing of the machine's memory has to be
//! mapped for the GPU before a program asks.

use crate::gpu::render::{Page, Pages};
use alloc::vec::Vec;

/// The bytes of the driver's part.
pub const OWN_BYTES: u64 = 48 << 20;
/// Marks the physical address of a page table that lies in video memory.
pub const LOCAL_PAGE: u64 = 1 << 63;

/// A place in the driver's part: where it starts, and its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub start: u64,
    pub bytes: u64,
}

const fn after(before: Place, bytes: u64) -> Place {
    Place {
        start: before.start + before.bytes,
        bytes,
    }
}

/// Firmware on its way to the processor that checks it: megabytes at a megabyte's boundary.
pub const STAGING: Place = Place {
    start: 0,
    bytes: 4 << 20,
};
pub const SECURITY_RING: Place = after(STAGING, 64 << 10);
pub const SECURITY_COMMAND: Place = after(SECURITY_RING, 4 << 10);
pub const SECURITY_ANSWER: Place = after(SECURITY_COMMAND, 4 << 10);
pub const POWER_TABLE: Place = after(SECURITY_ANSWER, 56 << 10);
pub const INTERRUPT_RING: Place = after(POWER_TABLE, 256 << 10);
pub const DRAWING_RING: Place = after(INTERRUPT_RING, 256 << 10);
pub const COMPUTE_RINGS: Place = after(DRAWING_RING, 256 << 10);
pub const COPY_RING: Place = after(COMPUTE_RINGS, 64 << 10);
pub const QUEUE_DESCRIPTORS: Place = after(COPY_RING, 16 << 10);
pub const QUEUE_EVENTS: Place = after(QUEUE_DESCRIPTORS, 16 << 10);
/// Where the GPU says how far it has read each ring.
pub const POINTERS: Place = after(QUEUE_EVENTS, 4 << 10);
/// Where accesses outside of every mapping go.
pub const FALLBACK: Place = after(POINTERS, 4 << 10);
/// A number for each queue: how many submissions are done.
pub const FENCES: Place = after(FALLBACK, 24 << 10);
const TABLES_START: u64 = 6 << 20;

const _: () = assert!(FENCES.start + FENCES.bytes <= TABLES_START);

/// The driver's part of video memory as both sides see it.
#[derive(Debug, Clone, Copy)]
pub struct Window {
    /// Where the processor reaches it.
    pub pointer: *mut u8,
    /// Where it lies in video memory.
    pub start: u64,
    /// Where video memory starts in the GPU's addresses without an address space.
    pub video_start: u64,
}

// SAFETY: it names memory that belongs to one driver, which the kernel calls from one thread.
unsafe impl Send for Window {}

impl Window {
    /// The GPU's address of byte `at` of a place.
    pub fn address(&self, place: Place, at: u64) -> u64 {
        assert!(at < place.bytes);
        self.video_start + self.start + place.start + at
    }

    fn page(&self, place: Place) -> Page {
        Page {
            physical: self.start + place.start,
            // SAFETY: every place lies inside the part, which is mapped for good.
            pointer: unsafe { self.pointer.add(place.start as usize) },
            bytes: place.bytes,
        }
    }

    pub fn read(&self, place: Place, word: u64) -> u32 {
        self.page(place).read32(word as usize)
    }

    pub fn read_wide(&self, place: Place, word: u64) -> u64 {
        self.page(place).read(word as usize)
    }

    pub fn write(&self, place: Place, word: u64, value: u32) {
        self.page(place).write32(word as usize, value);
    }

    pub fn write_wide(&self, place: Place, word: u64, value: u64) {
        self.page(place).write(word as usize, value);
    }

    /// Puts bytes at the start of a place and zeros after them, up to a whole page.
    pub fn fill(&self, place: Place, bytes: &[u8]) {
        let page = self.page(place);
        page.copy_from(0, bytes);
        let end = (bytes.len() as u64).next_multiple_of(4096).min(place.bytes);
        for at in bytes.len() as u64..end {
            page.copy_from(at as usize, &[0]);
        }
    }

    /// Fills a place with zeros.
    pub fn clear(&self, place: Place) {
        for word in 0..place.bytes / 8 {
            self.write_wide(place, word, 0);
        }
    }

    pub fn copy_out(&self, place: Place, bytes: usize) -> Vec<u8> {
        (0..bytes.div_ceil(4))
            .flat_map(|word| self.read(place, word as u64).to_le_bytes())
            .take(bytes)
            .collect()
    }
}

/// Pages for page tables, from the driver's part as long as it has some and then from the
/// machine's memory.
#[derive(Debug)]
pub struct TablePool {
    window: Window,
    next: u64,
    free: Vec<u64>,
}

const TABLE_BYTES: u64 = 4096;

impl TablePool {
    pub fn new(window: Window) -> Self {
        Self {
            window,
            next: TABLES_START,
            free: Vec::new(),
        }
    }

    pub fn with<'a>(&'a mut self, machine: &'a mut dyn Pages) -> TablePages<'a> {
        TablePages {
            pool: self,
            machine,
        }
    }
}

/// What gives the tables of an address space their pages.
pub struct TablePages<'a> {
    pool: &'a mut TablePool,
    machine: &'a mut dyn Pages,
}

impl Pages for TablePages<'_> {
    fn take(&mut self, bytes: u64) -> Option<Page> {
        if bytes > TABLE_BYTES {
            return self.machine.take(bytes);
        }
        let start = match self.pool.free.pop() {
            Some(start) => start,
            None if self.pool.next < OWN_BYTES => {
                self.pool.next += TABLE_BYTES;
                self.pool.next - TABLE_BYTES
            }
            None => return self.machine.take(bytes),
        };
        let place = Place {
            start,
            bytes: TABLE_BYTES,
        };
        self.pool.window.clear(place);
        let page = self.pool.window.page(place);
        Some(Page {
            physical: page.physical | LOCAL_PAGE,
            ..page
        })
    }

    fn give_back(&mut self, page: Page) {
        match page.physical & LOCAL_PAGE {
            0 => self.machine.give_back(page),
            _ => {
                let start = (page.physical & !LOCAL_PAGE) - self.pool.window.start;
                self.pool.free.push(start);
            }
        }
    }

    fn write_back(&mut self, page: &Page) {
        if page.physical & LOCAL_PAGE == 0 {
            self.machine.write_back(page);
        }
    }
}
