//! The `ethernet` driver module (#192): Intel's e1000, e1000e, igb, igc and ixgbe and Realtek's
//! RTL8111/8168, RTL8125 and RTL8139, built as a relocatable object the kernel loads when it
//! finds an Ethernet controller ([`eggos_drivers::ethernet::adapter`]). It reaches the kernel
//! only through the module interface ([`eggos_drivers::module::abi`]): its heap and DMA
//! memory come from the host, its registers come mapped, and the adapter it starts becomes the
//! network stack's through a network port.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};
use eggos_drivers::dma::{DmaAddr, DmaMemory};
use eggos_drivers::ethernet::adapter::{Adapter, kind_of};
use eggos_drivers::ethernet::{
    MAX_JUMBO_MTU, MEMORY_BYTES, STANDARD_MTU, WakeOnLan, frame_bytes_for,
};
use eggos_drivers::io::Mmio;
use eggos_drivers::module::abi::{
    self, Device, DeviceKind, Driver, Host, Module, NetworkPort, Outcome, ProbeCalls,
};

const START_TIMEOUT_MS: u64 = 1_000;
const PCI_COMMAND: u16 = 0x04;
const MEMORY_AND_BUS_MASTER: u32 = 1 << 1 | 1 << 2;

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
        let text = "the ethernet module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

struct Block(abi::DmaBlock);

// SAFETY: the host's block is coherent DMA memory, kept for good and this adapter's alone.
unsafe impl DmaMemory for Block {
    fn as_mut_ptr(&self) -> *mut u8 {
        self.0.cpu
    }

    fn dma_addr(&self) -> DmaAddr {
        DmaAddr::new(self.0.device)
    }

    fn len(&self) -> usize {
        self.0.bytes
    }
}

type Wired = Adapter<Mmio, Block>;

fn adapter(context: usize) -> &'static mut Wired {
    // SAFETY: `context` is this module's leaked adapter; the network stack's lock serializes calls.
    unsafe { &mut *(context as *mut Wired) }
}

extern "C" fn link_up(context: usize) -> bool {
    adapter(context).is_link_up()
}

extern "C" fn receive(context: usize, buffer: *mut u8, capacity: usize) -> usize {
    // SAFETY: the kernel passes `capacity` writable bytes at `buffer` for the call.
    let frame = unsafe { core::slice::from_raw_parts_mut(buffer, capacity) };
    adapter(context).receive(frame).unwrap_or(0)
}

extern "C" fn transmit(context: usize, frame: *const u8, bytes: usize) -> bool {
    // SAFETY: the kernel passes `bytes` readable bytes at `frame` for the call.
    let frame = unsafe { core::slice::from_raw_parts(frame, bytes) };
    adapter(context).transmit(frame).is_ok()
}

extern "C" fn set_mtu(context: usize, mtu: u32) -> bool {
    let frame = frame_bytes_for((mtu as usize).max(STANDARD_MTU));
    adapter(context).set_max_frame(frame).is_ok()
}

extern "C" fn set_wake(context: usize, on: bool) -> bool {
    let wake = match on {
        true => WakeOnLan::MagicPacket,
        false => WakeOnLan::Off,
    };
    adapter(context).set_wake_on_lan(wake);
    true
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    if device.kind != DeviceKind::Pci {
        return Outcome::refused("not a PCI function");
    }
    let Some(kind) = kind_of(device.vendor, device.device) else {
        return Outcome::refused("an Ethernet adapter no driver takes yet");
    };
    if !device.coherent {
        return Outcome::refused("the device's DMA is not coherent");
    }
    let region = device.regions[0];
    if device.region_count == 0 || region.mapped == 0 {
        return Outcome::refused("the adapter's registers are not mapped");
    }
    let command = (calls.config_read)(calls.context, PCI_COMMAND);
    (calls.config_write)(calls.context, PCI_COMMAND, command | MEMORY_AND_BUS_MASTER);
    // SAFETY: the kernel mapped the register BAR as device memory for good, for this driver alone.
    let regs = unsafe { Mmio::new(region.mapped, region.bytes as usize) };
    let mut block = abi::DmaBlock {
        cpu: core::ptr::null_mut(),
        device: 0,
        bytes: 0,
        physical: 0,
    };
    if !(host.dma_allocate)(MEMORY_BYTES, &mut block) {
        return Outcome::refused("no memory for the adapter's rings");
    }
    let mut keep_waiting = || (calls.within)(calls.context, START_TIMEOUT_MS);
    let started = match Adapter::start(kind, regs, Block(block), &mut keep_waiting) {
        Ok(started) => started,
        Err((error, _)) => return Outcome::refused(error.description()),
    };
    let mac = started.mac();
    let max_mtu = match started.takes_jumbo_frames() {
        true => MAX_JUMBO_MTU,
        false => STANDARD_MTU,
    };
    let leaked: &'static mut Wired = Box::leak(Box::new(started));
    let port = NetworkPort {
        context: leaked as *mut Wired as usize,
        mac,
        mtu: STANDARD_MTU as u32,
        link_up,
        receive,
        transmit,
        max_mtu: max_mtu as u32,
        set_mtu,
        set_wake,
    };
    match (host.install_network)(&port) {
        true => Outcome::bound(),
        false => Outcome::refused("a network adapter is already in use"),
    }
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("ethernet"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("ethernet"),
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
