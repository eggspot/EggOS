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

use super::dma::DmaRegion;
use super::{Deadline, DeviceId, DriverDescriptor, Identity, Match, Probe, ProbeError, ProbePass};
use crate::sync::SpinLock;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU32, Ordering};
use core::time::Duration;
use eggos_drivers::device_tree::{self, Tree};
use eggos_drivers::dma::DmaMemory;
use eggos_drivers::gpu::qualcomm_qmp_dp::TypeCPlug;
use eggos_drivers::io::Mmio;
use eggos_drivers::qualcomm::glink::{self, Event, Glink, Mailbox};
use eggos_drivers::qualcomm::pmic_glink::{self, PortReport, Report};
use eggos_drivers::qualcomm::rpmh::{self, CommandDatabase, Rsc};
use eggos_drivers::qualcomm::scm::{Scm, SecureMonitor};
use eggos_drivers::qualcomm::smem::{self, HardwareMutex, Smem};
use eggos_drivers::qualcomm::{ADSP_COMPATIBLE, ADSP_RAILS, mdt};
use eggos_hal::{PhysicalRange, Platform, fdt};

pub static QUALCOMM_ADSP_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "qualcomm-adsp",
    pass: ProbePass::Device,
    matches: &[
        Match::Compatible(ADSP_COMPATIBLE[0].0),
        Match::Compatible(ADSP_COMPATIBLE[1].0),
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
const STATUS_EVERY_POLLS: u32 = 600;
const FIRST_BATTERY: u32 = 0;
const SMEM_COMPATIBLE: &[u8] = b"qcom,smem";
const COMMAND_DATABASE_COMPATIBLE: &[u8] = b"qcom,cmd-db";
const RSC_COMPATIBLE: &[u8] = b"qcom,rpmh-rsc";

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

struct Rails {
    database: CommandDatabase<Mmio>,
    rsc: Rsc<Mmio>,
}

struct Found {
    images: Vec<Image>,
    rails: Option<Rails>,
    smem: Smem<Mmio>,
    mutex: Option<(HardwareMutex<Mmio>, usize)>,
    remote: u16,
    mailbox: Mailbox<Mmio>,
}

struct Port {
    number: u8,
    phy_start: u64,
    plug: Option<TypeCPlug>,
    hot_plug: bool,
}

static FOUND: SpinLock<Option<Found>> = SpinLock::new(None);
static PORTS: SpinLock<Vec<Port>> = SpinLock::new(Vec::new());
static STATUS: SpinLock<&'static str> = SpinLock::new("no ADSP");
static HOT_PLUG_EVENTS: AtomicU32 = AtomicU32::new(0);

fn set_status(words: &'static str) {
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

/// How many times a DisplayPort sink was plugged, unplugged or raised a hot-plug interrupt on
/// a USB-C port: what a display driver watches to light a screen again.
pub fn hot_plug_events() -> u32 {
    HOT_PLUG_EVENTS.load(Ordering::Acquire)
}

fn refused(words: &'static str) -> ProbeError {
    ProbeError::Refused(words)
}

fn node_at(tree: &fdt::Fdt<'static>, ordinal: usize) -> Option<fdt::Node<'static>> {
    tree.nodes().map_while(Result::ok).nth(ordinal)
}

fn map(probe: &mut dyn Probe, (start, bytes): (u64, u64)) -> Result<Mmio, ProbeError> {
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

fn mailbox(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    edge: usize,
) -> Result<Mailbox<Mmio>, ProbeError> {
    if let Some(ipc) = tree.property(edge, b"qcom,ipc") {
        let node = device_tree::cell(ipc, 0)
            .and_then(|phandle| tree.with_phandle(phandle))
            .ok_or(refused(
                "the GLINK edge's doorbell is not in the device tree",
            ))?;
        let regs = map(
            probe,
            tree.registers(node)
                .ok_or(refused("no doorbell registers"))?,
        )?;
        return Ok(Mailbox::Apcs {
            regs,
            offset: device_tree::cell(ipc, 1).unwrap_or(0) as usize,
            bit: device_tree::cell(ipc, 2).unwrap_or(0),
        });
    }
    let mboxes = tree
        .property(edge, b"mboxes")
        .ok_or(refused("the GLINK edge names no doorbell"))?;
    let node = device_tree::cell(mboxes, 0)
        .and_then(|phandle| tree.with_phandle(phandle))
        .ok_or(refused(
            "the GLINK edge's doorbell is not in the device tree",
        ))?;
    let regs = map(
        probe,
        tree.registers(node)
            .ok_or(refused("no doorbell registers"))?,
    )?;
    if device_tree::is_compatible(tree, node, glink::IPCC_COMPATIBLE) {
        return Ok(Mailbox::Ipcc {
            regs,
            client: device_tree::cell(mboxes, 1).unwrap_or(0),
            signal: device_tree::cell(mboxes, 2).unwrap_or(0),
        });
    }
    let offset = glink::APCS_LAYOUTS
        .iter()
        .find(|(compatible, _)| device_tree::is_compatible(tree, node, compatible))
        .map(|&(_, offset)| offset)
        .ok_or(refused("a doorbell of a kind EggOS does not know"))?;
    Ok(Mailbox::Apcs {
        regs,
        offset,
        bit: device_tree::cell(mboxes, 1).unwrap_or(0),
    })
}

fn shared_memory(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
) -> Result<Smem<Mmio>, ProbeError> {
    let node = tree
        .compatible(SMEM_COMPATIBLE)
        .ok_or(refused("no SMEM in the device tree"))?;
    let region = tree
        .registers(node)
        .or_else(|| {
            device_tree::follow(tree, node, b"memory-region")
                .and_then(|region| tree.registers(region))
        })
        .ok_or(refused("SMEM has no memory"))?;
    Ok(Smem {
        memory: map(probe, region)?,
        bytes: region.1 as usize,
    })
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

fn rails(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>) -> Option<Rails> {
    let database_node = tree.compatible(COMMAND_DATABASE_COMPATIBLE)?;
    let database = CommandDatabase {
        memory: map(probe, tree.registers(database_node)?).ok()?,
    };
    let rsc_node = tree.compatible(RSC_COMPATIBLE)?;
    let drv = device_tree::cell(tree.property(rsc_node, b"qcom,drv-id")?, 0)?;
    let wanted = alloc::format!("drv-{drv}");
    let index = strings(tree.property(rsc_node, b"reg-names")?)
        .position(|name| name == wanted.as_bytes())?;
    let block = node_at(tree, rsc_node)?.reg_entries().nth(index)?;
    let tcs_offset = device_tree::cell(tree.property(rsc_node, b"qcom,tcs-offset")?, 0)?;
    let config_cells = tree.property(rsc_node, b"qcom,tcs-config")?;
    let mut config = [(0, 0); 4];
    for (pair, entry) in config.iter_mut().enumerate() {
        *entry = (
            device_tree::cell(config_cells, pair * 2)?,
            device_tree::cell(config_cells, pair * 2 + 1)?,
        );
    }
    let rsc = Rsc::new(map(probe, block).ok()?, tcs_offset as usize, drv, config)?;
    Some(Rails { database, rsc })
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
            hot_plug: false,
        });
    }
}

fn node_ordinal(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>, id: DeviceId) -> Option<usize> {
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
    let edge = tree
        .child(node, b"glink-edge")
        .ok_or(refused("the ADSP has no GLINK edge"))?;
    let remote = tree
        .property(edge, b"qcom,remote-pid")
        .and_then(|value| device_tree::cell(value, 0))
        .ok_or(refused("the GLINK edge names no remote processor"))? as u16;
    let found = Found {
        images: images(probe, &tree, node, (peripheral, dtb_peripheral))?,
        rails: rails(probe, &tree),
        smem: shared_memory(probe, &tree)?,
        mutex: hardware_mutex(probe, &tree),
        remote,
        mailbox: mailbox(probe, &tree, edge)?,
    };
    note_ports(&tree);
    *FOUND.lock() = Some(found);
    set_status("waiting for the ADSP firmware");
    Ok(())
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

fn vote_rails<P: Platform>(rails: &Rails) {
    for rail in ADSP_RAILS {
        let mut deadline = Deadline::after::<P>(VOTE_TIMEOUT_MS);
        if !rpmh::vote_highest_corner(&rails.database, &rails.rsc, rail, &mut || {
            deadline.keep_waiting()
        }) {
            set_status("RPMh did not take the ADSP's power vote");
        }
    }
}

fn open_edge<P: Platform>(found: Found) -> Result<Glink<Mmio, Mailbox<Mmio>>, &'static str> {
    let Found {
        smem,
        mutex,
        remote,
        mailbox,
        ..
    } = found;
    let mut partition = None;
    for _ in 0..PARTITION_TRIES {
        partition = smem.partition(remote);
        if partition.is_some() {
            break;
        }
        crate::thread::sleep::<P>(POLL_INTERVAL);
    }
    let partition = partition.ok_or("SMEM has no partition shared with the ADSP")?;
    if let Some((mutex, lock)) = &mutex {
        let mut deadline = Deadline::after::<P>(LOCK_TIMEOUT_MS);
        if !mutex.lock(*lock, &mut || deadline.keep_waiting()) {
            return Err("SMEM's hardware mutex stayed taken");
        }
    }
    let edge = Glink::new(smem, partition, mailbox);
    if let Some((mutex, lock)) = &mutex {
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
    port.hot_plug = hot_plug;
}

fn answer<P: Platform>(message: &[u8], outgoing: &mut VecDeque<Vec<u8>>, full_charge: &mut u32) {
    match pmic_glink::parse(message) {
        Some(Report::Port(report)) => {
            record_port(&report);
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

fn serve<P: Platform>(mut edge: Glink<Mmio, Mailbox<Mmio>>) {
    let channel = edge.listen(pmic_glink::CHANNEL);
    if edge.start().is_err() {
        return set_status("GLINK's ring to the ADSP is full");
    }
    set_status("waiting for the ADSP's PMIC services");
    let mut outgoing: VecDeque<Vec<u8>> = VecDeque::new();
    let mut full_charge = 0;
    let mut polls = 0u32;
    loop {
        for event in edge.poll() {
            match event {
                Event::Opened(opened) if opened == channel => {
                    set_status("the ADSP's PMIC services are running");
                    outgoing.extend([
                        pmic_glink::altmode_notifications_on().to_vec(),
                        pmic_glink::battery_notifications_on().to_vec(),
                        pmic_glink::battery_info_request(FIRST_BATTERY).to_vec(),
                    ]);
                }
                Event::Message(from, message) if from == channel => {
                    answer::<P>(&message, &mut outgoing, &mut full_charge);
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
        if polls >= STATUS_EVERY_POLLS && edge.is_open(channel) {
            polls = 0;
            outgoing.push_back(pmic_glink::battery_status_request(FIRST_BATTERY).to_vec());
        }
        crate::thread::sleep::<P>(POLL_INTERVAL);
    }
}

fn bring_up<P: Platform>(mut found: Found) {
    if let Some(rails) = &found.rails {
        vote_rails::<P>(rails);
    }
    let mut scm = Scm::new(Monitor::<P>(PhantomData));
    set_status("starting the ADSP");
    for image in core::mem::take(&mut found.images) {
        if let Err(reason) = boot_image::<P>(&mut scm, &image) {
            return set_status(reason);
        }
    }
    match open_edge::<P>(found) {
        Ok(edge) => serve::<P>(edge),
        Err(reason) => set_status(reason),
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
