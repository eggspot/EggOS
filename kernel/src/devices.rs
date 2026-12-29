//! The driver model (M5, D110): devices the firmware describes, and the drivers built into the
//! kernel that bind to them.
//!
//! - **Discovery.** At boot the buses describe what they find as plain [`DeviceNode`]s, an
//!   identity and resources (register ranges, interrupts, DMA coherence), in a [`DeviceTable`]
//!   on the heap, as large as what was found: every enabled device-tree node with a
//!   `compatible` on AArch64 and RISC-V, every PCI function the firmware's `MCFG` lets the
//!   kernel reach on x86_64.
//! - **Drivers.** A driver is a `const` [`DriverDescriptor`]: a name, a probe pass, a match table
//!   and a probe function. [`BUILTIN`] lists those the kernel's cargo features build in, so a
//!   driver not enabled costs nothing (D18).
//! - **Probing.** Passes run in order, interrupt controllers, then buses, then devices (as
//!   FreeBSD's bus passes), each offering every unbound device to the driver that matches it
//!   best ([`best_driver`]). A bus driver adds the devices it finds behind a device as its
//!   children (a virtio transport adds the virtio device), which the later passes probe; a
//!   driver that finds nothing there ([`ProbeError::Absent`], an empty virtio-mmio slot)
//!   leaves the device unbound.
//! - **The `devices` capability** ([`for_each`]) lists them all with their binding;
//!   `/proc/driver/devices` ([`devices_text`]) is what its front-ends read (D22, D184): `device
//!   list`, the MCP tool `device_list` and Settings' About.
//! - **Interrupts** ([`interrupts`], D184): a driver connects its device's line, whose handler
//!   quiets the device and wakes the driver's thread.

mod acpi_bus;
pub mod acpi_namespace;
#[cfg(any(test, feature = "vendor-gpus"))]
pub mod amd_display;
#[cfg(any(test, feature = "vendor-gpus"))]
mod amd_render;
#[cfg(any(test, feature = "apple-display"))]
pub mod apple_display;
mod channel_bus;
pub mod dma;
#[cfg(any(test, feature = "ethernet"))]
pub mod ethernet;
mod fdt_bus;
pub mod gic_its;
#[cfg(any(test, feature = "gpio"))]
pub mod gpio;
#[cfg(any(test, feature = "i2c-hid"))]
pub mod i2c;
#[cfg(any(test, feature = "intel-display"))]
pub mod intel_display;
#[cfg(any(test, feature = "intel-display"))]
mod intel_render;
#[cfg(any(test, feature = "intel-wifi"))]
pub mod intel_wifi;
pub mod interrupts;
pub mod message_interrupts;
pub mod modules;
#[cfg(any(test, feature = "vendor-gpus"))]
mod nvidia_render;
mod pci_bus;
pub mod pci_hotplug;
#[cfg(any(test, feature = "qualcomm-adsp"))]
pub mod qualcomm_adsp;
#[cfg(any(test, feature = "qualcomm-adsp"))]
mod qualcomm_adsp_audio;
#[cfg(any(
    test,
    target_arch = "aarch64",
    feature = "qualcomm-adsp",
    feature = "soc-display"
))]
pub mod qualcomm_pmic;
#[cfg(any(test, feature = "qualcomm-usb"))]
pub mod qualcomm_usb;
#[cfg(any(test, feature = "rtc"))]
pub mod rtc;
pub(crate) mod selftest;
#[cfg(any(test, feature = "soc-display"))]
pub mod soc_display;
#[cfg(any(test, feature = "hd-audio"))]
pub mod sound;
#[cfg(any(test, feature = "nvme", feature = "ahci"))]
pub mod storage;
pub mod type_c_phys;
#[cfg(any(test, feature = "xhci"))]
pub mod usb;
#[cfg(any(test, feature = "vendor-gpus"))]
pub mod vendor_gpus;
#[cfg(any(test, feature = "virtio"))]
pub mod virtio;
pub mod window;

use crate::memory::Memory;
use crate::sync::LeafSpinLock;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt::Write;
use eggos_drivers::pci::{self, ConfigSpace};
use eggos_hal::fdt::InterruptSpecifier;
use eggos_hal::{DeviceLine, InterruptMessage, PhysicalRange, Platform};

/// Register ranges a device records: a PCI function's six BARs, by BAR number.
pub const MAX_REGIONS: usize = 6;
/// Interrupts a device records.
pub const MAX_INTERRUPTS: usize = 2;

/// A device's place in the [`DeviceTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(u16);

impl DeviceId {
    /// The device's index in the table, in discovery order.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// When a driver probes: every device is offered to interrupt controller drivers first, then
/// to bus drivers, then to device drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProbePass {
    InterruptController,
    Bus,
    Device,
}

impl ProbePass {
    /// Every pass, in order.
    pub const ALL: [ProbePass; 3] = [Self::InterruptController, Self::Bus, Self::Device];
}

/// One entry of a driver's match table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// A device-tree `compatible` string.
    Compatible(&'static [u8]),
    /// A PCI function's vendor and device id.
    PciId { vendor: u16, device: u16 },
    /// A PCI function of a vendor whose device id is in `first..=last`.
    PciIdRange { vendor: u16, first: u16, last: u16 },
    /// A PCI function's class and subclass.
    PciClass { class: u8, subclass: u8 },
    /// A PCI function of a vendor, of a class and subclass (#221).
    PciVendorClass {
        vendor: u16,
        class: u8,
        subclass: u8,
    },
    /// An ACPI `_HID` or `_CID` (D252).
    AcpiHid(&'static [u8]),
    /// A virtio device type, behind any transport.
    VirtioId(u32),
    /// A channel device's control-unit type (D322).
    ControlUnit(u16),
}

impl Match {
    /// How well this entry matches `identity`: `None` if it does not, else a rank, lower being
    /// more specific. A device-tree match ranks by the position of the matching string in the
    /// device's `compatible` list (its most specific string is first); a PCI id ranks 0, an
    /// id range or a vendor's class 1, a class 2; a virtio type 0.
    pub fn rank(&self, identity: &Identity) -> Option<u32> {
        match (*self, identity) {
            (Match::Compatible(wanted), Identity::DeviceTree { compatible, .. }) => compatible
                .split(|&byte| byte == 0)
                .filter(|string| !string.is_empty())
                .position(|string| string == wanted)
                .map(|position| position as u32),
            (Match::PciId { vendor, device }, Identity::Pci(function)) => {
                (function.vendor_id == vendor && function.device_id == device).then_some(0)
            }
            (
                Match::PciIdRange {
                    vendor,
                    first,
                    last,
                },
                Identity::Pci(function),
            ) => {
                let in_range = (first..=last).contains(&function.device_id);
                (function.vendor_id == vendor && in_range).then_some(1)
            }
            (Match::PciClass { class, subclass }, Identity::Pci(function)) => {
                (function.class == class && function.subclass == subclass).then_some(2)
            }
            (
                Match::PciVendorClass {
                    vendor,
                    class,
                    subclass,
                },
                Identity::Pci(function),
            ) => {
                let of_class = function.class == class && function.subclass == subclass;
                (function.vendor_id == vendor && of_class).then_some(1)
            }
            (Match::VirtioId(wanted), Identity::Virtio { device_type, .. }) => {
                (*device_type == wanted).then_some(0)
            }
            (Match::ControlUnit(wanted), Identity::Channel { control_unit, .. }) => {
                (*control_unit == wanted).then_some(0)
            }
            (Match::AcpiHid(wanted), Identity::Acpi { hid, cid, .. }) => {
                if acpi_bus::text(hid) == wanted {
                    Some(0)
                } else {
                    (acpi_bus::text(cid) == wanted).then_some(1)
                }
            }
            _ => None,
        }
    }
}

/// Why a driver did not take a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    /// Nothing is there (an empty slot): the device stays unbound, which is no failure.
    Absent,
    /// The driver cannot drive the device, for this reason.
    Refused(&'static str),
}

/// What a probe function is given: the table and what the kernel lends drivers.
pub trait Probe {
    /// The device table, being probed.
    fn table(&mut self) -> &mut DeviceTable;
    /// Maps the device registers at `region` into the kernel's device window as device memory
    /// and returns the virtual address of `region.start`. Windows stay mapped.
    fn map_window(&mut self, region: PhysicalRange) -> Result<usize, ProbeError>;
    /// The PCI configuration space discovery found, if any.
    fn pci_config(&self) -> Option<&dyn ConfigSpace>;
    /// Maps memory a device shows at `region` (video memory behind a BAR) write-combining
    /// ([`window::map_write_combining`], D245, D496) and returns the virtual address of
    /// `region.start`. None by default.
    fn map_write_combining(&mut self, _region: PhysicalRange) -> Result<usize, ProbeError> {
        Err(ProbeError::Refused("no write-combining mappings"))
    }
    /// A zeroed framebuffer of at least `bytes` bytes for a device that takes its memory in
    /// pieces (D580): larger than one DMA block when the kernel can map several contiguously
    /// for the CPU ([`dma::DmaRegion::allocate_mapped`]), else one block.
    fn allocate_framebuffer(&mut self, bytes: usize) -> Result<dma::DmaRegion, ProbeError> {
        dma::DmaRegion::allocate(bytes)
            .map_err(|_| ProbeError::Refused("no memory for the framebuffer"))
    }
    /// The framebuffer the firmware lit and the loader passed on (D236), if any. None by
    /// default.
    fn boot_framebuffer(&self) -> Option<eggos_hal::handoff::Framebuffer> {
        None
    }
    /// A deadline `milliseconds` from now, for polling a device.
    fn deadline(&self, milliseconds: u64) -> Deadline;
    /// Routes the device-tree interrupt `specifier` to the boot CPU
    /// ([`Platform::route_device_interrupt`]). None by default.
    fn route_interrupt(
        &mut self,
        _specifier: &InterruptSpecifier,
    ) -> Result<DeviceLine, ProbeError> {
        Err(ProbeError::Refused("no device interrupts"))
    }
    /// Routes the device-tree interrupt `specifier` as a level line masked each time it fires
    /// ([`Platform::route_masked_device_interrupt`], D623). None by default.
    fn route_masked_interrupt(
        &mut self,
        _specifier: &InterruptSpecifier,
    ) -> Result<DeviceLine, ProbeError> {
        Err(ProbeError::Refused("no masked device interrupts"))
    }
    /// Takes a message-signalled interrupt for a device ([`Platform::message_interrupt`]). None
    /// by default.
    fn message_interrupt(&mut self) -> Result<(DeviceLine, InterruptMessage), ProbeError> {
        Err(ProbeError::Refused("no message-signalled interrupts"))
    }
    /// Takes a message-signalled interrupt for the PCI function whose requester id is
    /// `requester` (bus, device, function): through the ITS where there is one (D618), else as
    /// [`Self::message_interrupt`].
    fn message_interrupt_from(
        &mut self,
        _requester: u32,
    ) -> Result<(DeviceLine, InterruptMessage), ProbeError> {
        self.message_interrupt()
    }
    /// Turns LPIs on ([`Platform::enable_lpis`], D618). None by default.
    fn enable_lpis(
        &mut self,
        _properties: u64,
        _pending: u64,
        _id_bits: u32,
    ) -> Result<(u16, u64), ProbeError> {
        Err(ProbeError::Refused("no LPIs"))
    }
    /// The machine's channel subsystem ([`Platform::channel_subsystem`], D322). None by default.
    fn channel_subsystem(&self) -> Option<&'static dyn eggos_drivers::channel::ChannelSubsystem> {
        None
    }
    /// Routes the legacy interrupt input `global` ([`Platform::route_legacy_interrupt`], a PCI
    /// function's INTx, D413). None by default.
    fn legacy_interrupt(&mut self, _global: u32) -> Result<DeviceLine, ProbeError> {
        Err(ProbeError::Refused("no legacy interrupts"))
    }
    /// Disconnects and gives back `line` ([`crate::devices::interrupts::disconnect`], D413).
    /// Nothing by default.
    fn release_interrupt(&mut self, _line: DeviceLine) {}
    /// A driver starts probing a device: what it maps from here on is the probe's (D554).
    /// Nothing by default.
    fn probe_started(&mut self) {}
    /// The probe that [`Self::probe_started`] began refused the device or found it absent: the
    /// windows it mapped are given back ([`window::release`], D554). Nothing by default.
    fn probe_failed(&mut self) {}
    /// Says `line` was just connected, so it can join the CPUs' turns
    /// ([`crate::devices::interrupts::follow`], D536). Nothing by default.
    fn interrupt_connected(&mut self, _line: DeviceLine) {}
    /// The machine's device tree ([`Platform::device_tree`]), for a driver that follows a
    /// node's phandles (D547). None by default.
    fn device_tree(&self) -> Option<&'static [u8]> {
        None
    }
}

/// A driver built into the kernel.
#[derive(Debug)]
pub struct DriverDescriptor {
    pub name: &'static str,
    pub pass: ProbePass,
    pub matches: &'static [Match],
    /// Takes device `DeviceId` of the table `Probe` gives, or says why not.
    pub probe: fn(&mut dyn Probe, DeviceId) -> Result<(), ProbeError>,
}

impl DriverDescriptor {
    /// The best rank of the driver's match table for `identity`, if any entry matches.
    pub fn rank(&self, identity: &Identity) -> Option<u32> {
        self.matches
            .iter()
            .filter_map(|entry| entry.rank(identity))
            .min()
    }
}

/// The driver of `drivers` for `pass` whose match table ranks `identity` best; between equal
/// ranks, the first in `drivers`.
pub fn best_driver(
    drivers: &[&'static DriverDescriptor],
    pass: ProbePass,
    identity: &Identity,
) -> Option<&'static DriverDescriptor> {
    drivers
        .iter()
        .filter(|driver| driver.pass == pass)
        .filter_map(|driver| Some((driver.rank(identity)?, *driver)))
        .min_by_key(|&(rank, _)| rank)
        .map(|(_, driver)| driver)
}

/// The drivers this kernel was built with (cargo features, D18).
pub const BUILTIN: &[&DriverDescriptor] = &[
    #[cfg(any(test, feature = "virtio"))]
    &virtio::MMIO_DRIVER,
    #[cfg(any(test, feature = "virtio"))]
    &virtio::PCI_DRIVER,
    #[cfg(any(test, feature = "virtio"))]
    &virtio::CCW_DRIVER,
    #[cfg(any(test, feature = "virtio-iommu"))]
    &virtio::IOMMU_DRIVER,
    #[cfg(any(test, feature = "virtio-rng"))]
    &virtio::RNG_DRIVER,
    #[cfg(any(test, feature = "virtio-sound"))]
    &virtio::SOUND_DRIVER,
    #[cfg(any(test, feature = "virtio-gpu"))]
    &virtio::GPU_DRIVER,
    #[cfg(any(test, feature = "virtio-input"))]
    &virtio::INPUT_DRIVER,
    #[cfg(any(test, feature = "virtio-blk"))]
    &virtio::BLOCK_DRIVER,
    #[cfg(any(test, feature = "virtio-console"))]
    &virtio::CONSOLE_DRIVER,
    #[cfg(any(test, feature = "virtio-net"))]
    &virtio::NET_DRIVER,
    #[cfg(target_arch = "aarch64")]
    &gic_its::ITS_DRIVER,
    #[cfg(any(test, feature = "rtc"))]
    &rtc::PL031_DRIVER,
    #[cfg(any(test, feature = "rtc"))]
    &rtc::GOLDFISH_DRIVER,
    #[cfg(any(test, feature = "nvme"))]
    &storage::NVME_DRIVER,
    #[cfg(any(test, feature = "ahci"))]
    &storage::AHCI_DRIVER,
    #[cfg(any(test, feature = "xhci"))]
    &usb::XHCI_DRIVER,
    #[cfg(any(test, feature = "ethernet"))]
    &ethernet::ETHERNET_DRIVER,
    #[cfg(any(test, feature = "hd-audio"))]
    &sound::HD_AUDIO_DRIVER,
    #[cfg(any(test, all(feature = "vendor-gpus", feature = "amd-display")))]
    &vendor_gpus::AMD_DISPLAY_DRIVER,
    #[cfg(any(test, feature = "apple-display"))]
    &apple_display::APPLE_DISPLAY_DRIVER,
    #[cfg(any(test, feature = "soc-display"))]
    &soc_display::ROCKCHIP_DISPLAY_DRIVER,
    #[cfg(any(test, feature = "soc-display"))]
    &soc_display::ROCKCHIP_VOP2_DRIVER,
    #[cfg(any(test, feature = "soc-display"))]
    &soc_display::ALLWINNER_DISPLAY_DRIVER,
    #[cfg(any(test, feature = "soc-display"))]
    &soc_display::QUALCOMM_DISPLAY_DRIVER,
    #[cfg(any(test, feature = "soc-display"))]
    &soc_display::QUALCOMM_DPU_DRIVER,
    #[cfg(any(test, feature = "vendor-gpus"))]
    &vendor_gpus::NVIDIA_DISPLAY_DRIVER,
    #[cfg(any(test, feature = "intel-display"))]
    &intel_display::INTEL_DISPLAY_DRIVER,
    #[cfg(any(test, feature = "intel-wifi"))]
    &intel_wifi::INTEL_WIFI_DRIVER,
    #[cfg(any(test, feature = "gpio"))]
    &gpio::GPIO_DRIVER,
    #[cfg(any(test, feature = "i2c-hid"))]
    &i2c::I2C_HID_DRIVER,
    #[cfg(any(test, feature = "qualcomm-adsp"))]
    &qualcomm_adsp::QUALCOMM_ADSP_DRIVER,
    #[cfg(any(test, feature = "qualcomm-usb"))]
    &qualcomm_usb::QUALCOMM_USB_DRIVER,
];

/// Lets the network adapter whose Wake-on-LAN is on signal a wake from the bus, whether a
/// built-in driver or a module drives it (D708, #192).
pub fn arm_network_wake() {
    #[cfg(any(test, feature = "ethernet"))]
    ethernet::arm_wake();
    modules::arm_wake();
}

/// What the Wi-Fi adapter reached, for `/proc/driver/wifi` (D274, D275): the `intel-wifi`
/// module's station when it runs one, the built-in driver's otherwise.
pub fn wifi_status() -> alloc::string::String {
    if let Some(status) = modules::wireless_status() {
        return status;
    }
    #[cfg(any(test, feature = "intel-wifi"))]
    return intel_wifi::status();
    #[cfg(not(any(test, feature = "intel-wifi")))]
    return alloc::string::String::from("no Wi-Fi driver in this kernel");
}

/// What the GPUs without a display driver of their own said at probe (D448): one line each.
pub fn display_hardware_text() -> alloc::string::String {
    let mut all = modules::summary();
    #[cfg(any(test, feature = "intel-display"))]
    all.insert_str(0, &intel_render::summary());
    #[cfg(any(test, feature = "vendor-gpus"))]
    all.insert_str(0, &vendor_gpus::summary());
    all
}

/// Starts loading the Intel display's firmware (D444), or AMD's display microcontroller's
/// (D514), or NVIDIA's GSP-RM (D522), once the file systems are mounted; and the thread that keeps
/// Apple's DCPs answered (#196); and Intel's, AMD's and
/// NVIDIA's GPUs for programs (#240).
pub fn start_display_firmware<P: eggos_hal::Platform>() {
    #[cfg(any(test, feature = "apple-display"))]
    let _ = apple_display::start::<P>();
    #[cfg(any(test, feature = "intel-display"))]
    let _ = intel_display::start_firmware::<P>();
    #[cfg(any(test, feature = "intel-display"))]
    let _ = intel_render::start::<P>();
    #[cfg(any(test, feature = "vendor-gpus"))]
    let _ = amd_display::start_firmware::<P>();
    #[cfg(any(test, feature = "vendor-gpus"))]
    let _ = vendor_gpus::start_gsp::<P>();
    #[cfg(any(test, feature = "vendor-gpus"))]
    let _ = amd_render::start::<P>();
}

/// The regular file at `path` whole, when it is there and at most `largest` bytes: the
/// firmware a driver loads once the file systems are mounted.
pub(crate) fn read_firmware(path: &str, largest: u64) -> Option<alloc::vec::Vec<u8>> {
    let root = crate::vfs::root();
    let node = crate::vfs::resolve(root, root, path.as_bytes()).ok()?;
    let size = node.attributes().size;
    if node.kind() != crate::vfs::NodeKind::Regular || size > largest {
        return None;
    }
    let bytes = crate::linux::exec::ProgramBytes::read(node, size, size).ok()?;
    Some(bytes.bytes().to_vec())
}

/// Starts bringing the Wi-Fi adapter up once the file systems are mounted (D274).
pub fn start_wifi<P: eggos_hal::Platform>() {
    #[cfg(any(test, feature = "intel-wifi"))]
    let _ = intel_wifi::start::<P>();
}

/// Tells the drivers that follow a screen that the one named `name` was lit or went dark: the
/// MSM8996's sound, whose HDMI port runs only beside its screen (#238).
#[cfg_attr(not(any(test, feature = "qualcomm-adsp")), expect(unused_variables))]
pub fn screen_changed<P: eggos_hal::Platform>(name: &str) {
    #[cfg(any(test, feature = "qualcomm-adsp"))]
    qualcomm_adsp_audio::screen_changed::<P>(name);
}

/// Starts the coprocessors whose firmware the file systems hold (#230): a Snapdragon laptop's
/// ADSP, which reports USB-C plugs and the battery, and the MSM8996's, which plays the sound.
pub fn start_coprocessors<P: eggos_hal::Platform>() {
    #[cfg(any(test, feature = "qualcomm-adsp"))]
    let _ = qualcomm_adsp::start::<P>();
}

/// What the USB ports of a system on a chip reached, for `/proc/driver/usb` (#239): a line
/// each, and one for the coprocessor that serves their USB-C connectors.
pub fn usb_text() -> alloc::string::String {
    #[cfg(any(test, feature = "qualcomm-usb"))]
    return qualcomm_usb::status_text();
    #[cfg(not(any(test, feature = "qualcomm-usb")))]
    return alloc::string::String::new();
}

/// Starts the threads that serve USB devices plugged in and out (#239), once the file systems
/// are mounted, and again after a controller was plugged in.
pub fn start_usb<P: eggos_hal::Platform>() {
    #[cfg(any(test, feature = "xhci"))]
    usb::start::<P>();
    #[cfg(any(test, feature = "qualcomm-usb"))]
    qualcomm_usb::start::<P>();
}

/// Starts the GPIO controllers' interrupt threads (D789).
pub fn start_gpio<P: eggos_hal::Platform>() {
    #[cfg(any(test, feature = "gpio"))]
    gpio::start::<P>();
}

/// What a device is, as the bus that found it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// A device-tree node: its name with its unit address, and its `compatible` strings (each
    /// ended by a NUL, most specific first).
    DeviceTree {
        name: &'static [u8],
        compatible: &'static [u8],
    },
    /// A PCI function.
    Pci(pci::Function),
    /// A virtio device behind a transport its parent's driver set up; `transport` is that
    /// driver's handle for it.
    Virtio { device_type: u32, transport: u8 },
    /// A device the ACPI namespace declares (D252): its `_HID` and `_CID`, NUL-padded, its
    /// namespace path, and its place on an I2C bus when it names one (D462).
    Acpi {
        hid: [u8; acpi_bus::ID_BYTES],
        cid: [u8; acpi_bus::ID_BYTES],
        path: [u8; acpi_bus::PATH_BYTES],
        i2c: Option<acpi_bus::I2cTarget>,
        /// The global system interrupt its `_CRS` names first (D789).
        interrupt: Option<u32>,
    },
    /// A device on an s390x I/O subchannel (D322): the subchannel's identification word, the
    /// device number, and the control unit's type and model from `SENSE ID` (0 when it did not
    /// answer).
    Channel {
        subchannel: u32,
        device_number: u16,
        control_unit: u16,
        model: u8,
    },
}

/// Whether a device's DMA sees the CPU's caches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaCoherence {
    Coherent,
    /// Needs cache maintenance around DMA: drivers that do it take a region made by
    /// `dma::DmaRegion::allocate_for` (D563); the others refuse the device.
    NonCoherent,
}

/// How a device's driver hears from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The driver looks at the device when it needs to: at intervals, or until an answer came.
    Polled,
    /// The device interrupts the driver ([`interrupts`], D184).
    Interrupts,
}

/// Which driver, if any, has a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    Unbound,
    Bound(&'static str),
    /// The driver named refused it, for the reason given.
    Refused(&'static str, &'static str),
}

/// A device: what it is and the resources the firmware gave it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceNode {
    pub identity: Identity,
    /// The device whose driver found this one, if not a firmware description.
    pub parent: Option<DeviceId>,
    /// Register ranges, in the firmware's order (a PCI function's by BAR number); empty slots
    /// are empty ranges.
    pub regions: [PhysicalRange; MAX_REGIONS],
    pub interrupts: [Option<InterruptSpecifier>; MAX_INTERRUPTS],
    pub dma: DmaCoherence,
    pub binding: Binding,
    /// How its driver hears from it, once bound.
    pub delivery: Delivery,
    /// What it adds to a CPU physical address to use it as a DMA address (device-tree
    /// `dma-ranges`, D554), wrapping; 0 for most.
    pub dma_offset: u64,
}

impl DeviceNode {
    /// A device with no resources yet, coherent, unbound.
    pub const fn new(identity: Identity) -> Self {
        Self {
            identity,
            parent: None,
            regions: [PhysicalRange { start: 0, end: 0 }; MAX_REGIONS],
            interrupts: [None; MAX_INTERRUPTS],
            dma: DmaCoherence::Coherent,
            binding: Binding::Unbound,
            delivery: Delivery::Polled,
            dma_offset: 0,
        }
    }

    /// The register ranges that are not empty.
    pub fn regions(&self) -> impl Iterator<Item = PhysicalRange> + '_ {
        self.regions
            .iter()
            .copied()
            .filter(|region| !region.is_empty())
    }
}

/// Every device discovered, in discovery order, children after their parents.
#[derive(Debug)]
pub struct DeviceTable {
    nodes: Vec<DeviceNode>,
    dropped: usize,
}

impl DeviceTable {
    pub const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            dropped: 0,
        }
    }

    /// Adds `node`; `None`, counted as dropped, when there is no memory for it.
    pub fn add(&mut self, node: DeviceNode) -> Option<DeviceId> {
        let id = u16::try_from(self.nodes.len()).ok().map(DeviceId);
        if id.is_none() || self.nodes.try_reserve(1).is_err() {
            self.dropped += 1;
            return None;
        }
        self.nodes.push(node);
        id
    }

    pub fn get(&self, id: DeviceId) -> Option<&DeviceNode> {
        self.nodes.get(id.index())
    }

    /// Every device with its id, in discovery order.
    pub fn iter(&self) -> impl Iterator<Item = (DeviceId, &DeviceNode)> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (DeviceId(index as u16), node))
    }

    pub fn get_mut(&mut self, id: DeviceId) -> Option<&mut DeviceNode> {
        self.nodes.get_mut(id.index())
    }

    /// How many devices it holds.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Devices discovery found but there was no memory to record.
    pub fn dropped(&self) -> usize {
        self.dropped
    }
}

impl Default for DeviceTable {
    fn default() -> Self {
        Self::new()
    }
}

/// A point on the platform's clock to poll a device until, or to sleep until while its
/// interrupt is awaited.
#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    ticks: fn() -> u64,
    frequency: fn() -> u64,
    end: u64,
    park: fn(&interrupts::DeviceEvents, u64, u64) -> u64,
}

impl Deadline {
    /// `milliseconds` from now on platform `P`'s clock.
    pub fn after<P: Platform>(milliseconds: u64) -> Self {
        let ticks = eggos_hal::time::mul_div_ceil(milliseconds, P::clock_frequency(), 1000);
        Self {
            ticks: P::clock_ticks,
            frequency: P::clock_frequency,
            end: P::clock_ticks().saturating_add(ticks),
            park: interrupts::DeviceEvents::wait::<P>,
        }
    }

    /// A deadline `milliseconds` from now on the same clock: for a driver that keeps polling
    /// after its probe (D462).
    pub fn again_after(&self, milliseconds: u64) -> Self {
        let ticks = eggos_hal::time::mul_div_ceil(milliseconds, (self.frequency)(), 1000);
        Self {
            end: (self.ticks)().saturating_add(ticks),
            ..*self
        }
    }

    /// Whether the deadline is still ahead: what a polling loop asks before it polls again.
    pub fn keep_waiting(&mut self) -> bool {
        (self.ticks)() < self.end
    }

    /// What a loop waiting for a device that interrupts asks before it looks again: sleeps
    /// until `events` were raised since `seen` (which it updates) or the deadline, and says
    /// whether the deadline was still ahead. Read `seen` ([`interrupts::DeviceEvents::raised`])
    /// before the first look at the device. Call it as
    /// [`interrupts::DeviceEvents::wait`] is called: with no lock held.
    pub fn sleep_until_raised(
        &mut self,
        events: &interrupts::DeviceEvents,
        seen: &mut u64,
    ) -> bool {
        if (self.ticks)() >= self.end {
            return false;
        }
        *seen = (self.park)(events, *seen, self.end);
        true
    }
}

static DEVICES: LeafSpinLock<Option<Box<DeviceTable>>> = LeafSpinLock::new_leaf(None);

/// What discovery and probing did at boot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    pub devices: usize,
    pub bound: usize,
    pub refused: usize,
    pub dropped: usize,
    /// Why the firmware's description could not be read, if it could not.
    pub discovery_error: Option<&'static str>,
    /// What loading the ACPI namespace did, on a machine with ACPI (D538).
    pub acpi: Option<acpi_namespace::Started>,
}

struct BootProbe<'a, P: Platform> {
    table: &'a mut DeviceTable,
    memory: &'a mut Memory<P>,
    ecam: Option<pci::ecam::Ecam>,
    firmware: Option<&'static dyn ConfigSpace>,
    /// The windows the probe under way mapped, given back if it fails (D554).
    mapped: Vec<usize>,
}

impl<P: Platform> Probe for BootProbe<'_, P> {
    fn table(&mut self) -> &mut DeviceTable {
        self.table
    }

    fn map_window(&mut self, region: PhysicalRange) -> Result<usize, ProbeError> {
        let address = window::map::<P>(self.memory, region)
            .map_err(|error| ProbeError::Refused(error.description()))?;
        let _ = self
            .mapped
            .try_reserve(1)
            .map(|()| self.mapped.push(address));
        Ok(address)
    }

    fn probe_started(&mut self) {
        self.mapped.clear();
    }

    fn probe_failed(&mut self) {
        for address in core::mem::take(&mut self.mapped) {
            window::release::<P>(self.memory, address);
        }
    }

    fn map_write_combining(&mut self, region: PhysicalRange) -> Result<usize, ProbeError> {
        window::map_write_combining::<P>(self.memory, region)
            .map_err(|error| ProbeError::Refused(error.description()))
    }

    fn allocate_framebuffer(&mut self, bytes: usize) -> Result<dma::DmaRegion, ProbeError> {
        let memory = &mut *self.memory;
        dma::DmaRegion::allocate_mapped(bytes, |pieces| window::map_ram::<P>(memory, pieces).ok())
            .map_err(|_| ProbeError::Refused("no memory for the framebuffer"))
    }

    fn boot_framebuffer(&self) -> Option<eggos_hal::handoff::Framebuffer> {
        P::boot_framebuffer()
    }

    fn pci_config(&self) -> Option<&dyn ConfigSpace> {
        match &self.ecam {
            Some(ecam) => Some(ecam as &dyn ConfigSpace),
            None => self.firmware,
        }
    }

    fn deadline(&self, milliseconds: u64) -> Deadline {
        Deadline::after::<P>(milliseconds)
    }

    fn route_interrupt(
        &mut self,
        specifier: &InterruptSpecifier,
    ) -> Result<DeviceLine, ProbeError> {
        P::route_device_interrupt(specifier).map_err(ProbeError::Refused)
    }

    fn route_masked_interrupt(
        &mut self,
        specifier: &InterruptSpecifier,
    ) -> Result<DeviceLine, ProbeError> {
        P::route_masked_device_interrupt(specifier).map_err(ProbeError::Refused)
    }

    fn message_interrupt(&mut self) -> Result<(DeviceLine, InterruptMessage), ProbeError> {
        P::message_interrupt().map_err(ProbeError::Refused)
    }

    fn message_interrupt_from(
        &mut self,
        requester: u32,
    ) -> Result<(DeviceLine, InterruptMessage), ProbeError> {
        let routed =
            gic_its::message_for(requester, &mut |id| P::route_lpi(id), &mut |milliseconds| {
                self.deadline(milliseconds)
            });
        match routed {
            Some(result) => result,
            None => self.message_interrupt(),
        }
    }

    fn enable_lpis(
        &mut self,
        properties: u64,
        pending: u64,
        id_bits: u32,
    ) -> Result<(u16, u64), ProbeError> {
        P::enable_lpis(properties, pending, id_bits).map_err(ProbeError::Refused)
    }

    fn channel_subsystem(&self) -> Option<&'static dyn eggos_drivers::channel::ChannelSubsystem> {
        P::channel_subsystem()
    }

    fn legacy_interrupt(&mut self, global: u32) -> Result<DeviceLine, ProbeError> {
        P::route_legacy_interrupt(global, false).map_err(ProbeError::Refused)
    }

    fn release_interrupt(&mut self, line: DeviceLine) {
        interrupts::disconnect::<P>(line);
    }

    fn interrupt_connected(&mut self, line: DeviceLine) {
        interrupts::follow::<P>(line);
    }

    fn device_tree(&self) -> Option<&'static [u8]> {
        P::device_tree()
    }
}

/// Discovers the devices the firmware describes and probes [`BUILTIN`]'s drivers on them, once,
/// at boot on the boot CPU before any other starts (device windows are mapped on it alone).
pub fn discover_and_probe<P: Platform>(memory: &mut Memory<P>) -> Report {
    let mut devices = DEVICES.lock();
    let mut report = Report::default();
    if let Some(table) = devices.as_ref() {
        return summarize(table, report);
    }
    let table = devices.insert(Box::new(DeviceTable::new()));
    if let Some(blob) = P::device_tree()
        && let Err(error) = fdt_bus::discover(blob, table, P::DEVICE_TREE_DMA_COHERENT_BY_DEFAULT)
    {
        report.discovery_error = Some(error);
    }
    fdt_bus::apply_dma_offsets(table);
    let mut probe = BootProbe {
        table,
        memory,
        ecam: None,
        firmware: None,
        mapped: Vec::new(),
    };
    if let Some(mcfg) = P::acpi_table(b"MCFG")
        && let Err(error) = pci_bus::discover(&mut probe, mcfg)
    {
        report.discovery_error = Some(error);
    }
    if probe.ecam.is_none()
        && let Some(blob) = P::device_tree()
        && let Err(error) = pci_bus::discover_device_tree(&mut probe, blob)
    {
        report.discovery_error = Some(error);
    }
    if probe.ecam.is_none()
        && let Some(blob) = P::device_tree()
        && let Err(error) = pci_bus::discover_firmware(&mut probe, blob)
    {
        report.discovery_error = Some(error);
    }
    let configuration = probe.ecam.clone();
    let mut map = |region| window::map::<P>(probe.memory, region).ok();
    if let Some(started) = acpi_namespace::start::<P>(&mut map, configuration) {
        report.acpi = Some(started);
    }
    if let Some(dsdt) = P::acpi_dsdt() {
        acpi_bus::discover(dsdt, probe.table, &acpi_namespace::is_present);
    }
    if let Some(channels) = P::channel_subsystem()
        && let Err(error) = channel_bus::discover(channels, probe.table)
    {
        report.discovery_error = Some(error);
    }
    probe_all(&mut probe, BUILTIN);
    modules::load_at_boot::<P>(&mut probe);
    {
        let BootProbe {
            table,
            memory,
            ecam,
            firmware,
            ..
        } = &mut probe;
        let config = ecam
            .as_ref()
            .map(|ecam| ecam as &dyn ConfigSpace)
            .or(*firmware);
        if let Some(config) = config {
            pci_hotplug::prepare(config, table, &mut |region| {
                pci_hotplug::boot_map::<P>(memory, region)
            });
        }
    }
    match (probe.ecam.take(), probe.firmware) {
        (Some(ecam), _) => {
            interrupts::keep_configuration(alloc::boxed::Box::leak(alloc::boxed::Box::new(ecam)))
        }
        (None, Some(firmware)) => interrupts::keep_configuration(firmware),
        (None, None) => {}
    }
    table.nodes.shrink_to_fit();
    summarize(table, report)
}

fn summarize(table: &DeviceTable, mut report: Report) -> Report {
    report.devices = table.len();
    report.dropped = table.dropped();
    for (_, node) in table.iter() {
        match node.binding {
            Binding::Bound(_) => report.bound += 1,
            Binding::Refused(..) => report.refused += 1,
            Binding::Unbound => {}
        }
    }
    report
}

/// Offers every unbound device of the table to `drivers`, pass by pass; devices a pass adds are
/// offered too.
pub fn probe_all(probe: &mut dyn Probe, drivers: &[&'static DriverDescriptor]) {
    for pass in ProbePass::ALL {
        let mut index = 0;
        while index < probe.table().len() {
            let id = DeviceId(index as u16);
            index += 1;
            let Some(node) = probe.table().get(id).copied() else {
                continue;
            };
            if node.binding != Binding::Unbound {
                continue;
            }
            let Some(driver) = best_driver(drivers, pass, &node.identity) else {
                continue;
            };
            probe.probe_started();
            let result = (driver.probe)(probe, id);
            if result.is_err() {
                probe.probe_failed();
            }
            let binding = match result {
                Ok(()) => Binding::Bound(driver.name),
                Err(ProbeError::Absent) => Binding::Unbound,
                Err(ProbeError::Refused(reason)) => Binding::Refused(driver.name, reason),
            };
            if let Some(node) = probe.table().get_mut(id) {
                node.binding = binding;
            }
        }
    }
}

/// The `devices` capability (D22): calls `device` with every device discovered, in order.
pub fn for_each(device: &mut dyn FnMut(DeviceId, &DeviceNode)) {
    if let Some(table) = DEVICES.lock().as_ref() {
        for (id, node) in table.iter() {
            device(id, node);
        }
    }
}

/// What a device is to a person, as `/proc/driver/devices`, `device list` and Settings' About
/// say it (docs/ux/devices-v0.3.md): `display`, `input`, `disk`, `network`, `console`, `entropy`,
/// `clock`, `serial`, `interrupt-controller`, `bus` or `other`.
pub fn class(identity: &Identity) -> &'static str {
    match *identity {
        Identity::Virtio { device_type, .. } => match device_type {
            eggos_drivers::virtio::device_type::GPU => "display",
            eggos_drivers::virtio::device_type::INPUT => "input",
            eggos_drivers::virtio::device_type::BLOCK => "disk",
            eggos_drivers::virtio::device_type::NETWORK => "network",
            eggos_drivers::virtio::device_type::CONSOLE => "console",
            eggos_drivers::virtio::device_type::ENTROPY => "entropy",
            _ => "other",
        },
        Identity::Pci(function) => match (function.class, function.subclass) {
            (0x01, _) => "disk",
            (0x02, _) => "network",
            (0x03, _) => "display",
            (0x06, _) | (0x0c, 0x03) => "bus",
            (0x07, 0x00) => "serial",
            (0x08, 0x00) => "interrupt-controller",
            (0x08, 0x03) => "clock",
            (0x09, _) => "input",
            (0x10, _) => "entropy",
            _ => "other",
        },
        Identity::DeviceTree { compatible, .. } => device_tree_class(compatible),
        Identity::Acpi { hid, .. } => acpi_bus::class(&hid),
        Identity::Channel { control_unit, .. } => channel_bus::class(control_unit),
    }
}

fn device_tree_class(compatible: &[u8]) -> &'static str {
    const CLASSES: [(&[u8], &str); 13] = [
        (b"virtio,mmio", "bus"),
        (b"pci-host", "bus"),
        (b"simple-bus", "bus"),
        (b"gic", "interrupt-controller"),
        (b"plic", "interrupt-controller"),
        (b"clint", "interrupt-controller"),
        (b"pl011", "serial"),
        (b"ns16550", "serial"),
        (b"uart", "serial"),
        (b"pl031", "clock"),
        (b"rtc", "clock"),
        (b"framebuffer", "display"),
        (b"keyboard", "input"),
    ];
    let contains = |string: &[u8], part: &[u8]| string.windows(part.len()).any(|at| at == part);
    compatible
        .split(|&byte| byte == 0)
        .filter(|string| !string.is_empty())
        .find_map(|string| {
            CLASSES
                .iter()
                .find(|(part, _)| contains(string, part))
                .map(|&(_, class)| class)
        })
        .unwrap_or("other")
}

/// `/proc/driver/devices` (D184): one line per device, in discovery order, its fields separated
/// by tabs: its id, its parent's id or `-`, its bus (`devicetree`, `pci`, `virtio`, `acpi`, `ccw`), its
/// [`class`], its name (the node's name, the PCI address, the virtio type), its description (the
/// first `compatible` string, `vendor:device class cccc`, `virtio <type>`), its driver or `-`,
/// its state (`bound`, `unbound`, `refused`), how its driver hears from it (`interrupts`,
/// `polled`, or `-` when unbound or a bus), why it was refused or `-`, and the driver module
/// that serves it or is wanted for it, or `-` (#192). Text that is not printable ASCII shows
/// as `?`.
pub fn devices_text() -> Option<Vec<u8>> {
    let mut text = TextBuffer(Vec::new());
    let assigned = modules::assignments();
    for_each(&mut |id, node| {
        let module = assigned
            .iter()
            .find(|&&(device, _)| device == id)
            .map(|&(_, module)| module);
        let _ = write_device_line(&mut text, id, node, module);
    });
    Some(text.0)
}

struct TextBuffer(Vec<u8>);

impl Write for TextBuffer {
    fn write_str(&mut self, string: &str) -> core::fmt::Result {
        self.0
            .try_reserve(string.len())
            .map_err(|_| core::fmt::Error)?;
        self.0.extend_from_slice(string.as_bytes());
        Ok(())
    }
}

/// Writes `node`'s line of [`devices_text`].
pub fn write_device_line(
    text: &mut dyn Write,
    id: DeviceId,
    node: &DeviceNode,
    module: Option<&str>,
) -> core::fmt::Result {
    let class = class(&node.identity);
    write!(text, "{}\t", id.index())?;
    match node.parent {
        Some(parent) => write!(text, "{}\t", parent.index())?,
        None => text.write_str("-\t")?,
    }
    match node.identity {
        Identity::DeviceTree { name, compatible } => {
            write!(text, "devicetree\t{class}\t")?;
            write_printable(text, name)?;
            text.write_str("\t")?;
            write_printable(
                text,
                compatible.split(|&byte| byte == 0).next().unwrap_or(&[]),
            )?;
        }
        Identity::Pci(function) => write!(
            text,
            "pci\t{class}\t{}\t{:04x}:{:04x} class {:02x}{:02x}",
            function.address,
            function.vendor_id,
            function.device_id,
            function.class,
            function.subclass
        )?,
        Identity::Virtio { device_type, .. } => {
            let name = eggos_drivers::virtio::device_type_name(device_type);
            write!(text, "virtio\t{class}\t{name}\tvirtio {name}")?;
        }
        Identity::Acpi { hid, path, .. } => {
            write!(text, "acpi\t{class}\t")?;
            write_printable(text, acpi_bus::text(&path))?;
            text.write_str("\t")?;
            write_printable(text, acpi_bus::text(&hid))?;
        }
        Identity::Channel {
            subchannel,
            device_number,
            control_unit,
            model,
        } => write!(
            text,
            "ccw\t{class}\t{}\t0.0.{device_number:04x} control unit {control_unit:04x}/{model:02x}",
            channel_name(subchannel)
        )?,
    }
    let delivery = match (node.binding, node.delivery) {
        (Binding::Bound(_), _) if matches!(class, "bus" | "interrupt-controller") => "-",
        (Binding::Bound(_), Delivery::Interrupts) => "interrupts",
        (Binding::Bound(_), Delivery::Polled) => "polled",
        _ => "-",
    };
    let module = module.unwrap_or("-");
    match node.binding {
        Binding::Unbound => writeln!(text, "\t-\tunbound\t-\t-\t{module}"),
        Binding::Bound(driver) => {
            writeln!(text, "\t{driver}\tbound\t{delivery}\t-\t{module}")
        }
        Binding::Refused(driver, reason) => {
            write!(text, "\t{driver}\trefused\t-\t")?;
            write_printable(text, reason.as_bytes())?;
            writeln!(text, "\t{module}")
        }
    }
}

fn channel_name(subchannel: u32) -> impl core::fmt::Display {
    eggos_drivers::channel::SubchannelId::from_word(subchannel)
        .unwrap_or(eggos_drivers::channel::SubchannelId::new(0, 0))
}

fn write_printable(text: &mut dyn Write, bytes: &[u8]) -> core::fmt::Result {
    bytes.iter().try_for_each(|&byte| {
        let printable = byte.is_ascii_graphic() || byte == b' ';
        text.write_char(if printable { char::from(byte) } else { '?' })
    })
}

impl core::fmt::Display for DeviceNode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.identity {
            Identity::DeviceTree { name, compatible } => {
                let first = compatible.split(|&byte| byte == 0).next().unwrap_or(&[]);
                write_ascii(f, name)?;
                f.write_str(" (")?;
                write_ascii(f, first)?;
                f.write_str(")")?;
            }
            Identity::Pci(function) => write!(
                f,
                "pci {} {:04x}:{:04x} class {:02x}{:02x}",
                function.address,
                function.vendor_id,
                function.device_id,
                function.class,
                function.subclass
            )?,
            Identity::Virtio { device_type, .. } => write!(
                f,
                "virtio {} (type {device_type})",
                eggos_drivers::virtio::device_type_name(device_type)
            )?,
            Identity::Acpi { hid, path, .. } => {
                f.write_str("acpi ")?;
                write_ascii(f, acpi_bus::text(&path))?;
                f.write_str(" (")?;
                write_ascii(f, acpi_bus::text(&hid))?;
                f.write_str(")")?;
            }
            Identity::Channel {
                subchannel,
                device_number,
                control_unit,
                model,
            } => write!(
                f,
                "ccw {} device 0.0.{device_number:04x} (control unit {control_unit:04x}/{model:02x})",
                channel_name(subchannel)
            )?,
        }
        for region in self.regions() {
            write!(f, " {region}")?;
        }
        match self.binding {
            Binding::Unbound => Ok(()),
            Binding::Bound(driver) => write!(f, ": {driver}"),
            Binding::Refused(driver, reason) => {
                write!(f, ": {driver} refused: {reason}")
            }
        }
    }
}

fn write_ascii(f: &mut core::fmt::Formatter<'_>, bytes: &[u8]) -> core::fmt::Result {
    bytes.iter().try_for_each(|&byte| {
        let printable = byte.is_ascii_graphic() || byte == b' ';
        f.write_char(if printable { char::from(byte) } else { '?' })
    })
}

#[cfg(test)]
mod tests;
