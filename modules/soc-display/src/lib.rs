//! The `soc-display` driver module (#221): the display controllers beside Arm Mali and Adreno
//! GPUs, Rockchip's VOP on the RK3399, Allwinner's DE2 mixers on the H3, H5 and A64 and
//! Qualcomm's MDP5, built as a relocatable object the kernel loads while it boots when the
//! device tree names one. Each finds the plane the firmware lit and hands the kernel a flip
//! port: the kernel adds a second framebuffer and flips the plane between the two.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicPtr, Ordering};
use eggos_drivers::gpu::allwinner_de2::{self, Mixer};
use eggos_drivers::gpu::qualcomm_mdp5::{self, Mdp5, Pipe};
use eggos_drivers::gpu::rockchip_vop::{self, Vop};
use eggos_drivers::io::Mmio;
use eggos_drivers::module::abi::{
    self, Device, DeviceKind, Driver, FlipPort, Host, Module, Outcome, ProbeCalls,
};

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
        let text = "the soc-display module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

enum Engine {
    Vop(Vop<Mmio>),
    Mixer { mixer: Mixer<Mmio>, channel: usize },
    Mdp5 { mdp: Mdp5<Mmio>, pipe: Pipe },
}

fn engine(context: usize) -> &'static mut Engine {
    // SAFETY: `context` is this module's leaked engine; the display's lock serializes calls.
    unsafe { &mut *(context as *mut Engine) }
}

extern "C" fn flip(context: usize, address: u64) {
    match engine(context) {
        Engine::Vop(vop) => vop.flip(address),
        Engine::Mixer { mixer, channel } => mixer.flip(*channel, address),
        Engine::Mdp5 { mdp, pipe } => mdp.flip(*pipe, address),
    }
}

extern "C" fn flipped(context: usize) -> bool {
    match engine(context) {
        Engine::Vop(vop) => vop.flipped(),
        Engine::Mixer { mixer, .. } => mixer.flipped(),
        Engine::Mdp5 { mdp, pipe } => mdp.flipped(*pipe),
    }
}

fn registers(calls: &ProbeCalls, device: &Device) -> Option<Mmio> {
    let region = device.regions[0];
    if device.region_count == 0 || region.bytes == 0 {
        return None;
    }
    let mapped = match region.mapped {
        0 => (calls.map_window)(calls.context, region.physical, region.bytes),
        at => at,
    };
    // SAFETY: the kernel mapped the controller's register block as device memory for good.
    (mapped != 0).then(|| unsafe { Mmio::new(mapped, region.bytes as usize) })
}

type Plane = (u64, u32, u32, u32);

fn found(identifier: &[u8], regs: Mmio) -> Result<(Engine, Plane, bool), &'static str> {
    if rockchip_vop::COMPATIBLE.contains(&identifier) {
        let vop = Vop::new(regs);
        let lit = vop
            .lit_window()
            .ok_or("the firmware lit no 32-bit window")?;
        let plane = (lit.address, lit.width, lit.height, lit.stride);
        return Ok((Engine::Vop(vop), plane, true));
    }
    if allwinner_de2::COMPATIBLE.contains(&identifier) {
        let mixer = Mixer::new(regs);
        let lit = mixer.lit_layer().ok_or("the firmware lit no UI channel")?;
        let plane = (lit.address, lit.width, lit.height, lit.stride);
        let channel = lit.channel;
        return Ok((Engine::Mixer { mixer, channel }, plane, false));
    }
    if identifier == qualcomm_mdp5::COMPATIBLE {
        let mdp = Mdp5::new(regs).ok_or("the display processor is not an MDP5")?;
        let lit = mdp.lit_pipe().ok_or("the bootloader lit no 32-bit pipe")?;
        let plane = (lit.address, lit.width, lit.height, lit.stride);
        let pipe = lit.pipe;
        return Ok((Engine::Mdp5 { mdp, pipe }, plane, true));
    }
    Err("not a display controller this module drives")
}

extern "C" fn probe(_host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    if device.kind != DeviceKind::DeviceTree {
        return Outcome::refused("not a device-tree device");
    }
    let Some(regs) = registers(calls, device) else {
        return Outcome::refused("the display controller's registers are not mapped");
    };
    let (engine, (address, width, height, stride), below_4_gib) =
        match found(device.identifier(), regs) {
            Ok(found) => found,
            Err(reason) => return Outcome::refused(reason),
        };
    let leaked: &'static mut Engine = Box::leak(Box::new(engine));
    let port = FlipPort {
        context: leaked as *mut Engine as usize,
        flip,
        flipped,
        address,
        width,
        height,
        stride,
        below_4_gib,
    };
    (calls.install_flipping_display)(calls.context, &port)
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("soc-display"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("soc-display"),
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
