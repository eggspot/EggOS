//! USB host controllers (D239): xHCI on PCI, with the HID keyboards and mice on its ports
//! installed as one input device ([`crate::input`]) and each USB flash drive as one of the
//! kernel's disks ([`crate::block`], D264), both sharing the controller behind one lock.
//! Devices may be plugged in and out at any time (#239): a thread sleeps until a port changes,
//! detaches what left, attaches what came and has the input device and the disks follow, the
//! input device anew when anything left so that keys and buttons held on it are let go. The
//! drivers of controllers elsewhere (`qualcomm_usb`) serve theirs through [`UsbHost`] too.

use super::dma::DmaRegion;
use super::interrupts::DeviceEvents;
use super::{
    DeviceId, DmaCoherence, DriverDescriptor, Identity, Match, Probe, ProbeError, ProbePass,
};
use crate::block::{BlockDevice, BlockError};
use crate::devices::Deadline;
use crate::input::InputDevice;
use crate::sync::{LeafSpinLock, SleepLock, SleepLockGuard, Sleeping, SpinLock};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use eggos_drivers::input::{Capabilities, LockLights, RawEvent};
use eggos_drivers::io::Mmio;
use eggos_drivers::pci;
use eggos_drivers::usb::xhci::{self, AttachedDisk, Xhci};
use eggos_hal::Platform;

const SERIAL_BUS: u8 = 0x0c;
const USB: u8 = 0x03;
const XHCI_INTERFACE: u8 = 0x30;
const START_TIMEOUT_MS: u64 = 2_000;
const SETTLE_MS: u64 = 300;
const ATTACH_TIMEOUT_MS: u64 = 5_000;
const DETACH_TIMEOUT_MS: u64 = 1_000;
const PLUG_SETTLES: Duration = Duration::from_millis(100);
const HUB_LOOK_MS: u64 = 1_000;
const IDLE_LOOK_MS: u64 = 60_000;

/// xHCI controllers (PCI class 0Ch, subclass 03h, interface 30h).
pub static XHCI_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "xhci",
    pass: ProbePass::Device,
    matches: &[Match::PciClass {
        class: SERIAL_BUS,
        subclass: USB,
    }],
    probe: probe_xhci,
};

#[derive(Clone, Copy)]
struct Wakes {
    ports: fn(),
    input: fn(),
}

static WAKES: LeafSpinLock<Option<Wakes>> = LeafSpinLock::new_leaf(None);
static PORT_EVENTS: DeviceEvents = DeviceEvents::new();
static PCI_HOSTS: SpinLock<Vec<UsbHost>> = SpinLock::new(Vec::new());
static IS_SERVING: AtomicBool = AtomicBool::new(false);

fn wake(which: fn(Wakes) -> fn()) {
    let wakes = *WAKES.lock();
    if let Some(wakes) = wakes {
        which(wakes)();
    }
}

struct Controller {
    xhci: SleepLock<Xhci<Mmio, DmaRegion>>,
}

impl Controller {
    fn lock(&self) -> SleepLockGuard<'_, Xhci<Mmio, DmaRegion>> {
        self.xhci.lock()
    }

    fn transfer(
        &self,
        work: impl FnOnce(&mut Xhci<Mmio, DmaRegion>) -> Result<(), xhci::Error>,
    ) -> Result<(), BlockError> {
        let mut xhci = self.xhci.lock();
        let result = work(&mut xhci);
        let has_reports = xhci.has_pending_reports();
        drop(xhci);
        if has_reports {
            wake(|wakes| wakes.input);
        }
        result.map_err(|error| BlockError::Device(error.description()))
    }
}

struct UsbInput {
    controller: Arc<Controller>,
    capabilities: Capabilities,
    is_replaced: Arc<AtomicBool>,
}

impl InputDevice for UsbInput {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn poll(&mut self, budget: usize, event: &mut dyn FnMut(RawEvent)) -> usize {
        let Some(mut xhci) = self.controller.xhci.try_lock() else {
            return 0;
        };
        let taken = xhci.poll(budget, event);
        let ports_changed = xhci.ports_changed();
        drop(xhci);
        if ports_changed {
            wake(|wakes| wakes.ports);
        }
        taken
    }

    fn set_lock_lights(&mut self, lights: LockLights) -> bool {
        match self.controller.xhci.try_lock() {
            Some(mut xhci) => {
                xhci.set_lights(lights);
                true
            }
            None => false,
        }
    }

    fn is_gone(&self) -> bool {
        self.is_replaced.load(Ordering::Acquire)
    }
}

struct UsbDisk {
    controller: Arc<Controller>,
    disk: AttachedDisk,
    sectors: u64,
}

impl UsbDisk {
    fn check_range(&self, sector: u64, length: usize) -> Result<(), BlockError> {
        let whole = length.is_multiple_of(eggos_drivers::storage::SECTOR_SIZE);
        let end = sector.checked_add((length / eggos_drivers::storage::SECTOR_SIZE) as u64);
        match (whole, end) {
            (true, Some(end)) if end <= self.sectors => Ok(()),
            _ => Err(BlockError::OutOfRange),
        }
    }
}

impl BlockDevice for UsbDisk {
    fn sectors(&self) -> u64 {
        self.sectors
    }
    fn is_read_only(&self) -> bool {
        false
    }
    fn read(
        &mut self,
        sector: u64,
        buffer: &mut [u8],
        deadline: &mut Deadline,
    ) -> Result<(), BlockError> {
        self.check_range(sector, buffer.len())?;
        self.controller.transfer(|xhci| {
            xhci.disk_read(self.disk, sector, buffer, &mut || deadline.keep_waiting())
        })
    }
    fn write(
        &mut self,
        sector: u64,
        buffer: &[u8],
        deadline: &mut Deadline,
    ) -> Result<(), BlockError> {
        self.check_range(sector, buffer.len())?;
        self.controller.transfer(|xhci| {
            xhci.disk_write(self.disk, sector, buffer, &mut || deadline.keep_waiting())
        })
    }
    fn flush(&mut self, deadline: &mut Deadline) -> Result<(), BlockError> {
        self.controller
            .transfer(|xhci| xhci.disk_flush(self.disk, &mut || deadline.keep_waiting()))
    }
}

struct ShownInput {
    capabilities: Capabilities,
    is_replaced: Arc<AtomicBool>,
}

/// A host controller with the input device and the disks the kernel has of it.
pub(super) struct UsbHost {
    controller: Arc<Controller>,
    input: Option<ShownInput>,
    disks: Vec<(AttachedDisk, usize)>,
    is_interrupting: bool,
    retry: Option<Deadline>,
}

impl UsbHost {
    /// Installs what is attached to `xhci`; `is_interrupting` says its interrupts raise
    /// [`crate::input::DEVICE_EVENTS`].
    pub(super) fn new(xhci: Xhci<Mmio, DmaRegion>, is_interrupting: bool) -> Self {
        let mut host = Self {
            controller: Arc::new(Controller {
                xhci: SleepLock::new(xhci, Sleeping::once_scheduled()),
            }),
            input: None,
            disks: Vec::new(),
            is_interrupting,
            retry: None,
        };
        host.follow_devices(false);
        host
    }

    fn follow_devices(&mut self, has_left: bool) {
        let (capabilities, attached) = {
            let xhci = self.controller.lock();
            (xhci.capabilities(), xhci.disks().collect::<Vec<_>>())
        };
        self.disks.retain(|&(disk, place)| {
            let is_attached = attached.iter().any(|&(attached, _)| attached == disk);
            if !is_attached {
                crate::block::remove(place);
            }
            is_attached
        });
        for (disk, sectors) in attached {
            if self.disks.iter().any(|&(known, _)| known == disk) {
                continue;
            }
            let device = Box::new(UsbDisk {
                controller: self.controller.clone(),
                disk,
                sectors,
            });
            if let Ok(place) = crate::block::install(device, crate::block::DiskKind::Scsi) {
                self.disks.push((disk, place));
            }
        }
        let is_unchanged = self
            .input
            .as_ref()
            .is_some_and(|shown| shown.capabilities == capabilities);
        if has_left || !is_unchanged {
            self.replace_input(capabilities);
        }
    }

    fn replace_input(&mut self, capabilities: Capabilities) {
        if let Some(shown) = self.input.take() {
            shown.is_replaced.store(true, Ordering::Release);
        }
        let is_replaced = Arc::new(AtomicBool::new(false));
        let device = Box::new(UsbInput {
            controller: self.controller.clone(),
            capabilities,
            is_replaced: is_replaced.clone(),
        });
        let installed = match self.is_interrupting {
            true => crate::input::install_interrupting(device),
            false => crate::input::install(device),
        };
        self.input = installed.is_ok().then_some(ShownInput {
            capabilities,
            is_replaced,
        });
    }

    /// Whether [`Self::service`] has something to look at that raises no event: a hub, whose
    /// ports it sees change only with `look_at_hubs`, or a device to be tried again.
    pub(super) fn needs_looks(&self) -> bool {
        let xhci = self.controller.lock();
        xhci.has_hubs() || xhci.has_waiting()
    }

    /// Whether a file system is mounted from one of the disks.
    pub(super) fn has_mounted_disk(&self) -> bool {
        self.disks
            .iter()
            .any(|&(_, place)| crate::block::facts(place).mounted_on.is_some())
    }

    /// Attaches and detaches what was plugged in and out since the last call, waiting until new
    /// plugs settled: whether the controller is still there. Call it from a thread with no lock
    /// held.
    pub(super) fn service<P: Platform>(&mut self, look_at_hubs: bool) -> bool {
        let (is_gone, changes) = {
            let mut xhci = self.controller.lock();
            let mut deadline = Deadline::after::<P>(DETACH_TIMEOUT_MS);
            match xhci.is_gone() {
                true => {
                    xhci.stop(&mut || false);
                    (true, xhci::PortChanges::default())
                }
                false => (
                    false,
                    xhci.note_port_changes(look_at_hubs, &mut || deadline.keep_waiting()),
                ),
            }
        };
        if is_gone {
            self.forget_devices();
            return false;
        }
        let is_due = changes.waits
            && self
                .retry
                .as_mut()
                .is_none_or(|retry| !retry.keep_waiting());
        let attaches = changes.arrived || is_due;
        if attaches {
            if changes.arrived {
                crate::thread::sleep::<P>(PLUG_SETTLES);
            }
            let mut deadline = Deadline::after::<P>(ATTACH_TIMEOUT_MS);
            let still_waits = {
                let mut xhci = self.controller.lock();
                xhci.attach_waiting(&mut || deadline.keep_waiting());
                xhci.has_waiting()
            };
            self.retry = still_waits.then(|| Deadline::after::<P>(HUB_LOOK_MS));
        }
        if changes.left || attaches {
            self.follow_devices(changes.left);
            crate::input::DEVICE_EVENTS.raise::<P>();
        }
        true
    }

    fn forget_devices(&mut self) {
        for (_, place) in self.disks.drain(..) {
            crate::block::remove(place);
        }
        if let Some(shown) = self.input.take() {
            shown.is_replaced.store(true, Ordering::Release);
        }
    }

    /// Halts the controller, whose devices are then gone: whether it halted.
    pub(super) fn stop<P: Platform>(&mut self) -> bool {
        let mut deadline = Deadline::after::<P>(DETACH_TIMEOUT_MS);
        let halted = self.controller.lock().stop(&mut || deadline.keep_waiting());
        self.forget_devices();
        crate::input::DEVICE_EVENTS.raise::<P>();
        halted
    }

    /// Starts the controller again after [`Self::stop`]. Its devices come as port changes.
    pub(super) fn restart<P: Platform>(&mut self) -> Result<(), &'static str> {
        {
            let mut deadline = Deadline::after::<P>(START_TIMEOUT_MS);
            let mut xhci = self.controller.lock();
            xhci.restart(&mut || deadline.keep_waiting())
                .map_err(|error| error.description())?;
            if self.is_interrupting {
                xhci.enable_interrupts();
            }
        }
        self.follow_devices(false);
        Ok(())
    }
}

/// Lets the input devices and disks of USB controllers wake the threads that serve them on
/// platform `P`, and those threads sleep while another uses the controller.
pub(super) fn set_wakes<P: Platform>() {
    crate::sync::let_waiters_sleep::<P>();
    *WAKES.lock() = Some(Wakes {
        ports: || PORT_EVENTS.raise::<P>(),
        input: || crate::input::DEVICE_EVENTS.raise::<P>(),
    });
}

/// Starts the thread that serves the PCI controllers' ports once there is one, or has it look
/// at one plugged in since.
pub fn start<P: Platform>() {
    if PCI_HOSTS.lock().is_empty() {
        return;
    }
    if IS_SERVING.swap(true, Ordering::AcqRel) {
        PORT_EVENTS.raise::<P>();
        return;
    }
    set_wakes::<P>();
    if crate::thread::spawn::<P, _>(serve_ports::<P>).is_err() {
        IS_SERVING.store(false, Ordering::Release);
    }
}

fn serve_ports<P: Platform>() {
    let mut hosts: Vec<UsbHost> = Vec::new();
    loop {
        let mut seen = PORT_EVENTS.raised();
        hosts.append(&mut PCI_HOSTS.lock());
        hosts.retain_mut(|host| host.service::<P>(true));
        let needs_looks = hosts.iter().any(UsbHost::needs_looks);
        let look_after = if needs_looks {
            HUB_LOOK_MS
        } else {
            IDLE_LOOK_MS
        };
        Deadline::after::<P>(look_after).sleep_until_raised(&PORT_EVENTS, &mut seen);
    }
}

fn probe_xhci(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let node = *probe
        .table()
        .get(id)
        .ok_or(ProbeError::Refused("no such device"))?;
    let Identity::Pci(function) = node.identity else {
        return Err(ProbeError::Refused("not a PCI function"));
    };
    if function.prog_if != XHCI_INTERFACE {
        return Err(ProbeError::Refused("a USB controller older than xHCI"));
    }
    if node.dma != DmaCoherence::Coherent {
        return Err(ProbeError::Refused("the device's DMA is not coherent"));
    }
    let region = node.regions[0];
    if region.is_empty() {
        return Err(ProbeError::Refused(
            "the controller's registers are not in memory space",
        ));
    }
    let length = usize::try_from(region.len())
        .map_err(|_| ProbeError::Refused("the register block is too large"))?;
    let base = probe.map_window(region)?;
    let config = probe
        .pci_config()
        .ok_or(ProbeError::Refused("no PCI configuration space"))?;
    pci::enable_memory_and_bus_master(config, function.address);
    // SAFETY: BAR 0 of an xHCI controller is its register block, mapped as device memory by
    // `map_window` for as long as the kernel runs; only this driver drives the controller.
    let regs = unsafe { Mmio::new(base, length) };
    let memory = DmaRegion::allocate(xhci::MEMORY_BYTES)
        .map_err(|_| ProbeError::Refused("no memory for the controller's rings"))?;
    let mut deadline = probe.deadline(START_TIMEOUT_MS);
    let mut controller =
        Xhci::new(regs, memory, &mut || deadline.keep_waiting()).map_err(|(error, memory)| {
            if let Some(memory) = memory {
                // SAFETY: handed back only when the controller is halted and never had it, or
                // halted after.
                unsafe { memory.free() };
            }
            ProbeError::Refused(error.description())
        })?;
    let mut settle = probe.deadline(SETTLE_MS);
    let mut attach = probe.deadline(ATTACH_TIMEOUT_MS);
    controller.attach_devices(&mut || settle.keep_waiting(), &mut || attach.keep_waiting());
    let interrupting =
        super::message_interrupts::connect(probe, id, &crate::input::DEVICE_EVENTS).is_ok();
    if interrupting {
        controller.enable_interrupts();
    }
    PCI_HOSTS
        .lock()
        .push(UsbHost::new(controller, interrupting));
    Ok(())
}
