//! Loadable driver modules (#192): the drivers most machines lack are built beside the kernel
//! as relocatable objects, and the kernel carries only their index (names, SHA-256 hashes,
//! layout sizes and the devices they take, [`eggos_drivers::module::index`]). At boot, once
//! the built-in drivers had their turn, every device still unbound that a module takes is
//! noted; its registers are mapped, and each module wanted gets its pages (a run executed, a
//! run of data, and a writable alias to load through), all while only the boot CPU runs. Once
//! the file systems are mounted a thread reads each wanted module's object from the
//! `driver-modules` component, refuses it unless its hash is the index's, links it into its
//! pages ([`eggos_drivers::module::image`]), calls its entry with the kernel's services and
//! offers it the devices it was wanted for. A module stays loaded; the devices it serves say
//! so in `/proc/driver/devices`.

use super::interrupts::DeviceEvents;
use super::{Binding, DEVICES, DeviceId, DeviceNode, DmaCoherence, Identity, Match};
use crate::display::Mode;
use crate::memory::{FRAMES, Memory};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use eggos_drivers::dma::DmaMemory;
use eggos_drivers::module::abi::{self, Host};
use eggos_drivers::module::image;
use eggos_drivers::module::index::{self, ModuleEntry, ModuleMatch};
use eggos_drivers::pci::ConfigSpace;
use eggos_hal::paging::Attributes;
use eggos_hal::{PhysicalRange, Platform};

static INDEX: &[u8] = include_bytes!(env!("EGGOS_MODULE_INDEX_FILE"));
const MODULE_FOLDER: &str = "/usr/lib/eggos/modules";
const LARGEST_MODULE: u64 = 16 << 20;
const FILE_RETRY: core::time::Duration = core::time::Duration::from_secs(10);
const FRAME_BYTES: u64 = 4096;

/// A device a module was noted for, with its registers mapped at boot.
struct Wanted {
    device: DeviceId,
    module: &'static str,
    mapped: [usize; abi::MOST_REGIONS],
}

/// A module's pages: where its layout runs (code executable, data writable) and the alias it
/// is written through while it is linked.
struct Pages {
    module: &'static str,
    run: usize,
    load: usize,
    bytes: u64,
}

struct Noted {
    wanted: Vec<Wanted>,
    pages: Vec<Pages>,
}

static NOTED: SpinLock<Noted> = SpinLock::new(Noted {
    wanted: Vec::new(),
    pages: Vec::new(),
});

/// The devices a loaded module serves: the device and the module's name.
static SERVED: SpinLock<Vec<(DeviceId, &'static str)>> = SpinLock::new(Vec::new());

/// The modules that could not be loaded, and why.
static FAILED: SpinLock<Vec<(&'static str, &'static str)>> = SpinLock::new(Vec::new());

fn modules() -> Option<index::ModuleIndex<'static>> {
    index::parse(INDEX)
}

fn as_match(one: &ModuleMatch<'static>) -> Match {
    match *one {
        ModuleMatch::PciId { vendor, device } => Match::PciId { vendor, device },
        ModuleMatch::PciIdRange {
            vendor,
            first,
            last,
        } => Match::PciIdRange {
            vendor,
            first,
            last,
        },
        ModuleMatch::PciClass { class, subclass } => Match::PciClass { class, subclass },
        ModuleMatch::PciVendorClass {
            vendor,
            class,
            subclass,
        } => Match::PciVendorClass {
            vendor,
            class,
            subclass,
        },
        ModuleMatch::AcpiHid(hid) => Match::AcpiHid(hid),
        ModuleMatch::Compatible(text) => Match::Compatible(text),
        ModuleMatch::VirtioId(id) => Match::VirtioId(id),
    }
}

/// The module that takes `identity` best, if the index lists one.
pub fn module_for(identity: &Identity) -> Option<ModuleEntry<'static>> {
    modules()?
        .best(&mut |one| as_match(one).rank(identity))
        .map(|(entry, _)| entry)
}

/// The module serving device `id`, if a module took it.
pub fn served_by(id: DeviceId) -> Option<&'static str> {
    SERVED
        .lock()
        .iter()
        .find(|&&(device, _)| device == id)
        .map(|&(_, module)| module)
}

/// Each device a module serves or is wanted for, and the module's name: what
/// `/proc/driver/devices` says.
pub fn assignments() -> Vec<(DeviceId, &'static str)> {
    let mut assigned: Vec<(DeviceId, &'static str)> = SERVED.lock().clone();
    for wanted in &NOTED.lock().wanted {
        if !assigned.iter().any(|&(device, _)| device == wanted.device) {
            assigned.push((wanted.device, wanted.module));
        }
    }
    assigned
}

/// Notes device `id`, which module `entry` takes but which could not be offered it while the
/// kernel booted: its registers are mapped and the module's pages kept, for the thread
/// [`start`] runs once the file systems are mounted. On the boot CPU before any other starts.
fn note_one<P: Platform>(
    table: &super::DeviceTable,
    memory: &mut Memory<P>,
    id: DeviceId,
    entry: &ModuleEntry<'static>,
) {
    let Some(node) = table.get(id) else {
        return;
    };
    let mut noted = NOTED.lock();
    let mut mapped = [0usize; abi::MOST_REGIONS];
    for (slot, region) in mapped.iter_mut().zip(node.regions()) {
        *slot = super::window::map::<P>(memory, region).unwrap_or(0);
    }
    noted.wanted.push(Wanted {
        device: id,
        module: entry.name,
        mapped,
    });
    if noted.pages.iter().any(|pages| pages.module == entry.name) {
        return;
    }
    if let Some(pages) = reserve_pages::<P>(memory, entry) {
        noted.pages.push(pages);
    }
}

fn reserve_pages<P: Platform>(
    memory: &mut Memory<P>,
    entry: &ModuleEntry<'static>,
) -> Option<Pages> {
    let bytes = u64::from(entry.layout_bytes).next_multiple_of(FRAME_BYTES);
    let executed = u64::from(entry.executed_bytes)
        .next_multiple_of(FRAME_BYTES)
        .min(bytes);
    let frames = bytes / FRAME_BYTES;
    let order = frames.next_power_of_two().trailing_zeros();
    let physical = FRAMES.lock().as_mut()?.allocate_contiguous(order)?;
    let run = super::window::map_pieces_as::<P>(
        memory,
        &[
            (physical, executed, Attributes::TEXT),
            (
                physical + executed,
                bytes - executed,
                Attributes::READ_WRITE,
            ),
        ],
    )
    .ok()?;
    let load =
        super::window::map_pieces_as::<P>(memory, &[(physical, bytes, Attributes::READ_WRITE)])
            .ok()?;
    Some(Pages {
        module: entry.name,
        run,
        load,
        bytes,
    })
}

struct Services {
    spawn: fn(extern "C" fn(usize), usize) -> bool,
    sleep: fn(u64),
    write_log: fn(&[u8]),
    ticks: fn() -> u64,
    make_instructions_visible: fn(usize, usize),
    random: fn(&mut [u8]),
    wall_seconds: fn() -> i64,
    raise: fn(&DeviceEvents),
    wait: fn(&DeviceEvents, u64, u64) -> u64,
    network_received: fn(),
    attach_wireless: fn(Box<dyn crate::net::NetDevice>) -> bool,
}

static SERVICES: SpinLock<Option<Services>> = SpinLock::new(None);

extern "C" fn host_log(text: *const u8, bytes: usize) {
    if text.is_null() {
        return;
    }
    // SAFETY: a module passes `bytes` readable bytes at `text` for the call.
    let text = unsafe { core::slice::from_raw_parts(text, bytes) };
    if let Some(services) = SERVICES.lock().as_ref() {
        (services.write_log)(text);
    }
}

extern "C" fn host_allocate(bytes: usize, align: usize) -> *mut u8 {
    match core::alloc::Layout::from_size_align(bytes.max(1), align.max(1)) {
        // SAFETY: the layout has a non-zero size.
        Ok(layout) => unsafe { alloc::alloc::alloc(layout) },
        Err(_) => core::ptr::null_mut(),
    }
}

extern "C" fn host_release(at: *mut u8, bytes: usize, align: usize) {
    if at.is_null() {
        return;
    }
    if let Ok(layout) = core::alloc::Layout::from_size_align(bytes.max(1), align.max(1)) {
        // SAFETY: a module gives back what `host_allocate` gave it, with the same layout.
        unsafe { alloc::alloc::dealloc(at, layout) };
    }
}

extern "C" fn host_dma_allocate(bytes: usize, block: *mut abi::DmaBlock) -> bool {
    if block.is_null() {
        return false;
    }
    let Ok(region) = super::dma::DmaRegion::allocate(bytes) else {
        return false;
    };
    let given = abi::DmaBlock {
        cpu: DmaMemory::as_mut_ptr(&region),
        device: DmaMemory::dma_addr(&region).get(),
        bytes: DmaMemory::len(&region),
        physical: region.physical(),
    };
    MODULE_DMA.lock().push(region);
    // SAFETY: the module passed a writable `DmaBlock` for the answer.
    unsafe { block.write(given) };
    true
}

/// The DMA memory modules were given, until they give it back.
static MODULE_DMA: SpinLock<Vec<super::dma::DmaRegion>> = SpinLock::new(Vec::new());

extern "C" fn host_dma_release(physical: u64) -> bool {
    let region = {
        let mut given = MODULE_DMA.lock();
        let Some(index) = given
            .iter()
            .position(|region| region.physical() == physical)
        else {
            return false;
        };
        given.swap_remove(index)
    };
    // SAFETY: the module gives a block back once no device it drives reaches it.
    unsafe { region.free() };
    true
}

extern "C" fn host_write_back(at: *const u8, bytes: usize) {
    if at.is_null() {
        return;
    }
    // SAFETY: a module passes `bytes` of its own memory at `at` for the call.
    unsafe { eggos_hal::cache::write_back_for_device(at, bytes) };
}

fn spawn_for<P: Platform>(run: extern "C" fn(usize), context: usize) -> bool {
    crate::thread::spawn::<P, _>(move || run(context)).is_ok()
}

fn sleep_for<P: Platform>(microseconds: u64) {
    crate::thread::sleep::<P>(core::time::Duration::from_micros(microseconds));
}

extern "C" fn host_spawn(run: extern "C" fn(usize), context: usize) -> bool {
    let spawn = SERVICES.lock().as_ref().map(|services| services.spawn);
    spawn.is_some_and(|spawn| spawn(run, context))
}

extern "C" fn host_sleep(microseconds: u64) {
    let sleep = SERVICES.lock().as_ref().map(|services| services.sleep);
    if let Some(sleep) = sleep {
        sleep(microseconds);
    }
}

extern "C" fn host_read_file(
    path: *const u8,
    path_bytes: usize,
    largest: u64,
    file: *mut abi::FileBytes,
) -> bool {
    if path.is_null() || file.is_null() {
        return false;
    }
    // SAFETY: a module passes `path_bytes` readable bytes of path at `path` for the call.
    let path = unsafe { core::slice::from_raw_parts(path, path_bytes) };
    let Ok(path) = core::str::from_utf8(path) else {
        return false;
    };
    let Some(bytes) = super::read_firmware(path, largest) else {
        return false;
    };
    let data = host_allocate(bytes.len(), 8);
    if data.is_null() {
        return false;
    }
    // SAFETY: `data` is fresh heap memory of `bytes.len()` bytes.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
    // SAFETY: the module passed a writable `FileBytes` for the answer.
    unsafe {
        file.write(abi::FileBytes {
            data,
            bytes: bytes.len(),
        })
    };
    true
}

extern "C" fn host_hand_over_scanout(port: *const abi::ScanoutPort) -> bool {
    if port.is_null() {
        return false;
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    let firmware = abi::text(&port.firmware);
    if !firmware.is_empty() {
        *DISPLAY_FIRMWARE.lock() = Some(String::from(firmware));
    }
    crate::display::hand_over(ModuleScanout {
        port,
        draws_pointer: !(port.pointer_image)(port.context).is_null(),
        events: None,
        rects: Vec::new(),
    });
    true
}

/// Lets every loaded module hand its devices back as the firmware left them, as the machine
/// goes down. Polls only.
pub fn shut_down() {
    let loaded: Vec<&'static abi::Module> =
        LOADED.lock().iter().map(|&(_, module)| module).collect();
    for module in loaded {
        if let Some(shutdown) = module.shutdown {
            shutdown();
        }
    }
}

static SUMMARY: SpinLock<String> = SpinLock::new(String::new());

extern "C" fn host_summary(text: *const u8, bytes: usize) {
    if text.is_null() {
        return;
    }
    // SAFETY: a module passes `bytes` readable bytes at `text` for the call.
    let text = unsafe { core::slice::from_raw_parts(text, bytes) };
    SUMMARY.lock().push_str(&String::from_utf8_lossy(text));
}

/// What the modules' GPU drivers said, one line each, for `/proc/driver/display`.
pub fn summary() -> String {
    SUMMARY.lock().clone()
}

extern "C" fn host_ticks() -> u64 {
    SERVICES
        .lock()
        .as_ref()
        .map_or(0, |services| (services.ticks)())
}

/// The network stack's adapter over a module's `port`, as a module's install gets it.
pub(crate) fn network_adapter(port: abi::NetworkPort) -> Box<dyn crate::net::NetDevice> {
    Box::new(ModuleNetwork {
        port,
        function: None,
        mtu: (port.mtu as usize).max(SMALLEST_MTU),
        wake: false,
    })
}

extern "C" fn host_install_network(port: *const abi::NetworkPort) -> bool {
    if port.is_null() {
        return false;
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    let function = *PROBING.lock();
    let mtu = (port.mtu as usize).max(SMALLEST_MTU);
    crate::net::install(Box::new(ModuleNetwork {
        port,
        function,
        mtu,
        wake: false,
    }))
    .is_ok()
}

/// A network adapter a module drives, as the network stack sees it, with the PCI function it
/// is and the MTU and wake setting the stack gave it.
struct ModuleNetwork {
    port: abi::NetworkPort,
    function: Option<eggos_drivers::pci::Address>,
    mtu: usize,
    wake: bool,
}

const SMALLEST_MTU: usize = 68;

/// The PCI function being offered to a module now, for the network port it may install.
static PROBING: SpinLock<Option<eggos_drivers::pci::Address>> = SpinLock::new(None);

/// The PCI function of a module's adapter whose Wake-on-LAN is on.
static WAKE_FUNCTION: SpinLock<Option<eggos_drivers::pci::Address>> = SpinLock::new(None);

/// Lets a module's adapter whose Wake-on-LAN is on signal a wake from the bus, as the machine
/// goes to sleep or powers off.
pub fn arm_wake() {
    let Some(address) = *WAKE_FUNCTION.lock() else {
        return;
    };
    if let Some(config) = super::interrupts::kept_configuration() {
        eggos_drivers::pci::arm_wake(config, address);
    }
}

// SAFETY: the port's context is the module's adapter, which the network stack's lock alone uses.
unsafe impl Send for ModuleNetwork {}

impl crate::net::NetDevice for ModuleNetwork {
    fn mac(&self) -> eggos_net::ethernet::MacAddress {
        eggos_net::ethernet::MacAddress(self.port.mac)
    }

    fn mtu(&self) -> usize {
        self.mtu
    }

    fn max_mtu(&self) -> usize {
        self.port.max_mtu as usize
    }

    fn set_mtu(&mut self, mtu: usize) -> Result<(), &'static str> {
        if !(SMALLEST_MTU..=self.max_mtu()).contains(&mtu) {
            return Err("the MTU is outside what the adapter takes");
        }
        if !(self.port.set_mtu)(self.port.context, mtu as u32) {
            return Err("the adapter refused the MTU");
        }
        self.mtu = mtu;
        Ok(())
    }

    fn wake_on_lan(&self) -> Option<bool> {
        Some(self.wake)
    }

    fn set_wake_on_lan(&mut self, on: bool) -> Result<(), &'static str> {
        if !(self.port.set_wake)(self.port.context, on) {
            return Err("the adapter cannot wake the machine");
        }
        self.wake = on;
        *WAKE_FUNCTION.lock() = self.function.filter(|_| on);
        Ok(())
    }

    fn is_link_up(&self) -> bool {
        (self.port.link_up)(self.port.context)
    }

    fn receive(&mut self, frame: &mut [u8]) -> Option<usize> {
        match (self.port.receive)(self.port.context, frame.as_mut_ptr(), frame.len()) {
            0 => None,
            bytes => Some(bytes.min(frame.len())),
        }
    }

    fn transmit(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        match (self.port.transmit)(self.port.context, frame.as_ptr(), frame.len()) {
            true => Ok(()),
            false => Err("the adapter could not send the frame"),
        }
    }
}

extern "C" fn host_install_wireless(port: *const abi::NetworkPort) -> bool {
    if port.is_null() {
        return false;
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    let Some(attach) = SERVICES
        .lock()
        .as_ref()
        .map(|services| services.attach_wireless)
    else {
        return false;
    };
    attach(network_adapter(port))
}

type StatusText = extern "C" fn(out: *mut u8, capacity: usize) -> usize;

static WIRELESS_STATUS: SpinLock<Option<StatusText>> = SpinLock::new(None);

extern "C" fn host_publish_wireless_status(status: StatusText) {
    *WIRELESS_STATUS.lock() = Some(status);
}

/// What a module's Wi-Fi station says for `/proc/driver/wifi`, when one runs.
pub fn wireless_status() -> Option<String> {
    let status = (*WIRELESS_STATUS.lock())?;
    let mut text = alloc::vec![0u8; STATUS_BYTES];
    let mut length = status(text.as_mut_ptr(), text.len());
    if length > text.len() {
        text.resize(length, 0);
        length = status(text.as_mut_ptr(), text.len()).min(text.len());
    }
    text.truncate(length);
    Some(String::from_utf8_lossy(&text).into_owned())
}

const STATUS_BYTES: usize = 4096;
const MOST_MODULE_EVENTS: usize = 8;

static MODULE_EVENTS: [DeviceEvents; MOST_MODULE_EVENTS] =
    [const { DeviceEvents::new() }; MOST_MODULE_EVENTS];
static EVENTS_GIVEN: AtomicUsize = AtomicUsize::new(0);

fn module_events(event: usize) -> Option<&'static DeviceEvents> {
    let index = event.checked_sub(1)?;
    MODULE_EVENTS
        .get(index)
        .filter(|_| index < EVENTS_GIVEN.load(Ordering::Acquire))
}

extern "C" fn host_event_new() -> usize {
    EVENTS_GIVEN
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |given| {
            (given < MOST_MODULE_EVENTS).then_some(given + 1)
        })
        .map_or(0, |given| given + 1)
}

extern "C" fn host_event_raised(event: usize) -> u64 {
    module_events(event).map_or(0, DeviceEvents::raised)
}

extern "C" fn host_event_raise(event: usize) {
    let raise = SERVICES.lock().as_ref().map(|services| services.raise);
    if let (Some(events), Some(raise)) = (module_events(event), raise) {
        raise(events);
    }
}

extern "C" fn host_event_wait(event: usize, seen: u64, microseconds: u64) -> u64 {
    let wait = SERVICES.lock().as_ref().map(|services| services.wait);
    match (module_events(event), wait) {
        (Some(events), Some(wait)) => wait(events, seen, microseconds),
        _ => seen,
    }
}

extern "C" fn host_random(out: *mut u8, bytes: usize) {
    if out.is_null() {
        return;
    }
    let random = SERVICES.lock().as_ref().map(|services| services.random);
    // SAFETY: a module passes `bytes` writable bytes at `out` for the call.
    let out = unsafe { core::slice::from_raw_parts_mut(out, bytes) };
    if let Some(random) = random {
        random(out);
    }
}

extern "C" fn host_wall_seconds() -> i64 {
    let seconds = SERVICES
        .lock()
        .as_ref()
        .map(|services| services.wall_seconds);
    seconds.map_or(0, |seconds| seconds())
}

extern "C" fn host_network_received() {
    let received = SERVICES
        .lock()
        .as_ref()
        .map(|services| services.network_received);
    if let Some(received) = received {
        received();
    }
}

fn raise_for<P: Platform>(events: &DeviceEvents) {
    events.raise::<P>();
}

fn wait_for<P: Platform>(events: &DeviceEvents, seen: u64, microseconds: u64) -> u64 {
    let ticks = (u128::from(microseconds) * u128::from(P::clock_frequency())).div_ceil(1_000_000);
    let deadline = P::clock_ticks().saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX));
    events.wait::<P>(seen, deadline)
}

fn wall_seconds_for<P: Platform>() -> i64 {
    i64::try_from(crate::wall_clock::seconds::<P>()).unwrap_or(i64::MAX)
}

fn network_received_for<P: Platform>() {
    crate::net::DEVICE_EVENTS.raise::<P>();
}

fn attach_wireless_for<P: Platform>(device: Box<dyn crate::net::NetDevice>) -> bool {
    crate::net::attach_wireless::<P>(device).is_ok()
}

const INTEL_VENDOR: u16 = 0x8086;

fn identity_of(context: &mut ProbeContext<'_>) -> Option<Identity> {
    let id = context.device;
    match context.probe.as_deref_mut() {
        Some(probe) => probe.table().get(id).map(|node| node.identity),
        None => DEVICES
            .lock()
            .as_ref()
            .and_then(|table| table.get(id))
            .map(|node| node.identity),
    }
}

fn i2c_target_of(context: &mut ProbeContext<'_>) -> Option<super::acpi_bus::I2cTarget> {
    match identity_of(context)? {
        Identity::Acpi { i2c, .. } => i2c,
        _ => None,
    }
}

extern "C" fn probe_i2c_target(context: usize, target: *mut abi::I2cTarget) -> bool {
    let context = context_of(context);
    let Some(found) = i2c_target_of(context).filter(|_| !target.is_null()) else {
        return false;
    };
    let answer = abi::I2cTarget {
        address: found.address,
        ten_bit: found.ten_bit,
        speed_hz: found.speed_hz,
        descriptor_register: found
            .descriptor_register
            .map_or(abi::NO_REGISTER, u32::from),
        has_pin_interrupt: found.interrupt.is_some(),
    };
    // SAFETY: the module passed a writable `I2cTarget` for the answer.
    unsafe { target.write(answer) };
    true
}

fn root_bus_function(
    table: &super::DeviceTable,
    device: u8,
    function: u8,
) -> Option<(eggos_drivers::pci::Function, PhysicalRange)> {
    table.iter().find_map(|(_, node)| match node.identity {
        Identity::Pci(found)
            if found.address.bus == 0
                && found.address.device == device
                && found.address.function == function =>
        {
            Some((found, node.regions[0]))
        }
        _ => None,
    })
}

fn i2c_pci_controller(
    context: &mut ProbeContext<'_>,
    device: u8,
    function: u8,
) -> Option<(PhysicalRange, bool)> {
    let (found, region) = match context.probe.as_deref_mut() {
        Some(probe) => root_bus_function(probe.table(), device, function),
        None => DEVICES
            .lock()
            .as_ref()
            .and_then(|table| root_bus_function(table, device, function)),
    }?;
    let config = match context.probe.as_deref() {
        Some(probe) => probe.pci_config(),
        None => context.config.map(|config| config as &dyn ConfigSpace),
    }?;
    eggos_drivers::pci::enable_memory_and_bus_master(config, found.address);
    Some((region, found.vendor_id == INTEL_VENDOR))
}

extern "C" fn probe_i2c_bus(context: usize, bus: *mut abi::I2cBus) -> bool {
    let context = context_of(context);
    let Some(target) = i2c_target_of(context).filter(|_| !bus.is_null()) else {
        return false;
    };
    let found = match target.controller {
        super::acpi_bus::I2cController::Registers(region) => Some((region, false)),
        super::acpi_bus::I2cController::PciSlot { device, function } => {
            i2c_pci_controller(context, device, function)
        }
    };
    let Some((region, intel)) = found.filter(|(region, _)| !region.is_empty()) else {
        return false;
    };
    let answer = abi::I2cBus {
        physical: region.start,
        bytes: region.len(),
        intel,
    };
    // SAFETY: the module passed a writable `I2cBus` for the answer.
    unsafe { bus.write(answer) };
    true
}

extern "C" fn host_type_c_plug(phy_start: u64, plug: *mut abi::TypeCPlugState) -> bool {
    let Some(reported) = reported_type_c_plug(phy_start) else {
        return false;
    };
    if plug.is_null() {
        return false;
    }
    let state = abi::TypeCPlugState {
        reversed: reported.reversed,
        lanes: reported.lanes as u8,
    };
    // SAFETY: the module passes a writable `TypeCPlugState` it owns for this call.
    unsafe { plug.write(state) };
    true
}

#[cfg_attr(not(any(test, feature = "qualcomm-adsp")), expect(unused_variables))]
fn reported_type_c_plug(phy_start: u64) -> Option<eggos_drivers::gpu::qualcomm_qmp_dp::TypeCPlug> {
    #[cfg(any(test, feature = "qualcomm-adsp"))]
    return super::qualcomm_adsp::type_c_plug(phy_start);
    #[cfg(not(any(test, feature = "qualcomm-adsp")))]
    return None;
}

extern "C" fn host_with_type_c_phys(work: extern "C" fn(context: usize), context: usize) {
    super::type_c_phys::hold_while(&mut || work(context));
}

extern "C" fn host_display_port_hot_plug(phy_start: u64) -> u32 {
    match reported_hot_plug(phy_start) {
        Some(true) => abi::SCREEN_PLUGGED,
        Some(false) => abi::SCREEN_UNPLUGGED,
        None => abi::SCREEN_UNREPORTED,
    }
}

#[cfg_attr(not(any(test, feature = "qualcomm-adsp")), expect(unused_variables))]
fn reported_hot_plug(phy_start: u64) -> Option<bool> {
    #[cfg(any(test, feature = "qualcomm-adsp"))]
    return super::qualcomm_adsp::display_port_hot_plug(phy_start);
    #[cfg(not(any(test, feature = "qualcomm-adsp")))]
    return None;
}

extern "C" fn probe_bind_pin_interrupt(context: usize, event: usize) -> bool {
    let context = context_of(context);
    let line = i2c_target_of(context).and_then(|target| target.interrupt);
    match (line, module_events(event)) {
        (Some(line), Some(events)) => bind_pin(line, events),
        _ => false,
    }
}

#[cfg(any(test, feature = "gpio"))]
fn bind_pin(line: super::acpi_bus::GpioLine, events: &'static DeviceEvents) -> bool {
    events.wake_input_waiters_too();
    let trigger = eggos_drivers::gpio::Trigger {
        edge: line.edge,
        active_low: line.active_low,
        both_edges: line.both_edges,
    };
    super::gpio::bind(&line.controller, line.pin, trigger, events)
}

#[cfg(not(any(test, feature = "gpio")))]
fn bind_pin(_line: super::acpi_bus::GpioLine, _events: &'static DeviceEvents) -> bool {
    false
}

/// An input device a module drives, as the kernel's input thread polls it.
struct ModuleInput {
    port: abi::InputPort,
    capabilities: eggos_drivers::input::Capabilities,
}

type EventCallback<'a> = &'a mut dyn FnMut(eggos_drivers::input::RawEvent);

extern "C" fn sink_event(sink_context: usize, kind: u16, code: u16, value: i32) {
    // SAFETY: `sink_context` is the live callback of the poll that passed it, for that poll.
    let sink = unsafe { &mut *(sink_context as *mut EventCallback<'_>) };
    sink(eggos_drivers::input::RawEvent::new(kind, code, value));
}

impl crate::input::InputDevice for ModuleInput {
    fn capabilities(&self) -> eggos_drivers::input::Capabilities {
        self.capabilities
    }

    fn poll(
        &mut self,
        budget: usize,
        event: &mut dyn FnMut(eggos_drivers::input::RawEvent),
    ) -> usize {
        let mut sink: EventCallback<'_> = event;
        let sink_context = &mut sink as *mut EventCallback<'_> as usize;
        (self.port.poll)(self.port.context, budget, sink_event, sink_context)
    }
}

extern "C" fn host_install_input(port: *const abi::InputPort) -> bool {
    if port.is_null() {
        return false;
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    let given = port.capabilities;
    let range = |min, max| eggos_drivers::input::AxisRange { min, max };
    let capabilities = eggos_drivers::input::Capabilities {
        keyboard: given.keyboard,
        buttons: given.buttons,
        relative: given.relative,
        wheel: given.wheel,
        absolute: given.absolute.then(|| {
            (
                range(given.x_min, given.x_max),
                range(given.y_min, given.y_max),
            )
        }),
    };
    crate::input::install(Box::new(ModuleInput { port, capabilities })).is_ok()
}

extern "C" fn host_install_sound(port: *const abi::SoundPort) -> bool {
    if port.is_null() {
        return false;
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    let id: &'static str = Box::leak(String::from(abi::text(&port.id)).into_boxed_str());
    crate::sound::install(Box::new(ModuleSound { port, id })).is_ok()
}

/// A sound output a module drives, as the kernel's sound layer sees it.
struct ModuleSound {
    port: abi::SoundPort,
    id: &'static str,
}

// SAFETY: the port's context is the module's controller, which the sound output's lock alone uses.
unsafe impl Send for ModuleSound {}

impl crate::sound::SoundOutput for ModuleSound {
    fn id(&self) -> &'static str {
        self.id
    }

    fn name(&self) -> &'static str {
        match self.port.jack {
            abi::Jack::Headphone => "Headphones",
            abi::Jack::LineOut => "Line out",
            abi::Jack::Speaker => "Built-in speakers",
            abi::Jack::Hdmi => "HDMI",
        }
    }

    fn format(&self) -> eggos_drivers::sound::PcmFormat {
        eggos_drivers::sound::PcmFormat {
            rate: self.port.rate,
            channels: self.port.channels,
        }
    }

    fn write(&mut self, samples: &[u8]) -> usize {
        (self.port.write)(self.port.context, samples.as_ptr(), samples.len()).min(samples.len())
    }
}

struct ProbeContext<'a> {
    config: Option<&'static dyn ConfigSpace>,
    address: Option<eggos_drivers::pci::Address>,
    started: u64,
    ticks_per_millisecond: u64,
    probe: Option<&'a mut dyn super::Probe>,
    device: DeviceId,
}

fn context_of<'a>(context: usize) -> &'a mut ProbeContext<'a> {
    // SAFETY: `context` is the live `ProbeContext` of this probe, used by nothing else meanwhile.
    unsafe { &mut *(context as *mut ProbeContext<'a>) }
}

fn with_config<R>(
    context: &ProbeContext<'_>,
    use_it: impl FnOnce(&dyn ConfigSpace, eggos_drivers::pci::Address) -> R,
) -> Option<R> {
    let address = context.address?;
    let config = match context.probe.as_deref() {
        Some(probe) => probe.pci_config(),
        None => context.config,
    }?;
    Some(use_it(config, address))
}

extern "C" fn probe_config_read(context: usize, offset: u16) -> u32 {
    with_config(context_of(context), |config, address| {
        config.read32(address, offset & !3)
    })
    .unwrap_or(u32::MAX)
}

extern "C" fn probe_config_write(context: usize, offset: u16, value: u32) {
    let _ = with_config(context_of(context), |config, address| {
        config.write32(address, offset & !3, value)
    });
}

extern "C" fn probe_within(context: usize, milliseconds: u64) -> bool {
    let context = context_of(context);
    let elapsed = host_ticks().saturating_sub(context.started);
    elapsed < milliseconds.saturating_mul(context.ticks_per_millisecond)
}

extern "C" fn probe_map_window(context: usize, physical: u64, bytes: u64) -> usize {
    let context = context_of(context);
    let Some(probe) = context.probe.as_deref_mut() else {
        return 0;
    };
    let Some(end) = physical.checked_add(bytes) else {
        return 0;
    };
    probe
        .map_window(PhysicalRange {
            start: physical,
            end,
        })
        .unwrap_or(0)
}

/// A display engine a module drives, as the kernel's flipping scanout uses it.
struct ModuleFlipEngine {
    port: abi::FlipPort,
}

// SAFETY: the port's context is the module's engine, which the display's lock alone uses.
unsafe impl Send for ModuleFlipEngine {}

impl crate::display::flipping::FlipEngine for ModuleFlipEngine {
    fn flip(&mut self, address: u64) {
        (self.port.flip)(self.port.context, address);
    }

    fn flipped(&mut self) -> bool {
        (self.port.flipped)(self.port.context)
    }

    fn cursor_image(&mut self) -> Option<&mut [u32]> {
        let image = (self.port.cursor_image)(self.port.context);
        let side = abi::CURSOR_SIDE_PIXELS as usize;
        // SAFETY: a non-null image is the module's own cursor memory of `side` by `side` pixels.
        (!image.is_null()).then(|| unsafe { core::slice::from_raw_parts_mut(image, side * side) })
    }

    fn show_cursor(&mut self, at: (i32, i32)) {
        (self.port.cursor)(self.port.context, abi::CURSOR_SHOW, at.0, at.1);
    }

    fn move_cursor(&mut self, at: (i32, i32)) {
        (self.port.cursor)(self.port.context, abi::CURSOR_MOVE, at.0, at.1);
    }

    fn hide_cursor(&mut self) {
        (self.port.cursor)(self.port.context, abi::CURSOR_HIDE, 0, 0);
    }
}

extern "C" fn probe_install_flipping_display(
    context: usize,
    port: *const abi::FlipPort,
) -> abi::Outcome {
    let context = context_of(context);
    let Some(probe) = context.probe.as_deref_mut() else {
        return abi::Outcome::refused("a display is taken over only while the kernel boots");
    };
    if port.is_null() {
        return abi::Outcome::refused("no display engine");
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    let plane = (port.address, port.width, port.height, port.stride);
    let engine = ModuleFlipEngine { port };
    let taken = match port.own_buffers {
        true => light_own_buffers(probe, context.device, engine),
        false => match screen_label(&port.screen_name, port.built_in) {
            Some(screen) => crate::display::flipping::take_over_beside(
                probe,
                engine,
                plane,
                port.below_4_gib,
                screen,
            ),
            None => crate::display::flipping::take_over(probe, engine, plane, port.below_4_gib),
        },
    };
    match taken {
        Ok(()) => abi::Outcome::bound(),
        Err(super::ProbeError::Refused(reason)) => abi::Outcome::refused(reason),
        Err(super::ProbeError::Absent) => abi::Outcome::refused("the display is not there"),
    }
}

#[cfg(any(test, target_arch = "aarch64"))]
fn power_panel(
    probe: &mut dyn super::Probe,
    device: DeviceId,
) -> Option<super::qualcomm_pmic::Backlight> {
    let node = *probe.table().get(device)?;
    let Identity::DeviceTree { compatible, .. } = node.identity else {
        return None;
    };
    let first = compatible.split(|&byte| byte == 0).next()?;
    let start = node.regions().next()?.start;
    super::qualcomm_pmic::power_display_panel(probe, first, start)
}

#[cfg_attr(
    not(any(test, target_arch = "aarch64")),
    expect(
        unused_variables,
        reason = "only Snapdragon panels are powered by the kernel"
    )
)]
fn light_own_buffers(
    probe: &mut dyn super::Probe,
    device: DeviceId,
    engine: ModuleFlipEngine,
) -> Result<(), super::ProbeError> {
    use crate::display::flipping::{install_beside, install_flipping, own_buffers};
    let port = engine.port;
    let bytes = u64::from(port.stride) * u64::from(port.height);
    if port.stride < port.width * 4 || bytes == 0 {
        return Err(super::ProbeError::Refused(
            "the frame's rows are shorter than its width",
        ));
    }
    let buffers = own_buffers(probe, bytes, port.below_4_gib)?;
    #[cfg(any(test, target_arch = "aarch64"))]
    let backlight = match port.built_in {
        true => power_panel(probe, device),
        false => None,
    };
    if !(port.light)(port.context, buffers[0].address) {
        return Err(super::ProbeError::Refused(
            "the module could not light its display",
        ));
    }
    #[cfg(any(test, target_arch = "aarch64"))]
    if let Some(backlight) = backlight {
        backlight.light(&probe.deadline(0));
    }
    let size = (port.width, port.height, port.stride);
    match screen_label(&port.screen_name, port.built_in) {
        Some(screen) => install_beside(engine, size, buffers, screen),
        None => install_flipping(engine, size, buffers),
    }
}

fn screen_label(name: &[u8], built_in: bool) -> Option<(&str, crate::display::ScreenKind)> {
    use crate::display::ScreenKind;
    let kind = match built_in {
        true => ScreenKind::BuiltIn,
        false => ScreenKind::External,
    };
    Some((abi::text(name), kind)).filter(|(name, _)| !name.is_empty())
}

struct ModulePipe {
    port: abi::ConnectorPort,
    pipe: usize,
}

impl eggos_drivers::gpu::late_output::LateEngine for ModulePipe {
    fn flip(&mut self, address: u64) {
        (self.port.flip)(self.pipe, address);
    }

    fn flipped(&mut self) -> bool {
        (self.port.flipped)(self.pipe)
    }
}

impl Drop for ModulePipe {
    fn drop(&mut self) {
        (self.port.release)(self.pipe);
    }
}

struct ModuleOutput {
    port: abi::ConnectorPort,
}

impl eggos_drivers::gpu::late_output::LateOutput for ModuleOutput {
    fn sink_present(&mut self) -> bool {
        (self.port.sink_present)(self.port.context)
    }

    fn preferred_timing(
        &mut self,
        _keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> Option<eggos_drivers::edid::Timing> {
        let (mut width, mut height) = (0u32, 0u32);
        let answered = (self.port.preferred_size)(self.port.context, &mut width, &mut height);
        (answered && width != 0 && height != 0).then_some(eggos_drivers::edid::Timing {
            clock_khz: 0,
            width,
            height,
            horizontal_blank: 0,
            vertical_blank: 0,
            horizontal_sync_offset: 0,
            horizontal_sync_width: 0,
            vertical_sync_offset: 0,
            vertical_sync_width: 0,
            horizontal_sync_positive: false,
            vertical_sync_positive: false,
        })
    }

    fn light(
        &mut self,
        _timing: &eggos_drivers::edid::Timing,
        (address, stride): (u64, u32),
        _keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> Result<Box<dyn eggos_drivers::gpu::late_output::LateEngine>, &'static str> {
        match (self.port.light)(self.port.context, address, stride) {
            0 => Err("the module could not light its output"),
            pipe => Ok(Box::new(ModulePipe {
                port: self.port,
                pipe,
            })),
        }
    }

    fn darken(&mut self, _pause: &mut dyn FnMut(u32)) {
        (self.port.dark)(self.port.context);
    }

    fn keep_link(
        &mut self,
        _keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> bool {
        (self.port.keep_link)(self.port.context)
    }

    fn prefer_smaller(&mut self) -> bool {
        (self.port.prefer_smaller)(self.port.context)
    }

    fn below_4_gib(&self) -> bool {
        self.port.below_4_gib
    }

    fn stride_alignment(&self) -> u32 {
        self.port.stride_alignment
    }

    fn frame_memory(&mut self, bytes: u64) -> eggos_drivers::gpu::late_output::FrameMemory {
        use eggos_drivers::gpu::late_output::{FrameMemory, OwnFrame};
        let mut places = [abi::FramePlace::default(); 2];
        match (self.port.frames)(self.port.context, bytes, &mut places) {
            abi::FRAMES_KERNEL => FrameMemory::Kernel,
            abi::FRAMES_OWN => FrameMemory::Own(places.map(|place| OwnFrame {
                address: place.address,
                window: place.window,
            })),
            _ => FrameMemory::Full,
        }
    }
}

extern "C" fn probe_name_screen(
    _context: usize,
    name: *const [u8; abi::NAME_BYTES],
    built_in: bool,
) {
    // SAFETY: the module passes null or a name field valid for the call.
    let name = unsafe { name.as_ref() };
    if let Some((name, kind)) = name.and_then(|name| screen_label(name, built_in)) {
        crate::display::name_main_screen(name, kind);
    }
}

extern "C" fn probe_register_connector(context: usize, port: *const abi::ConnectorPort) -> bool {
    let context = context_of(context);
    let Some(probe) = context.probe.as_deref() else {
        return false;
    };
    if port.is_null() {
        return false;
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    let Some((name, kind)) = screen_label(&port.name, port.built_in) else {
        return false;
    };
    let output = Box::new(ModuleOutput { port });
    let connector = crate::display::late::LateConnector::new(name, kind, output, probe.deadline(0));
    crate::display::hot_plug::register(Box::new(connector), None);
    true
}

struct ModuleLink(abi::LinkPort);

impl crate::display::hot_plug::LinkKeeper for ModuleLink {
    fn keep(&mut self) -> bool {
        (self.0.keep)(self.0.context)
    }
}

extern "C" fn probe_register_link(context: usize, port: *const abi::LinkPort) -> bool {
    if context_of(context).probe.is_none() || port.is_null() {
        return false;
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    crate::display::hot_plug::look_after(Box::new(ModuleLink(port)));
    true
}

extern "C" fn probe_map_write_combining(context: usize, physical: u64, bytes: u64) -> usize {
    let context = context_of(context);
    let Some(probe) = context.probe.as_deref_mut() else {
        return 0;
    };
    let Some(end) = physical.checked_add(bytes) else {
        return 0;
    };
    probe
        .map_write_combining(PhysicalRange {
            start: physical,
            end,
        })
        .unwrap_or(0)
}

extern "C" fn probe_device_tree(context: usize, bytes: *mut usize) -> *const u8 {
    let context = context_of(context);
    let tree = context
        .probe
        .as_deref()
        .and_then(|probe| probe.device_tree());
    let Some(tree) = tree else {
        return core::ptr::null();
    };
    if !bytes.is_null() {
        // SAFETY: the module passed a writable `usize` for the length.
        unsafe { bytes.write(tree.len()) };
    }
    tree.as_ptr()
}

/// A framebuffer a module's device shows as it is written, as the kernel's display.
struct ModuleFramebuffer {
    pixels: *mut u32,
    mode: Mode,
}

// SAFETY: the pixels are mapped for good for this scanout alone; the display's lock serializes.
unsafe impl Send for ModuleFramebuffer {}

impl crate::display::Scanout for ModuleFramebuffer {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn pixels(&mut self) -> &mut [u32] {
        let count = self.mode.width as usize * self.mode.height as usize;
        // SAFETY: `pixels` maps `count` pixels for good, and `&mut self` makes the borrow unique.
        unsafe { core::slice::from_raw_parts_mut(self.pixels, count) }
    }

    fn flush(
        &mut self,
        rects: &[crate::display::Rect],
        _deadline: &mut super::Deadline,
    ) -> Result<usize, &'static str> {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        Ok(rects.len())
    }
}

extern "C" fn probe_install_framebuffer_display(
    context: usize,
    pixels: usize,
    width: u32,
    height: u32,
    stride: u32,
) -> abi::Outcome {
    let context = context_of(context);
    if context.probe.is_none() {
        return abi::Outcome::refused("a display is taken over only while the kernel boots");
    }
    if pixels == 0 || width == 0 || height == 0 || stride != width * 4 {
        return abi::Outcome::refused("the framebuffer's rows are not its width's");
    }
    let scanout = ModuleFramebuffer {
        pixels: pixels as *mut u32,
        mode: Mode::new(width, height),
    };
    match crate::display::install(scanout) {
        Ok(()) => abi::Outcome::bound(),
        Err(_) => abi::Outcome::refused("a display is already in use"),
    }
}

static DISPLAY_EVENTS: super::interrupts::DeviceEvents = super::interrupts::DeviceEvents::new();
static DISPLAY_INTERRUPTING: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static DISPLAY_FIRMWARE: SpinLock<Option<String>> = SpinLock::new(None);

extern "C" fn probe_connect_display_interrupt(context: usize) -> bool {
    let context = context_of(context);
    let Some(probe) = context.probe.as_deref_mut() else {
        return false;
    };
    let connected =
        super::message_interrupts::connect(probe, context.device, &DISPLAY_EVENTS).is_ok();
    DISPLAY_INTERRUPTING.store(connected, core::sync::atomic::Ordering::Release);
    connected
}

extern "C" fn deadline_keep_waiting(deadline: usize) -> bool {
    // SAFETY: `deadline` is the `Deadline` the flush below passes for the call, alive during it.
    let deadline = unsafe { &mut *(deadline as *mut super::Deadline) };
    deadline.keep_waiting()
}

/// A display a module drives whole, as the kernel's display.
struct ModuleScanout {
    port: abi::ScanoutPort,
    draws_pointer: bool,
    events: Option<&'static super::interrupts::DeviceEvents>,
    rects: Vec<abi::Rect>,
}

// SAFETY: the port's context is the module's display, which the display's lock alone uses.
unsafe impl Send for ModuleScanout {}

fn flushed(answer: i64) -> Result<usize, &'static str> {
    usize::try_from(answer).map_err(|_| "the display did not take the last frame in time")
}

impl ModuleScanout {
    fn take_rects(&mut self, rects: &[crate::display::Rect]) {
        self.rects.clear();
        self.rects.extend(rects.iter().map(|rect| abi::Rect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }));
    }
}

impl crate::display::Scanout for ModuleScanout {
    fn mode(&self) -> Mode {
        let (mut width, mut height) = (0u32, 0u32);
        (self.port.mode)(self.port.context, &mut width, &mut height);
        Mode::new(width, height)
    }

    fn pixels(&mut self) -> &mut [u32] {
        let mode = crate::display::Scanout::mode(self);
        let count = mode.width as usize * mode.height as usize;
        let pixels = (self.port.pixels)(self.port.context);
        if pixels.is_null() {
            return &mut [];
        }
        // SAFETY: the module's frame holds the mode's pixels; `&mut self` makes the borrow unique.
        unsafe { core::slice::from_raw_parts_mut(pixels, count) }
    }

    fn flush(
        &mut self,
        rects: &[crate::display::Rect],
        deadline: &mut super::Deadline,
    ) -> Result<usize, &'static str> {
        self.take_rects(rects);
        let answer = (self.port.flush)(
            self.port.context,
            self.rects.as_ptr(),
            self.rects.len(),
            deadline_keep_waiting,
            deadline as *mut super::Deadline as usize,
        );
        flushed(answer)
    }

    fn flush_events(&self) -> Option<&'static super::interrupts::DeviceEvents> {
        self.events
    }

    fn start_flush(&mut self, rects: &[crate::display::Rect]) -> Result<usize, &'static str> {
        self.take_rects(rects);
        let answer =
            (self.port.start_flush)(self.port.context, self.rects.as_ptr(), self.rects.len());
        flushed(answer)
    }

    fn finish_flush(&mut self) -> Result<Option<usize>, &'static str> {
        match (self.port.finish_flush)(self.port.context) {
            abi::FLUSH_PENDING => Ok(None),
            answer => flushed(answer).map(Some),
        }
    }

    fn sinks(&self) -> String {
        let mut text = alloc::vec![0u8; 1024];
        let written = (self.port.sinks)(self.port.context, text.as_mut_ptr(), text.len());
        text.truncate(written.min(1024));
        String::from_utf8(text).unwrap_or_default()
    }

    fn load_firmware(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        match (self.port.load_firmware)(self.port.context, bytes.as_ptr(), bytes.len()) {
            true => Ok(()),
            false => Err("not display firmware for this device"),
        }
    }

    fn draws_pointer(&self) -> bool {
        self.draws_pointer
    }

    fn pointer_image(&mut self) -> Option<&mut [u32]> {
        let image = (self.port.pointer_image)(self.port.context);
        if image.is_null() {
            return None;
        }
        let side = eggos_drivers::desktop::CURSOR_SIDE as usize;
        // SAFETY: a module's pointer image holds 64 by 64 pixels for good; the borrow is unique.
        Some(unsafe { core::slice::from_raw_parts_mut(image, side * side) })
    }

    fn show_pointer(
        &mut self,
        hotspot: (u32, u32),
        at: (u32, u32),
        _deadline: &mut super::Deadline,
    ) -> Result<(), &'static str> {
        match (self.port.show_pointer)(self.port.context, hotspot.0, hotspot.1, at.0, at.1) {
            true => Ok(()),
            false => Err("the display could not show the pointer"),
        }
    }

    fn move_pointer(
        &mut self,
        at: (u32, u32),
        _deadline: &mut super::Deadline,
    ) -> Result<(), &'static str> {
        match (self.port.move_pointer)(self.port.context, at.0, at.1) {
            true => Ok(()),
            false => Err("the display could not move the pointer"),
        }
    }

    fn hide_pointer(&mut self, _deadline: &mut super::Deadline) -> Result<(), &'static str> {
        match (self.port.hide_pointer)(self.port.context) {
            true => Ok(()),
            false => Err("the display could not hide the pointer"),
        }
    }

    fn can_change_mode(&self) -> bool {
        self.port.can_change_mode
    }

    fn preferred_mode(&mut self, _deadline: &mut super::Deadline) -> Option<Mode> {
        let (mut width, mut height) = (0u32, 0u32);
        (self.port.preferred_mode)(self.port.context, &mut width, &mut height)
            .then(|| Mode::new(width, height))
    }

    fn change_mode(
        &mut self,
        mode: Mode,
        deadline: &mut super::Deadline,
    ) -> Result<(), &'static str> {
        let changed = (self.port.change_mode)(
            self.port.context,
            mode.width,
            mode.height,
            deadline_keep_waiting,
            deadline as *mut super::Deadline as usize,
        );
        match changed {
            true => Ok(()),
            false => Err("the display could not change to the mode"),
        }
    }
}

extern "C" fn probe_install_scanout(context: usize, port: *const abi::ScanoutPort) -> abi::Outcome {
    let context = context_of(context);
    if context.probe.is_none() {
        return abi::Outcome::refused("a display is taken over only while the kernel boots");
    }
    if port.is_null() {
        return abi::Outcome::refused("no display");
    }
    // SAFETY: the module passes a port valid for the call; it is copied.
    let port = unsafe { *port };
    let firmware = abi::text(&port.firmware);
    if !firmware.is_empty() {
        *DISPLAY_FIRMWARE.lock() = Some(String::from(firmware));
    }
    let interrupting = DISPLAY_INTERRUPTING.load(core::sync::atomic::Ordering::Acquire);
    let scanout = ModuleScanout {
        port,
        draws_pointer: !(port.pointer_image)(port.context).is_null(),
        events: interrupting.then_some(&DISPLAY_EVENTS),
        rects: Vec::new(),
    };
    match crate::display::install(scanout) {
        Ok(()) => abi::Outcome::bound(),
        Err(_) => abi::Outcome::refused("a display is already in use"),
    }
}

extern "C" fn probe_boot_framebuffer(
    context: usize,
    framebuffer: *mut abi::BootFramebuffer,
) -> bool {
    let context = context_of(context);
    let given = context
        .probe
        .as_deref()
        .and_then(|probe| probe.boot_framebuffer());
    let Some(given) = given.filter(|_| !framebuffer.is_null()) else {
        return false;
    };
    // SAFETY: the module passed a writable `BootFramebuffer` for the answer.
    unsafe {
        framebuffer.write(abi::BootFramebuffer {
            address: given.address,
            size: given.size,
            width: given.width,
            height: given.height,
            stride_pixels: given.stride_pixels,
            format: given.format,
        })
    };
    true
}

static HOST: SpinLock<Option<&'static Host>> = SpinLock::new(None);

/// The kernel's services to modules, made once.
pub(crate) fn host<P: Platform>() -> &'static Host {
    let mut kept = HOST.lock();
    if let Some(host) = *kept {
        return host;
    }
    *SERVICES.lock() = Some(Services {
        spawn: spawn_for::<P>,
        sleep: sleep_for::<P>,
        write_log: crate::console::write::<P>,
        ticks: P::clock_ticks,
        make_instructions_visible: P::make_instructions_visible,
        random: crate::random::fill::<P>,
        wall_seconds: wall_seconds_for::<P>,
        raise: raise_for::<P>,
        wait: wait_for::<P>,
        network_received: network_received_for::<P>,
        attach_wireless: attach_wireless_for::<P>,
    });
    let host: &'static Host = Box::leak(Box::new(Host {
        version: abi::VERSION,
        log: host_log,
        allocate: host_allocate,
        release: host_release,
        dma_allocate: host_dma_allocate,
        ticks: host_ticks,
        ticks_per_second: P::clock_frequency(),
        install_network: host_install_network,
        install_sound: host_install_sound,
        write_back: host_write_back,
        spawn: host_spawn,
        sleep: host_sleep,
        read_file: host_read_file,
        summary: host_summary,
        hand_over_scanout: host_hand_over_scanout,
        random: host_random,
        wall_seconds: host_wall_seconds,
        event_new: host_event_new,
        event_raised: host_event_raised,
        event_raise: host_event_raise,
        event_wait: host_event_wait,
        network_received: host_network_received,
        install_wireless: host_install_wireless,
        publish_wireless_status: host_publish_wireless_status,
        install_input: host_install_input,
        dma_release: host_dma_release,
        type_c_plug: host_type_c_plug,
        display_port_hot_plug: host_display_port_hot_plug,
        with_type_c_phys: host_with_type_c_phys,
        direct_map_offset: FRAMES
            .lock()
            .as_ref()
            .map_or(0, |frames| frames.physical_memory_offset()),
    }));
    *kept = Some(host);
    host
}

/// The modules linked so far.
static LOADED: SpinLock<Vec<(&'static str, &'static abi::Module)>> = SpinLock::new(Vec::new());

fn loaded(name: &str) -> Option<&'static abi::Module> {
    LOADED
        .lock()
        .iter()
        .find(|&&(module, _)| module == name)
        .map(|&(_, module)| module)
}

/// The module's object at `/usr/lib/eggos/modules/<name>.o` in the initramfs embedded in the
/// kernel, which can be read while the kernel boots.
fn member_named(archive: &'static [u8], wanted: &[u8]) -> Option<&'static [u8]> {
    crate::vfs::cpio::Members::of(archive)
        .filter_map(Result::ok)
        .find(|member| {
            let path = member.name.strip_prefix(b"./").unwrap_or(member.name);
            let path = path.strip_prefix(b"/").unwrap_or(path);
            path == wanted
        })
        .map(|member| member.data)
}

/// The object of module `name` at hand while the kernel boots: in the `MODULES.CPIO` the
/// loader read from the boot partition, or else in the embedded initramfs.
fn object_at_hand<P: Platform>(name: &str) -> Option<&'static [u8]> {
    let file = alloc::format!("{name}.o");
    let from_boot_partition = P::boot_file(eggos_hal::handoff::BootFile::Modules)
        .and_then(|archive| member_named(archive, file.as_bytes()));
    from_boot_partition.or_else(|| {
        let embedded = alloc::format!("{}/{file}", &MODULE_FOLDER[1..]);
        member_named(crate::vfs::initramfs::embedded(), embedded.as_bytes())
    })
}

/// The object of module `name` an installation can keep: at hand while booting, or else in the
/// `driver-modules` component, when the index's hash says it is the module.
fn keepable_object<P: Platform>(name: &str) -> Option<alloc::borrow::Cow<'static, [u8]>> {
    if let Some(object) = object_at_hand::<P>(name) {
        return Some(alloc::borrow::Cow::Borrowed(object));
    }
    let entry = modules()?.find(name)?;
    let path = alloc::format!("{MODULE_FOLDER}/{name}.o");
    let object = super::read_firmware(&path, LARGEST_MODULE)?;
    hash_matches(&entry, &object).then_some(alloc::borrow::Cow::Owned(object))
}

/// The driver modules this machine uses (linked, or wanted by a device and not yet at hand),
/// as the `newc` archive an installation keeps as its `MODULES.CPIO` (#221); `None` when it
/// uses none.
pub fn kept_archive<P: Platform>() -> Option<Vec<u8>> {
    let mut names: Vec<&'static str> = LOADED.lock().iter().map(|&(name, _)| name).collect();
    names.extend(NOTED.lock().wanted.iter().map(|wanted| wanted.module));
    names.sort_unstable();
    names.dedup();
    let files: Vec<(String, alloc::borrow::Cow<'static, [u8]>)> = names
        .into_iter()
        .filter_map(|name| Some((alloc::format!("{name}.o"), keepable_object::<P>(name)?)))
        .collect();
    if files.is_empty() {
        return None;
    }
    let members: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_ref()))
        .collect();
    Some(crate::vfs::cpio::archive_of(&members))
}

/// Links the modules whose objects are at hand (on the boot partition or in the embedded
/// initramfs) and offers them the unbound devices they take, during boot probing with the boot
/// probe at hand: such a module's driver maps windows and takes over a display as a built-in
/// one does. The devices whose modules are not at hand are noted for the thread [`start`] runs
/// once the file systems are mounted.
pub(super) fn load_at_boot<P: Platform>(probe: &mut super::BootProbe<'_, P>) {
    if modules().is_none_or(|index| index.is_empty()) {
        return;
    }
    let candidates: Vec<(DeviceId, ModuleEntry<'static>)> = probe
        .table
        .iter()
        .filter(|(_, node)| node.binding == Binding::Unbound)
        .filter_map(|(id, node)| Some((id, module_for(&node.identity)?)))
        .collect();
    let host = host::<P>();
    let ticks_per_second = P::clock_frequency();
    for (id, entry) in candidates {
        let at_hand = object_at_hand::<P>(entry.name).and_then(|object| {
            if let Some(module) = loaded(entry.name) {
                return Some(module);
            }
            let pages = reserve_pages::<P>(probe.memory, &entry)?;
            let linked = link(
                entry.name,
                object,
                host,
                (pages.run, pages.load, pages.bytes),
            );
            linked
                .map_err(|reason| FAILED.lock().push((entry.name, reason)))
                .ok()
        });
        let Some(module) = at_hand else {
            note_one::<P>(probe.table, probe.memory, id, &entry);
            continue;
        };
        let Some(node) = probe.table.get(id).copied() else {
            continue;
        };
        let binding = {
            let boot: &mut dyn super::Probe = &mut *probe;
            offer_node(
                module,
                host,
                (id, &node),
                [0; abi::MOST_REGIONS],
                ticks_per_second,
                Some(boot),
            )
        };
        if matches!(binding, Binding::Bound(_)) {
            SERVED.lock().push((id, entry.name));
        }
        if let Some(node) = probe.table.get_mut(id) {
            node.binding = binding;
        }
    }
}

/// Starts the thread that loads the wanted modules once the file systems are mounted; whether
/// any module is wanted.
pub fn start<P: Platform>() -> bool {
    let firmware = DISPLAY_FIRMWARE.lock().take();
    if let Some(path) = firmware {
        let _ = crate::thread::spawn::<P, _>(move || {
            let bytes = loop {
                if let Some(bytes) = super::read_firmware(&path, LARGEST_MODULE) {
                    break bytes;
                }
                crate::thread::sleep::<P>(FILE_RETRY);
            };
            let _ = crate::display::load_firmware(&bytes);
        });
    }
    if NOTED.lock().wanted.is_empty() {
        return false;
    }
    let host = host::<P>();
    crate::thread::spawn::<P, _>(move || {
        let names: Vec<&'static str> = {
            let noted = NOTED.lock();
            let mut names: Vec<&'static str> =
                noted.wanted.iter().map(|wanted| wanted.module).collect();
            names.sort_unstable();
            names.dedup();
            names
        };
        for name in names {
            let path = alloc::format!("{MODULE_FOLDER}/{name}.o");
            let object = loop {
                if let Some(object) = super::read_firmware(&path, LARGEST_MODULE) {
                    break object;
                }
                crate::thread::sleep::<P>(FILE_RETRY);
            };
            if let Err(reason) = load(name, &object, host, P::clock_frequency()) {
                FAILED.lock().push((name, reason));
            }
        }
    })
    .is_ok()
}

/// Whether `object`'s SHA-256 is the one the index holds for module `entry`.
pub fn hash_matches(entry: &ModuleEntry<'_>, object: &[u8]) -> bool {
    let digest = eggos_crypto::sha2::digest(eggos_crypto::HashAlgorithm::Sha256, object);
    eggos_crypto::constant_time::equal(digest.as_bytes(), entry.hash)
}

/// Checks `object` against the index, links it into its pages (the run alias, the load alias
/// and their bytes) and calls its entry; the module's descriptor.
fn link(
    name: &'static str,
    object: &[u8],
    host: &'static Host,
    (run, load, bytes): (usize, usize, u64),
) -> Result<&'static abi::Module, &'static str> {
    let entry = modules()
        .and_then(|index| index.find(name))
        .ok_or("the module is not in the index")?;
    if !hash_matches(&entry, object) {
        return Err("the module's hash is not the one this kernel was built with");
    }
    let plan = image::plan(object).map_err(|_| "the module is not a relocatable object")?;
    if plan.total_bytes > bytes || plan.executed_bytes != u64::from(entry.executed_bytes) {
        return Err("the module's layout is not the index's");
    }
    // SAFETY: the load alias maps the module's `bytes` for good, writable, unused until linked.
    let memory = unsafe { core::slice::from_raw_parts_mut(load as *mut u8, bytes as usize) };
    let entry_address = image::link(object, &plan, memory, run as u64, &mut |_| None, abi::ENTRY)
        .map_err(|_| "the module could not be linked")?;
    if let Some(services) = SERVICES.lock().as_ref() {
        (services.make_instructions_visible)(run, plan.executed_bytes as usize);
    }
    // SAFETY: a module's entry symbol is an `abi::Entry` inside its executed pages.
    let start: abi::Entry =
        unsafe { core::mem::transmute::<usize, abi::Entry>(entry_address as usize) };
    let module = start(host);
    if module.version != abi::VERSION {
        return Err("the module is for another interface version");
    }
    LOADED.lock().push((name, module));
    Ok(module)
}

fn load(
    name: &'static str,
    object: &[u8],
    host: &'static Host,
    ticks_per_second: u64,
) -> Result<(), &'static str> {
    let pages = {
        let noted = NOTED.lock();
        let pages = noted
            .pages
            .iter()
            .find(|pages| pages.module == name)
            .ok_or("no pages were kept for the module")?;
        (pages.run, pages.load, pages.bytes)
    };
    let module = match loaded(name) {
        Some(module) => module,
        None => link(name, object, host, pages)?,
    };
    let wanted: Vec<(DeviceId, [usize; abi::MOST_REGIONS])> = NOTED
        .lock()
        .wanted
        .iter()
        .filter(|wanted| wanted.module == name)
        .map(|wanted| (wanted.device, wanted.mapped))
        .collect();
    for (device, mapped) in wanted {
        offer(module, host, device, mapped, ticks_per_second, name);
    }
    Ok(())
}

fn device_of(node: &DeviceNode, mapped: &[usize; abi::MOST_REGIONS]) -> abi::Device {
    let mut regions = [abi::Region::default(); abi::MOST_REGIONS];
    let mut count = 0;
    for ((slot, region), &at) in regions.iter_mut().zip(node.regions()).zip(mapped) {
        *slot = abi::Region {
            physical: region.start,
            bytes: region.len(),
            mapped: at,
        };
        count += 1;
    }
    let mut identifier = [0u8; abi::IDENTIFIER_BYTES];
    let named: &[u8] = match node.identity {
        Identity::DeviceTree { compatible, .. } => {
            compatible.split(|&byte| byte == 0).next().unwrap_or(&[])
        }
        Identity::Acpi { ref hid, .. } => super::acpi_bus::text(hid),
        _ => &[],
    };
    let kept = named.len().min(abi::IDENTIFIER_BYTES);
    identifier[..kept].copy_from_slice(&named[..kept]);
    let (kind, vendor, device, class, subclass) = match node.identity {
        Identity::Pci(function) => (
            abi::DeviceKind::Pci,
            function.vendor_id,
            function.device_id,
            function.class,
            function.subclass,
        ),
        Identity::Acpi { .. } => (abi::DeviceKind::Acpi, 0, 0, 0, 0),
        _ => (abi::DeviceKind::DeviceTree, 0, 0, 0, 0),
    };
    abi::Device {
        kind,
        vendor,
        device,
        class,
        subclass,
        coherent: node.dma == DmaCoherence::Coherent,
        region_count: count,
        regions,
        identifier,
        pci_address: match node.identity {
            Identity::Pci(function) => {
                u32::from(function.address.bus) << 8
                    | u32::from(function.address.device) << 3
                    | u32::from(function.address.function)
            }
            _ => 0,
        },
    }
}

/// Offers `node` to each of `module`'s drivers until one takes it; the binding it ends with.
/// `probe` is the boot probe while the kernel boots, for the drivers' window mappings and
/// display take-over.
fn offer_node(
    module: &'static abi::Module,
    host: &'static Host,
    (id, node): (DeviceId, &DeviceNode),
    mapped: [usize; abi::MOST_REGIONS],
    ticks_per_second: u64,
    probe: Option<&mut dyn super::Probe>,
) -> Binding {
    let mut mapped = mapped;
    if let Some(probe) = probe {
        for (slot, region) in mapped.iter_mut().zip(node.regions()) {
            if *slot == 0 {
                *slot = probe.map_window(region).unwrap_or(0);
            }
        }
        return offer_with(
            module,
            host,
            (id, node),
            mapped,
            ticks_per_second,
            Some(probe),
        );
    }
    offer_with(module, host, (id, node), mapped, ticks_per_second, None)
}

fn offer_with(
    module: &'static abi::Module,
    host: &'static Host,
    (id, node): (DeviceId, &DeviceNode),
    mapped: [usize; abi::MOST_REGIONS],
    ticks_per_second: u64,
    probe: Option<&mut dyn super::Probe>,
) -> Binding {
    let device = device_of(node, &mapped);
    let address = match node.identity {
        Identity::Pci(function) => Some(function.address),
        _ => None,
    };
    let mut context = ProbeContext {
        config: super::interrupts::kept_configuration(),
        address,
        started: host_ticks(),
        ticks_per_millisecond: (ticks_per_second / 1000).max(1),
        probe,
        device: id,
    };
    let calls = abi::ProbeCalls {
        context: &mut context as *mut ProbeContext<'_> as usize,
        config_read: probe_config_read,
        config_write: probe_config_write,
        within: probe_within,
        map_window: probe_map_window,
        install_flipping_display: probe_install_flipping_display,
        map_write_combining: probe_map_write_combining,
        device_tree: probe_device_tree,
        install_framebuffer_display: probe_install_framebuffer_display,
        connect_display_interrupt: probe_connect_display_interrupt,
        install_scanout: probe_install_scanout,
        boot_framebuffer: probe_boot_framebuffer,
        i2c_target: probe_i2c_target,
        i2c_bus: probe_i2c_bus,
        bind_pin_interrupt: probe_bind_pin_interrupt,
        register_connector: probe_register_connector,
        name_screen: probe_name_screen,
        register_link: probe_register_link,
    };
    let mut binding = Binding::Unbound;
    *PROBING.lock() = address;
    for driver in module.drivers() {
        let outcome = (driver.probe)(host, &calls, &device);
        let driver_name = abi::text(&driver.name);
        match outcome.status {
            abi::Outcome::BOUND => {
                binding = Binding::Bound(driver_name);
                break;
            }
            abi::Outcome::ABSENT => continue,
            _ => {
                let reason = Box::leak(String::from(outcome.reason()).into_boxed_str());
                binding = Binding::Refused(driver_name, reason);
            }
        }
    }
    *PROBING.lock() = None;
    binding
}

fn offer(
    module: &'static abi::Module,
    host: &'static Host,
    id: DeviceId,
    mapped: [usize; abi::MOST_REGIONS],
    ticks_per_second: u64,
    name: &'static str,
) {
    let node = {
        let devices = DEVICES.lock();
        let Some(node) = devices.as_ref().and_then(|table| table.get(id)).copied() else {
            return;
        };
        node
    };
    if node.binding != Binding::Unbound {
        return;
    }
    let binding = offer_node(module, host, (id, &node), mapped, ticks_per_second, None);
    if matches!(binding, Binding::Bound(_)) {
        SERVED.lock().push((id, name));
    }
    if let Some(node) = DEVICES.lock().as_mut().and_then(|table| table.get_mut(id)) {
        node.binding = binding;
    }
}

/// The boot self-test of the module check (#221): every module at hand while booting
/// passes its hash check, and a copy with one bit flipped is refused before anything is linked.
pub fn tampered_objects_are_refused<P: Platform>() -> Result<(), &'static str> {
    let Some(index) = modules() else {
        return Err("the kernel's module index is damaged");
    };
    let host = host::<P>();
    for entry in index.entries() {
        let Some(object) = object_at_hand::<P>(entry.name) else {
            continue;
        };
        if !hash_matches(&entry, object) {
            return Err("a module at hand fails its own hash check");
        }
        let mut tampered = object.to_vec();
        let middle = tampered.len() / 2;
        tampered[middle] ^= 1;
        if hash_matches(&entry, &tampered) {
            return Err("a tampered module passed the hash check");
        }
        if link(entry.name, &tampered, host, (0, 0, 0)).is_ok() {
            return Err("a tampered module was linked");
        }
    }
    Ok(())
}

/// `/proc/driver/modules`: one line per module of the index, its name, whether it is
/// `loaded`, `wanted`, `failed` (with why) or `idle`, and its layout's bytes.
pub fn modules_text() -> Vec<u8> {
    let mut text = String::new();
    let served = SERVED.lock();
    let noted = NOTED.lock();
    let failed = FAILED.lock();
    for entry in modules().into_iter().flat_map(|index| index.entries()) {
        let state = match (
            served.iter().any(|&(_, module)| module == entry.name),
            failed.iter().find(|&&(module, _)| module == entry.name),
            noted
                .wanted
                .iter()
                .any(|wanted| wanted.module == entry.name),
        ) {
            (true, _, _) => String::from("loaded\t-"),
            (_, Some(&(_, reason)), _) => alloc::format!("failed\t{reason}"),
            (_, _, true) => String::from("wanted\t-"),
            _ => String::from("idle\t-"),
        };
        text.push_str(&alloc::format!(
            "{}\t{state}\t{}\n",
            entry.name,
            entry.layout_bytes
        ));
    }
    text.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use eggos_drivers::module::index::{HASH_BYTES, ModuleRecord, encode};

    #[test]
    fn an_object_whose_hash_is_not_the_index_s_is_refused() {
        let object = b"\x7fELF a module".to_vec();
        let digest = eggos_crypto::sha2::digest(eggos_crypto::HashAlgorithm::Sha256, &object);
        let mut hash = [0u8; HASH_BYTES];
        hash.copy_from_slice(digest.as_bytes());
        let bytes = encode(&[ModuleRecord {
            name: "ethernet",
            hash,
            layout_bytes: 0x1000,
            executed_bytes: 0x1000,
            matches: vec![ModuleMatch::PciClass {
                class: 2,
                subclass: 0,
            }],
        }]);
        let index = index::parse(&bytes).unwrap();
        let entry = index.find("ethernet").unwrap();
        assert!(hash_matches(&entry, &object));
        let mut tampered = object.clone();
        tampered[5] ^= 1;
        assert!(!hash_matches(&entry, &tampered));
    }

    #[test]
    fn module_matches_rank_as_the_built_in_drivers_do() {
        let ethernet = ModuleMatch::PciClass {
            class: 2,
            subclass: 0,
        };
        assert!(matches!(
            as_match(&ethernet),
            Match::PciClass {
                class: 2,
                subclass: 0
            }
        ));
    }
}
