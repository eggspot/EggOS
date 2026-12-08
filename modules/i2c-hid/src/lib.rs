//! The `i2c-hid` driver module (#221): HID over I2C devices (D462), built as a relocatable object
//! the kernel loads while it boots when the ACPI namespace declares one (`PNP0C50`). The probe
//! brings up the DesignWare controller the device's connection names, shared by every device on
//! the same bus, and starts the device; it is then one of the kernel's input devices: polled
//! every [`POLL_INTERVAL_MS`] when it has sensor reports, read when its GPIO pin interrupts
//! otherwise (D789).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use eggos_drivers::i2c::{DesignWare, Speed, designware};
use eggos_drivers::input::RawEvent;
use eggos_drivers::input::i2c_hid::I2cHid;
use eggos_drivers::io::Mmio;
use eggos_drivers::module::abi::{
    self, Device, DeviceKind, Driver, Host, Module, Outcome, ProbeCalls,
};

/// How often a sensor is asked for its readings.
pub const POLL_INTERVAL_MS: u64 = 100;
const SETUP_TIMEOUT_MS: u64 = 200;
const TRANSFER_TIMEOUT_MS: u64 = 20;
const INTEL_LPSS_CLOCK_HZ: u32 = 120_000_000;
const OTHER_CLOCK_HZ: u32 = 100_000_000;
const INTEL_LPSS_BLOCK_BYTES: u64 = 0x1000;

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
        let text = "the i2c-hid module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

/// A lock spinning until it is free, or tried once.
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

    fn try_lock(&self) -> Option<Guard<'_, T>> {
        self.taken
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Guard { lock: self })
    }

    fn lock(&self) -> Guard<'_, T> {
        loop {
            if let Some(guard) = self.try_lock() {
                return guard;
            }
            core::hint::spin_loop();
        }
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

fn ticks() -> u64 {
    host().map_or(0, |host| (host.ticks)())
}

fn ticks_after(milliseconds: u64) -> u64 {
    host().map_or(0, |host| {
        let ticks = (u128::from(milliseconds) * u128::from(host.ticks_per_second)).div_ceil(1000);
        (host.ticks)().saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX))
    })
}

fn waiting_until(end: u64) -> impl FnMut() -> bool {
    move || ticks() < end
}

type Controller = Arc<SpinLock<DesignWare<Mmio>>>;

static CONTROLLERS: SpinLock<Vec<(u64, Controller)>> = SpinLock::new(Vec::new());

/// A device's GPIO interrupt: the host event its pin raises and the count last read.
struct PinInterrupt {
    event: usize,
    seen: u64,
}

struct Sensor {
    controller: Controller,
    device: I2cHid,
    next_poll: u64,
    interrupt: Option<PinInterrupt>,
}

impl Sensor {
    fn poll(&mut self, event: &mut dyn FnMut(RawEvent)) -> usize {
        if let Some(interrupt) = self.interrupt.as_mut() {
            let raised = host().map_or(0, |host| (host.event_raised)(interrupt.event));
            if raised == interrupt.seen {
                return 0;
            }
            let Some(mut bus) = self.controller.try_lock() else {
                return 0;
            };
            interrupt.seen = raised;
            let mut keep_waiting = waiting_until(ticks_after(TRANSFER_TIMEOUT_MS));
            return self
                .device
                .read_input(&mut *bus, &mut keep_waiting, event)
                .unwrap_or(0);
        }
        if ticks() < self.next_poll {
            return 0;
        }
        self.next_poll = ticks_after(POLL_INTERVAL_MS);
        let Some(mut bus) = self.controller.try_lock() else {
            return 0;
        };
        let mut keep_waiting = waiting_until(ticks_after(TRANSFER_TIMEOUT_MS));
        self.device
            .poll(&mut *bus, &mut keep_waiting, event)
            .unwrap_or(0)
    }
}

extern "C" fn poll_sensor(
    context: usize,
    _budget: usize,
    sink: abi::EventSink,
    sink_context: usize,
) -> usize {
    // SAFETY: `context` is a sensor this module leaked at install; the input thread alone polls it.
    let sensor = unsafe { &mut *(context as *mut Sensor) };
    let mut event = |raw: RawEvent| sink(sink_context, raw.kind, raw.code, raw.value);
    sensor.poll(&mut event)
}

fn controller_for(calls: &ProbeCalls, speed_hz: u32) -> Result<Controller, &'static str> {
    let mut bus = abi::I2cBus::default();
    if !(calls.i2c_bus)(calls.context, &mut bus) {
        return Err("the I2C controller is missing or not in memory space");
    }
    let known = CONTROLLERS
        .lock()
        .iter()
        .find(|(start, _)| *start == bus.physical)
        .map(|(_, controller)| Arc::clone(controller));
    if let Some(controller) = known {
        return Ok(controller);
    }
    let length = usize::try_from(bus.bytes)
        .map_err(|_| "the I2C controller's register block is too large")?;
    let base = match (calls.map_window)(calls.context, bus.physical, bus.bytes) {
        0 => return Err("the I2C controller's registers could not be mapped"),
        at => at,
    };
    // SAFETY: the window maps the controller's register block as device memory, for good.
    let regs = unsafe { Mmio::new(base, length) };
    if bus.intel && bus.bytes >= INTEL_LPSS_BLOCK_BYTES {
        designware::release_intel_reset(&regs);
    }
    let clock = match bus.intel {
        true => INTEL_LPSS_CLOCK_HZ,
        false => OTHER_CLOCK_HZ,
    };
    let mut keep_waiting = waiting_until(ticks_after(SETUP_TIMEOUT_MS));
    let controller = DesignWare::new(regs, clock, Speed::of_hz(speed_hz), &mut keep_waiting)
        .map_err(|error| error.description())?;
    let controller = Arc::new(SpinLock::new(controller));
    let mut controllers = CONTROLLERS.lock();
    if controllers.try_reserve(1).is_ok() {
        controllers.push((bus.physical, Arc::clone(&controller)));
    }
    Ok(controller)
}

fn probe_device(host: &Host, calls: &ProbeCalls, device: &Device) -> Result<(), &'static str> {
    if device.kind != DeviceKind::Acpi {
        return Err("not an ACPI device");
    }
    let mut target = abi::I2cTarget::default();
    if !(calls.i2c_target)(calls.context, &mut target) {
        return Err("no I2C connection the ACPI namespace names as data");
    }
    let controller = controller_for(calls, target.speed_hz)?;
    let register = u16::try_from(target.descriptor_register).ok();
    let mut keep_waiting = waiting_until(ticks_after(SETUP_TIMEOUT_MS));
    let started = {
        let mut bus = controller.lock();
        I2cHid::start(
            &mut *bus,
            target.address,
            target.ten_bit,
            register,
            &mut keep_waiting,
        )
    };
    let started = started.map_err(|error| error.description())?;
    let interrupt = match (started.has_polled_reports(), target.has_pin_interrupt) {
        (true, _) => None,
        (false, true) => {
            let event = (host.event_new)();
            if event == 0 || !(calls.bind_pin_interrupt)(calls.context, event) {
                return Err("the I2C HID device's GPIO interrupt could not be armed");
            }
            Some(PinInterrupt {
                event,
                seen: (host.event_raised)(event),
            })
        }
        (false, false) => {
            return Err("an I2C HID device that reports on an interrupt its resources do not name");
        }
    };
    let given = started.capabilities();
    let (x, y) = given.absolute.unwrap_or_default();
    let capabilities = abi::InputCapabilities {
        keyboard: given.keyboard,
        buttons: given.buttons,
        relative: given.relative,
        wheel: given.wheel,
        absolute: given.absolute.is_some(),
        x_min: x.min,
        x_max: x.max,
        y_min: y.min,
        y_max: y.max,
    };
    let sensor = Box::into_raw(Box::new(Sensor {
        controller,
        device: started,
        next_poll: ticks_after(POLL_INTERVAL_MS),
        interrupt,
    }));
    let port = abi::InputPort {
        context: sensor as usize,
        capabilities,
        poll: poll_sensor,
    };
    if !(host.install_input)(&port) {
        // SAFETY: the kernel refused the port, so nothing else holds the sensor leaked above.
        drop(unsafe { Box::from_raw(sensor) });
        return Err("no room for another input device");
    }
    Ok(())
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    match probe_device(host, calls, device) {
        Ok(()) => Outcome::bound(),
        Err(reason) => Outcome::refused(reason),
    }
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("i2c-hid"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("i2c-hid"),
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
