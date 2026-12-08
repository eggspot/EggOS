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

use super::{Binding, DeviceId, DeviceNode, DmaCoherence, Identity, Match, DEVICES};
use crate::memory::{FRAMES, Memory};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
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

/// Notes every unbound device of the table a module takes, maps its registers and the pages
/// of each module wanted. Runs at boot after the built-in drivers' probing, on the boot CPU
/// before any other starts; does nothing for a kernel built without modules.
pub fn note_wanted<P: Platform>(table: &super::DeviceTable, memory: &mut Memory<P>) {
    if modules().is_none_or(|index| index.is_empty()) {
        return;
    }
    let mut noted = NOTED.lock();
    for (id, node) in table.iter() {
        if node.binding != Binding::Unbound {
            continue;
        }
        let Some(entry) = module_for(&node.identity) else {
            continue;
        };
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
            continue;
        }
        if let Some(pages) = reserve_pages::<P>(memory, &entry) {
            noted.pages.push(pages);
        }
    }
}

fn reserve_pages<P: Platform>(
    memory: &mut Memory<P>,
    entry: &ModuleEntry<'static>,
) -> Option<Pages> {
    let bytes = u64::from(entry.layout_bytes).next_multiple_of(FRAME_BYTES);
    let executed = u64::from(entry.executed_bytes).next_multiple_of(FRAME_BYTES).min(bytes);
    let frames = bytes / FRAME_BYTES;
    let order = frames.next_power_of_two().trailing_zeros();
    let physical = FRAMES.lock().as_mut()?.allocate_contiguous(order)?;
    let run = super::window::map_pieces_as::<P>(
        memory,
        &[
            (physical, executed, Attributes::TEXT),
            (physical + executed, bytes - executed, Attributes::READ_WRITE),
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
    write_log: fn(&[u8]),
    ticks: fn() -> u64,
    make_instructions_visible: fn(usize, usize),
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
    };
    core::mem::forget(region);
    // SAFETY: the module passed a writable `DmaBlock` for the answer.
    unsafe { block.write(given) };
    true
}

extern "C" fn host_ticks() -> u64 {
    SERVICES
        .lock()
        .as_ref()
        .map_or(0, |services| (services.ticks)())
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

struct ProbeContext {
    config: Option<&'static dyn ConfigSpace>,
    address: Option<eggos_drivers::pci::Address>,
    started: u64,
    ticks_per_millisecond: u64,
}

extern "C" fn probe_config_read(context: usize, offset: u16) -> u32 {
    // SAFETY: `context` is the `ProbeContext` the kernel made for this probe, alive during it.
    let context = unsafe { &*(context as *const ProbeContext) };
    match (context.config, context.address) {
        (Some(config), Some(address)) => config.read32(address, offset & !3),
        _ => u32::MAX,
    }
}

extern "C" fn probe_config_write(context: usize, offset: u16, value: u32) {
    // SAFETY: as for reads.
    let context = unsafe { &*(context as *const ProbeContext) };
    if let (Some(config), Some(address)) = (context.config, context.address) {
        config.write32(address, offset & !3, value);
    }
}

extern "C" fn probe_within(context: usize, milliseconds: u64) -> bool {
    // SAFETY: as for reads.
    let context = unsafe { &*(context as *const ProbeContext) };
    let elapsed = host_ticks().saturating_sub(context.started);
    elapsed < milliseconds.saturating_mul(context.ticks_per_millisecond)
}

/// Starts the thread that loads the wanted modules once the file systems are mounted; whether
/// any module is wanted.
pub fn start<P: Platform>() -> bool {
    if NOTED.lock().wanted.is_empty() {
        return false;
    }
    *SERVICES.lock() = Some(Services {
        write_log: crate::console::write::<P>,
        ticks: P::clock_ticks,
        make_instructions_visible: P::make_instructions_visible,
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
    }));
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

fn load(
    name: &'static str,
    object: &[u8],
    host: &'static Host,
    ticks_per_second: u64,
) -> Result<(), &'static str> {
    let entry = modules()
        .and_then(|index| index.find(name))
        .ok_or("the module is not in the index")?;
    if !hash_matches(&entry, object) {
        return Err("the module's hash is not the one this kernel was built with");
    }
    let plan = image::plan(object).map_err(|_| "the module is not a relocatable object")?;
    let (run, load, bytes) = {
        let noted = NOTED.lock();
        let pages = noted
            .pages
            .iter()
            .find(|pages| pages.module == name)
            .ok_or("no pages were kept for the module")?;
        (pages.run, pages.load, pages.bytes)
    };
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
    }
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
    let device = device_of(&node, &mapped);
    let address = match node.identity {
        Identity::Pci(function) => Some(function.address),
        _ => None,
    };
    let context = ProbeContext {
        config: super::interrupts::kept_configuration(),
        address,
        started: host_ticks(),
        ticks_per_millisecond: (ticks_per_second / 1000).max(1),
    };
    let calls = abi::ProbeCalls {
        context: &context as *const ProbeContext as usize,
        config_read: probe_config_read,
        config_write: probe_config_write,
        within: probe_within,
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
    if matches!(binding, Binding::Bound(_)) {
        SERVED.lock().push((id, name));
    }
    if let Some(node) = DEVICES
        .lock()
        .as_mut()
        .and_then(|table| table.get_mut(id))
    {
        node.binding = binding;
    }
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
            noted.wanted.iter().any(|wanted| wanted.module == entry.name),
        ) {
            (true, _, _) => String::from("loaded\t-"),
            (_, Some(&(_, reason)), _) => alloc::format!("failed\t{reason}"),
            (_, _, true) => String::from("wanted\t-"),
            _ => String::from("idle\t-"),
        };
        text.push_str(&alloc::format!(
            "{}\t{state}\t{}\n",
            entry.name, entry.layout_bytes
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
