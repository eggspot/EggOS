//! Apple silicon's displays through their DCPs (D547): each coprocessor started and woken,
//! RTKit's handshake answered with shared memory the DCP's DART maps, the iBoot display service
//! found on EPIC, the screen powered and set to the mode iBoot would choose. Two framebuffers of
//! the kernel's own, each mapped at one address in the DCP's DART and the display pipe's, take
//! turns: a flush copies what changed into the hidden one and swaps it in. The device tree gives
//! each DCP (`apple,dcp` for the built-in screen, `apple,dcpext` for an external port: its
//! coprocessor registers, mailbox, DART stream and `apple,dcp-index`) and the display pipes
//! (`apple,display-subsystem`: one DART stream per DCP, in index order). The first DCP with a
//! screen is the display; every other one is a hot-plug output with a picture and a mode of its
//! own (#236), whichever of them had a screen at boot. A kernel thread keeps every DCP's RTKit
//! answered after boot and notices screens plugged and unplugged. Until it is lit the screen
//! keeps the firmware's framebuffer (D542).

use super::dma::DmaRegion;
use super::{DeviceId, DriverDescriptor, Identity, Match, Probe, ProbeError, ProbePass};
use crate::display::{Mode, Rect, Scanout, ScreenKind};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use eggos_drivers::apple::dart::{self, Dart, DartMemory, PAGE_BYTES};
use eggos_drivers::apple::dcp::{
    self, ColorMode, DisplayService, Firmware, Surface, TimingMode, surface_format,
};
use eggos_drivers::apple::epic::{EpicError, Link, SharedBuffer};
use eggos_drivers::apple::mailbox::{self, Mailbox};
use eggos_drivers::apple::rtkit::{Rtkit, RtkitError, SharedMemory};
use eggos_drivers::dma::DmaMemory;
use eggos_drivers::edid::Timing;
use eggos_drivers::gpu::late_output::{FULL_HD_60, LateEngine, LateOutput};
use eggos_drivers::io::{Mmio, RegisterIo};
use eggos_hal::fdt::{self, Node};
use eggos_hal::{PhysicalRange, Platform};

pub static APPLE_DISPLAY_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "apple-display",
    pass: ProbePass::Device,
    matches: &[
        Match::Compatible(b"apple,dcp"),
        Match::Compatible(b"apple,dcpext"),
    ],
    probe,
};

const DISPLAY_SUBSYSTEM: &[u8] = b"apple,display-subsystem";
const CPU_CONTROL: usize = 0x44;
const CPU_START: u32 = 0x10;
const COPROCESSOR_BYTES: u64 = 0x1000;
const MAILBOX_BYTES: u64 = 0x4000;
const DART_BYTES: u64 = 0x4000;
const BOOT_TIMEOUT_MS: u64 = 2_000;
const SWAP_TIMEOUT_MS: u64 = 100;
const SERVICE_TIMEOUT_MS: u64 = 500;
const PUMP_INTERVAL: core::time::Duration = core::time::Duration::from_millis(10);
const FIRST_SHARED_ADDRESS: u64 = 0x1_0000;
const BYTES_PER_PIXEL: u32 = 4;
const FIRMWARE_VERSION: &[u8] = b"asahi,os-fw-version";
const IOMMU_CELLS_DEFAULT: u32 = 1;
const MAX_PENDING: usize = 16;
const STRIDE_ALIGNMENT: u32 = 64;
const BUILT_IN_PANEL: &[u8] = b"apple,panel";
const NO_DCP: usize = usize::MAX;

struct KernelTables {
    regions: Vec<DmaRegion>,
}

// SAFETY: each new table is a fresh, zeroed `DmaRegion` of `PAGE_BYTES` (a power-of-two block
// of frames, aligned to its size), kept in `regions` for as long as the DART lives and given
// to nothing else; `table_at` reaches a firmware table through the direct map, which covers
// all RAM, and the DART driver is its only user once the kernel took the DART.
unsafe impl DartMemory for KernelTables {
    fn new_table(&mut self) -> Option<(usize, u64)> {
        let region = DmaRegion::allocate(PAGE_BYTES as usize).ok()?;
        let table = (region.as_mut_ptr() as usize, region.physical());
        self.regions.push(region);
        Some(table)
    }

    fn table_at(&mut self, physical: u64) -> Option<usize> {
        let offset = crate::memory::FRAMES
            .lock()
            .as_ref()?
            .physical_memory_offset();
        Some((physical as usize).wrapping_add(offset))
    }
}

struct DcpMemory {
    dart: Dart<Mmio, KernelTables>,
    regions: Vec<DmaRegion>,
}

impl DcpMemory {
    fn share(&mut self, bytes: u64, wanted: u64) -> Option<SharedBuffer> {
        let bytes = bytes.max(1).next_multiple_of(PAGE_BYTES);
        let region = DmaRegion::allocate(bytes as usize).ok()?;
        let address = match wanted {
            0 => self.dart.find_free(FIRST_SHARED_ADDRESS, bytes)?,
            given => given,
        };
        self.dart.map(address, region.physical(), bytes).ok()?;
        let buffer = SharedBuffer {
            base: region.as_mut_ptr() as usize,
            bytes: bytes as usize,
            device_address: address,
        };
        self.regions.push(region);
        Some(buffer)
    }
}

impl SharedMemory for DcpMemory {
    fn shared_memory(&mut self, _endpoint: u8, bytes: u64, address: u64) -> Option<u64> {
        self.share(bytes, address)
            .map(|buffer| buffer.device_address)
    }
}

struct DcpLink<'a> {
    rtkit: &'a mut Rtkit<Mmio>,
    memory: &'a mut DcpMemory,
    waiting: &'a mut VecDeque<(u8, u64)>,
    deadline: super::Deadline,
}

impl DcpLink<'_> {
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
            if !self.deadline.keep_waiting() {
                return Err(RtkitError::NoSuchEndpoint);
            }
            self.pump()?;
        }
        Ok(())
    }
}

// SAFETY: every buffer comes from `DcpMemory::share`: a fresh `DmaRegion` (direct-mapped,
// coherent, owned by `memory` for as long as the DCP runs) mapped at its device address in the
// DCP's DART, used only by the DCP and this driver.
unsafe impl Link for DcpLink<'_> {
    fn send(&mut self, endpoint: u8, payload: u64) -> Result<(), RtkitError> {
        self.rtkit.send(endpoint, payload)
    }

    fn next(&mut self, endpoint: u8) -> Result<Option<u64>, RtkitError> {
        loop {
            if let Some(index) = self.waiting.iter().position(|&(from, _)| from == endpoint) {
                return Ok(self.waiting.remove(index).map(|(_, payload)| payload));
            }
            if !self.deadline.keep_waiting() {
                return Ok(None);
            }
            self.pump()?;
        }
    }

    fn allocate(&mut self, bytes: usize) -> Option<SharedBuffer> {
        self.memory.share(bytes as u64, 0)
    }
}

/// A framebuffer: blocks of DMA memory mapped one after another at `address` in the DCP's DART
/// and the display pipe's, so a screen of any size fits however memory is broken up.
struct Framebuffer {
    blocks: Vec<DmaRegion>,
    address: u64,
    bytes: u64,
}

impl Framebuffer {
    fn write(&self, mut offset: usize, mut data: &[u8]) {
        for block in &self.blocks {
            if data.is_empty() {
                return;
            }
            let length = DmaMemory::len(block);
            if offset >= length {
                offset -= length;
                continue;
            }
            let taken = data.len().min(length - offset);
            // SAFETY: `offset + taken` stays inside this framebuffer's own direct-mapped block.
            unsafe {
                let at = block.as_mut_ptr().add(offset);
                core::ptr::copy_nonoverlapping(data.as_ptr(), at, taken);
                eggos_hal::cache::write_back_for_device(at, taken);
            }
            data = &data[taken..];
            offset = 0;
        }
    }
}

/// One DCP and its screen: the coprocessor's link, the display service, the modes its screen
/// takes and the one it shows (none while nothing is plugged in), and the two framebuffers of
/// the picture's size, the one shown and what the hidden one misses.
struct Dcp {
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

/// Every DCP driven, in the order they were found.
static DCPS: SpinLock<Vec<Dcp>> = SpinLock::new(Vec::new());

/// Which of [`DCPS`] the first screen is on.
static FIRST: AtomicUsize = AtomicUsize::new(NO_DCP);
static EXTERNAL_SCREENS: AtomicUsize = AtomicUsize::new(0);

fn with_service<T>(
    dcp: &mut Dcp,
    deadline: super::Deadline,
    call: impl FnOnce(&mut DisplayService, &mut DcpLink<'_>) -> Result<T, EpicError>,
) -> Result<T, EpicError> {
    let Dcp {
        rtkit,
        memory,
        waiting,
        service,
        ..
    } = dcp;
    let mut link = DcpLink {
        rtkit,
        memory,
        waiting,
        deadline,
    };
    call(service, &mut link)
}

impl Dcp {
    fn allocate(&mut self, width: u32, height: u32) -> Result<Framebuffer, &'static str> {
        let stride = u64::from(width * BYTES_PER_PIXEL);
        let bytes = (stride * u64::from(height)).next_multiple_of(PAGE_BYTES);
        let largest = (eggos_hal::memory::FRAME_SIZE << crate::memory::MAX_ORDER).max(PAGE_BYTES);
        let address = self
            .memory
            .dart
            .find_free(FIRST_SHARED_ADDRESS, bytes)
            .ok_or("no room in the DCP's DART")?;
        let mut blocks = Vec::new();
        let mut covered = 0;
        while covered < bytes {
            let length = (bytes - covered).min(largest);
            let block = DmaRegion::allocate(length as usize)
                .map_err(|_| "no memory for the framebuffer")?;
            let at = address + covered;
            let mapped = self.memory.dart.map(at, block.physical(), length).is_ok()
                && self.display_dart.map(at, block.physical(), length).is_ok();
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
            // SAFETY: the DARTs no longer map the block and the DCP shows another framebuffer.
            unsafe { block.free() };
        }
    }

    fn take_picture_size(
        &mut self,
        picture: (u32, u32),
        deadline: super::Deadline,
    ) -> Result<(), &'static str> {
        let fresh = [
            self.allocate(picture.0, picture.1)?,
            self.allocate(picture.0, picture.1)?,
        ];
        let old = core::mem::replace(&mut self.buffers, fresh.into());
        self.picture = picture;
        let whole = Rect::new(0, 0, picture.0, picture.1);
        self.missing = [vec![whole], vec![whole]];
        self.front = None;
        self.show(0, deadline)?;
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

    fn show(&mut self, index: usize, deadline: super::Deadline) -> Result<(), &'static str> {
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
        with_service(self, deadline, |service, link| {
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
            let offset = (y as usize * stride + rect.x as usize) * BYTES_PER_PIXEL as usize;
            self.buffers[buffer].write(offset, &row);
        }
    }

    fn post(&mut self, frame: &[u32], rects: &[Rect], deadline: super::Deadline) {
        let hidden = self.front.map_or(0, |front| 1 - front);
        let missing = core::mem::take(&mut self.missing[hidden]);
        for rect in missing.iter().chain(rects) {
            self.copy(hidden, frame, *rect);
        }
        remember(&mut self.missing[1 - hidden], rects);
        if self.show(hidden, deadline).is_err() {
            remember(&mut self.missing[hidden], rects);
        }
    }

    fn pump(&mut self, is_first: bool, deadline: super::Deadline) {
        if self.crashed {
            return;
        }
        let mut link = DcpLink {
            rtkit: &mut self.rtkit,
            memory: &mut self.memory,
            waiting: &mut self.waiting,
            deadline: deadline_again(&deadline),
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
            let said = with_service(self, deadline_again(&deadline), |service, link| {
                service.take_unasked(link, payload)
            });
            replug |= said.unwrap_or(false);
        }
        if replug {
            self.check_screen(deadline_again(&deadline));
            if is_first {
                self.follow_first_screen(deadline_again(&deadline));
            }
        }
    }

    fn check_screen(&mut self, deadline: super::Deadline) {
        let plugged = with_service(self, deadline_again(&deadline), |service, link| {
            service.hot_plug(link)
        });
        if let Ok(plugged) = plugged {
            self.attached = plugged.is_some();
            self.left |= !self.attached;
        }
    }

    fn follow_first_screen(&mut self, deadline: super::Deadline) {
        match (self.attached, self.timing) {
            (true, None) => {
                if self.light(deadline_again(&deadline)).is_ok() {
                    let whole = Rect::new(0, 0, self.picture.0, self.picture.1);
                    self.missing = [vec![whole], vec![whole]];
                }
            }
            (false, Some(_)) => self.timing = None,
            _ => {}
        }
    }

    fn read_modes(&mut self, deadline: super::Deadline) -> Result<TimingMode, EpicError> {
        let (modes, colors) = with_service(self, deadline, |service, link| {
            service.set_power(link, true)?;
            Ok((service.timing_modes(link)?, service.color_modes(link)?))
        })?;
        let timing = dcp::choose_timing(&modes).ok_or(EpicError::Malformed)?;
        self.color = Some(dcp::choose_color(&colors).ok_or(EpicError::Malformed)?);
        self.modes = modes;
        Ok(timing)
    }

    fn set_timing(
        &mut self,
        timing: TimingMode,
        deadline: super::Deadline,
    ) -> Result<(), EpicError> {
        let color = self.color.ok_or(EpicError::Malformed)?;
        with_service(self, deadline, |service, link| {
            service.set_mode(link, timing, color)
        })?;
        self.timing = Some(timing);
        Ok(())
    }

    fn light(&mut self, deadline: super::Deadline) -> Result<TimingMode, EpicError> {
        let timing = self.read_modes(deadline_again(&deadline))?;
        self.set_timing(timing, deadline)?;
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

    fn show_frame(&mut self, physical: u64, deadline: super::Deadline) -> Result<(), &'static str> {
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
        with_service(self, deadline, |service, link| service.swap(link, &surface))
            .map_err(|_| "the DCP did not take the swap")
    }

    fn light_beside(
        &mut self,
        (physical, stride): (u64, u32),
        (width, height): (u32, u32),
        deadline: super::Deadline,
    ) -> Result<(), &'static str> {
        let timing = dcp::mode_of_size(&self.modes, width, height)
            .ok_or("the screen does not take that size")?;
        self.set_timing(timing, deadline_again(&deadline))
            .map_err(|_| "the DCP did not take the mode")?;
        self.frame = Some(LateFrame {
            stride,
            width,
            height,
        });
        self.show_frame(physical, deadline)
    }

    fn darken(&mut self, deadline: super::Deadline) {
        self.frame = None;
        self.timing = None;
        if !self.crashed {
            let _ = with_service(self, deadline, |service, link| {
                service.set_power(link, false)
            });
        }
        for frame in core::mem::take(&mut self.mapped) {
            let _ = self.memory.dart.unmap(frame.address, frame.bytes);
            let _ = self.display_dart.unmap(frame.address, frame.bytes);
        }
    }
}

fn deadline_again(deadline: &super::Deadline) -> super::Deadline {
    deadline.again_after(SERVICE_TIMEOUT_MS)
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
    template: super::Deadline,
}

/// The two frames a lit one swaps between.
struct DcpFrames {
    index: usize,
    template: super::Deadline,
}

impl LateEngine for DcpFrames {
    fn flip(&mut self, address: u64) {
        let _ = with_dcp(self.index, |dcp| {
            dcp.show_frame(address, self.template.again_after(SWAP_TIMEOUT_MS))
        });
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
        let mode = with_dcp(self.index, |dcp| {
            dcp.read_modes(self.template.again_after(SERVICE_TIMEOUT_MS))
        })?
        .ok()?;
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
            dcp.light_beside(
                frame,
                (timing.width, timing.height),
                self.template.again_after(SERVICE_TIMEOUT_MS),
            )
        })
        .ok_or("no such DCP")?;
        if let Err(reason) = lit {
            self.darken(pause);
            return Err(reason);
        }
        Ok(Box::new(DcpFrames {
            index: self.index,
            template: self.template,
        }))
    }

    fn darken(&mut self, _pause: &mut dyn FnMut(u32)) {
        let _ = with_dcp(self.index, |dcp| {
            dcp.darken(self.template.again_after(SERVICE_TIMEOUT_MS))
        });
    }

    fn below_4_gib(&self) -> bool {
        false
    }

    fn stride_alignment(&self) -> u32 {
        STRIDE_ALIGNMENT
    }
}

/// The display the first screen's DCP drives: the picture the kernel draws, copied into its
/// hidden framebuffer and swapped in at every flush.
struct AppleScanout {
    frame: Vec<u32>,
    mode: Mode,
}

impl Scanout for AppleScanout {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn pixels(&mut self) -> &mut [u32] {
        &mut self.frame
    }

    fn flush(
        &mut self,
        rects: &[Rect],
        deadline: &mut super::Deadline,
    ) -> Result<usize, &'static str> {
        let mut dcps = DCPS.lock();
        let first = dcps
            .get_mut(FIRST.load(Ordering::Acquire))
            .ok_or("no DCP drives the display")?;
        first.post(&self.frame, rects, deadline.again_after(SWAP_TIMEOUT_MS));
        Ok(rects.len())
    }

    fn can_change_mode(&self) -> bool {
        true
    }

    fn preferred_mode(&mut self, _deadline: &mut super::Deadline) -> Option<Mode> {
        let dcps = DCPS.lock();
        let timing = dcp::choose_timing(&dcps.get(FIRST.load(Ordering::Acquire))?.modes)?;
        Some(Mode::new(timing.width, timing.height))
    }

    fn change_mode(
        &mut self,
        mode: Mode,
        deadline: &mut super::Deadline,
    ) -> Result<(), &'static str> {
        let mut dcps = DCPS.lock();
        let first = dcps
            .get_mut(FIRST.load(Ordering::Acquire))
            .ok_or("no DCP drives the display")?;
        let timing = dcp::mode_of_size(&first.modes, mode.width, mode.height)
            .ok_or("the screen does not take that size")?;
        first
            .set_timing(timing, deadline.again_after(SERVICE_TIMEOUT_MS))
            .map_err(|_| "the DCP did not take the mode")?;
        let swap_deadline = deadline.again_after(SWAP_TIMEOUT_MS);
        first.take_picture_size((mode.width, mode.height), swap_deadline)?;
        self.frame = vec![0; mode.width as usize * mode.height as usize];
        self.mode = mode;
        Ok(())
    }
}

/// Starts the thread that keeps every DCP's RTKit answered once the kernel runs and notices
/// screens plugged in or out; whether there is a DCP to keep.
pub fn start<P: Platform>() -> bool {
    if DCPS.lock().is_empty() {
        return false;
    }
    crate::thread::spawn::<P, _>(|| {
        loop {
            crate::thread::sleep::<P>(PUMP_INTERVAL);
            let mut dcps = DCPS.lock();
            let first = FIRST.load(Ordering::Acquire);
            for (index, dcp) in dcps.iter_mut().enumerate() {
                dcp.pump(
                    index == first,
                    super::Deadline::after::<P>(SERVICE_TIMEOUT_MS),
                );
            }
        }
    })
    .is_ok()
}

fn reference(cells: &[u8]) -> Option<(u32, Option<u32>)> {
    let word = |at: usize| Some(u32::from_be_bytes(cells.get(at..at + 4)?.try_into().ok()?));
    Some((word(0)?, word(4)))
}

fn map_registers(probe: &mut dyn Probe, node: &Node<'_>, bytes: u64) -> Result<Mmio, ProbeError> {
    let (start, length) = node
        .reg_entries()
        .next()
        .ok_or(ProbeError::Refused("a node has no registers"))?;
    let length = match length {
        0 => bytes,
        given => given,
    };
    let virt = probe.map_window(PhysicalRange::from_start_length(start, length))?;
    // SAFETY: `map_window` mapped the node's register block as device memory for good; only
    // this driver reaches it.
    Ok(unsafe { Mmio::new(virt, length as usize) })
}

/// The DART that `iommus` entry `index` names (each entry a phandle and its DART's
/// `#iommu-cells`), taken over for this driver.
fn dart_at(
    probe: &mut dyn Probe,
    tree: &'static [u8],
    iommus: &[u8],
    index: usize,
) -> Result<Dart<Mmio, KernelTables>, ProbeError> {
    let mut at = 0;
    let mut left = index;
    let (iommu, stream) = loop {
        let entry = iommus.get(at..).unwrap_or(&[]);
        let (phandle, stream) = reference(entry).ok_or(ProbeError::Refused("no such DART"))?;
        let iommu = fdt::node_with_phandle(tree, phandle)
            .ok_or(ProbeError::Refused("the DART is not in the device tree"))?;
        if left == 0 {
            break (iommu, stream);
        }
        left -= 1;
        at += 4 * (1 + iommu.iommu_cells.unwrap_or(IOMMU_CELLS_DEFAULT) as usize);
    };
    let kind = dart::Kind::of_compatible(iommu.compatible_strings())
        .ok_or(ProbeError::Refused("a DART of a kind EggOS does not know"))?;
    let registers = map_registers(probe, &iommu, DART_BYTES)?;
    let tables = KernelTables {
        regions: Vec::new(),
    };
    let stream = stream.unwrap_or(0) as u8;
    Dart::new(registers, kind, stream, tables, true)
        .map_err(|_| ProbeError::Refused("the DART could not be taken"))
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

/// The device-tree node the probed device is: the enabled DCP of its name.
fn node_of(probe: &mut dyn Probe, tree: &'static [u8], id: DeviceId) -> Option<Node<'static>> {
    let Identity::DeviceTree { name, .. } = probe.table().get(id)?.identity else {
        return None;
    };
    fdt::Fdt::new(tree)
        .ok()?
        .nodes()
        .map_while(Result::ok)
        .find(|node| node.enabled && node.name == name)
}

fn probe(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let tree = probe
        .device_tree()
        .ok_or(ProbeError::Refused("no device tree"))?;
    let node = node_of(probe, tree, id).ok_or(ProbeError::Refused("no DCP in the device tree"))?;
    let subsystem = fdt::enabled_compatible(tree, DISPLAY_SUBSYSTEM)
        .ok_or(ProbeError::Refused("no display pipe in the device tree"))?;
    let coprocessor = map_registers(probe, &node, COPROCESSOR_BYTES)?;
    let (mailbox_phandle, _) =
        reference(node.mboxes).ok_or(ProbeError::Refused("the DCP names no mailbox"))?;
    let mailbox_node = fdt::node_with_phandle(tree, mailbox_phandle).ok_or(ProbeError::Refused(
        "the DCP's mailbox is not in the device tree",
    ))?;
    let layout = mailbox::Layout::of_compatible(mailbox_node.compatible_strings()).ok_or(
        ProbeError::Refused("a mailbox of a kind EggOS does not know"),
    )?;
    let mailbox = Mailbox::new(map_registers(probe, &mailbox_node, MAILBOX_BYTES)?, layout);
    let dcp_dart = dart_at(probe, tree, node.iommus, 0)?;
    let pipe = node.dcp_index.unwrap_or(0) as usize;
    let display_dart = dart_at(probe, tree, subsystem.iommus, pipe)?;
    let firmware = firmware_of(tree);
    let control = coprocessor.read32(CPU_CONTROL);
    coprocessor.write32(CPU_CONTROL, control | CPU_START);
    let mut rtkit = Rtkit::new(mailbox);
    let mut memory = DcpMemory {
        dart: dcp_dart,
        regions: Vec::new(),
    };
    let mut waiting = VecDeque::new();
    let refused = |_: EpicError| ProbeError::Refused("the DCP did not answer as expected");
    let rtkit_refused = |_: RtkitError| ProbeError::Refused("the DCP's RTKit did not start");
    rtkit.wake().map_err(rtkit_refused)?;
    let service = {
        let mut link = DcpLink {
            rtkit: &mut rtkit,
            memory: &mut memory,
            waiting: &mut waiting,
            deadline: probe.deadline(BOOT_TIMEOUT_MS),
        };
        link.until_running().map_err(rtkit_refused)?;
        link.rtkit
            .start_endpoint(dcp::ENDPOINT)
            .map_err(rtkit_refused)?;
        DisplayService::start(&mut link, firmware).map_err(refused)?
    };
    let mut dcp = Dcp {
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
    let plugged = with_service(
        &mut dcp,
        probe.deadline(BOOT_TIMEOUT_MS),
        |service, link| {
            service.set_power(link, true)?;
            service.hot_plug(link)
        },
    )
    .map_err(refused)?;
    dcp.attached = plugged.is_some();
    let built_in =
        node.is_compatible(b"apple,dcp") && fdt::enabled_compatible(tree, BUILT_IN_PANEL).is_some();
    let index = DCPS.lock().len();
    let takes_display =
        dcp.attached && FIRST.load(Ordering::Acquire) == NO_DCP && crate::display::mode().is_none();
    let (name, kind) = match built_in {
        true => (alloc::string::String::from("Built-in"), ScreenKind::BuiltIn),
        false => (
            alloc::format!(
                "External {}",
                EXTERNAL_SCREENS.fetch_add(1, Ordering::AcqRel) + 1
            ),
            ScreenKind::External,
        ),
    };
    if takes_display {
        let timing = dcp
            .light(probe.deadline(BOOT_TIMEOUT_MS))
            .map_err(refused)?;
        let picture = (timing.width, timing.height);
        dcp.take_picture_size(picture, probe.deadline(BOOT_TIMEOUT_MS))
            .map_err(ProbeError::Refused)?;
        DCPS.lock().push(dcp);
        FIRST.store(index, Ordering::Release);
        let scanout = AppleScanout {
            frame: vec![0; picture.0 as usize * picture.1 as usize],
            mode: Mode::new(picture.0, picture.1),
        };
        if crate::display::install(scanout).is_err() {
            FIRST.store(NO_DCP, Ordering::Release);
            DCPS.lock().pop();
            return Err(ProbeError::Refused("a display is already in use"));
        }
        crate::display::name_main_screen(&name, kind);
    } else {
        DCPS.lock().push(dcp);
        let output = DcpOutput {
            index,
            template: probe.deadline(0),
        };
        let connector = crate::display::late::LateConnector::new(
            &name,
            kind,
            Box::new(output),
            probe.deadline(0),
        );
        crate::display::hot_plug::register(Box::new(connector), None);
    }
    if let Some(node) = probe.table().get_mut(id) {
        node.delivery = super::Delivery::Polled;
    }
    Ok(())
}
