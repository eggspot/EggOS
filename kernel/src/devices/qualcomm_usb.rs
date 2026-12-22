//! The USB ports of Snapdragon computers (#239: the X1E80100, the SC8280XP and the MSM8996):
//! DWC3 controllers with their PHYs, clocks, resets and power domains. At probe each port's
//! registers are mapped, its supplies voted up and its interrupt connected; a port the
//! firmware left running with a device on it, a USB disk EggOS booted from for example, is
//! taken over as it is. Once the file systems are mounted one thread starts the other ports
//! and serves them all, asleep until one interrupts or a USB-C connector changes.
//!
//! A port with a USB-C connector takes the role its partner leaves free, as UCSI on the ADSP
//! says ([`super::qualcomm_adsp`]): a host serves keyboards, mice, hubs and disks through
//! [`super::usb`]; plugged into a computer, EggOS is a network adapter, `usb0` on both ends.
//! A plug the other way up, or DisplayPort taking all four lanes, sets the port up again,
//! unless a file system is mounted from a disk on it.

use super::dma::DmaRegion;
use super::interrupts::DeviceEvents;
use super::qualcomm_adsp::{self, connect_line, interrupt_of, map, node_ordinal};
use super::qualcomm_pmic::{self, Rails};
use super::usb::{self, UsbHost};
use super::{
    Deadline, DeviceId, DmaCoherence, DriverDescriptor, Match, Probe, ProbeError, ProbePass,
};
use crate::net::NetDevice;
use crate::sync::{SleepLock, Sleeping, SpinLock};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use eggos_drivers::device_tree::Tree;
use eggos_drivers::io::{Mmio, RegisterIo};
use eggos_drivers::qualcomm::gcc::{Controller, Gcc};
use eggos_drivers::qualcomm::spmi::PmicArbiter;
use eggos_drivers::qualcomm::usb_port::{
    self, Line, Needs, PhyPlace, Roles, UsbPort, WHOLE_COMPATIBLE, WRAPPER_COMPATIBLE,
};
use eggos_drivers::qualcomm::usb2_phy::{self, RESET_US, Repeater, Usb2Phy};
use eggos_drivers::qualcomm::usb3_phy::Usb3Phy;
use eggos_drivers::usb::dwc3::{self, Dwc3, QualcommGlue, Role};
use eggos_drivers::usb::dwc3_device::{self, Dwc3Device};
use eggos_drivers::usb::network_function::NetworkFunction;
use eggos_drivers::usb::xhci::{self, Xhci};
use eggos_hal::{PhysicalRange, Platform, fdt};
use eggos_net::ethernet::MacAddress;

/// The USB controllers of Snapdragon chips.
pub static QUALCOMM_USB_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "qualcomm-usb",
    pass: ProbePass::Device,
    matches: &[
        Match::Compatible(WRAPPER_COMPATIBLE),
        Match::Compatible(WHOLE_COMPATIBLE),
    ],
    probe,
};

const STEP_TIMEOUT_MS: u64 = 100;
const START_TIMEOUT_MS: u64 = 2_000;
const SETTLE_MS: u64 = 300;
const ATTACH_TIMEOUT_MS: u64 = 5_000;
const CONTROLLER_RESET_US: u32 = 200;
const HUB_LOOK_MS: u64 = 1_000;
const RETRY_MS: u64 = 1_000;
const MOST_RETRIES: u32 = 3;
const POLL_MS: u64 = 10;
const IDLE_LOOK_MS: u64 = 60_000;
const LONGEST_SPIN_US: u32 = 1_000;
const NETWORK_MTU: usize = 1500;
const ALL_LANES: u32 = 4;

const HOST_RUNTIME_OFFSET: usize = 0x18;
const HOST_CAPABILITY_LENGTH: usize = 0x00;
const HOST_STATUS: usize = 0x04;
const HOST_EVENT_INTERRUPT: u32 = 1 << 3;
const HOST_INTERRUPTER: usize = 0x20;
const HOST_INTERRUPT_PENDING: u32 = 1 << 0;

static USB_EVENTS: DeviceEvents = DeviceEvents::new();
static PORTS: SpinLock<Vec<Port>> = SpinLock::new(Vec::new());
static CLOCK_CONTROLLERS: SpinLock<Vec<(u64, Arc<Gcc<Mmio>>)>> = SpinLock::new(Vec::new());
static STATUSES: SpinLock<Vec<(u64, &'static str)>> = SpinLock::new(Vec::new());

#[derive(Clone)]
struct ClockLine {
    controller: Arc<Gcc<Mmio>>,
    index: u32,
}

struct Lines {
    clocks: Vec<ClockLine>,
    resets: Vec<ClockLine>,
    domain: Option<ClockLine>,
}

struct Usb2Place {
    phy: Usb2Phy<Mmio>,
    lines: Lines,
    repeater: Option<(PmicArbiter<Mmio>, Repeater)>,
}

struct Usb3Place {
    phy: Usb3Phy<Mmio>,
    lines: Lines,
    start: u64,
    is_clocked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Setting {
    role: Role,
    is_reversed: bool,
    has_usb3: bool,
}

type NetworkDevice = Dwc3Device<Mmio, DmaRegion>;
type NetworkSlot = Arc<SleepLock<Option<NetworkDevice>>>;

struct Port {
    core_start: u64,
    core_base: usize,
    quirks: dwc3::Quirks,
    glue: QualcommGlue<Mmio>,
    lines: Lines,
    usb2: Vec<Usb2Place>,
    usb3: Vec<Usb3Place>,
    roles: Roles,
    dma: DmaCoherence,
    is_interrupting: bool,
    setting: Option<Setting>,
    host: Option<UsbHost>,
    is_host_running: bool,
    network: NetworkSlot,
    is_network_attached: bool,
    is_bus_powered: bool,
    retry: Option<Deadline>,
    tries_left: u32,
    macs: [MacAddress; 2],
}

fn refused(words: &'static str) -> ProbeError {
    ProbeError::Refused(words)
}

fn set_status(core: u64, words: &'static str) {
    let mut statuses = STATUSES.lock();
    match statuses.iter_mut().find(|(start, _)| *start == core) {
        Some((_, status)) => *status = words,
        None => statuses.push((core, words)),
    }
}

/// What each port reached, a line each, then what the ADSP reached on a machine with ports.
pub fn status_text() -> String {
    let mut text = String::new();
    for (start, words) in STATUSES.lock().iter() {
        let _ = writeln!(text, "usb {start:x}: {words}");
    }
    if !text.is_empty() {
        let _ = writeln!(text, "adsp: {}", qualcomm_adsp::status());
    }
    text
}

fn acknowledge(context: usize) {
    // SAFETY: `context` is a core's register window, which probe mapped for good.
    let regs = unsafe { Mmio::new(context, dwc3::REGISTER_BYTES) };
    let core = Dwc3 {
        regs: &regs,
        ports: 0,
        quirks: dwc3::Quirks::default(),
    };
    match core.role() {
        Some(Role::Device) => {
            let size = regs.read32(dwc3_device::EVENT_SIZE);
            regs.write32(
                dwc3_device::EVENT_SIZE,
                size | dwc3_device::EVENT_INTERRUPT_MASKED,
            );
        }
        _ => {
            let runtime = (regs.read32(HOST_RUNTIME_OFFSET) & !0x1f) as usize;
            let operational = usize::from(regs.read8(HOST_CAPABILITY_LENGTH));
            regs.write32(operational + HOST_STATUS, HOST_EVENT_INTERRUPT);
            let management = regs.read32(runtime + HOST_INTERRUPTER);
            regs.write32(
                runtime + HOST_INTERRUPTER,
                management | HOST_INTERRUPT_PENDING,
            );
            let _ = regs.read32(runtime + HOST_INTERRUPTER);
        }
    }
}

fn clock_controller(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    node: usize,
) -> Option<Arc<Gcc<Mmio>>> {
    let block = tree.registers(node)?;
    let known = CLOCK_CONTROLLERS
        .lock()
        .iter()
        .find(|(start, _)| *start == block.0)
        .map(|(_, controller)| controller.clone());
    if known.is_some() {
        return known;
    }
    let controller = Arc::new(Gcc {
        regs: map(probe, block).ok()?,
        controller: Controller::of_node(tree, node)?,
    });
    CLOCK_CONTROLLERS.lock().push((block.0, controller.clone()));
    Some(controller)
}

fn lines(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>, needs: &Needs) -> Option<Lines> {
    let mut all = |lines: &[Line]| {
        lines
            .iter()
            .map(|line| {
                Some(ClockLine {
                    controller: clock_controller(probe, tree, line.controller)?,
                    index: line.index,
                })
            })
            .collect::<Option<Vec<_>>>()
    };
    Some(Lines {
        clocks: all(&needs.clocks)?,
        resets: all(&needs.resets)?,
        domain: all(needs.domain.as_slice())?.pop(),
    })
}

fn usb2_place(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    place: &PhyPlace<usb2_phy::Model>,
) -> Result<Usb2Place, ProbeError> {
    let repeater = usb_port::repeater(tree, place.node).and_then(|(_, pmic, repeater)| {
        Some((qualcomm_pmic::pmic_arbiter(probe, tree, pmic)?, repeater))
    });
    Ok(Usb2Place {
        phy: Usb2Phy {
            regs: map(probe, place.registers)?,
            model: place.model,
        },
        lines: lines(probe, tree, &place.needs)
            .ok_or(refused("the USB 2 PHY's clocks could not be mapped"))?,
        repeater,
    })
}

fn vote_supplies(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    rails: Option<&Rails>,
    node: usize,
) {
    let deadline = probe.deadline(STEP_TIMEOUT_MS);
    match rails {
        Some(rails) => qualcomm_pmic::enable_supplies(rails, tree, node, &deadline),
        None => qualcomm_pmic::enable_smd_supplies(tree, node, &deadline),
    };
}

fn mac_addresses(tree: &fdt::Fdt<'static>, core: u64) -> [MacAddress; 2] {
    let names = [b"serial-number".as_slice(), b"model"]
        .into_iter()
        .filter_map(|name| tree.property(0, name));
    let seed = names
        .flatten()
        .copied()
        .chain(core.to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    [0u8, 1].map(|end| {
        let [a, b, c, d, e, ..] = seed.to_le_bytes();
        MacAddress([0x02, a, b, c, d, (e & !1) | end])
    })
}

fn port_place(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    port: &UsbPort,
) -> Result<Port, ProbeError> {
    if port.core.1 < dwc3::REGISTER_BYTES as u64 - 0x100 {
        return Err(refused("the USB core's register block is too small"));
    }
    let window = PhysicalRange::from_start_length(port.core.0, dwc3::REGISTER_BYTES as u64);
    let core_base = probe.map_window(window)?;
    let usb2 = port
        .usb2
        .iter()
        .map(|place| usb2_place(probe, tree, place))
        .collect::<Result<Vec<_>, _>>()?;
    let usb3 = port
        .usb3
        .iter()
        .map(|place| {
            Ok(Usb3Place {
                phy: Usb3Phy {
                    regs: map(probe, place.registers)?,
                    model: place.model,
                    exclusively: super::type_c_phys::hold_while,
                },
                is_clocked: false,
                lines: lines(probe, tree, &place.needs)
                    .ok_or(refused("the USB3 PHY's clocks could not be mapped"))?,
                start: place.registers.0,
            })
        })
        .collect::<Result<Vec<_>, ProbeError>>()?;
    Ok(Port {
        core_start: port.core.0,
        core_base,
        quirks: port.quirks,
        glue: QualcommGlue {
            regs: map(probe, port.glue)?,
        },
        lines: lines(probe, tree, &port.needs)
            .ok_or(refused("the USB controller's clocks could not be mapped"))?,
        usb2,
        usb3,
        roles: port.roles,
        dma: match port.is_dma_coherent {
            true => DmaCoherence::Coherent,
            false => DmaCoherence::NonCoherent,
        },
        is_interrupting: false,
        setting: None,
        host: None,
        is_host_running: false,
        network: Arc::new(SleepLock::new(None, Sleeping::once_scheduled())),
        is_network_attached: false,
        is_bus_powered: false,
        retry: None,
        tries_left: MOST_RETRIES,
        macs: mac_addresses(tree, port.core.0),
    })
}

fn probe(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let blob = probe.device_tree().ok_or(refused("no device tree"))?;
    let tree = fdt::Fdt::new(blob).map_err(|_| refused("the device tree is damaged"))?;
    let node = node_ordinal(probe, &tree, id).ok_or(refused("not in the device tree"))?;
    let found = usb_port::usb_port(&tree, node)
        .ok_or(refused("a USB controller with a PHY EggOS does not know"))?;
    let controllers_before = CLOCK_CONTROLLERS.lock().len();
    let mut port = port_place(probe, &tree, &found).inspect_err(|_| {
        CLOCK_CONTROLLERS.lock().truncate(controllers_before);
    })?;
    let rails = qualcomm_pmic::rails(probe, &tree);
    if rails.is_none() {
        qualcomm_pmic::open_smd_rails(probe, &tree);
    }
    let phys = found.usb2.iter().map(|phy| phy.node);
    for phy in phys.chain(found.usb3.iter().map(|phy| phy.node)) {
        vote_supplies(probe, &tree, rails.as_ref(), phy);
        if let Some((repeater, _, _)) = usb_port::repeater(&tree, phy) {
            vote_supplies(probe, &tree, rails.as_ref(), repeater);
        }
    }
    port.is_interrupting = interrupt_of(&tree, found.core_node, 0)
        .and_then(|interrupt| probe.route_interrupt(&interrupt).ok())
        .is_some_and(|line| connect_line(probe, line, (acknowledge, port.core_base), &USB_EVENTS));
    set_status(port.core_start, "waiting for its thread");
    if port.firmware_runs_it(found.master_clock) {
        port.take_over(probe);
    }
    PORTS.lock().push(port);
    Ok(())
}

fn pause<P: Platform>(microseconds: u32) {
    if microseconds >= LONGEST_SPIN_US {
        crate::thread::sleep::<P>(Duration::from_micros(u64::from(microseconds)));
        return;
    }
    let ticks =
        eggos_hal::time::mul_div_ceil(u64::from(microseconds), P::clock_frequency(), 1_000_000);
    let end = P::clock_ticks().saturating_add(ticks);
    while P::clock_ticks() < end {
        core::hint::spin_loop();
    }
}

impl Lines {
    fn power_up<P: Platform>(&self) -> bool {
        let mut deadline = Deadline::after::<P>(STEP_TIMEOUT_MS);
        self.domain.as_ref().is_none_or(|domain| {
            domain
                .controller
                .power_up(domain.index, &mut || deadline.keep_waiting())
        })
    }

    fn start_clocks<P: Platform>(&self) -> bool {
        self.clocks.iter().all(|clock| {
            let mut deadline = Deadline::after::<P>(STEP_TIMEOUT_MS);
            !clock.controller.has_clock(clock.index)
                || clock
                    .controller
                    .start_clock(clock.index, &mut pause::<P>, &mut || {
                        deadline.keep_waiting()
                    })
        })
    }

    fn are_clocks_running(&self) -> bool {
        self.clocks.iter().all(|clock| {
            !clock.controller.has_clock(clock.index) || clock.controller.clock_runs(clock.index)
        })
    }

    fn pulse_resets<P: Platform>(&self, microseconds: u32) {
        for held in [true, false] {
            for reset in &self.resets {
                reset.controller.set_reset(reset.index, held);
            }
            pause::<P>(microseconds);
        }
    }
}

impl Port {
    fn core_regs(&self) -> Mmio {
        // SAFETY: the core's register window, which probe mapped for good, for this port alone.
        unsafe { Mmio::new(self.core_base, dwc3::REGISTER_BYTES) }
    }

    fn core(&self) -> Dwc3<Mmio> {
        Dwc3 {
            regs: self.core_regs(),
            ports: self.usb2.len(),
            quirks: self.quirks,
        }
    }

    fn firmware_runs_it(&self, master: Option<Line>) -> bool {
        let is_powered = self
            .lines
            .domain
            .as_ref()
            .is_some_and(|domain| domain.controller.domain_is_up(domain.index));
        let is_clocked = master.is_some_and(|master| {
            self.lines.clocks.iter().any(|clock| {
                clock.index == master.index && clock.controller.clock_runs(clock.index)
            })
        });
        if !is_powered || !is_clocked || self.roles == Roles::Device {
            return false;
        }
        let core = self.core();
        core.answers() && core.role() == Some(Role::Host) && xhci::is_any_port_connected(&core.regs)
    }

    fn take_over(&mut self, probe: &mut dyn Probe) {
        let deadline = probe.deadline(START_TIMEOUT_MS);
        let mut start = deadline.again_after(START_TIMEOUT_MS);
        let started = self.new_host(&mut || start.keep_waiting());
        match started {
            Ok(mut xhci) => {
                let mut settle = deadline.again_after(SETTLE_MS);
                let mut attach = deadline.again_after(SETTLE_MS + ATTACH_TIMEOUT_MS);
                xhci.attach_devices(&mut || settle.keep_waiting(), &mut || attach.keep_waiting());
                self.host = Some(UsbHost::new(xhci, self.is_interrupting));
                self.is_host_running = true;
                for place in &mut self.usb3 {
                    place.is_clocked = place.lines.are_clocks_running();
                }
                self.setting = Some(Setting {
                    role: Role::Host,
                    is_reversed: self
                        .usb3
                        .iter()
                        .any(|place| place.is_clocked && place.phy.is_reversed()),
                    has_usb3: !self.usb3.is_empty(),
                });
                set_status(self.core_start, "a host, as the firmware left it");
            }
            Err(words) => set_status(self.core_start, words),
        }
    }

    fn new_host(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<Xhci<Mmio, DmaRegion>, &'static str> {
        let memory = self.memory(xhci::MEMORY_BYTES)?;
        let mut xhci =
            Xhci::new(self.core_regs(), memory, keep_waiting).map_err(|(error, memory)| {
                if let Some(memory) = memory {
                    // SAFETY: handed back only by a controller that is halted or never had it.
                    unsafe { memory.free() };
                }
                error.description()
            })?;
        if self.is_interrupting {
            xhci.enable_interrupts();
        }
        Ok(xhci)
    }

    fn memory(&self, bytes: usize) -> Result<DmaRegion, &'static str> {
        DmaRegion::allocate_for(bytes, self.dma)
            .ok_or("this CPU's caches cannot be kept in step with the USB controller")?
            .map_err(|_| "no memory for the USB controller's rings")
    }

    fn connector(&self) -> Option<qualcomm_adsp::Connector> {
        self.usb3
            .iter()
            .find_map(|place| qualcomm_adsp::connector(place.start))
    }

    fn is_plugged(&self) -> bool {
        self.connector()
            .and_then(|connector| connector.status)
            .is_none_or(|status| status.connected)
    }

    fn follow_bus_power(&mut self) {
        let is_plugged = self.is_plugged();
        if self.is_bus_powered != is_plugged {
            self.is_bus_powered = is_plugged;
            self.glue.set_bus_powered(is_plugged);
        }
    }

    fn try_again_later<P: Platform>(&mut self) {
        self.retry = (self.tries_left > 0).then(|| Deadline::after::<P>(RETRY_MS));
        self.tries_left = self.tries_left.saturating_sub(1);
    }

    fn wanted(&self) -> Setting {
        let current = self.setting.unwrap_or(Setting {
            role: Role::Host,
            is_reversed: false,
            has_usb3: !self.usb3.is_empty(),
        });
        let role = match self.roles {
            Roles::Host => Some(Role::Host),
            Roles::Device => Some(Role::Device),
            Roles::Either => None,
        };
        let Some(connector) = self.connector() else {
            return Setting {
                role: role.unwrap_or(current.role),
                ..current
            };
        };
        let partner_role = match connector.status {
            Some(status) if status.connected && !status.is_host() => Role::Device,
            Some(status) if status.connected => Role::Host,
            _ => {
                return Setting {
                    role: role.unwrap_or(current.role),
                    ..current
                };
            }
        };
        Setting {
            role: role.unwrap_or(partner_role),
            is_reversed: connector.reversed.unwrap_or(current.is_reversed),
            has_usb3: !self.usb3.is_empty() && connector.display_port_lanes != Some(ALL_LANES),
        }
    }

    fn follow<P: Platform>(&mut self) {
        let wanted = self.wanted();
        let is_in_use =
            self.is_host_running && self.host.as_ref().is_some_and(UsbHost::has_mounted_disk);
        let is_changed = self.setting != Some(wanted);
        let is_due = self
            .retry
            .as_mut()
            .is_some_and(|retry| !retry.keep_waiting());
        if is_in_use || !(is_changed || is_due) {
            return;
        }
        if is_changed {
            self.tries_left = MOST_RETRIES;
        }
        self.retry = None;
        self.stop::<P>();
        self.setting = Some(wanted);
        let words = match self.start::<P>(wanted) {
            Ok(words) => words,
            Err(words) => {
                self.try_again_later::<P>();
                words
            }
        };
        set_status(self.core_start, words);
    }

    fn stop<P: Platform>(&mut self) {
        if self.is_host_running {
            self.is_host_running = false;
            if let Some(host) = &mut self.host {
                host.stop::<P>();
            }
        }
        let network = self.network.lock().take();
        if let Some(mut network) = network {
            let mut deadline = Deadline::after::<P>(STEP_TIMEOUT_MS);
            let halted = network.disconnect(&mut || deadline.keep_waiting());
            self.is_bus_powered = false;
            self.glue.set_bus_powered(false);
            if halted {
                // SAFETY: the controller halted, so it no longer reaches its memory.
                unsafe { network.into_memory().free() };
            }
        }
        for place in self.usb3.iter().filter(|place| place.is_clocked) {
            place.phy.stop();
        }
    }

    fn start_phys<P: Platform>(&mut self, setting: Setting) -> Result<bool, &'static str> {
        for place in &self.usb2 {
            if !place.lines.power_up::<P>() || !place.lines.start_clocks::<P>() {
                return Err("the USB 2 PHY's clocks did not start");
            }
            place.lines.pulse_resets::<P>(RESET_US);
            if let Some((arbiter, repeater)) = &place.repeater {
                let mut deadline = Deadline::after::<P>(STEP_TIMEOUT_MS);
                let is_running = repeater.start(arbiter, setting.role == Role::Host, &mut || {
                    deadline.keep_waiting()
                });
                if is_running != Ok(true) {
                    return Err("the USB 2 repeater did not start");
                }
            }
            if !place.phy.start(&mut pause::<P>) {
                return Err("the USB 2 PHY did not start");
            }
        }
        if !setting.has_usb3 {
            return Ok(false);
        }
        Ok(self.usb3.iter_mut().all(|place| {
            if !place.lines.power_up::<P>() || !place.lines.start_clocks::<P>() {
                return false;
            }
            place.is_clocked = true;
            if !place.phy.display_port_runs() {
                place.lines.pulse_resets::<P>(RESET_US);
            }
            let mut deadline = Deadline::after::<P>(STEP_TIMEOUT_MS);
            place
                .phy
                .start(setting.is_reversed, &mut || deadline.keep_waiting())
        }))
    }

    fn start<P: Platform>(&mut self, setting: Setting) -> Result<&'static str, &'static str> {
        if !self.lines.power_up::<P>() {
            return Err("the USB controller's power domain did not come up");
        }
        self.lines.pulse_resets::<P>(CONTROLLER_RESET_US);
        if !self.lines.start_clocks::<P>() {
            return Err("the USB controller's clocks did not start");
        }
        let has_usb3 = self.start_phys::<P>(setting)?;
        if !has_usb3 {
            self.glue.run_from_usb2_clock(&mut pause::<P>);
        }
        let core = self.core();
        if !core.answers() {
            return Err("no DWC3 controller answers");
        }
        core.take_role(setting.role, &mut pause::<P>);
        match setting.role {
            Role::Host => self.start_host::<P>()?,
            Role::Device => self.start_network::<P>(core, has_usb3)?,
        }
        Ok(match (setting.role, has_usb3) {
            (Role::Host, true) => "a host with USB3",
            (Role::Host, false) => "a host with USB 2",
            (Role::Device, _) => "a network adapter for the computer it is plugged into",
        })
    }

    fn start_host<P: Platform>(&mut self) -> Result<(), &'static str> {
        match &mut self.host {
            Some(host) => host.restart::<P>()?,
            None => {
                let mut deadline = Deadline::after::<P>(START_TIMEOUT_MS);
                let xhci = self.new_host(&mut || deadline.keep_waiting())?;
                self.host = Some(UsbHost::new(xhci, self.is_interrupting));
            }
        }
        self.is_host_running = true;
        Ok(())
    }

    fn start_network<P: Platform>(
        &mut self,
        core: Dwc3<Mmio>,
        has_usb3: bool,
    ) -> Result<(), &'static str> {
        let memory = self.memory(dwc3_device::MEMORY_BYTES)?;
        let [_, computer] = self.macs;
        let function = NetworkFunction::new(computer.0);
        let mut device =
            Dwc3Device::new(core, memory, function, pause::<P>).map_err(|(error, memory)| {
                // SAFETY: handed back before any device was given it.
                unsafe { memory.free() };
                error.description()
            })?;
        self.follow_bus_power();
        let mut deadline = Deadline::after::<P>(STEP_TIMEOUT_MS);
        let connected = device.connect(has_usb3, &mut || deadline.keep_waiting());
        *self.network.lock() = Some(device);
        connected.map_err(|error| error.description())?;
        if !self.is_network_attached {
            let [own, _] = self.macs;
            crate::net::attach_usb::<P>(Box::new(UsbNetwork {
                slot: self.network.clone(),
                mac: own,
            }))?;
            self.is_network_attached = true;
        }
        Ok(())
    }

    fn service<P: Platform>(&mut self, look_at_hubs: bool) {
        self.follow::<P>();
        if self.is_host_running
            && let Some(host) = &mut self.host
        {
            crate::input::DEVICE_EVENTS.raise::<P>();
            if !host.service::<P>(look_at_hubs) {
                self.host = None;
                self.is_host_running = false;
                self.try_again_later::<P>();
                set_status(self.core_start, "the USB controller stopped answering");
            }
            return;
        }
        if self.network.lock().is_some() {
            self.follow_bus_power();
        }
        let mut network = self.network.lock();
        if let Some(device) = network.as_mut() {
            device.service();
            drop(network);
            crate::net::DEVICE_EVENTS.raise::<P>();
        }
    }

    fn look_after_ms(&self) -> u64 {
        let is_polled = !self.is_interrupting && self.network.lock().is_some();
        let needs_looks = self.retry.is_some()
            || self.is_host_running && self.host.as_ref().is_some_and(UsbHost::needs_looks);
        match (is_polled, needs_looks, self.is_interrupting) {
            (true, _, _) => POLL_MS,
            (false, true, _) | (false, false, false) => HUB_LOOK_MS,
            (false, false, true) => IDLE_LOOK_MS,
        }
    }
}

struct UsbNetwork {
    slot: NetworkSlot,
    mac: MacAddress,
}

impl NetDevice for UsbNetwork {
    fn mac(&self) -> MacAddress {
        self.mac
    }
    fn mtu(&self) -> usize {
        NETWORK_MTU
    }
    fn is_link_up(&self) -> bool {
        self.slot
            .lock()
            .as_ref()
            .is_some_and(Dwc3Device::is_link_up)
    }
    fn receive(&mut self, frame: &mut [u8]) -> Option<usize> {
        self.slot.lock().as_mut()?.receive(frame)
    }
    fn transmit(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        self.slot
            .lock()
            .as_mut()
            .ok_or("no computer uses the USB network")?
            .transmit(frame)
            .map_err(|error| error.description())
    }
}

static IS_SERVING: AtomicBool = AtomicBool::new(false);

/// Starts the thread that starts and serves the ports probe found.
pub fn start<P: Platform>() {
    if PORTS.lock().is_empty() || IS_SERVING.swap(true, Ordering::AcqRel) {
        return;
    }
    usb::set_wakes::<P>();
    qualcomm_adsp::watch_connectors(&USB_EVENTS);
    if crate::thread::spawn::<P, _>(serve::<P>).is_err() {
        IS_SERVING.store(false, Ordering::Release);
    }
}

fn serve<P: Platform>() {
    let mut ports = core::mem::take(&mut *PORTS.lock());
    let mut last_hub_look = P::clock_ticks();
    let hub_look_ticks = eggos_hal::time::mul_div_ceil(HUB_LOOK_MS, P::clock_frequency(), 1000);
    loop {
        let mut seen = USB_EVENTS.raised();
        let now = P::clock_ticks();
        let look_at_hubs = now.saturating_sub(last_hub_look) >= hub_look_ticks;
        if look_at_hubs {
            last_hub_look = now;
        }
        for port in &mut ports {
            port.service::<P>(look_at_hubs);
        }
        let look_after = ports
            .iter()
            .map(Port::look_after_ms)
            .min()
            .unwrap_or(IDLE_LOOK_MS);
        Deadline::after::<P>(look_after).sleep_until_raised(&USB_EVENTS, &mut seen);
    }
}
