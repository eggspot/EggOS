//! Wired Ethernet adapters on PCI (D240, D615): Intel's e1000, e1000e, igb, igc and ixgbe,
//! Realtek's RTL8111/8168, RTL8125 and RTL8139, the first one found installed as the network
//! stack's adapter ([`crate::net`]), polled.

use super::dma::DmaRegion;
use super::{
    DeviceId, DmaCoherence, DriverDescriptor, Identity, Match, Probe, ProbeError, ProbePass,
};
use crate::net::NetDevice;
use alloc::boxed::Box;
use eggos_drivers::ethernet::adapter::{self, kind_of};
use eggos_drivers::ethernet::{
    self, MAX_JUMBO_MTU, MEMORY_BYTES, STANDARD_MTU, WakeOnLan, frame_bytes_for,
};
use eggos_drivers::io::Mmio;
use eggos_drivers::pci;
use eggos_net::ethernet::MacAddress;

const NETWORK: u8 = 0x02;
const ETHERNET: u8 = 0x00;
const START_TIMEOUT_MS: u64 = 1_000;
const SMALLEST_MTU: usize = 68;

/// The PCI function of the adapter whose Wake-on-LAN is on, for [`arm_wake`].
static WAKE_FUNCTION: crate::sync::SpinLock<Option<pci::Address>> = crate::sync::SpinLock::new(None);

/// Lets the adapter whose Wake-on-LAN is on signal a wake from the bus (its power management
/// capability's PME enable, its old PME status cleared), as the machine goes to sleep or powers
/// off (D708). Nothing when no adapter wakes the machine or it has no such capability.
pub fn arm_wake() {
    let Some(address) = *WAKE_FUNCTION.lock() else {
        return;
    };
    if let Some(config) = super::interrupts::kept_configuration() {
        pci::arm_wake(config, address);
    }
}

/// Ethernet controllers (PCI class 02h, subclass 00h) of the kinds the drivers take.
pub static ETHERNET_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "ethernet",
    pass: ProbePass::Device,
    matches: &[Match::PciClass {
        class: NETWORK,
        subclass: ETHERNET,
    }],
    probe: probe_ethernet,
};

type Adapter = adapter::Adapter<Mmio, DmaRegion>;

/// An adapter with the MTU and wake setting the stack gave it (D708).
struct Ethernet {
    adapter: Adapter,
    function: pci::Address,
    mtu: usize,
    wake: bool,
}

impl NetDevice for Ethernet {
    fn mac(&self) -> MacAddress {
        MacAddress(self.adapter.mac())
    }

    fn mtu(&self) -> usize {
        self.mtu
    }

    fn is_link_up(&self) -> bool {
        self.adapter.is_link_up()
    }

    fn receive(&mut self, frame: &mut [u8]) -> Option<usize> {
        self.adapter.receive(frame)
    }

    fn transmit(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        self.adapter
            .transmit(frame)
            .map_err(ethernet::Error::description)
    }

    fn max_mtu(&self) -> usize {
        match self.adapter.takes_jumbo_frames() {
            true => MAX_JUMBO_MTU,
            false => STANDARD_MTU,
        }
    }

    fn set_mtu(&mut self, mtu: usize) -> Result<(), &'static str> {
        if !(SMALLEST_MTU..=self.max_mtu()).contains(&mtu) {
            return Err("the MTU is outside what the adapter takes");
        }
        self.adapter
            .set_max_frame(frame_bytes_for(mtu.max(STANDARD_MTU)))
            .map_err(ethernet::Error::description)?;
        self.mtu = mtu;
        Ok(())
    }

    fn wake_on_lan(&self) -> Option<bool> {
        Some(self.wake)
    }

    fn set_wake_on_lan(&mut self, on: bool) -> Result<(), &'static str> {
        let wake = match on {
            true => WakeOnLan::MagicPacket,
            false => WakeOnLan::Off,
        };
        self.adapter.set_wake_on_lan(wake);
        self.wake = on;
        *WAKE_FUNCTION.lock() = on.then_some(self.function);
        Ok(())
    }
}

fn probe_ethernet(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let node = *probe
        .table()
        .get(id)
        .ok_or(ProbeError::Refused("no such device"))?;
    let Identity::Pci(function) = node.identity else {
        return Err(ProbeError::Refused("not a PCI function"));
    };
    let kind = kind_of(function.vendor_id, function.device_id).ok_or(ProbeError::Refused(
        "an Ethernet adapter no driver takes yet",
    ))?;
    if node.dma != DmaCoherence::Coherent {
        return Err(ProbeError::Refused("the device's DMA is not coherent"));
    }
    let region = node.regions().next().ok_or(ProbeError::Refused(
        "the adapter's registers are not in memory space",
    ))?;
    let length = usize::try_from(region.len())
        .map_err(|_| ProbeError::Refused("the register block is too large"))?;
    let base = probe.map_window(region)?;
    let config = probe
        .pci_config()
        .ok_or(ProbeError::Refused("no PCI configuration space"))?;
    pci::enable_memory_and_bus_master(config, function.address);
    // SAFETY: the adapter's first memory BAR is its register block, mapped as device memory by
    // `map_window` for as long as the kernel runs; only this driver drives the adapter.
    let regs = unsafe { Mmio::new(base, length) };
    let memory = DmaRegion::allocate(MEMORY_BYTES)
        .map_err(|_| ProbeError::Refused("no memory for the adapter's rings"))?;
    let mut deadline = probe.deadline(START_TIMEOUT_MS);
    let mut keep_waiting = || deadline.keep_waiting();
    let refuse = |(error, memory): (ethernet::Error, DmaRegion)| {
        // SAFETY: the drivers hand the memory back only before the adapter was given it.
        unsafe { memory.free() };
        ProbeError::Refused(error.description())
    };
    let mut adapter = Adapter::start(kind, regs, memory, &mut keep_waiting).map_err(refuse)?;
    let interrupting = matches!(adapter, Adapter::E1000(_))
        && super::message_interrupts::connect(probe, id, &crate::net::DEVICE_EVENTS).is_ok();
    if interrupting {
        adapter.enable_interrupts();
    }
    let device = Ethernet {
        adapter,
        function: function.address,
        mtu: STANDARD_MTU,
        wake: false,
    };
    match interrupting {
        true => crate::net::install_interrupting(Box::new(device)),
        false => crate::net::install(Box::new(device)),
    }
    .map_err(|_| ProbeError::Refused("a network adapter is already in use"))
}
