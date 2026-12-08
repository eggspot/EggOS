//! The `hd-audio` driver module (#221): Intel High Definition Audio controllers, built as a
//! relocatable object the kernel loads when it finds an audio device on PCI
//! ([`eggos_drivers::sound::hda`]). It reaches the kernel only through the module interface:
//! its heap and DMA memory from the host, its registers mapped by the kernel, and the output it
//! sets up becomes the machine's sound output through a sound port.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};
use eggos_drivers::dma::{DmaAddr, DmaMemory};
use eggos_drivers::io::Mmio;
use eggos_drivers::module::abi::{
    self, Device, DeviceKind, Driver, Host, Module, Outcome, ProbeCalls, SoundPort,
};
use eggos_drivers::sound::hda::{self, HdAudio, Jack};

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
        let text = "the hd-audio module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

struct Block(abi::DmaBlock);

// SAFETY: the host's block is coherent DMA memory, kept for good and this controller's alone.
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

type Controller = HdAudio<Mmio, Block>;

extern "C" fn write(context: usize, samples: *const u8, bytes: usize) -> usize {
    // SAFETY: `context` is this module's leaked controller; the sound output's lock serializes it.
    let controller = unsafe { &mut *(context as *mut Controller) };
    // SAFETY: the kernel passes `bytes` readable bytes at `samples` for the call.
    let samples = unsafe { core::slice::from_raw_parts(samples, bytes) };
    controller.write(samples)
}

fn jack_of(jack: Jack) -> abi::Jack {
    match jack {
        Jack::LineOut => abi::Jack::LineOut,
        Jack::Speaker => abi::Jack::Speaker,
        Jack::Headphone => abi::Jack::Headphone,
    }
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    if device.kind != DeviceKind::Pci {
        return Outcome::refused("not a PCI function");
    }
    if !device.coherent {
        return Outcome::refused("the device's DMA is not coherent");
    }
    let region = device.regions[0];
    if device.region_count == 0 || region.mapped == 0 {
        return Outcome::refused("the controller's registers are not mapped");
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
    if !(host.dma_allocate)(hda::MEMORY_BYTES, &mut block) {
        return Outcome::refused("no memory for the controller's rings");
    }
    let mut keep_waiting = || (calls.within)(calls.context, START_TIMEOUT_MS);
    let controller = match HdAudio::new(regs, Block(block), &mut keep_waiting) {
        Ok(controller) => controller,
        Err((error, _)) => return Outcome::refused(error.description()),
    };
    let format = controller.format();
    let jack = jack_of(controller.jack());
    let leaked: &'static mut Controller = Box::leak(Box::new(controller));
    let port = SoundPort {
        context: leaked as *mut Controller as usize,
        id: abi::name("hda0-out"),
        jack,
        rate: format.rate,
        channels: format.channels,
        write,
    };
    match (host.install_sound)(&port) {
        true => Outcome::bound(),
        false => Outcome::refused("a sound output is already in use"),
    }
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("hd-audio"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("hd-audio"),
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
