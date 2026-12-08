//! The `apple-display` driver module (#221): Apple silicon's display through its DCP, built as a
//! relocatable object the kernel loads while it boots when the device tree names an
//! `apple,dcp`. It starts and wakes the coprocessor, answers RTKit's handshake with shared
//! memory its DART maps, finds the iBoot display service on EPIC, powers the screen at the mode
//! iBoot would choose and shows a framebuffer of its own, mapped at one address in the DCP's
//! DART and the display pipe's, which the kernel installs as its display (D547).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::collections::VecDeque;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};
use eggos_drivers::apple::dart::{self, Dart, DartMemory, PAGE_BYTES};
use eggos_drivers::apple::dcp::{self, DisplayService, Firmware, Surface, surface_format};
use eggos_drivers::apple::epic::{EpicError, Link, SharedBuffer};
use eggos_drivers::apple::mailbox::{self, Mailbox};
use eggos_drivers::apple::rtkit::{Rtkit, RtkitError, SharedMemory};
use eggos_drivers::io::{Mmio, RegisterIo};
use eggos_drivers::module::abi::{self, Device, Driver, Host, Module, Outcome, ProbeCalls};
use eggos_hal::fdt::{self, Node};

const DISPLAY_SUBSYSTEM: &[u8] = b"apple,display-subsystem";
const CPU_CONTROL: usize = 0x44;
const CPU_START: u32 = 0x10;
const COPROCESSOR_BYTES: u64 = 0x1000;
const MAILBOX_BYTES: u64 = 0x4000;
const DART_BYTES: u64 = 0x4000;
const BOOT_TIMEOUT_MS: u64 = 2_000;
const FIRST_SHARED_ADDRESS: u64 = 0x1_0000;
const BYTES_PER_PIXEL: u32 = 4;
const FIRMWARE_VERSION: &[u8] = b"asahi,os-fw-version";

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

fn dma(host: &Host, bytes: usize) -> Option<abi::DmaBlock> {
    let mut block = abi::DmaBlock {
        cpu: core::ptr::null_mut(),
        device: 0,
        bytes: 0,
        physical: 0,
    };
    (host.dma_allocate)(bytes, &mut block).then_some(block)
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
    rtkit: &'a mut Rtkit<Mmio>,
    memory: &'a mut DcpMemory,
    waiting: VecDeque<(u8, u64)>,
    calls: &'a ProbeCalls,
}

impl DcpLink<'_> {
    fn keep_waiting(&self) -> bool {
        (self.calls.within)(self.calls.context, BOOT_TIMEOUT_MS)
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

fn dart_of(
    host: &'static Host,
    calls: &ProbeCalls,
    tree: &'static [u8],
    node: &Node<'_>,
) -> Result<Dart<Mmio, KernelTables>, &'static str> {
    let (phandle, stream) = reference(node.iommus).ok_or("the node names no DART")?;
    let iommu = fdt::node_with_phandle(tree, phandle).ok_or("the DART is not in the device tree")?;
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

fn light(host: &'static Host, calls: &ProbeCalls) -> Result<Outcome, &'static str> {
    let tree = device_tree(calls).ok_or("no device tree")?;
    let node = fdt::enabled_compatible(tree, b"apple,dcp").ok_or("no DCP in the device tree")?;
    let subsystem = fdt::enabled_compatible(tree, DISPLAY_SUBSYSTEM)
        .ok_or("no display pipe in the device tree")?;
    let coprocessor = map_registers(calls, &node, COPROCESSOR_BYTES)?;
    let (mailbox_phandle, _) = reference(node.mboxes).ok_or("the DCP names no mailbox")?;
    let mailbox_node = fdt::node_with_phandle(tree, mailbox_phandle)
        .ok_or("the DCP's mailbox is not in the device tree")?;
    let layout = mailbox::Layout::of_compatible(mailbox_node.compatible_strings())
        .ok_or("a mailbox of a kind EggOS does not know")?;
    let mailbox = Mailbox::new(map_registers(calls, &mailbox_node, MAILBOX_BYTES)?, layout);
    let dcp_dart = dart_of(host, calls, tree, &node)?;
    let mut display_dart = dart_of(host, calls, tree, &subsystem)?;
    let firmware = firmware_of(tree);
    let control = coprocessor.read32(CPU_CONTROL);
    coprocessor.write32(CPU_CONTROL, control | CPU_START);
    let mut rtkit = Rtkit::new(mailbox);
    let mut memory = DcpMemory {
        host,
        dart: dcp_dart,
    };
    let refused = |_: EpicError| "the DCP did not answer as expected";
    let rtkit_refused = |_: RtkitError| "the DCP's RTKit did not start";
    rtkit.wake().map_err(rtkit_refused)?;
    let mut link = DcpLink {
        rtkit: &mut rtkit,
        memory: &mut memory,
        waiting: VecDeque::new(),
        calls,
    };
    link.until_running().map_err(rtkit_refused)?;
    link.rtkit
        .start_endpoint(dcp::ENDPOINT)
        .map_err(rtkit_refused)?;
    let mut service = DisplayService::start(&mut link, firmware).map_err(refused)?;
    service.set_power(&mut link, true).map_err(refused)?;
    if service.hot_plug(&mut link).map_err(refused)?.is_none() {
        return Err("no screen is attached");
    }
    let timing = dcp::choose_timing(&service.timing_modes(&mut link).map_err(refused)?)
        .ok_or("the screen reports no timing mode")?;
    let color = dcp::choose_color(&service.color_modes(&mut link).map_err(refused)?)
        .ok_or("the screen reports no color mode")?;
    service
        .set_mode(&mut link, timing, color)
        .map_err(refused)?;
    let stride = timing.width * BYTES_PER_PIXEL;
    let bytes = (u64::from(stride) * u64::from(timing.height)).next_multiple_of(PAGE_BYTES);
    let framebuffer = dma(host, bytes as usize).ok_or("no memory for the framebuffer")?;
    let address = link
        .memory
        .dart
        .find_free(FIRST_SHARED_ADDRESS, bytes)
        .ok_or("no room in the DCP's DART")?;
    let shared_refused = |_| "the framebuffer could not be mapped";
    link.memory
        .dart
        .map(address, framebuffer.physical, bytes)
        .map_err(shared_refused)?;
    display_dart
        .map(address, framebuffer.physical, bytes)
        .map_err(shared_refused)?;
    let surface = Surface {
        address,
        stride,
        width: timing.width,
        height: timing.height,
        format: surface_format::BGRA,
    };
    service.set_surface(&mut link, &surface).map_err(refused)?;
    let pixels = (calls.map_write_combining)(calls.context, framebuffer.physical, bytes);
    if pixels == 0 {
        return Err("the framebuffer could not be mapped for the CPU");
    }
    core::mem::forget(memory);
    core::mem::forget(display_dart);
    Ok((calls.install_framebuffer_display)(
        calls.context,
        pixels,
        timing.width,
        timing.height,
        stride,
    ))
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, _device: &Device) -> Outcome {
    light(host, calls).unwrap_or_else(Outcome::refused)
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
