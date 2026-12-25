//! Memory that programs share with a GPU: the machine's, in blocks as large as there are, or the
//! GPU's own.

use super::Gpu;
use crate::memory::FRAMES;
use crate::process::LentFrames;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use eggos_drivers::gpu::render::{Page, Pages, Piece};
use eggos_hal::atomic::AtomicU64;
use eggos_hal::memory::FRAME_SIZE;
use eggos_hal::paging::MemoryType;

/// The largest block taken at once: two megabytes, a GPU's large page.
const LARGEST_ORDER: u32 = 9;

static NEXT_NUMBER: AtomicU64 = AtomicU64::new(1);

/// Where memory comes from.
enum Backing {
    /// Blocks of frames: the first frame of each, its order, and where in the memory it is.
    Machine(Vec<(u64, u32, u64)>),
    /// A range of a GPU's own memory, and where the processor reaches it, if it does.
    Local {
        gpu: Arc<Gpu>,
        start: u64,
        mapped_at: Option<u64>,
    },
}

/// A piece of memory with a handle in one or more programs.
pub struct SharedMemory {
    backing: Backing,
    bytes: u64,
    memory_type: Option<MemoryType>,
    number: u64,
}

impl core::fmt::Debug for SharedMemory {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SharedMemory")
            .field("bytes", &self.bytes)
            .field("is_local", &self.is_local())
            .finish_non_exhaustive()
    }
}

fn reach(physical: u64) -> *mut u8 {
    let offset = FRAMES
        .lock()
        .as_ref()
        .map_or(0, |allocator| allocator.physical_memory_offset());
    (physical as usize).wrapping_add(offset) as *mut u8
}

fn take_block(order: u32, is_for_program: bool) -> Option<u64> {
    let physical = {
        let mut allocator = FRAMES.lock();
        let allocator = allocator.as_mut()?;
        match is_for_program {
            true => allocator.allocate_contiguous_for_user(order)?,
            false => allocator.allocate_contiguous(order)?,
        }
    };
    // SAFETY: the block was just allocated, so nothing else uses it, and the direct map has it.
    unsafe { eggos_hal::memory::zero(reach(physical), (FRAME_SIZE << order) as usize) };
    Some(physical)
}

fn free_block(physical: u64, order: u32) {
    if let Some(allocator) = FRAMES.lock().as_mut() {
        // SAFETY: the block came from `take_block` with this order, and its last user is gone.
        unsafe { allocator.free_contiguous(physical, order) };
    }
}

impl SharedMemory {
    /// Zeros in the machine's memory; `None` without enough of it.
    pub fn of_machine(bytes: u64, memory_type: Option<MemoryType>) -> Option<Arc<Self>> {
        let frames = bytes.div_ceil(FRAME_SIZE).max(1);
        let mut blocks: Vec<(u64, u32, u64)> = Vec::new();
        let mut covered = 0;
        while covered < frames {
            let left = frames - covered;
            let mut order = left.ilog2().min(LARGEST_ORDER);
            let block = loop {
                match (take_block(order, true), order) {
                    (Some(block), _) => break Some(block),
                    (None, 0) => break None,
                    (None, _) => order -= 1,
                }
            };
            let Some(block) = block else {
                for (block, order, _) in blocks {
                    free_block(block, order);
                }
                return None;
            };
            blocks.push((block, order, covered * FRAME_SIZE));
            covered += 1 << order;
        }
        Some(Arc::new(Self {
            backing: Backing::Machine(blocks),
            bytes: frames * FRAME_SIZE,
            memory_type,
            number: NEXT_NUMBER.fetch_add(1, Ordering::Relaxed),
        }))
    }

    /// A range of a GPU's own memory, which goes back to it at the end.
    pub(super) fn of_gpu(
        gpu: Arc<Gpu>,
        start: u64,
        bytes: u64,
        mapped_at: Option<u64>,
    ) -> Arc<Self> {
        Arc::new(Self {
            backing: Backing::Local {
                gpu,
                start,
                mapped_at,
            },
            bytes,
            memory_type: Some(MemoryType::WriteCombining),
            number: NEXT_NUMBER.fetch_add(1, Ordering::Relaxed),
        })
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    pub fn is_local(&self) -> bool {
        matches!(self.backing, Backing::Local { .. })
    }

    /// Whether it is the memory of `gpu`, or the machine's, which every GPU reaches.
    pub(super) fn is_reached_by(&self, gpu: &Gpu) -> bool {
        match &self.backing {
            Backing::Machine(_) => true,
            Backing::Local { gpu: own, .. } => core::ptr::eq(&**own, gpu),
        }
    }

    /// Whether programs can map it.
    pub fn is_mappable(&self) -> bool {
        match &self.backing {
            Backing::Machine(_) => true,
            Backing::Local { mapped_at, .. } => mapped_at.is_some(),
        }
    }

    /// The runs of memory that bytes `offset..offset + bytes` are in.
    pub(super) fn pieces(&self, offset: u64, bytes: u64) -> Vec<Piece> {
        match &self.backing {
            Backing::Local { start, .. } => alloc::vec![Piece {
                start: start + offset,
                bytes,
                is_local: true,
            }],
            Backing::Machine(blocks) => {
                let end = offset + bytes;
                blocks
                    .iter()
                    .filter_map(|&(first, order, at)| {
                        let from = offset.max(at);
                        let to = end.min(at + (FRAME_SIZE << order));
                        (from < to).then(|| Piece {
                            start: first + (from - at),
                            bytes: to - from,
                            is_local: false,
                        })
                    })
                    .collect()
            }
        }
    }

    /// Reads whole pixels from byte `offset` on into `out`; whether they are all there.
    pub fn read_pixels(&self, offset: u64, out: &mut [u32]) -> bool {
        let end = offset.checked_add(out.len() as u64 * 4);
        if !self.is_mappable()
            || !offset.is_multiple_of(4)
            || end.is_none_or(|end| end > self.bytes)
        {
            return false;
        }
        let mut offset = offset;
        let mut out = out;
        while !out.is_empty() {
            let within = offset % FRAME_SIZE;
            let count = (((FRAME_SIZE - within) / 4) as usize).min(out.len());
            let (now, rest) = out.split_at_mut(count);
            let from = reach(self.frame_at(offset - within)).wrapping_add(within as usize);
            // SAFETY: the pixels are in one frame of this memory, which the direct map has.
            unsafe {
                core::ptr::copy_nonoverlapping(from.cast::<u32>(), now.as_mut_ptr(), count);
            }
            offset += count as u64 * 4;
            out = rest;
        }
        true
    }
}

impl LentFrames for SharedMemory {
    fn frame_at(&self, offset: u64) -> u64 {
        match &self.backing {
            Backing::Local { mapped_at, .. } => mapped_at.unwrap_or(0) + offset,
            Backing::Machine(blocks) => {
                let after = blocks.partition_point(|&(_, _, at)| at <= offset);
                let (first, _, at) = blocks[after.saturating_sub(1)];
                first + (offset - at)
            }
        }
    }

    fn length(&self) -> u64 {
        self.bytes
    }

    fn memory_type(&self) -> Option<MemoryType> {
        self.memory_type
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        match &self.backing {
            Backing::Machine(blocks) => {
                for &(first, order, _) in blocks {
                    free_block(first, order);
                }
            }
            Backing::Local { gpu, start, .. } => gpu.give_back_local(*start, self.bytes),
        }
    }
}

/// Pages for drivers themselves.
#[derive(Debug, Default)]
pub struct KernelPages;

impl Pages for KernelPages {
    fn take(&mut self, bytes: u64) -> Option<Page> {
        let order = bytes
            .div_ceil(FRAME_SIZE)
            .max(1)
            .next_power_of_two()
            .ilog2();
        if order > crate::memory::MAX_ORDER {
            return None;
        }
        let physical = take_block(order, false)?;
        Some(Page {
            physical,
            pointer: reach(physical),
            bytes: FRAME_SIZE << order,
        })
    }

    fn give_back(&mut self, page: Page) {
        free_block(page.physical, (page.bytes / FRAME_SIZE).ilog2());
    }
}

/// Free ranges, by where they start.
#[derive(Debug, Default)]
pub(super) struct Ranges {
    free: BTreeMap<u64, u64>,
}

impl Ranges {
    pub(super) fn of(start: u64, end: u64) -> Self {
        Self {
            free: BTreeMap::from([(start, end)]),
        }
    }

    /// The lowest free range of `bytes` bytes at a multiple of `alignment` that ends before
    /// `limit`, or where `is_high` the highest.
    pub(super) fn take(
        &mut self,
        bytes: u64,
        alignment: u64,
        limit: u64,
        is_high: bool,
    ) -> Option<u64> {
        let fits = |(&from, &end): (&u64, &u64)| {
            let end = end.min(limit);
            let start = match is_high {
                false => from.checked_next_multiple_of(alignment)?,
                true => end.checked_sub(bytes)? / alignment * alignment,
            };
            (start >= from && start.checked_add(bytes)? <= end).then_some((from, start))
        };
        let (from, start) = match is_high {
            false => self.free.iter().find_map(fits),
            true => self.free.iter().rev().find_map(fits),
        }?;
        let end = self.free.remove(&from)?;
        if from < start {
            self.free.insert(from, start);
        }
        if start + bytes < end {
            self.free.insert(start + bytes, end);
        }
        Some(start)
    }

    pub(super) fn give_back(&mut self, start: u64, bytes: u64) {
        let (mut start, mut end) = (start, start + bytes);
        if let Some(after) = self.free.remove(&end) {
            end = after;
        }
        if let Some((&before, &before_end)) = self.free.range(..start).next_back()
            && before_end == start
        {
            self.free.remove(&before);
            start = before;
        }
        self.free.insert(start, end);
    }

    /// How many bytes are free.
    pub(super) fn left(&self) -> u64 {
        self.free.iter().map(|(start, end)| end - start).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_come_from_either_end_and_grow_together_again() {
        let mut ranges = Ranges::of(0x1000, 0x10_0000);
        let low = ranges.take(0x2000, 0x1000, u64::MAX, false).unwrap();
        let high = ranges.take(0x2000, 0x1_0000, u64::MAX, true).unwrap();
        assert_eq!((low, high), (0x1000, 0xF_0000));
        assert_eq!(ranges.take(0x1_0000, 0x1000, 0x1_0000, false), None);
        let mapped = ranges.take(0x1000, 0x1000, 0x8_0000, true).unwrap();
        assert_eq!(mapped, 0x7_F000);
        assert_eq!(ranges.left(), 0xF_F000 - 0x5000);
        for (start, bytes) in [(low, 0x2000), (high, 0x2000), (mapped, 0x1000)] {
            ranges.give_back(start, bytes);
        }
        assert_eq!(ranges.free, BTreeMap::from([(0x1000, 0x10_0000)]));
    }
}
