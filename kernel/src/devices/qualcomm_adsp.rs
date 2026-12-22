//! The audio DSP (ADSP) of Snapdragon laptops (#230: the SC8280XP and the Snapdragon X's
//! X1E80100), started for the PMIC GLINK services its firmware runs. At probe the driver maps
//! the ADSP's memory, SMEM and its hardware mutex, the GLINK doorbell, the command database
//! and the application processor's RSC, and notes which DisplayPort PHY each USB-C connector
//! leads to. Once the file systems are mounted a thread votes the ADSP's power rails up through
//! RPMh, loads its signed firmware (the device tree image first where there is one) and has
//! TrustZone check and start it, then opens GLINK over SMEM and serves `PMIC_RTR_ADSP_APPS`:
//! each USB-C port's orientation, DisplayPort lanes and hot-plug, which the DisplayPort output
//! takes over the firmware's guess, and the battery's charge and line power, which go into the
//! machine's power state beside the other power sources.
//!
//! The thread sleeps until the ADSP interrupts it (#235): the GLINK edge's and SMP2P's signals
//! arrive through the IPCC, whose own interrupt takes and clears them, or straight from the GIC;
//! RPMh's votes wait on the RSC's completion interrupt. Over SMP2P the ADSP says it is ready and
//! that it took over its power votes, which then drop to their lowest corner; when it says it
//! crashed, the driver reads why from SMEM, asks it to stop, has TrustZone shut it down, frees
//! the SMEM mutex it may hold and starts it again. UCSI over the same channel reports each
//! USB-C connector's partner, data role and power role.
//!
//! The MSM8996's ADSP (#238) is started, watched and restarted the same way, its core rail
//! voted up through the RPM. Its firmware has no PMIC services; it plays the sound, over SMD
//! (`qualcomm_adsp_audio`).

use super::dma::DmaRegion;
use super::interrupts::{self, DeviceEvents, Handler};
use super::qualcomm_adsp_audio::{self, AudioPlace};
use super::qualcomm_pmic::{self, Rails, SMEM_COMPATIBLE, mailbox, rails, shared_memory};
use super::{Deadline, DeviceId, DriverDescriptor, Identity, Match, Probe, ProbeError, ProbePass};
use crate::sync::SpinLock;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::time::Duration;
use eggos_drivers::device_tree::{self, Tree};
use eggos_drivers::dma::DmaMemory;
use eggos_drivers::gpu::qualcomm_qmp_dp::TypeCPlug;
use eggos_drivers::io::Mmio;
use eggos_drivers::qualcomm::glink::{self, Event, Glink, Mailbox};
use eggos_drivers::qualcomm::pmic_glink::{self, PortReport, Report};
use eggos_drivers::qualcomm::rpmh;
use eggos_drivers::qualcomm::scm::{Scm, SecureMonitor};
use eggos_drivers::qualcomm::smd::SmdEdge;
use eggos_drivers::qualcomm::smem::{self, HardwareMutex, Smem};
use eggos_drivers::qualcomm::smp2p::{self, Smp2p, q6};
use eggos_drivers::qualcomm::ucsi_glink::{ConnectorStatus, Ucsi};
use eggos_drivers::qualcomm::{ADSP_COMPATIBLE, ADSP_RAILS, MSM8996_ADSP, mdt};
use eggos_hal::fdt::InterruptSpecifier;
use eggos_hal::{DeviceLine, PhysicalRange, Platform, fdt};

pub static QUALCOMM_ADSP_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "qualcomm-adsp",
    pass: ProbePass::Device,
    matches: &[
        Match::Compatible(ADSP_COMPATIBLE[0].0),
        Match::Compatible(ADSP_COMPATIBLE[1].0),
        Match::Compatible(ADSP_COMPATIBLE[2].0),
    ],
    probe,
};

const FIRMWARE_FOLDER: &str = "/usr/lib/firmware";
const DEFAULT_FIRMWARE: [&str; 2] = ["adsp.mdt", "adsp_dtb.mdt"];
const LARGEST_FIRMWARE: u64 = 128 << 20;
const FIRMWARE_RETRY: Duration = Duration::from_secs(10);
const VOTE_TIMEOUT_MS: u64 = 100;
const LOCK_TIMEOUT_MS: u64 = 1000;
const PARTITION_TRIES: u32 = 50;
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const NAP: Duration = Duration::from_millis(1);
const STATUS_EVERY_POLLS: u32 = 600;
const STATUS_EVERY_MS: u64 = 30_000;
const STOP_TIMEOUT_MS: u64 = 5_000;
const CRASH_REASON_ITEM: u16 = 423;
const CRASH_REASON_BYTES: usize = 64;
const SMP2P_COMPATIBLE: &[u8] = b"qcom,smp2p";
const RSC_COMPATIBLE: &[u8] = b"qcom,rpmh-rsc";
const IPCC_REGISTER_BYTES: usize = 0x40;
const LOCK_TRIES: u32 = 1000;
const FIRST_BATTERY: u32 = 0;

struct Carveout {
    start: u64,
    bytes: usize,
    virt: usize,
}

struct Image {
    peripheral: u32,
    path: String,
    carveout: Carveout,
}

struct Smp2pPlace {
    smem: Smem<Mmio>,
    items: (u16, u16),
    hosts: (u16, u16),
    mailbox: Mailbox<Mmio>,
}

enum Services {
    PmicOverGlink,
    AudioOverSmd(AudioPlace),
}

struct Found {
    services: Services,
    images: Vec<Image>,
    rails: Option<Rails>,
    smem: Smem<Mmio>,
    mutex: Option<(HardwareMutex<Mmio>, usize)>,
    remote: u16,
    mailbox: Mailbox<Mmio>,
    smp2p: Option<Smp2pPlace>,
}

struct Port {
    number: u8,
    phy_start: u64,
    plug: Option<TypeCPlug>,
    reversed: Option<bool>,
    hot_plug: bool,
    status: Option<ConnectorStatus>,
}

static FOUND: SpinLock<Option<Found>> = SpinLock::new(None);
static PORTS: SpinLock<Vec<Port>> = SpinLock::new(Vec::new());
static STATUS: SpinLock<&'static str> = SpinLock::new("no ADSP");
static HOT_PLUG_EVENTS: AtomicU32 = AtomicU32::new(0);
pub(super) static ADSP_EVENTS: DeviceEvents = DeviceEvents::new();
static RSC_EVENTS: DeviceEvents = DeviceEvents::new();
static ADSP_INTERRUPTS: AtomicBool = AtomicBool::new(false);
static RSC_INTERRUPT: AtomicBool = AtomicBool::new(false);
static CONNECTOR_WATCHER: SpinLock<Option<&'static DeviceEvents>> = SpinLock::new(None);
static LAST_CRASH: SpinLock<String> = SpinLock::new(String::new());

pub(super) fn set_status(words: &'static str) {
    *STATUS.lock() = words;
}

/// What the ADSP reached.
pub fn status() -> &'static str {
    *STATUS.lock()
}

/// The plug the ADSP's port manager reported on the USB-C port whose DisplayPort PHY's
/// registers start at `phy_start`, when it reported one.
pub fn type_c_plug(phy_start: u64) -> Option<TypeCPlug> {
    PORTS
        .lock()
        .iter()
        .find(|port| port.phy_start == phy_start)
        .and_then(|port| port.plug)
}

/// Whether a DisplayPort sink asserts hot-plug on the USB-C port whose DisplayPort PHY's
/// registers start at `phy_start` (#231), when that port is one the ADSP reports.
pub fn display_port_hot_plug(phy_start: u64) -> Option<bool> {
    PORTS
        .lock()
        .iter()
        .find(|port| port.phy_start == phy_start)
        .map(|port| port.hot_plug)
}

/// A USB-C connector as the ADSP last reported it: UCSI's status, whether the plug is reversed
/// and how many lanes DisplayPort has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Connector {
    pub status: Option<ConnectorStatus>,
    pub reversed: Option<bool>,
    pub display_port_lanes: Option<u32>,
}

/// The USB-C connector behind the PHY whose registers start at `phy_start` (#239), when the
/// ADSP serves it.
pub fn connector(phy_start: u64) -> Option<Connector> {
    PORTS
        .lock()
        .iter()
        .find(|port| port.phy_start == phy_start)
        .map(|port| Connector {
            status: port.status,
            reversed: port.reversed,
            display_port_lanes: port.plug.map(|plug| plug.lanes),
        })
}

/// Has `events` raised each time a connector's state changes.
pub fn watch_connectors(events: &'static DeviceEvents) {
    *CONNECTOR_WATCHER.lock() = Some(events);
}

fn connectors_changed<P: Platform>() {
    let watcher = *CONNECTOR_WATCHER.lock();
    if let Some(events) = watcher {
        events.raise::<P>();
    }
}

/// Why the ADSP last crashed, as its firmware wrote it in SMEM; empty when it has not.
pub fn last_crash() -> String {
    LAST_CRASH.lock().clone()
}

/// Each USB-C connector's state as UCSI last reported it: the port number and its status.
pub fn type_c_ports() -> Vec<(u8, ConnectorStatus)> {
    PORTS
        .lock()
        .iter()
        .filter_map(|port| Some((port.number, port.status?)))
        .collect()
}

/// How many times a DisplayPort sink was plugged, unplugged or raised a hot-plug interrupt on
/// a USB-C port: what a display driver watches to light a screen again.
pub fn hot_plug_events() -> u32 {
    HOT_PLUG_EVENTS.load(Ordering::Acquire)
}

fn refused(words: &'static str) -> ProbeError {
    ProbeError::Refused(words)
}

pub(super) fn map(probe: &mut dyn Probe, (start, bytes): (u64, u64)) -> Result<Mmio, ProbeError> {
    let virt = probe.map_window(PhysicalRange::from_start_length(start, bytes))?;
    // SAFETY: `map_window` mapped the block as device memory for good, for this driver alone.
    Ok(unsafe { Mmio::new(virt, bytes as usize) })
}

fn strings(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    value
        .split(|&byte| byte == 0)
        .filter(|entry| !entry.is_empty())
}

fn carveouts(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>, node: usize) -> Vec<Carveout> {
    let Some(regions) = tree.property(node, b"memory-region") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for index in 0..regions.len() / 4 {
        let Some((start, bytes)) = device_tree::cell(regions, index)
            .and_then(|phandle| tree.with_phandle(phandle))
            .and_then(|region| tree.registers(region))
        else {
            break;
        };
        let range = PhysicalRange::from_start_length(start, bytes);
        let Ok(virt) = probe.map_write_combining(range) else {
            break;
        };
        found.push(Carveout {
            start,
            bytes: bytes as usize,
            virt,
        });
    }
    found
}

fn images(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    node: usize,
    (peripheral, dtb_peripheral): (u32, u32),
) -> Result<Vec<Image>, ProbeError> {
    let mut regions = carveouts(probe, tree, node).into_iter();
    let names: Vec<String> = match tree.property(node, b"firmware-name") {
        Some(value) => strings(value)
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .collect(),
        None => DEFAULT_FIRMWARE
            .iter()
            .map(|&name| String::from(name))
            .collect(),
    };
    let main = regions
        .next()
        .ok_or(refused("the ADSP has no memory region"))?;
    let path = |index: usize| alloc::format!("{FIRMWARE_FOLDER}/{}", names[index]);
    let mut found = Vec::new();
    if dtb_peripheral != 0
        && names.len() > 1
        && let Some(carveout) = regions.next()
    {
        found.push(Image {
            peripheral: dtb_peripheral,
            path: path(1),
            carveout,
        });
    }
    found.push(Image {
        peripheral,
        path: path(0),
        carveout: main,
    });
    Ok(found)
}

fn hardware_mutex(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
) -> Option<(HardwareMutex<Mmio>, usize)> {
    let smem_node = tree.compatible(SMEM_COMPATIBLE)?;
    let hwlocks = tree.property(smem_node, b"hwlocks")?;
    let node = tree.with_phandle(device_tree::cell(hwlocks, 0)?)?;
    let lock = device_tree::cell(hwlocks, 1).map_or(smem::DEFAULT_LOCK, |lock| lock as usize);
    let &(_, first, stride) = smem::MUTEX_LAYOUTS
        .iter()
        .find(|(compatible, _, _)| device_tree::is_compatible(tree, node, compatible))?;
    let regs = map(probe, tree.registers(node)?).ok()?;
    Some((
        HardwareMutex {
            regs,
            first,
            stride,
        },
        lock,
    ))
}

fn note_ports(tree: &fdt::Fdt<'static>) {
    let Some(services) = tree.compatible(pmic_glink::COMPATIBLE) else {
        return;
    };
    let mut ports = PORTS.lock();
    ports.clear();
    for number in 0..u8::MAX {
        let name = alloc::format!("connector@{number}");
        let Some(connector) = tree.child(services, name.as_bytes()) else {
            if number > 0 {
                break;
            }
            continue;
        };
        let Some((phy_start, _)) =
            pmic_glink::connector_phy(tree, connector).and_then(|phy| tree.registers(phy))
        else {
            continue;
        };
        ports.push(Port {
            number,
            phy_start,
            plug: None,
            reversed: None,
            hot_plug: false,
            status: None,
        });
    }
}

pub(super) fn node_ordinal(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    id: DeviceId,
) -> Option<usize> {
    let Identity::DeviceTree { name, .. } = probe.table().get(id)?.identity else {
        return None;
    };
    tree.nodes()
        .map_while(Result::ok)
        .position(|node| node.enabled && node.name == name)
}

fn probe(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let blob = probe.device_tree().ok_or(refused("no device tree"))?;
    let tree = fdt::Fdt::new(blob).map_err(|_| refused("the device tree is damaged"))?;
    let node = node_ordinal(probe, &tree, id).ok_or(refused("no ADSP in the device tree"))?;
    let (_, peripheral, dtb_peripheral) = ADSP_COMPATIBLE
        .iter()
        .find(|(compatible, _, _)| device_tree::is_compatible(&tree, node, compatible))
        .copied()
        .ok_or(refused("not an ADSP this driver knows"))?;
    let plays_sound = device_tree::is_compatible(&tree, node, MSM8996_ADSP);
    let edge = match plays_sound {
        true => tree.child(node, b"smd-edge"),
        false => tree.child(node, b"glink-edge"),
    }
    .ok_or(refused("the ADSP has no edge to talk over"))?;
    let number_of = |name: &[u8]| {
        tree.property(edge, name)
            .and_then(|value| device_tree::cell(value, 0))
    };
    let remote = number_of(b"qcom,remote-pid")
        .ok_or(refused("the ADSP's edge names no remote processor"))? as u16;
    let services = match plays_sound {
        true => {
            let number =
                number_of(b"qcom,smd-edge").ok_or(refused("the ADSP's SMD edge has no number"))?;
            let edge = SmdEdge {
                number,
                remote: Some(remote),
            };
            qualcomm_pmic::open_smd_rails(probe, &tree);
            Services::AudioOverSmd(qualcomm_adsp_audio::place(probe, &tree, edge).map_err(refused)?)
        }
        false => Services::PmicOverGlink,
    };
    let found = Found {
        services,
        images: images(probe, &tree, node, (peripheral, dtb_peripheral))?,
        rails: rails(probe, &tree),
        smem: shared_memory(probe, &tree).map_err(refused)?,
        mutex: hardware_mutex(probe, &tree),
        remote,
        mailbox: mailbox(probe, &tree, edge).map_err(refused)?,
        smp2p: None,
    };
    let smp2p_ordinal = smp2p_node(&tree, remote);
    let found = Found {
        smp2p: smp2p_ordinal.and_then(|node| smp2p_place(probe, &tree, node, remote)),
        ..found
    };
    let interrupting = connect_adsp_interrupts(probe, &tree, [Some(edge), smp2p_ordinal]);
    ADSP_INTERRUPTS.store(interrupting, Ordering::Release);
    RSC_INTERRUPT.store(connect_rsc_interrupt(probe, &tree), Ordering::Release);
    note_ports(&tree);
    *FOUND.lock() = Some(found);
    set_status("waiting for the ADSP firmware");
    Ok(())
}

fn smp2p_node(tree: &fdt::Fdt<'static>, remote: u16) -> Option<usize> {
    tree.nodes()
        .map_while(Result::ok)
        .enumerate()
        .find(|(ordinal, node)| {
            let remote_pid = tree
                .property(*ordinal, b"qcom,remote-pid")
                .and_then(|value| device_tree::cell(value, 0));
            node.enabled
                && node.is_compatible(SMP2P_COMPATIBLE)
                && remote_pid == Some(u32::from(remote))
        })
        .map(|(ordinal, _)| ordinal)
}

fn smp2p_place(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    node: usize,
    remote: u16,
) -> Option<Smp2pPlace> {
    let items = tree.property(node, b"qcom,smem")?;
    let local = tree
        .property(node, b"qcom,local-pid")
        .and_then(|value| device_tree::cell(value, 0))
        .unwrap_or(0) as u16;
    Some(Smp2pPlace {
        smem: shared_memory(probe, tree).ok()?,
        items: (
            device_tree::cell(items, 0)? as u16,
            device_tree::cell(items, 1)? as u16,
        ),
        hosts: (local, remote),
        mailbox: mailbox(probe, tree, node).ok()?,
    })
}

pub(super) fn interrupt_of(
    tree: &fdt::Fdt<'static>,
    node: usize,
    index: usize,
) -> Option<InterruptSpecifier> {
    let cells_of = |phandle: u32| {
        tree.with_phandle(phandle)
            .and_then(|parent| tree.property(parent, b"#interrupt-cells"))
            .and_then(|value| device_tree::cell(value, 0))
    };
    tree.nodes()
        .map_while(Result::ok)
        .nth(node)?
        .interrupt_specifiers(cells_of)
        .nth(index)
}

fn acknowledge_nothing(_: usize) {}

fn acknowledge_ipcc(context: usize) {
    // SAFETY: `context` is the IPCC's register window, which probe mapped for good.
    let regs = unsafe { Mmio::new(context, IPCC_REGISTER_BYTES) };
    glink::take_ipcc_signals(&regs);
}

pub(super) fn connect_line(
    probe: &mut dyn Probe,
    line: DeviceLine,
    (acknowledge, context): (fn(usize), usize),
    events: &'static DeviceEvents,
) -> bool {
    let handler = Handler {
        acknowledge,
        context,
        events,
    };
    match interrupts::connect(line, handler) {
        Ok(()) => {
            probe.interrupt_connected(line);
            true
        }
        Err(_) => {
            probe.release_interrupt(line);
            false
        }
    }
}

fn connect_adsp_interrupts(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    nodes: [Option<usize>; 2],
) -> bool {
    let mut ipcc: Option<(usize, usize)> = None;
    let mut connected = false;
    for node in nodes.into_iter().flatten() {
        let Some(specifier) = interrupt_of(tree, node, 0) else {
            continue;
        };
        let controller = tree.with_phandle(specifier.controller);
        let through_ipcc = controller.is_some_and(|controller| {
            device_tree::is_compatible(tree, controller, glink::IPCC_COMPATIBLE)
        });
        match (through_ipcc, controller) {
            (true, Some(controller)) => {
                let window = match ipcc {
                    Some((_, window)) => Some(window),
                    None => tree.registers(controller).and_then(|(start, bytes)| {
                        probe
                            .map_window(PhysicalRange::from_start_length(start, bytes))
                            .ok()
                    }),
                };
                let Some(window) = window else {
                    continue;
                };
                // SAFETY: `window` maps the IPCC's registers as device memory for good.
                let regs = unsafe { Mmio::new(window, IPCC_REGISTER_BYTES) };
                glink::enable_ipcc_signal(&regs, specifier.cells[0], specifier.cells[1]);
                ipcc = Some((controller, window));
            }
            _ => {
                if let Ok(line) = probe.route_interrupt(&specifier) {
                    connected |= connect_line(probe, line, (acknowledge_nothing, 0), &ADSP_EVENTS);
                }
            }
        }
    }
    if let Some((controller, window)) = ipcc
        && let Some(specifier) = interrupt_of(tree, controller, 0)
        && let Ok(line) = probe.route_interrupt(&specifier)
    {
        connected |= connect_line(probe, line, (acknowledge_ipcc, window), &ADSP_EVENTS);
    }
    connected
}

fn connect_rsc_interrupt(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>) -> bool {
    let Some(rsc) = tree.compatible(RSC_COMPATIBLE) else {
        return false;
    };
    let Some(drv) = tree
        .property(rsc, b"qcom,drv-id")
        .and_then(|value| device_tree::cell(value, 0))
    else {
        return false;
    };
    let Some(specifier) = interrupt_of(tree, rsc, drv as usize) else {
        return false;
    };
    let Ok(line) = probe.route_masked_interrupt(&specifier) else {
        return false;
    };
    RSC_EVENTS.set_masked_line(line);
    connect_line(probe, line, (acknowledge_nothing, 0), &RSC_EVENTS)
}

struct Monitor<P: Platform>(PhantomData<P>);

impl<P: Platform> SecureMonitor for Monitor<P> {
    fn call(&mut self, registers: [u64; 8]) -> [u64; 8] {
        // SAFETY: the PAS calls name only the metadata buffer and carveout this driver owns.
        unsafe { P::secure_monitor_call(registers) }.unwrap_or([u64::MAX; 8])
    }

    fn pause(&mut self, milliseconds: u32) {
        crate::thread::sleep::<P>(Duration::from_millis(milliseconds.into()));
    }
}

fn read_until_present<P: Platform>(path: &str) -> Vec<u8> {
    loop {
        if let Some(bytes) = super::read_firmware(path, LARGEST_FIRMWARE) {
            return bytes;
        }
        crate::thread::sleep::<P>(FIRMWARE_RETRY);
    }
}

fn authenticate_and_start<P: Platform>(
    scm: &mut Scm<Monitor<P>>,
    image: &Image,
    bytes: &[u8],
    metadata: u64,
    segment_file: &mut dyn FnMut(usize) -> Option<Vec<u8>>,
) -> Result<(), &'static str> {
    let layout = mdt::layout(bytes).map_err(|_| "the ADSP firmware has nothing to load")?;
    scm.pas_init_image(image.peripheral, metadata)
        .map_err(|_| "TrustZone refused the ADSP firmware's signature")?;
    if layout.relocatable {
        scm.pas_mem_setup(image.peripheral, image.carveout.start, layout.span())
            .map_err(|_| "TrustZone refused the ADSP memory")?;
    }
    // SAFETY: the carveout is mapped for this driver alone until TrustZone takes it below.
    let memory = unsafe {
        core::slice::from_raw_parts_mut(image.carveout.virt as *mut u8, image.carveout.bytes)
    };
    mdt::load(bytes, memory, image.carveout.start, segment_file)
        .map_err(|_| "the ADSP firmware does not fit its memory")?;
    scm.pas_auth_and_reset(image.peripheral)
        .map_err(|_| "TrustZone did not start the ADSP")
}

fn boot_image<P: Platform>(scm: &mut Scm<Monitor<P>>, image: &Image) -> Result<(), &'static str> {
    let bytes = read_until_present::<P>(&image.path);
    let mut segment_file = |index: usize| {
        mdt::segment_file_name(&image.path, index)
            .and_then(|name| super::read_firmware(&name, LARGEST_FIRMWARE))
    };
    let metadata = mdt::metadata(&bytes, &mut segment_file)
        .map_err(|_| "the ADSP firmware's headers are damaged")?;
    let region =
        DmaRegion::allocate(metadata.len()).map_err(|_| "no memory for the ADSP metadata")?;
    // SAFETY: the region is ours, holds `metadata.len()` bytes and nothing reads it yet.
    unsafe {
        core::ptr::copy_nonoverlapping(metadata.as_ptr(), region.as_mut_ptr(), metadata.len())
    };
    // SAFETY: the region is ours and `metadata.len()` bytes of it were just written.
    unsafe { eggos_hal::cache::write_back_for_device(region.as_mut_ptr(), metadata.len()) };
    let started = authenticate_and_start(scm, image, &bytes, region.physical(), &mut segment_file);
    // SAFETY: TrustZone is done with the metadata once the image was authenticated or refused.
    unsafe { region.free() };
    started
}

fn rsc_wait<P: Platform>(milliseconds: u64) -> impl FnMut() -> bool {
    let mut deadline = Deadline::after::<P>(milliseconds);
    let interrupting = RSC_INTERRUPT.load(Ordering::Acquire);
    let mut seen = RSC_EVENTS.raised();
    move || match interrupting {
        true => deadline.sleep_until_raised(&RSC_EVENTS, &mut seen),
        false => deadline.keep_waiting(),
    }
}

fn vote_rails<P: Platform>(rails: &Rails) {
    for rail in ADSP_RAILS {
        let mut wait = rsc_wait::<P>(VOTE_TIMEOUT_MS);
        if !rpmh::vote_highest_corner(&rails.database, &rails.rsc, rail, &mut wait) {
            set_status("RPMh did not take the ADSP's power vote");
        }
    }
}

fn drop_proxy_votes<P: Platform>(rails: &Rails) {
    for rail in ADSP_RAILS {
        let mut wait = rsc_wait::<P>(VOTE_TIMEOUT_MS);
        rpmh::vote_lowest_corner(&rails.database, &rails.rsc, rail, &mut wait);
    }
}

fn open_edge<P: Platform>(
    smem: Smem<Mmio>,
    mutex: &Option<(HardwareMutex<Mmio>, usize)>,
    remote: u16,
    mailbox: Mailbox<Mmio>,
) -> Result<Glink<Mmio, Mailbox<Mmio>>, &'static str> {
    let mut partition = None;
    for _ in 0..PARTITION_TRIES {
        partition = smem.partition(remote);
        if partition.is_some() {
            break;
        }
        crate::thread::sleep::<P>(POLL_INTERVAL);
    }
    let partition = partition.ok_or("SMEM has no partition shared with the ADSP")?;
    if let Some((mutex, lock)) = mutex {
        let mut deadline = Deadline::after::<P>(LOCK_TIMEOUT_MS);
        if !mutex.lock(*lock, &mut || deadline.keep_waiting()) {
            return Err("SMEM's hardware mutex stayed taken");
        }
    }
    let edge = Glink::new(smem, partition, mailbox);
    if let Some((mutex, lock)) = mutex {
        mutex.unlock(*lock);
    }
    edge.map_err(|_| "SMEM has no room for GLINK's rings")
}

fn record_port(report: &PortReport) {
    let mut ports = PORTS.lock();
    let Some(port) = ports.iter_mut().find(|port| port.number == report.port) else {
        return;
    };
    let hot_plug = report.display_port.is_some_and(|mode| mode.hot_plug);
    let interrupt = report.display_port.is_some_and(|mode| mode.hot_plug_irq);
    if hot_plug != port.hot_plug || interrupt {
        HOT_PLUG_EVENTS.fetch_add(1, Ordering::Release);
    }
    port.plug = report.plug();
    port.reversed = report.reversed;
    port.hot_plug = hot_plug;
}

fn answer<P: Platform>(message: &[u8], outgoing: &mut VecDeque<Vec<u8>>, full_charge: &mut u32) {
    match pmic_glink::parse(message) {
        Some(Report::Port(report)) => {
            record_port(&report);
            connectors_changed::<P>();
            outgoing.push_back(pmic_glink::acknowledge_port(report.port).to_vec());
        }
        Some(Report::BatteryFull(full)) => {
            *full_charge = full;
            outgoing.push_back(pmic_glink::battery_status_request(FIRST_BATTERY).to_vec());
        }
        Some(Report::BatteryStatus(status)) => {
            if let Some(percent) = status.percent(*full_charge) {
                super::acpi_namespace::publish_battery::<P>(
                    percent,
                    status.charging,
                    status.line_power,
                );
            }
        }
        Some(Report::BatteryChanged) => {
            outgoing.push_back(pmic_glink::battery_status_request(FIRST_BATTERY).to_vec());
        }
        _ => {}
    }
}

fn record_connectors(ucsi: &Ucsi) {
    let mut ports = PORTS.lock();
    for (index, status) in ucsi.statuses.iter().enumerate() {
        let Some(status) = status else {
            continue;
        };
        if let Some(port) = ports
            .iter_mut()
            .find(|port| usize::from(port.number) == index)
        {
            port.status = Some(*status);
        }
    }
}

pub(super) struct Signals {
    smp2p: Option<Smp2p<Mmio, Mailbox<Mmio>>>,
    stop_entry: Option<usize>,
    handed_over: bool,
}

impl Signals {
    fn new(
        place: Option<Smp2pPlace>,
        mutex: &Option<(HardwareMutex<Mmio>, usize)>,
        remote: u16,
    ) -> Self {
        let smp2p = place.and_then(|place| {
            let partition = place.smem.partition(remote)?;
            if let Some((mutex, lock)) = mutex {
                let mut tries = 0u32;
                if !mutex.lock(*lock, &mut || {
                    tries += 1;
                    tries < LOCK_TRIES
                }) {
                    return None;
                }
            }
            let made = Smp2p::new(
                place.smem,
                partition,
                place.items,
                place.hosts,
                place.mailbox,
            );
            if let Some((mutex, lock)) = mutex {
                mutex.unlock(*lock);
            }
            made.ok()
        });
        let mut signals = Self {
            smp2p,
            stop_entry: None,
            handed_over: false,
        };
        signals.stop_entry = signals
            .smp2p
            .as_mut()
            .and_then(|state| state.entry(smp2p::MASTER_KERNEL).ok());
        signals
    }

    fn remote(&self) -> u32 {
        self.smp2p
            .as_ref()
            .and_then(|smp2p| smp2p.inbound(smp2p::SLAVE_KERNEL))
            .unwrap_or(0)
    }

    /// Whether the ADSP said it crashed.
    pub(super) fn crashed(&self) -> bool {
        self.remote() & q6::FATAL != 0
    }

    fn set_stop(&mut self, stop: bool) {
        if let (Some(smp2p), Some(entry)) = (self.smp2p.as_mut(), self.stop_entry) {
            smp2p.update(entry, q6::STOP, if stop { q6::STOP } else { 0 });
        }
    }
}

/// How serving the ADSP ended: it crashed, the shared memory and the doorbell given back for
/// its next start, or it can't be served.
pub(super) enum Ended {
    Crashed(Smem<Mmio>, Mailbox<Mmio>),
    Failed,
}

/// Sleeps until the ADSP signals or, where it does not interrupt, for a moment: whether
/// `deadline` was still ahead.
pub(super) fn nap<P: Platform>(deadline: &mut Deadline, seen: &mut u64) -> bool {
    match ADSP_INTERRUPTS.load(Ordering::Acquire) {
        true => deadline.sleep_until_raised(&ADSP_EVENTS, seen),
        false => {
            crate::thread::sleep::<P>(NAP);
            deadline.keep_waiting()
        }
    }
}

/// Sleeps until the ADSP signals or it is time to look at it anyway: whether time ran out.
pub(super) fn wait_for_signal<P: Platform>(seen: &mut u64) -> bool {
    match ADSP_INTERRUPTS.load(Ordering::Acquire) {
        true => {
            let before = *seen;
            let mut deadline = Deadline::after::<P>(STATUS_EVERY_MS);
            deadline.sleep_until_raised(&ADSP_EVENTS, seen);
            *seen == before
        }
        false => {
            crate::thread::sleep::<P>(POLL_INTERVAL);
            false
        }
    }
}

fn serve_pmic<P: Platform>(
    mut edge: Glink<Mmio, Mailbox<Mmio>>,
    signals: &mut Signals,
    rails: &Option<Rails>,
) -> Ended {
    let channel = edge.listen(pmic_glink::CHANNEL);
    if edge.start().is_err() {
        set_status("GLINK's ring to the ADSP is full");
        return Ended::Failed;
    }
    set_status("waiting for the ADSP's PMIC services");
    let mut outgoing: VecDeque<Vec<u8>> = VecDeque::new();
    let mut ucsi = Ucsi::default();
    let mut full_charge = 0;
    let mut polls = 0u32;
    let mut seen = ADSP_EVENTS.raised();
    loop {
        let remote = signals.remote();
        if signals.crashed() {
            let (smem, mailbox) = edge.into_parts();
            return Ended::Crashed(smem, mailbox);
        }
        if remote & q6::HANDOVER != 0 && !signals.handed_over {
            signals.handed_over = true;
            if let Some(rails) = rails {
                drop_proxy_votes::<P>(rails);
            }
        }
        for event in edge.poll() {
            match event {
                Event::Opened(opened) if opened == channel => {
                    set_status("the ADSP's PMIC services are running");
                    outgoing.extend([
                        pmic_glink::altmode_notifications_on().to_vec(),
                        pmic_glink::battery_notifications_on().to_vec(),
                        pmic_glink::battery_info_request(FIRST_BATTERY).to_vec(),
                    ]);
                    outgoing.extend(ucsi.start());
                }
                Event::Message(from, message) if from == channel => {
                    match ucsi.on_message(&message) {
                        Some(replies) => {
                            outgoing.extend(replies);
                            if ucsi.take_changed() {
                                record_connectors(&ucsi);
                                connectors_changed::<P>();
                            }
                        }
                        None => answer::<P>(&message, &mut outgoing, &mut full_charge),
                    }
                }
                Event::Closed(closed) if closed == channel => {
                    set_status("the ADSP closed its PMIC services");
                    outgoing.clear();
                }
                _ => {}
            }
        }
        while let Some(message) = outgoing.front() {
            if edge.send(channel, message).is_err() {
                break;
            }
            outgoing.pop_front();
        }
        polls += 1;
        let timed_out = wait_for_signal::<P>(&mut seen);
        let refresh = match ADSP_INTERRUPTS.load(Ordering::Acquire) {
            true => timed_out,
            false => polls >= STATUS_EVERY_POLLS,
        };
        if refresh && edge.is_open(channel) {
            polls = 0;
            outgoing.push_back(pmic_glink::battery_status_request(FIRST_BATTERY).to_vec());
        }
    }
}

fn note_crash_reason(smem: &Smem<Mmio>, remote: u16) {
    let Some(item) = smem.shared_item(Some(remote), CRASH_REASON_ITEM) else {
        return;
    };
    let mut reason = [0u8; CRASH_REASON_BYTES];
    for (index, byte) in reason.iter_mut().enumerate().take(item.bytes) {
        *byte = smem.memory.read8(item.at + index);
    }
    let end = reason
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(reason.len());
    *LAST_CRASH.lock() = String::from_utf8_lossy(&reason[..end]).into_owned();
}

fn stop<P: Platform>(scm: &mut Scm<Monitor<P>>, signals: &mut Signals, peripheral: u32) {
    signals.set_stop(true);
    let mut deadline = Deadline::after::<P>(STOP_TIMEOUT_MS);
    let mut seen = ADSP_EVENTS.raised();
    while signals.remote() & q6::STOP_ACKNOWLEDGED == 0 {
        let ahead = match ADSP_INTERRUPTS.load(Ordering::Acquire) {
            true => deadline.sleep_until_raised(&ADSP_EVENTS, &mut seen),
            false => {
                crate::thread::sleep::<P>(POLL_INTERVAL);
                deadline.keep_waiting()
            }
        };
        if !ahead {
            break;
        }
    }
    if scm.pas_shutdown(peripheral).is_err() {
        set_status("TrustZone did not shut the ADSP down");
    }
    signals.set_stop(false);
    signals.handed_over = false;
}

fn boot<P: Platform>(
    scm: &mut Scm<Monitor<P>>,
    images: &[Image],
    rails: &Option<Rails>,
) -> Result<(), &'static str> {
    if let Some(rails) = rails {
        vote_rails::<P>(rails);
    }
    set_status("starting the ADSP");
    for image in images {
        boot_image::<P>(scm, image)?;
    }
    Ok(())
}

fn bring_up<P: Platform>(found: Found) {
    let Found {
        mut services,
        images,
        rails,
        smem,
        mutex,
        remote,
        mailbox,
        smp2p,
    } = found;
    let mut scm = Scm::new(Monitor::<P>(PhantomData));
    let mut signals = Signals::new(smp2p, &mutex, remote);
    let mut parts = (smem, mailbox);
    let peripheral = images.first().map_or(0, |image| image.peripheral);
    loop {
        if matches!(services, Services::AudioOverSmd(_))
            && !qualcomm_pmic::vote_smd_core_rail(&Deadline::after::<P>(0))
        {
            set_status("the RPM did not take the ADSP's power vote");
        }
        if let Err(reason) = boot::<P>(&mut scm, &images, &rails) {
            return set_status(reason);
        }
        let (smem, mailbox) = parts;
        let ended = match &mut services {
            Services::PmicOverGlink => match open_edge::<P>(smem, &mutex, remote, mailbox) {
                Ok(edge) => serve_pmic::<P>(edge, &mut signals, &rails),
                Err(reason) => return set_status(reason),
            },
            Services::AudioOverSmd(audio) => {
                qualcomm_adsp_audio::serve::<P>(smem, mailbox, &signals, audio)
            }
        };
        let Ended::Crashed(smem, mailbox) = ended else {
            return;
        };
        set_status("the ADSP crashed: restarting it");
        parts = (smem, mailbox);
        note_crash_reason(&parts.0, remote);
        stop::<P>(&mut scm, &mut signals, peripheral);
        if let Some((mutex, lock)) = &mutex {
            mutex.bust(*lock, remote);
        }
    }
}

/// Starts the ADSP's thread once the file systems are mounted, when probe found one.
pub fn start<P: Platform>() -> bool {
    let Some(found) = FOUND.lock().take() else {
        return false;
    };
    if crate::thread::spawn::<P, _>(move || bring_up::<P>(found)).is_err() {
        set_status("no thread to start the ADSP");
    }
    true
}
