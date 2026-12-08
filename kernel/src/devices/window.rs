//! Device windows (D110): device registers mapped as device memory at addresses of their own in
//! the kernel's device window ([`crate::paging::device_window`]), handed out from its start. A
//! window is aligned to a large leaf's size where its physical address allows, so a large one
//! (PCI Express configuration space is 256 MiB) costs a few entries, and a register block inside
//! pages already mapped (QEMU's 32 virtio-mmio slots share 4 pages) reuses their window. Each
//! remembered window counts its users; [`release`] unmaps one when its last user gives it back,
//! with every CPU's translations of it dropped (D554). The addresses are not handed out again.

use crate::memory::{FRAMES, Memory};
use crate::paging::{self, MapError};
use crate::sync::LeafSpinLock;
use eggos_hal::paging::{Attributes, Format, MemoryType};
use eggos_hal::{PhysicalRange, Platform};

const REMEMBERED: usize = 32;

#[derive(Clone, Copy)]
struct Window {
    frames: PhysicalRange,
    virt: u64,
    memory_type: MemoryType,
    users: u32,
}

struct Windows {
    next: u64,
    mapped: [Window; REMEMBERED],
    count: usize,
}

static WINDOWS: LeafSpinLock<Windows> = LeafSpinLock::new_leaf(Windows {
    next: 0,
    mapped: [Window {
        frames: PhysicalRange { start: 0, end: 0 },
        virt: 0,
        memory_type: MemoryType::Device,
        users: 0,
    }; REMEMBERED],
    count: 0,
});

/// Maps the registers at `region` and returns the virtual address of `region.start`. Must run on
/// the boot CPU before any other starts ([`eggos_hal::Platform::make_kernel_mappings_visible`]).
pub fn map<P: Platform>(memory: &mut Memory<P>, region: PhysicalRange) -> Result<usize, MapError> {
    map_as(memory, region, Attributes::DEVICE)
}

/// As [`map`], write-combining: for a framebuffer the CPU writes and a display reads (D245).
pub fn map_write_combining<P: Platform>(
    memory: &mut Memory<P>,
    region: PhysicalRange,
) -> Result<usize, MapError> {
    map_as(memory, region, Attributes::FRAMEBUFFER)
}

fn map_as<P: Platform>(
    memory: &mut Memory<P>,
    region: PhysicalRange,
    attributes: Attributes,
) -> Result<usize, MapError> {
    if region.is_empty() {
        return Err(MapError::InvalidAddress);
    }
    let frames = region.covering_frames();
    let mut windows = WINDOWS.lock();
    let count = windows.count;
    let reused = windows.mapped[..count].iter_mut().find(|window| {
        window.memory_type == attributes.memory_type
            && window.frames.start <= frames.start
            && frames.end <= window.frames.end
    });
    if let Some(window) = reused {
        window.users = window.users.saturating_add(1);
        return Ok((window.virt + (region.start - window.frames.start)) as usize);
    }
    let window = paging::device_window::<P>();
    let largest = <P::PageTableFormat as Format>::max_leaf_level()
        .min(<P::PageTableFormat as Format>::LEVELS - 2);
    let alignment = (0..=largest)
        .rev()
        .map(<P::PageTableFormat as Format>::leaf_bytes)
        .find(|&size| frames.start.is_multiple_of(size) && frames.len() >= size)
        .unwrap_or(<P::PageTableFormat as Format>::leaf_bytes(0));
    if windows.next == 0 {
        windows.next = window.start;
    }
    let virt = windows
        .next
        .checked_next_multiple_of(alignment)
        .ok_or(MapError::OutsideDeviceWindow)?;
    let mut allocator = FRAMES.lock();
    let allocator = allocator.as_mut().ok_or(MapError::OutOfMemory)?;
    windows.next = virt.saturating_add(frames.len());
    memory.page_tables.map_window_as(
        &window,
        virt,
        frames.start,
        frames.len(),
        allocator,
        attributes,
    )?;
    P::make_kernel_mappings_visible(virt as usize, frames.len() as usize);
    let count = windows.count;
    if let Some(slot) = windows.mapped.get_mut(count) {
        *slot = Window {
            frames,
            virt,
            memory_type: attributes.memory_type,
            users: 1,
        };
        windows.count += 1;
    }
    Ok((virt + (region.start - frames.start)) as usize)
}

/// Maps RAM blocks (`pieces`, each a physical address and a length, page-aligned) one after
/// another at new addresses of the device window, as normal memory like the direct map's, and
/// returns the address of the first (D580): a large framebuffer the CPU draws into
/// contiguously while the device takes it in pieces. The mapping is for good. Must run where
/// [`map`] may.
pub fn map_ram<P: Platform>(memory: &mut Memory<P>, pieces: &[(u64, u64)]) -> Result<usize, MapError> {
    let mut typed = alloc::vec::Vec::with_capacity(pieces.len());
    typed.extend(
        pieces
            .iter()
            .map(|&(phys, length)| (phys, length, Attributes::READ_WRITE)),
    );
    map_pieces_as::<P>(memory, &typed)
}

/// As [`map_ram`], each piece with its own attributes: a driver module's code read and
/// executed, its data read and written, one after another (#192).
pub fn map_pieces_as<P: Platform>(
    memory: &mut Memory<P>,
    pieces: &[(u64, u64, Attributes)],
) -> Result<usize, MapError> {
    let total = pieces
        .iter()
        .try_fold(0u64, |total, &(_, length, _)| total.checked_add(length))
        .ok_or(MapError::InvalidAddress)?;
    if total == 0 {
        return Err(MapError::InvalidAddress);
    }
    let window = paging::device_window::<P>();
    let large = <P::PageTableFormat as Format>::leaf_bytes(
        <P::PageTableFormat as Format>::max_leaf_level()
            .min(<P::PageTableFormat as Format>::LEVELS - 2)
            .min(1),
    );
    let mut windows = WINDOWS.lock();
    if windows.next == 0 {
        windows.next = window.start;
    }
    let start = windows
        .next
        .checked_next_multiple_of(large)
        .ok_or(MapError::OutsideDeviceWindow)?;
    let end = start.checked_add(total).ok_or(MapError::OutsideDeviceWindow)?;
    if end > window.end {
        return Err(MapError::OutsideDeviceWindow);
    }
    windows.next = end;
    drop(windows);
    let mut allocator = FRAMES.lock();
    let allocator = allocator.as_mut().ok_or(MapError::OutOfMemory)?;
    let mut virt = start;
    for &(phys, length, attributes) in pieces {
        if length == 0 {
            continue;
        }
        memory
            .page_tables
            .map_window_as(&window, virt, phys, length, allocator, attributes)?;
        virt += length;
    }
    P::make_kernel_mappings_visible(start as usize, total as usize);
    Ok(start as usize)
}

/// Gives back a window [`map`] or [`map_write_combining`] returned `address` in: when its last
/// user gives it back it is unmapped and every CPU's translations of it are dropped (D554).
/// A window the module could not remember (past [`REMEMBERED`]) stays mapped.
pub fn release<P: Platform>(memory: &mut Memory<P>, address: usize) {
    let address = address as u64;
    let unmapped = {
        let mut windows = WINDOWS.lock();
        let count = windows.count;
        let Some(index) = windows.mapped[..count]
            .iter()
            .position(|window| window.virt <= address && address < window.virt + window.frames.len())
        else {
            return;
        };
        let window = &mut windows.mapped[index];
        window.users = window.users.saturating_sub(1);
        if window.users > 0 {
            return;
        }
        let gone = *window;
        windows.mapped.copy_within(index + 1..count, index);
        windows.count -= 1;
        gone
    };
    let window = paging::device_window::<P>();
    if memory
        .page_tables
        .unmap_device_window(&window, unmapped.virt, unmapped.frames.len())
        .is_ok()
    {
        crate::cpu::drop_kernel_translations::<P>(unmapped.virt, unmapped.frames.len());
    }
}
