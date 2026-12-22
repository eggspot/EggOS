//! The `apple-display` driver module (#221): Apple silicon's displays through their DCPs, built
//! as a relocatable object the kernel loads while it boots when the device tree names an
//! `apple,dcp` or `apple,dcpext`. For each it starts and wakes the coprocessor, answers RTKit's
//! handshake with shared memory its DART maps, finds the iBoot display service on EPIC and
//! powers the screen at the mode iBoot would choose (D547). Two framebuffers of its own, mapped
//! at one address in the DCP's DART and the display pipe's (the display subsystem's `iommus`
//! entry the DCP's `apple,dcp-index` names), take turns: a flush copies what changed into the
//! hidden one and swaps it in (#196). The first DCP with a screen is the kernel's display;
//! every other one is a hot-plug output with a picture and a mode of its own (#236). A thread
//! of its own keeps every DCP's RTKit answered after boot and notices screens plugged in or
//! out; the display's size changes through a new pair of framebuffers.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use eggos_drivers::apple::dart::{self, Dart, DartMemory, PAGE_BYTES};
use eggos_drivers::apple::dcp::{
    self, ColorMode, DisplayService, Firmware, Surface, TimingMode, surface_format,
};
use eggos_drivers::apple::epic::{EpicError, Link, SharedBuffer};
use eggos_drivers::apple::mailbox::{self, Mailbox};
use eggos_drivers::apple::rtkit::{Rtkit, RtkitError, SharedMemory};
use eggos_drivers::display::Rect;
use eggos_drivers::edid::Timing;
use eggos_drivers::gpu::late_output::{FULL_HD_60, LateEngine, LateOutput};
use eggos_drivers::io::{Mmio, RegisterIo};
use eggos_drivers::module::abi::{
    self, Device, Driver, Host, Module, Outcome, ProbeCalls, ScanoutPort,
};
use eggos_drivers::module::connector;
use eggos_hal::fdt::{self, Node};

const DISPLAY_SUBSYSTEM: &[u8] = b"apple,display-subsystem";
const CPU_CONTROL: usize = 0x44;
const CPU_START: u32 = 0x10;
const COPROCESSOR_BYTES: u64 = 0x1000;
const MAILBOX_BYTES: u64 = 0x4000;
const DART_BYTES: u64 = 0x4000;
const BOOT_TIMEOUT_MS: u64 = 2_000;
const SWAP_TIMEOUT_MS: u64 = 100;
const SERVICE_TIMEOUT_MS: u64 = 500;
const PUMP_INTERVAL_US: u64 = 10_000;
const FIRST_SHARED_ADDRESS: u64 = 0x1_0000;
const BYTES_PER_PIXEL: u32 = 4;
const FIRMWARE_VERSION: &[u8] = b"asahi,os-fw-version";
const IOMMU_CELLS_DEFAULT: u32 = 1;
const LARGEST_BLOCK: u64 = 4 << 20;
const MAX_PENDING: usize = 16;
const STRIDE_ALIGNMENT: u32 = 64;
const BUILT_IN_PANEL: &[u8] = b"apple,panel";
const NO_DCP: usize = usize::MAX;

static HOST: AtomicPtr<Host> = AtomicPtr::new(core::ptr::null_mut());

fn host() -> Option<&'static Host> {
    let host = HOST.load(Ordering::Acquire);
    // SAFETY: the pointer is null or the kernel's host table, which lives as long as the kernel.
    unsafe { host.as_ref() }
}

struct HostAllocator;

// SAFETY: the host's heap hands out memory of the size and alignment asked, or null.
unsafe impl GlobalAlloc for HostAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        host().map_or(core::ptr::null_mut(), |host| {
            (host.allocate)(layout.size(), layout.align())
        })
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        if let Some(host) = host() {
            (host.release)(at, layout.size(), layout.align());
        }
    }
}

#[cfg(not(test))]
#[global_allocator]
static ALLOCATOR: HostAllocator = HostAllocator;

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    if let Some(host) = host() {
        let text = "the apple-display module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

/// A lock spinning until it is free.
struct SpinLock<T> {
    taken: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: the value is reached only through a guard, which one holder has at a time.
unsafe impl<T: Send> Sync for SpinLock<T> {}

struct Guard<'a, T> {
    lock: &'a SpinLock<T>,
}

impl<T> SpinLock<T> {
    const fn new(value: T) -> Self {
        Self {
            taken: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    fn lock(&self) -> Guard<'_, T> {
        while self
            .taken
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Guard { lock: self }
    }
}

impl<T> core::ops::Deref for Guard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard holds the lock, so no one else reaches the value.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> core::ops::DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above, and `&mut self` makes the borrow unique.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.lock.taken.store(false, Ordering::Release);
    }
}

fn dma(host: &Host, bytes: usize) -> Option<abi::DmaBlock> {
    let mut block = abi::DmaBlock {
        cpu: core::ptr::null_mut(),
        device: 0,
        bytes: 0,
        physical: 0,
    };
    (host.dma_allocate)(bytes, &mut block).then_some(block)
}

fn ticks_after(host: &Host, milliseconds: u64) -> u64 {
    (host.ticks)().saturating_add(milliseconds * host.ticks_per_second / 1000)
}

struct KernelTables {
    host: &'static Host,
}

// SAFETY: tables are fresh, size-aligned host DMA pages or RAM reached through the direct map.
unsafe impl DartMemory for KernelTables {
    fn new_table(&mut self) -> Option<(usize, u64)> {
        let block = dma(self.host, PAGE_BYTES as usize)?;
        Some((block.cpu as usize, block.physical))
    }

    fn table_at(&mut self, physical: u64) -> Option<usize> {
        Some((physical as usize).wrapping_add(self.host.direct_map_offset))
    }
}

struct DcpMemory {
    host: &'static Host,
    dart: Dart<Mmio, KernelTables>,
}

impl DcpMemory {
    fn share(&mut self, bytes: u64, wanted: u64) -> Option<SharedBuffer> {
        let bytes = bytes.max(1).next_multiple_of(PAGE_BYTES);
        let block = dma(self.host, bytes as usize)?;
        let address = match wanted {
            0 => self.dart.find_free(FIRST_SHARED_ADDRESS, bytes)?,
            given => given,
        };
        self.dart.map(address, block.physical, bytes).ok()?;
        Some(SharedBuffer {
            base: block.cpu as usize,
            bytes: bytes as usize,
            device_address: address,
        })
    }
}

impl SharedMemory for DcpMemory {
    fn shared_memory(&mut self, _endpoint: u8, bytes: u64, address: u64) -> Option<u64> {
        self.share(bytes, address)
            .map(|buffer| buffer.device_address)
    }
}

struct DcpLink<'a> {
    host: &'static Host,
    rtkit: &'a mut Rtkit<Mmio>,
    memory: &'a mut DcpMemory,
    waiting: &'a mut VecDeque<(u8, u64)>,
    end: u64,
}

impl DcpLink<'_> {
    fn keep_waiting(&self) -> bool {
        (self.host.ticks)() < self.end
    }

    fn pump(&mut self) -> Result<(), RtkitError> {
        let Self {
            rtkit,
            memory,
            waiting,
            ..
        } = self;
        rtkit.poll(*memory, &mut |endpoint, payload| {
            waiting.push_back((endpoint, payload))
        })
    }

    fn until_running(&mut self) -> Result<(), RtkitError> {
        while !self.rtkit.is_running() {
            if !self.keep_waiting() {
                return Err(RtkitError::NoSuchEndpoint);
            }
            self.pump()?;
        }
        Ok(())
    }
}

// SAFETY: every buffer is fresh host DMA memory kept for good, mapped in the DCP's DART alone.
unsafe impl Link for DcpLink<'_> {
    fn send(&mut self, endpoint: u8, payload: u64) -> Result<(), RtkitError> {
        self.rtkit.send(endpoint, payload)
    }

    fn next(&mut self, endpoint: u8) -> Result<Option<u64>, RtkitError> {
        loop {
            if let Some(index) = self.waiting.iter().position(|&(from, _)| from == endpoint) {
                return Ok(self.waiting.remove(index).map(|(_, payload)| payload));
            }
            if !self.keep_waiting() {
                return Ok(None);
            }
            self.pump()?;
        }
    }

    fn allocate(&mut self, bytes: usize) -> Option<SharedBuffer> {
        self.memory.share(bytes as u64, 0)
    }
}

/// A framebuffer: host DMA blocks mapped one after another at `address` in the DCP's DART and
/// the display pipe's.
struct Framebuffer {
    blocks: Vec<abi::DmaBlock>,
    address: u64,
    bytes: u64,
}

impl Framebuffer {
    fn write(&self, host: &Host, mut offset: usize, mut data: &[u8]) {
        for block in &self.blocks {
            if data.is_empty() {
                return;
            }
            if offset >= block.bytes {
                offset -= block.bytes;
                continue;
            }
            let taken = data.len().min(block.bytes - offset);
            // SAFETY: `offset + taken` stays inside this framebuffer's own DMA block.
            let at = unsafe { block.cpu.add(offset) };
            // SAFETY: as above; `at` reaches `taken` writable bytes.
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), at, taken) };
            (host.write_back)(at, taken);
            data = &data[taken..];
            offset = 0;
        }
    }
}

/// One DCP and its screen, as the kernel's version keeps it (`kernel/src/devices/
/// apple_display.rs`).
struct Dcp {
    host: &'static Host,
    rtkit: Rtkit<Mmio>,
    memory: DcpMemory,
    display_dart: Dart<Mmio, KernelTables>,
    service: DisplayService,
    waiting: VecDeque<(u8, u64)>,
    color: Option<ColorMode>,
    modes: Vec<TimingMode>,
    timing: Option<TimingMode>,
    buffers: Vec<Framebuffer>,
    front: Option<usize>,
    missing: [Vec<Rect>; 2],
    picture: (u32, u32),
    crashed: bool,
    attached: bool,
    left: bool,
    frame: Option<LateFrame>,
    mapped: Vec<MappedFrame>,
}

/// The frames a further screen shows, as the hot-plug side gave them.
#[derive(Clone, Copy)]
struct LateFrame {
    stride: u32,
    width: u32,
    height: u32,
}

/// One such frame, mapped at `address` in the DCP's DART and the display pipe's.
#[derive(Clone, Copy)]
struct MappedFrame {
    physical: u64,
    address: u64,
    bytes: u64,
}

// SAFETY: a DCP's registers, DARTs and memory are its own; the `DCPS` lock serializes every use.
unsafe impl Send for Dcp {}

static DCPS: SpinLock<Vec<Dcp>> = SpinLock::new(Vec::new());

static PUMPING: AtomicBool = AtomicBool::new(false);

/// Which of [`DCPS`] the first screen is on.
static FIRST: AtomicUsize = AtomicUsize::new(NO_DCP);
static EXTERNAL_SCREENS: AtomicUsize = AtomicUsize::new(0);

fn with_service<T>(
    dcp: &mut Dcp,
    milliseconds: u64,
    call: impl FnOnce(&mut DisplayService, &mut DcpLink<'_>) -> Result<T, EpicError>,
) -> Result<T, EpicError> {
    let Dcp {
        host,
        rtkit,
        memory,
        waiting,
        service,
        ..
    } = dcp;
    let mut link = DcpLink {
        host,
        rtkit,
        memory,
        waiting,
        end: ticks_after(host, milliseconds),
    };
    call(service, &mut link)
}

impl Dcp {
    fn allocate(&mut self, width: u32, height: u32) -> Result<Framebuffer, &'static str> {
        let stride = u64::from(width * BYTES_PER_PIXEL);
        let bytes = (stride * u64::from(height)).next_multiple_of(PAGE_BYTES);
        let address = self
            .memory
            .dart
            .find_free(FIRST_SHARED_ADDRESS, bytes)
            .ok_or("no room in the DCP's DART")?;
        let mut blocks = Vec::new();
        let mut covered = 0;
        while covered < bytes {
            let length = (bytes - covered).min(LARGEST_BLOCK);
            let block = dma(self.host, length as usize).ok_or("no memory for the framebuffer")?;
            let at = address + covered;
            let mapped = self.memory.dart.map(at, block.physical, length).is_ok()
                && self.display_dart.map(at, block.physical, length).is_ok();
            blocks.push(block);
            if !mapped {
                return Err("the framebuffer could not be mapped");
            }
            covered += length;
        }
        Ok(Framebuffer {
            blocks,
            address,
            bytes,
        })
    }

    fn release(&mut self, buffer: Framebuffer) {
        let _ = self.memory.dart.unmap(buffer.address, buffer.bytes);
        let _ = self.display_dart.unmap(buffer.address, buffer.bytes);
        for block in buffer.blocks {
            (self.host.dma_release)(block.physical);
        }
    }

    fn take_picture_size(&mut self, picture: (u32, u32)) -> Result<(), &'static str> {
        let fresh = [
            self.allocate(picture.0, picture.1)?,
            self.allocate(picture.0, picture.1)?,
        ];
        let old = core::mem::replace(&mut self.buffers, fresh.into());
        self.picture = picture;
        let whole = Rect::new(0, 0, picture.0, picture.1);
        self.missing = [vec![whole], vec![whole]];
        self.front = None;
        self.show(0)?;
        for buffer in old {
            self.release(buffer);
        }
        Ok(())
    }

    fn surface(&self, index: usize) -> Surface {
        Surface {
            address: self.buffers[index].address,
            stride: self.picture.0 * BYTES_PER_PIXEL,
            width: self.picture.0,
            height: self.picture.1,
            format: surface_format::BGRA,
        }
    }

    fn show(&mut self, index: usize) -> Result<(), &'static str> {
        let Some(timing) = self.timing.filter(|_| !self.crashed) else {
            self.front = Some(index);
            return Ok(());
        };
        let surface = self.surface(index);
        let destination = match (timing.width, timing.height) == self.picture {
            true => [timing.width, timing.height, 0, 0],
            false => {
                let fitted = eggos_drivers::gpu::intel_modeset::fitted(
                    self.picture,
                    (timing.width, timing.height),
                );
                [fitted.0.0, fitted.0.1, fitted.1.0, fitted.1.1]
            }
        };
        with_service(self, SWAP_TIMEOUT_MS, |service, link| {
            service.swap_into(link, &surface, destination)
        })
        .map_err(|_| "the DCP did not take the swap")?;
        self.front = Some(index);
        Ok(())
    }

    fn copy(&self, buffer: usize, frame: &[u32], rect: Rect) {
        let rect = rect.clipped(self.picture.0, self.picture.1);
        let stride = self.picture.0 as usize;
        let mut row = vec![0u8; rect.width as usize * BYTES_PER_PIXEL as usize];
        for y in rect.y..rect.y + rect.height {
            let start = y as usize * stride + rect.x as usize;
            for (bytes, pixel) in row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(&frame[start..start + rect.width as usize])
            {
                bytes.copy_from_slice(&pixel.to_le_bytes());
            }
            let offset = start * BYTES_PER_PIXEL as usize;
            self.buffers[buffer].write(self.host, offset, &row);
        }
    }

    fn post(&mut self, frame: &[u32], rects: &[Rect]) {
        let hidden = self.front.map_or(0, |front| 1 - front);
        let missing = core::mem::take(&mut self.missing[hidden]);
        for rect in missing.iter().chain(rects) {
            self.copy(hidden, frame, *rect);
        }
        remember(&mut self.missing[1 - hidden], rects);
        if self.show(hidden).is_err() {
            remember(&mut self.missing[hidden], rects);
        }
    }

    fn pump(&mut self, is_first: bool) {
        if self.crashed {
            return;
        }
        let mut link = DcpLink {
            host: self.host,
            rtkit: &mut self.rtkit,
            memory: &mut self.memory,
            waiting: &mut self.waiting,
            end: ticks_after(self.host, SERVICE_TIMEOUT_MS),
        };
        if link.pump().is_err() {
            self.crashed = true;
            return;
        }
        let mut replug = self.service.take_spoken();
        while let Some((endpoint, payload)) = self.waiting.pop_front() {
            if endpoint != dcp::ENDPOINT {
                continue;
            }
            let said = with_service(self, SERVICE_TIMEOUT_MS, |service, link| {
                service.take_unasked(link, payload)
            });
            replug |= said.unwrap_or(false);
        }
        if replug {
            self.check_screen();
            if is_first {
                self.follow_first_screen();
            }
        }
    }

    fn check_screen(&mut self) {
        let plugged = with_service(self, SERVICE_TIMEOUT_MS, |service, link| {
            service.hot_plug(link)
        });
        if let Ok(plugged) = plugged {
            self.attached = plugged.is_some();
            self.left |= !self.attached;
        }
    }

    fn follow_first_screen(&mut self) {
        match (self.attached, self.timing) {
            (true, None) => {
                if self.light().is_ok() {
                    let whole = Rect::new(0, 0, self.picture.0, self.picture.1);
                    self.missing = [vec![whole], vec![whole]];
                }
            }
            (false, Some(_)) => self.timing = None,
            _ => {}
        }
    }

    fn read_modes(&mut self) -> Result<TimingMode, EpicError> {
        let (modes, colors) = with_service(self, SERVICE_TIMEOUT_MS, |service, link| {
            service.set_power(link, true)?;
            Ok((service.timing_modes(link)?, service.color_modes(link)?))
        })?;
        let timing = dcp::choose_timing(&modes).ok_or(EpicError::Malformed)?;
        self.color = Some(dcp::choose_color(&colors).ok_or(EpicError::Malformed)?);
        self.modes = modes;
        Ok(timing)
    }

    fn set_timing(&mut self, timing: TimingMode) -> Result<(), EpicError> {
        let color = self.color.ok_or(EpicError::Malformed)?;
        with_service(self, SERVICE_TIMEOUT_MS, |service, link| {
            service.set_mode(link, timing, color)
        })?;
        self.timing = Some(timing);
        Ok(())
    }

    fn light(&mut self) -> Result<TimingMode, EpicError> {
        let timing = self.read_modes()?;
        self.set_timing(timing)?;
        Ok(timing)
    }

    fn device_address(&mut self, frame: u64, bytes: u64) -> Result<u64, &'static str> {
        let offset = frame % PAGE_BYTES;
        let physical = frame - offset;
        let bytes = (offset + bytes).next_multiple_of(PAGE_BYTES);
        if let Some(mapped) = self.mapped.iter().find(|frame| frame.physical == physical) {
            return Ok(mapped.address + offset);
        }
        let address = self
            .memory
            .dart
            .find_free(FIRST_SHARED_ADDRESS, bytes)
            .ok_or("no room in the DCP's DART")?;
        let unmapped = "the framebuffer could not be mapped";
        self.memory
            .dart
            .map(address, physical, bytes)
            .map_err(|_| unmapped)?;
        if self.display_dart.map(address, physical, bytes).is_err() {
            let _ = self.memory.dart.unmap(address, bytes);
            return Err(unmapped);
        }
        self.mapped.push(MappedFrame {
            physical,
            address,
            bytes,
        });
        Ok(address + offset)
    }

    fn show_frame(&mut self, physical: u64) -> Result<(), &'static str> {
        let frame = self
            .frame
            .filter(|_| !self.crashed)
            .ok_or("the DCP shows no screen")?;
        let bytes = u64::from(frame.stride) * u64::from(frame.height);
        let surface = Surface {
            address: self.device_address(physical, bytes)?,
            stride: frame.stride,
            width: frame.width,
            height: frame.height,
            format: surface_format::BGRA,
        };
        with_service(self, SWAP_TIMEOUT_MS, |service, link| {
            service.swap(link, &surface)
        })
        .map_err(|_| "the DCP did not take the swap")
    }

    fn light_beside(
        &mut self,
        (physical, stride): (u64, u32),
        (width, height): (u32, u32),
    ) -> Result<(), &'static str> {
        let timing = dcp::mode_of_size(&self.modes, width, height)
            .ok_or("the screen does not take that size")?;
        self.set_timing(timing)
            .map_err(|_| "the DCP did not take the mode")?;
        self.frame = Some(LateFrame {
            stride,
            width,
            height,
        });
        self.show_frame(physical)
    }

    fn darken(&mut self) {
        self.frame = None;
        self.timing = None;
        if !self.crashed {
            let _ = with_service(self, SERVICE_TIMEOUT_MS, |service, link| {
                service.set_power(link, false)
            });
        }
        for frame in core::mem::take(&mut self.mapped) {
            let _ = self.memory.dart.unmap(frame.address, frame.bytes);
            let _ = self.display_dart.unmap(frame.address, frame.bytes);
        }
    }
}

fn remember(missing: &mut Vec<Rect>, rects: &[Rect]) {
    missing.extend_from_slice(rects);
    if missing.len() > MAX_PENDING
        && let Some(first) = missing.first().copied()
    {
        let all = missing.iter().fold(first, |all, rect| all.union(*rect));
        missing.clear();
        missing.push(all);
    }
}

/// The DCP numbered `index`, which a further screen is on.
fn with_dcp<T>(index: usize, use_it: impl FnOnce(&mut Dcp) -> T) -> Option<T> {
    DCPS.lock().get_mut(index).map(use_it)
}

/// A DCP beside the first screen's (#236): lit with a picture and a mode of its own when a
/// screen is plugged in.
struct DcpOutput {
    index: usize,
}

/// The two frames a lit one swaps between.
struct DcpFrames {
    index: usize,
}

impl LateEngine for DcpFrames {
    fn flip(&mut self, address: u64) {
        let _ = with_dcp(self.index, |dcp| dcp.show_frame(address));
    }

    fn flipped(&mut self) -> bool {
        true
    }
}

impl LateOutput for DcpOutput {
    fn sink_present(&mut self) -> bool {
        with_dcp(self.index, |dcp| {
            let left = core::mem::take(&mut dcp.left);
            dcp.attached && !left && !dcp.crashed
        })
        .unwrap_or(false)
    }

    fn preferred_timing(
        &mut self,
        _keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> Option<Timing> {
        let mode = with_dcp(self.index, |dcp| dcp.read_modes())?.ok()?;
        Some(Timing {
            width: mode.width,
            height: mode.height,
            ..FULL_HD_60
        })
    }

    fn light(
        &mut self,
        timing: &Timing,
        frame: (u64, u32),
        _keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Box<dyn LateEngine>, &'static str> {
        let lit = with_dcp(self.index, |dcp| {
            dcp.light_beside(frame, (timing.width, timing.height))
        })
        .ok_or("no such DCP")?;
        if let Err(reason) = lit {
            self.darken(pause);
            return Err(reason);
        }
        Ok(Box::new(DcpFrames { index: self.index }))
    }

    fn darken(&mut self, _pause: &mut dyn FnMut(u32)) {
        let _ = with_dcp(self.index, |dcp| dcp.darken());
    }

    fn below_4_gib(&self) -> bool {
        false
    }

    fn stride_alignment(&self) -> u32 {
        STRIDE_ALIGNMENT
    }
}

/// The picture the kernel draws, which the first screen's DCP shows.
struct Picture {
    frame: Vec<u32>,
    width: u32,
    height: u32,
}

static PICTURE: SpinLock<Option<Picture>> = SpinLock::new(None);

fn rects(given: *const abi::Rect, count: usize) -> Vec<Rect> {
    if given.is_null() {
        return Vec::new();
    }
    // SAFETY: the kernel passes `count` rectangles at `given` for the call.
    let given = unsafe { core::slice::from_raw_parts(given, count) };
    given
        .iter()
        .map(|rect| Rect::new(rect.x, rect.y, rect.width, rect.height))
        .collect()
}

extern "C" fn port_mode(_context: usize, width: *mut u32, height: *mut u32) {
    let picture = PICTURE.lock();
    let (shown_width, shown_height) = picture
        .as_ref()
        .map_or((0, 0), |picture| (picture.width, picture.height));
    // SAFETY: the kernel passes writable `u32`s for the answer.
    unsafe {
        width.write(shown_width);
        height.write(shown_height);
    }
}

extern "C" fn port_pixels(_context: usize) -> *mut u32 {
    PICTURE
        .lock()
        .as_mut()
        .map_or(core::ptr::null_mut(), |picture| picture.frame.as_mut_ptr())
}

fn post(given: *const abi::Rect, count: usize) -> i64 {
    let rects = rects(given, count);
    let picture = PICTURE.lock();
    let Some(picture) = picture.as_ref() else {
        return abi::FLUSH_FAILED;
    };
    with_dcp(FIRST.load(Ordering::Acquire), |first| {
        first.post(&picture.frame, &rects)
    });
    count as i64
}

extern "C" fn port_flush(
    _context: usize,
    given: *const abi::Rect,
    count: usize,
    _keep_waiting: extern "C" fn(usize) -> bool,
    _deadline: usize,
) -> i64 {
    post(given, count)
}

extern "C" fn port_start_flush(_context: usize, given: *const abi::Rect, count: usize) -> i64 {
    post(given, count)
}

extern "C" fn port_finish_flush(_context: usize) -> i64 {
    0
}

extern "C" fn port_pointer_image(_context: usize) -> *mut u32 {
    core::ptr::null_mut()
}

extern "C" fn port_show_pointer(_context: usize, _: u32, _: u32, _: u32, _: u32) -> bool {
    false
}

extern "C" fn port_move_pointer(_context: usize, _x: u32, _y: u32) -> bool {
    false
}

extern "C" fn port_hide_pointer(_context: usize) -> bool {
    false
}

extern "C" fn port_load_firmware(_context: usize, _bytes: *const u8, _count: usize) -> bool {
    false
}

extern "C" fn port_sinks(_context: usize, _out: *mut u8, _capacity: usize) -> usize {
    0
}

extern "C" fn port_change_mode(
    _context: usize,
    width: u32,
    height: u32,
    _keep_waiting: extern "C" fn(usize) -> bool,
    _deadline: usize,
) -> bool {
    let resized = with_dcp(FIRST.load(Ordering::Acquire), |first| {
        dcp::mode_of_size(&first.modes, width, height)
            .is_some_and(|timing| first.set_timing(timing).is_ok())
            && first.take_picture_size((width, height)).is_ok()
    });
    if resized != Some(true) {
        return false;
    }
    *PICTURE.lock() = Some(Picture {
        frame: vec![0; width as usize * height as usize],
        width,
        height,
    });
    true
}

extern "C" fn port_preferred_mode(_context: usize, width: *mut u32, height: *mut u32) -> bool {
    let timing = with_dcp(FIRST.load(Ordering::Acquire), |first| {
        dcp::choose_timing(&first.modes)
    });
    let Some(timing) = timing.flatten() else {
        return false;
    };
    // SAFETY: the kernel passes writable `u32`s for the answer.
    unsafe {
        width.write(timing.width);
        height.write(timing.height);
    }
    true
}

extern "C" fn pump_thread(_context: usize) {
    let Some(host) = host() else {
        return;
    };
    loop {
        (host.sleep)(PUMP_INTERVAL_US);
        let first = FIRST.load(Ordering::Acquire);
        for (index, dcp) in DCPS.lock().iter_mut().enumerate() {
            dcp.pump(index == first);
        }
    }
}

fn reference(cells: &[u8]) -> Option<(u32, Option<u32>)> {
    let word = |at: usize| Some(u32::from_be_bytes(cells.get(at..at + 4)?.try_into().ok()?));
    Some((word(0)?, word(4)))
}

fn map_registers(calls: &ProbeCalls, node: &Node<'_>, bytes: u64) -> Result<Mmio, &'static str> {
    let (start, length) = node.reg_entries().next().ok_or("a node has no registers")?;
    let length = match length {
        0 => bytes,
        given => given,
    };
    match (calls.map_window)(calls.context, start, length) {
        0 => Err("a register block could not be mapped"),
        // SAFETY: the kernel mapped the node's register block as device memory for good.
        virt => Ok(unsafe { Mmio::new(virt, length as usize) }),
    }
}

/// The DART that `iommus` entry `index` names (each entry a phandle and its DART's
/// `#iommu-cells`), taken over for this driver.
fn dart_at(
    host: &'static Host,
    calls: &ProbeCalls,
    tree: &'static [u8],
    iommus: &[u8],
    index: usize,
) -> Result<Dart<Mmio, KernelTables>, &'static str> {
    let mut at = 0;
    let mut left = index;
    let (iommu, stream) = loop {
        let entry = iommus.get(at..).unwrap_or(&[]);
        let (phandle, stream) = reference(entry).ok_or("no such DART")?;
        let iommu =
            fdt::node_with_phandle(tree, phandle).ok_or("the DART is not in the device tree")?;
        if left == 0 {
            break (iommu, stream);
        }
        left -= 1;
        at += 4 * (1 + iommu.iommu_cells.unwrap_or(IOMMU_CELLS_DEFAULT) as usize);
    };
    let kind = dart::Kind::of_compatible(iommu.compatible_strings())
        .ok_or("a DART of a kind EggOS does not know")?;
    let registers = map_registers(calls, &iommu, DART_BYTES)?;
    let stream = stream.unwrap_or(0) as u8;
    Dart::new(registers, kind, stream, KernelTables { host }, true)
        .map_err(|_| "the DART could not be taken")
}

fn firmware_of(tree: &'static [u8]) -> Firmware {
    let version = fdt::Fdt::new(tree)
        .ok()
        .and_then(|parsed| parsed.property_at(b"/chosen", FIRMWARE_VERSION));
    let major_minor = version.and_then(|text| {
        let text = text.split(|&byte| byte == 0).next()?;
        let mut parts = text.split(|&byte| byte == b'.');
        let number = |part: &[u8]| core::str::from_utf8(part).ok()?.parse::<u32>().ok();
        Some((
            number(parts.next()?)?,
            parts.next().and_then(number).unwrap_or(0),
        ))
    });
    match major_minor {
        Some(version) if version >= (13, 3) => Firmware::From13_3,
        _ => Firmware::Before13_3,
    }
}

fn device_tree(calls: &ProbeCalls) -> Option<&'static [u8]> {
    let mut bytes = 0usize;
    let tree = (calls.device_tree)(calls.context, &mut bytes);
    if tree.is_null() {
        return None;
    }
    // SAFETY: the kernel hands out the firmware's device tree, `bytes` long and kept for good.
    Some(unsafe { core::slice::from_raw_parts(tree, bytes) })
}

/// The enabled DCP node whose first `reg` entry is the registers `device` lists first.
fn node_of(tree: &'static [u8], device: &Device) -> Option<Node<'static>> {
    let first = device.regions.first().filter(|_| device.region_count > 0)?;
    fdt::Fdt::new(tree)
        .ok()?
        .nodes()
        .map_while(Result::ok)
        .find(|node| {
            node.enabled
                && (node.is_compatible(b"apple,dcp") || node.is_compatible(b"apple,dcpext"))
                && node
                    .reg_entries()
                    .next()
                    .is_some_and(|(start, _)| start == first.physical)
        })
}

fn light(
    host: &'static Host,
    calls: &ProbeCalls,
    device: &Device,
) -> Result<Outcome, &'static str> {
    let tree = device_tree(calls).ok_or("no device tree")?;
    let node = node_of(tree, device).ok_or("no DCP in the device tree")?;
    let subsystem = fdt::enabled_compatible(tree, DISPLAY_SUBSYSTEM)
        .ok_or("no display pipe in the device tree")?;
    let coprocessor = map_registers(calls, &node, COPROCESSOR_BYTES)?;
    let (mailbox_phandle, _) = reference(node.mboxes).ok_or("the DCP names no mailbox")?;
    let mailbox_node = fdt::node_with_phandle(tree, mailbox_phandle)
        .ok_or("the DCP's mailbox is not in the device tree")?;
    let layout = mailbox::Layout::of_compatible(mailbox_node.compatible_strings())
        .ok_or("a mailbox of a kind EggOS does not know")?;
    let mailbox = Mailbox::new(map_registers(calls, &mailbox_node, MAILBOX_BYTES)?, layout);
    let dcp_dart = dart_at(host, calls, tree, node.iommus, 0)?;
    let pipe = node.dcp_index.unwrap_or(0) as usize;
    let display_dart = dart_at(host, calls, tree, subsystem.iommus, pipe)?;
    let firmware = firmware_of(tree);
    let control = coprocessor.read32(CPU_CONTROL);
    coprocessor.write32(CPU_CONTROL, control | CPU_START);
    let mut rtkit = Rtkit::new(mailbox);
    let mut memory = DcpMemory {
        host,
        dart: dcp_dart,
    };
    let mut waiting = VecDeque::new();
    let refused = |_: EpicError| "the DCP did not answer as expected";
    let rtkit_refused = |_: RtkitError| "the DCP's RTKit did not start";
    rtkit.wake().map_err(rtkit_refused)?;
    let service = {
        let mut link = DcpLink {
            host,
            rtkit: &mut rtkit,
            memory: &mut memory,
            waiting: &mut waiting,
            end: ticks_after(host, BOOT_TIMEOUT_MS),
        };
        link.until_running().map_err(rtkit_refused)?;
        link.rtkit
            .start_endpoint(dcp::ENDPOINT)
            .map_err(rtkit_refused)?;
        DisplayService::start(&mut link, firmware).map_err(refused)?
    };
    let mut dcp = Dcp {
        host,
        rtkit,
        memory,
        display_dart,
        service,
        waiting,
        color: None,
        modes: Vec::new(),
        timing: None,
        buffers: Vec::new(),
        front: None,
        missing: [Vec::new(), Vec::new()],
        picture: (0, 0),
        crashed: false,
        attached: false,
        left: false,
        frame: None,
        mapped: Vec::new(),
    };
    let plugged = with_service(&mut dcp, BOOT_TIMEOUT_MS, |service, link| {
        service.set_power(link, true)?;
        service.hot_plug(link)
    })
    .map_err(refused)?;
    dcp.attached = plugged.is_some();
    let built_in =
        node.is_compatible(b"apple,dcp") && fdt::enabled_compatible(tree, BUILT_IN_PANEL).is_some();
    let index = DCPS.lock().len();
    let name = match built_in {
        true => alloc::string::String::from("Built-in"),
        false => alloc::format!(
            "External {}",
            EXTERNAL_SCREENS.fetch_add(1, Ordering::AcqRel) + 1
        ),
    };
    if !PUMPING.swap(true, Ordering::AcqRel) {
        let _ = (host.spawn)(pump_thread, 0);
    }
    if !dcp.attached || FIRST.load(Ordering::Acquire) != NO_DCP {
        DCPS.lock().push(dcp);
        let output = Box::new(DcpOutput { index });
        connector::register(host, calls, (&name, built_in), output);
        return Ok(Outcome::bound());
    }
    let timing = dcp.light().map_err(refused)?;
    let picture = (timing.width, timing.height);
    dcp.take_picture_size(picture)?;
    DCPS.lock().push(dcp);
    FIRST.store(index, Ordering::Release);
    *PICTURE.lock() = Some(Picture {
        frame: vec![0; picture.0 as usize * picture.1 as usize],
        width: picture.0,
        height: picture.1,
    });
    let port = ScanoutPort {
        context: 0,
        mode: port_mode,
        pixels: port_pixels,
        flush: port_flush,
        start_flush: port_start_flush,
        finish_flush: port_finish_flush,
        pointer_image: port_pointer_image,
        show_pointer: port_show_pointer,
        move_pointer: port_move_pointer,
        hide_pointer: port_hide_pointer,
        load_firmware: port_load_firmware,
        sinks: port_sinks,
        firmware: [0; abi::PATH_BYTES],
        can_change_mode: true,
        change_mode: port_change_mode,
        preferred_mode: port_preferred_mode,
    };
    let outcome = (calls.install_scanout)(calls.context, &port);
    match outcome.status == Outcome::BOUND {
        true => (calls.name_screen)(calls.context, &abi::name(&name), built_in),
        false => FIRST.store(NO_DCP, Ordering::Release),
    }
    Ok(outcome)
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    light(host, calls, device).unwrap_or_else(Outcome::refused)
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("apple-display"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("apple-display"),
    drivers: DRIVERS.as_ptr(),
    driver_count: DRIVERS.len(),
    shutdown: None,
};

/// The module's entry ([`abi::ENTRY`]): keeps the kernel's host table and lists the driver.
#[unsafe(no_mangle)]
pub extern "C" fn eggos_module_entry(host: &'static Host) -> &'static Module {
    HOST.store(host as *const Host as *mut Host, Ordering::Release);
    &MODULE
}
