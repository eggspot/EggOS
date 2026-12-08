//! The `intel-wifi` driver module (#221): Intel's Wi-Fi 6 and 6E adapters (D272, D274, D779),
//! built as a relocatable object the kernel loads while it boots when it finds an Intel network
//! controller of PCI class 02h, subclass 80h. The probe keeps the adapter's registers and starts
//! the station's thread; the kernel's network stack sees the station once it joins a network,
//! and `/proc/driver/wifi` reads what the module says through its status hook.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod station;

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use eggos_drivers::dma::{DmaAddr, DmaMemory};
pub(crate) use eggos_drivers::module::abi;
use eggos_drivers::module::abi::{Device, Driver, Host, Module, Outcome, ProbeCalls};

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
        let text = "the intel-wifi module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

/// A lock spinning until it is free.
pub(crate) struct SpinLock<T> {
    taken: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: the value is reached only through a guard, which one holder has at a time.
unsafe impl<T: Send> Sync for SpinLock<T> {}

pub(crate) struct Guard<'a, T> {
    lock: &'a SpinLock<T>,
}

impl<T> SpinLock<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self {
            taken: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    pub(crate) fn lock(&self) -> Guard<'_, T> {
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

/// DMA memory from the host, kept for good.
pub(crate) struct DmaRegion(abi::DmaBlock);

impl DmaRegion {
    pub(crate) fn allocate(bytes: usize) -> Result<Self, ()> {
        let host = host().ok_or(())?;
        let mut block = abi::DmaBlock {
            cpu: core::ptr::null_mut(),
            device: 0,
            bytes: 0,
            physical: 0,
        };
        (host.dma_allocate)(bytes, &mut block)
            .then_some(Self(block))
            .ok_or(())
    }
}

// SAFETY: the host's block is coherent DMA memory, kept for good and this driver's alone.
unsafe impl DmaMemory for DmaRegion {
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

// SAFETY: the block is this driver's own memory, which the station's thread alone uses.
unsafe impl Send for DmaRegion {}

/// Why a probe was refused.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ProbeError {
    Refused(&'static str),
}

/// A count of events a thread sleeps on until it moves past what the thread saw, kept by the
/// host; made the first time it is used.
pub(crate) struct Events {
    handle: AtomicUsize,
}

impl Events {
    pub(crate) const fn new() -> Self {
        Self {
            handle: AtomicUsize::new(0),
        }
    }

    fn handle(&self) -> usize {
        let kept = self.handle.load(Ordering::Acquire);
        if kept != 0 {
            return kept;
        }
        let made = host().map_or(0, |host| (host.event_new)());
        match self
            .handle
            .compare_exchange(0, made, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => made,
            Err(other) => other,
        }
    }

    pub(crate) fn raised(&self) -> u64 {
        let handle = self.handle();
        host().map_or(0, |host| (host.event_raised)(handle))
    }

    pub(crate) fn raise(&self) {
        let handle = self.handle();
        if let Some(host) = host() {
            (host.event_raise)(handle);
        }
    }

    pub(crate) fn wait(&self, seen: u64, microseconds: u64) -> u64 {
        let handle = self.handle();
        match host() {
            Some(host) if handle != 0 => (host.event_wait)(handle, seen, microseconds),
            _ => {
                sleep(microseconds);
                seen
            }
        }
    }
}

pub(crate) fn ticks() -> u64 {
    host().map_or(0, |host| (host.ticks)())
}

pub(crate) fn ticks_after(microseconds: u64) -> u64 {
    host().map_or(0, |host| {
        let per_second = u128::from(host.ticks_per_second);
        let ticks = (u128::from(microseconds) * per_second).div_ceil(1_000_000);
        (host.ticks)().saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX))
    })
}

pub(crate) fn now_ms() -> u64 {
    host().map_or(0, |host| {
        let ticks = u128::from((host.ticks)()) * 1000;
        u64::try_from(ticks / u128::from(host.ticks_per_second.max(1))).unwrap_or(u64::MAX)
    })
}

pub(crate) fn sleep(microseconds: u64) {
    if let Some(host) = host() {
        (host.sleep)(microseconds);
    }
}

pub(crate) fn spawn(run: extern "C" fn(usize)) -> bool {
    host().is_some_and(|host| (host.spawn)(run, 0))
}

pub(crate) fn random_fill(out: &mut [u8]) {
    if let Some(host) = host() {
        (host.random)(out.as_mut_ptr(), out.len());
    }
}

pub(crate) fn wall_seconds() -> i64 {
    host().map_or(0, |host| (host.wall_seconds)())
}

pub(crate) fn network_received() {
    if let Some(host) = host() {
        (host.network_received)();
    }
}

pub(crate) fn install_wireless(port: &abi::NetworkPort) -> bool {
    host().is_some_and(|host| (host.install_wireless)(port))
}

pub(crate) fn read_firmware(path: &str, largest: u64) -> Option<Vec<u8>> {
    let host = host()?;
    let mut file = abi::FileBytes {
        data: core::ptr::null_mut(),
        bytes: 0,
    };
    if !(host.read_file)(path.as_ptr(), path.len(), largest, &mut file) {
        return None;
    }
    // SAFETY: the host read `bytes` bytes into fresh heap memory at `data`, now this module's.
    let bytes = unsafe { core::slice::from_raw_parts(file.data, file.bytes) }.to_vec();
    (host.release)(file.data, file.bytes, 8);
    Some(bytes)
}

extern "C" fn wireless_status(out: *mut u8, capacity: usize) -> usize {
    let text = station::status();
    if !out.is_null() {
        let length = text.len().min(capacity);
        // SAFETY: the kernel passes `capacity` writable bytes at `out` for the call.
        unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), out, length) };
    }
    text.len()
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    match station::probe_adapter(calls, device) {
        Ok(()) => {
            (host.publish_wireless_status)(wireless_status);
            station::start();
            Outcome::bound()
        }
        Err(ProbeError::Refused(reason)) => Outcome::refused(reason),
    }
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("intel-wifi"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("intel-wifi"),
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
