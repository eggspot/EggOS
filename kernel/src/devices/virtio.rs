//! virtio in the driver model (D110): the virtio-mmio and modern virtio-pci transports as bus
//! drivers, each adding the virtio device it finds as a child, and the virtio entropy device,
//! GPU (D112), input devices (D113, on interrupts since D184), block device (D130) and console
//! device (D136) on top of either. A device's driver connects its interrupt with
//! [`connect_interrupt`]: the slot's line through the platform's interrupt controller on
//! virtio-mmio, an MSI-X message on virtio-pci.

use super::dma::DmaRegion;
use super::interrupts::{self, DeviceEvents, Handler};
use super::{
    Deadline, DeviceId, DeviceNode, DmaCoherence, DriverDescriptor, Identity, Match, Probe,
    ProbeError, ProbePass,
};
use crate::sync::LeafSpinLock;
use alloc::boxed::Box;
use alloc::vec::Vec;
use eggos_drivers::channel::{self, SubchannelId};
use eggos_drivers::io::Mmio;
use eggos_drivers::pci;
use eggos_drivers::pci::msix::MsixTable;
use eggos_drivers::virtio::ccw::{self as virtio_ccw, CcwTransport};
use eggos_drivers::virtio::mmio::MmioTransport;
use eggos_drivers::virtio::pci::{self as virtio_pci, PciTransport, VirtioPciCapability};
use eggos_drivers::virtio::{self, QueueAddresses, Transport};
use eggos_hal::PhysicalRange;

/// Transports the bus drivers can hold for their devices' drivers.
pub const MAX_TRANSPORTS: usize = 8;

/// A virtio device's transport, whichever bus it is on.
#[derive(Debug)]
pub enum AnyTransport {
    Mmio(MmioTransport<Mmio>),
    Pci(PciTransport<Mmio>),
    Ccw(CcwTransport<DmaRegion>),
}

macro_rules! each_transport {
    ($self:ident, $transport:ident => $body:expr) => {
        match $self {
            AnyTransport::Mmio($transport) => $body,
            AnyTransport::Pci($transport) => $body,
            AnyTransport::Ccw($transport) => $body,
        }
    };
}

impl Transport for AnyTransport {
    fn device_type(&self) -> u32 {
        each_transport!(self, t => t.device_type())
    }
    fn status(&self) -> u8 {
        each_transport!(self, t => t.status())
    }
    fn set_status(&self, status: u8) {
        each_transport!(self, t => t.set_status(status))
    }
    fn device_features(&self) -> u64 {
        each_transport!(self, t => t.device_features())
    }
    fn set_driver_features(&self, features: u64) {
        each_transport!(self, t => t.set_driver_features(features))
    }
    fn max_queue_size(&self, queue: u16) -> u16 {
        each_transport!(self, t => t.max_queue_size(queue))
    }
    fn set_up_queue(
        &self,
        queue: u16,
        size: u16,
        addresses: &QueueAddresses,
    ) -> Result<(), virtio::Error> {
        each_transport!(self, t => t.set_up_queue(queue, size, addresses))
    }
    fn notify(&self, queue: u16) {
        eggos_hal::memory::doorbell_barrier();
        each_transport!(self, t => t.notify(queue))
    }
    fn read_config8(&self, offset: usize) -> u8 {
        each_transport!(self, t => t.read_config8(offset))
    }
    fn write_config8(&self, offset: usize, value: u8) {
        each_transport!(self, t => t.write_config8(offset, value))
    }
    fn read_config32(&self, offset: usize) -> u32 {
        each_transport!(self, t => t.read_config32(offset))
    }
}

static TRANSPORTS: LeafSpinLock<[Option<Box<AnyTransport>>; MAX_TRANSPORTS]> =
    LeafSpinLock::new_leaf([const { None }; MAX_TRANSPORTS]);

/// virtio-mmio, version 2 (D110): a device-tree `virtio,mmio` slot.
pub static MMIO_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "virtio-mmio",
    pass: ProbePass::Bus,
    matches: &[Match::Compatible(b"virtio,mmio")],
    probe: probe_mmio,
};

/// Modern virtio-pci (D110): virtio's PCI vendor with a modern device id (0x1040 to 0x107f).
pub static PCI_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "virtio-pci",
    pass: ProbePass::Bus,
    matches: &[Match::PciIdRange {
        vendor: virtio_pci::VIRTIO_VENDOR_ID,
        first: *virtio_pci::MODERN_DEVICE_IDS.start(),
        last: *virtio_pci::MODERN_DEVICE_IDS.end(),
    }],
    probe: probe_pci,
};

/// virtio-ccw, revision 1 (D322): a channel device whose control unit is virtio's.
pub static CCW_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "virtio-ccw",
    pass: ProbePass::Bus,
    matches: &[Match::ControlUnit(virtio_ccw::CONTROL_UNIT_TYPE)],
    probe: probe_ccw,
};

fn probe_mmio(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let node = *probe
        .table()
        .get(id)
        .ok_or(ProbeError::Refused("no such device"))?;
    let region = node
        .regions()
        .next()
        .ok_or(ProbeError::Refused("the slot has no registers"))?;
    if region.len() < MMIO_REGISTERS_LENGTH {
        return Err(ProbeError::Refused(
            "the virtio-mmio slot is shorter than its registers",
        ));
    }
    let base = probe.map_window(region)?;
    let size = (region.len() as usize).min(virtio::mmio::REGISTER_BLOCK_SIZE);
    // SAFETY: `map_window` mapped the slot's registers as device memory, for good, and only
    // this driver reaches them.
    let regs = unsafe { Mmio::new(base, size) };
    match MmioTransport::new(regs) {
        Ok(transport) => {
            if transport.device_type() == virtio::device_type::GPU {
                crate::vfs::sysfs::register_gpu(crate::vfs::sysfs::GpuLocation::Platform {
                    slot: 0,
                });
                if let Some((base, length)) =
                    transport.shared_memory(eggos_drivers::virtio::gpu::three_d::SHM_HOST_VISIBLE)
                {
                    crate::rendering::set_host_window(base, length);
                }
            }
            add_device(probe, id, &node, AnyTransport::Mmio(transport))
        }
        Err(virtio::Error::NoDevice) => Err(ProbeError::Absent),
        Err(error) => Err(ProbeError::Refused(error.description())),
    }
}

fn probe_pci(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let node = *probe
        .table()
        .get(id)
        .ok_or(ProbeError::Refused("no such device"))?;
    let Identity::Pci(function) = node.identity else {
        return Err(ProbeError::Refused("not a PCI function"));
    };
    let device_type =
        virtio_pci::modern_device_type(function.device_id).ok_or(ProbeError::Refused(
            "a legacy or transitional virtio-pci device: only modern ones are supported (QEMU: \
         disable-legacy=on)",
        ))?;
    let config = probe
        .pci_config()
        .ok_or(ProbeError::Refused("no PCI configuration space"))?;
    let mut common = None;
    let mut notify = None;
    let mut device = None;
    for capability in virtio_pci::virtio_capabilities(config, function.address) {
        let slot = match capability.cfg_type {
            virtio_pci::COMMON => &mut common,
            virtio_pci::NOTIFY => &mut notify,
            virtio_pci::DEVICE => &mut device,
            _ => continue,
        };
        slot.get_or_insert(capability);
    }
    let (common, notify) = usable_capabilities(common, notify)?;
    let mut windows = [None; super::MAX_REGIONS];
    let mut regs = |capability: VirtioPciCapability| -> Result<Mmio, ProbeError> {
        let bar = usize::from(capability.bar);
        let region = node.regions[bar];
        let end = u64::from(capability.offset) + u64::from(capability.length);
        if region.is_empty() || end > region.len() {
            return Err(ProbeError::Refused(
                virtio::Error::BarOutOfRange.description(),
            ));
        }
        let base = match windows[bar] {
            Some(base) => base,
            None => *windows[bar].insert(probe.map_window(region)?),
        };
        // SAFETY: the capability lies inside the BAR, which `map_window` mapped as device
        // memory for good; only this driver reaches it.
        Ok(unsafe {
            Mmio::new(
                base + capability.offset as usize,
                capability.length as usize,
            )
        })
    };
    let transport = PciTransport::new(
        device_type,
        regs(common)?,
        regs(notify)?,
        notify.length as usize,
        notify.notify_off_multiplier,
        device.map(&mut regs).transpose()?,
    );
    if let Some(config) = probe.pci_config() {
        if device_type == virtio::device_type::GPU {
            let address = function.address;
            let class_word = config.read32(address, 8);
            crate::vfs::sysfs::register_gpu(crate::vfs::sysfs::GpuLocation::Pci {
                bus: address.bus,
                device: address.device,
                function: address.function,
                vendor: config.read16(address, 0),
                device_id: config.read16(address, 2),
                subsystem_vendor: config.read16(address, 0x2c),
                subsystem_device: config.read16(address, 0x2e),
                revision: class_word as u8,
                class: class_word >> 8,
            });
            let window = virtio_pci::shared_memory_regions(config, function.address)
                .find(|region| region.id == eggos_drivers::virtio::gpu::three_d::SHM_HOST_VISIBLE);
            if let Some(window) = window {
                let region = node.regions[usize::from(window.bar)];
                let end = window.offset.checked_add(window.length);
                if !region.is_empty() && end.is_some_and(|end| end <= region.len()) {
                    crate::rendering::set_host_window(region.start + window.offset, window.length);
                }
            }
        }
        pci::enable_memory_and_bus_master(config, function.address);
    }
    add_device(probe, id, &node, AnyTransport::Pci(transport))
}

fn probe_ccw(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let node = *probe
        .table()
        .get(id)
        .ok_or(ProbeError::Refused("no such device"))?;
    let Identity::Channel { subchannel, .. } = node.identity else {
        return Err(ProbeError::Refused("not a channel device"));
    };
    let subchannel =
        SubchannelId::from_word(subchannel).ok_or(ProbeError::Refused("not a subchannel"))?;
    let channels = probe
        .channel_subsystem()
        .ok_or(ProbeError::Refused("no channel subsystem"))?;
    let memory = DmaRegion::allocate(channel::BUFFER_BYTES)
        .map_err(|_| ProbeError::Refused("no memory for the channel programs"))?;
    match CcwTransport::new(channels, subchannel, memory) {
        Ok(transport) => add_device(probe, id, &node, AnyTransport::Ccw(transport)),
        Err((error, memory)) => {
            if error != virtio::Error::Channel(channel::ChannelError::TimedOut) {
                // SAFETY: every channel program run with the region ended, or none started.
                unsafe { memory.free() };
            }
            Err(ProbeError::Refused(error.description()))
        }
    }
}

const MMIO_REGISTERS_LENGTH: u64 = 0x100;
const COMMON_CONFIGURATION_LENGTH: u32 = 0x38;
const NOTIFICATION_LENGTH: u32 = 2;

fn usable_capabilities(
    common: Option<VirtioPciCapability>,
    notify: Option<VirtioPciCapability>,
) -> Result<(VirtioPciCapability, VirtioPciCapability), ProbeError> {
    match (common, notify) {
        (Some(common), Some(notify))
            if common.length >= COMMON_CONFIGURATION_LENGTH
                && notify.length >= NOTIFICATION_LENGTH =>
        {
            Ok((common, notify))
        }
        _ => Err(ProbeError::Refused(
            virtio::Error::BadCapabilities.description(),
        )),
    }
}

fn add_device(
    probe: &mut dyn Probe,
    parent: DeviceId,
    node: &DeviceNode,
    transport: AnyTransport,
) -> Result<(), ProbeError> {
    let device_type = transport.device_type();
    let handle = {
        let mut transports = TRANSPORTS.lock();
        let free = transports
            .iter()
            .position(Option::is_none)
            .ok_or(ProbeError::Refused("no room for another virtio transport"))?;
        transports[free] = Some(Box::new(transport));
        free as u8
    };
    let mut child = DeviceNode::new(Identity::Virtio {
        device_type,
        transport: handle,
    });
    child.parent = Some(parent);
    child.dma = node.dma;
    child.interrupts = node.interrupts;
    probe
        .table()
        .add(child)
        .ok_or(ProbeError::Refused("no memory to record the device"))?;
    Ok(())
}

/// What a driver whose device may interrupt gives its requests as `keep_waiting`: with `events`,
/// sleeping until the device's interrupt raises them or `deadline` passes; without, polling
/// until `deadline`. The count it compares with is read now, before the request is posted.
pub fn waiting_for<'a>(
    events: Option<&'static DeviceEvents>,
    deadline: &'a mut Deadline,
) -> impl FnMut() -> bool + 'a {
    let mut seen = events.map_or(0, DeviceEvents::raised);
    move || match events {
        Some(events) => deadline.sleep_until_raised(events, &mut seen),
        None => deadline.keep_waiting(),
    }
}

/// Has the virtio device `id`, whose transport is `transport`, interrupt: its interrupt's handler
/// acknowledges it and raises `events`. On virtio-mmio, the slot's device-tree interrupt routed
/// through the platform's controller; on virtio-pci, MSI-X entry 0 for its configuration and
/// every queue the driver enabled, so call it once the queues are set up. The driver then asks
/// the device for interrupts ([`eggos_drivers::virtio::queue::SplitQueue`]'s notifications) and
/// looks at it once, for what came before. Marks the device as [`super::Delivery::Interrupts`].
pub fn connect_interrupt(
    probe: &mut dyn Probe,
    id: DeviceId,
    transport: &AnyTransport,
    events: &'static DeviceEvents,
) -> Result<(), ProbeError> {
    let node = *probe
        .table()
        .get(id)
        .ok_or(ProbeError::Refused("no such device"))?;
    let parent_id = node.parent.ok_or(ProbeError::Refused(
        "the virtio device has no transport device",
    ))?;
    let parent = *probe
        .table()
        .get(parent_id)
        .ok_or(ProbeError::Refused("no such device"))?;
    let connection = match transport {
        AnyTransport::Mmio(_) => {
            let specifier = node.interrupts[0].ok_or(ProbeError::Refused(
                "the virtio-mmio slot names no interrupt",
            ))?;
            let region = parent
                .regions()
                .next()
                .ok_or(ProbeError::Refused("the slot has no registers"))?;
            let base = probe.map_window(region)?;
            let line = probe.route_interrupt(&specifier)?;
            (
                line,
                Handler {
                    acknowledge: acknowledge_mmio,
                    context: base,
                    events,
                },
                None,
            )
        }
        AnyTransport::Ccw(_) => {
            return Err(ProbeError::Refused(
                "virtio-ccw devices are polled: their indicators are not set up yet (D322)",
            ));
        }
        AnyTransport::Pci(pci_transport) => {
            let Identity::Pci(function) = parent.identity else {
                return Err(ProbeError::Refused("the transport is not a PCI function"));
            };
            let config = probe
                .pci_config()
                .ok_or(ProbeError::Refused("no PCI configuration space"))?;
            let msix = pci::msix::find(config, function.address)
                .ok_or(ProbeError::Refused("the function has no MSI-X"))?;
            let bar = parent.regions[usize::from(msix.bar)];
            let table_end = u64::from(msix.table_offset) + msix.table_bytes() as u64;
            if bar.is_empty() || table_end > bar.len() {
                return Err(ProbeError::Refused("the MSI-X table lies outside its BAR"));
            }
            let table = probe.map_window(PhysicalRange::from_start_length(
                bar.start + u64::from(msix.table_offset),
                msix.table_bytes() as u64,
            ))?;
            let kept = interrupts::MessageTable {
                address: table,
                bytes: msix.table_bytes(),
                entries: msix.entries,
                entry: 0,
            };
            // SAFETY: `map_window` mapped the table as device memory for good, inside the BAR the
            // capability names; only this driver reaches it.
            let table = MsixTable::new(
                unsafe { Mmio::new(table, msix.table_bytes()) },
                msix.entries,
            );
            let config = probe
                .pci_config()
                .ok_or(ProbeError::Refused("no PCI configuration space"))?;
            msix.enable(config, function.address);
            if connect_each_queue(probe, pci_transport, &table, kept, events) {
                if let Some(node) = probe.table().get_mut(id) {
                    node.delivery = super::Delivery::Interrupts;
                }
                return Ok(());
            }
            let (line, message) = probe.message_interrupt()?;
            table.set(0, message.address, message.data);
            if !pci_transport.route_interrupts_to(0) {
                return Err(ProbeError::Refused("the device took no MSI-X vector"));
            }
            (
                line,
                Handler {
                    acknowledge: acknowledge_nothing,
                    context: 0,
                    events,
                },
                Some(kept),
            )
        }
    };
    let (line, handler, table) = connection;
    match table {
        Some(table) => interrupts::connect_message(line, handler, table),
        None => interrupts::connect(line, handler),
    }
    .map_err(ProbeError::Refused)?;
    probe.interrupt_connected(line);
    if let Some(node) = probe.table().get_mut(id) {
        node.delivery = super::Delivery::Interrupts;
    }
    Ok(())
}

fn connect_each_queue(
    probe: &mut dyn Probe,
    transport: &PciTransport<Mmio>,
    table: &MsixTable<Mmio>,
    kept: interrupts::MessageTable,
    events: &'static DeviceEvents,
) -> bool {
    let wanted = transport.enabled_queues().saturating_add(1);
    if wanted < 3 || wanted > kept.entries {
        return false;
    }
    let mut lines = Vec::new();
    for entry in 0..wanted {
        match probe.message_interrupt() {
            Ok((line, message)) => {
                table.set(entry, message.address, message.data);
                lines.push((line, entry));
            }
            Err(_) => break,
        }
    }
    if lines.len() != usize::from(wanted) || !transport.route_each_queue() {
        for (line, _) in lines {
            probe.release_interrupt(line);
        }
        return false;
    }
    for (line, entry) in lines {
        let handler = Handler {
            acknowledge: acknowledge_nothing,
            context: 0,
            events,
        };
        let table = interrupts::MessageTable { entry, ..kept };
        if interrupts::connect_message(line, handler, table).is_ok() {
            probe.interrupt_connected(line);
        }
    }
    true
}

fn acknowledge_mmio(base: usize) {
    // SAFETY: `base` is a virtio-mmio slot's registers, which its bus driver mapped as device
    // memory for good; only the interrupt status and acknowledge registers are reached here,
    // which the device's driver never uses.
    let regs = unsafe { Mmio::new(base, MMIO_REGISTERS_LENGTH as usize) };
    virtio::mmio::acknowledge_interrupt(&regs);
}

fn acknowledge_nothing(_: usize) {}

fn take_transport(identity: &Identity) -> Option<AnyTransport> {
    let Identity::Virtio { transport, .. } = *identity else {
        return None;
    };
    TRANSPORTS
        .lock()
        .get_mut(usize::from(transport))?
        .take()
        .map(|boxed| *boxed)
}

fn give_back_transport(identity: &Identity, transport: AnyTransport) {
    if let Identity::Virtio {
        transport: handle, ..
    } = *identity
        && let Some(slot) = TRANSPORTS.lock().get_mut(usize::from(handle))
    {
        *slot = Some(Box::new(transport));
    }
}

#[cfg(any(test, feature = "virtio-gpu"))]
pub use gpu::GPU_DRIVER;

#[cfg(any(test, feature = "virtio-gpu"))]
mod gpu {
    use super::*;
    use crate::display::hot_plug::Connector;
    use crate::display::{Mode, Rect, Scanout};
    use crate::rendering::{Renderer, ThreeDCommand};
    use crate::sync::{SleepLock, Sleeping};
    use alloc::sync::Arc;
    use eggos_drivers::virtio::gpu::{
        CURSOR_BYTES, CURSOR_SIDE, FALLBACK_MODE, MEMORY_BYTES, Released, THREE_D_BYTES, VirtioGpu,
    };

    type Gpu = VirtioGpu<AnyTransport, DmaRegion>;
    type SharedGpu = Arc<SleepLock<Gpu>>;

    const _: () = assert!(CURSOR_SIDE == eggos_drivers::desktop::CURSOR_SIDE);

    const ANSWER_TIMEOUT_MS: u64 = 1000;

    /// The polled virtio GPU (virtio 1.2, 5.7), 2D: one framebuffer on scanout 0, installed as
    /// the kernel's display ([`crate::display`]), each further scanout a screen of its own once
    /// a monitor is on it (#236), and the cursor, which draws the desktop's
    /// pointer when the device has a cursor queue (D186). A device that takes 3D commands
    /// also serves the rendering contexts ([`crate::rendering`], D415).
    pub static GPU_DRIVER: DriverDescriptor = DriverDescriptor {
        name: "virtio-gpu",
        pass: ProbePass::Device,
        matches: &[Match::VirtioId(virtio::device_type::GPU)],
        probe: probe_gpu,
    };

    struct GpuScanout {
        gpu: SharedGpu,
        mode: Mode,
        cursor: bool,
        events: Option<&'static DeviceEvents>,
        three_d: bool,
        spare: Option<DmaRegion>,
    }

    impl Renderer for GpuScanout {
        fn capset_count(&self) -> u32 {
            self.gpu.lock().capset_count()
        }

        fn takes_context_init(&self) -> bool {
            self.gpu.lock().takes_context_init()
        }

        fn takes_blobs(&self) -> bool {
            self.gpu.lock().takes_blobs()
        }

        fn free_stream(&mut self) -> Option<usize> {
            self.gpu.lock().free_stream()
        }

        fn stream(&mut self, slot: usize) -> &mut [u8] {
            let mut gpu = self.gpu.lock();
            let Some(stream) = gpu.stream(slot) else {
                return &mut [];
            };
            let (start, length) = (stream.as_mut_ptr(), stream.len());
            drop(gpu);
            // SAFETY: the slot stays attached while the scanout lives; only `&mut self` writes it.
            unsafe { core::slice::from_raw_parts_mut(start, length) }
        }

        fn start_stream(
            &mut self,
            slot: usize,
            context: u32,
            length: u32,
            ring: Option<u8>,
        ) -> Result<u64, &'static str> {
            self.gpu
                .lock()
                .start_stream(slot, context, length, ring)
                .map_err(virtio::Error::description)
        }

        fn oldest_stream(&mut self) -> Option<u64> {
            self.gpu.lock().oldest_stream()
        }

        fn abandon_streams(&mut self) {
            self.gpu.lock().abandon_streams();
        }

        fn events(&self) -> Option<&'static DeviceEvents> {
            self.events
        }

        fn run(
            &mut self,
            command: &ThreeDCommand<'_>,
            answer: &mut [u8],
            deadline: &mut Deadline,
        ) -> Result<usize, &'static str> {
            let mut gpu = self.gpu.lock();
            let data = gpu
                .run_three_d(command, &mut || deadline.keep_waiting())
                .map_err(virtio::Error::description)?;
            let copied = data.len().min(answer.len());
            answer[..copied].copy_from_slice(&data[..copied]);
            Ok(copied)
        }
    }

    static GPU_EVENTS: DeviceEvents = DeviceEvents::new();

    impl Scanout for GpuScanout {
        fn shown_scanouts(&self) -> u16 {
            1 | self.gpu.lock().mirrored_scanouts()
        }

        fn mode(&self) -> Mode {
            self.mode
        }

        fn pixels(&mut self) -> &mut [u32] {
            let mut gpu = self.gpu.lock();
            let Some(pixels) = gpu.pixels() else {
                return &mut [];
            };
            let (start, length) = (pixels.as_mut_ptr(), pixels.len());
            drop(gpu);
            // SAFETY: only this scanout's `change_mode` (`&mut self`) replaces the framebuffer.
            unsafe { core::slice::from_raw_parts_mut(start, length) }
        }

        fn flush(
            &mut self,
            rects: &[Rect],
            deadline: &mut Deadline,
        ) -> Result<usize, &'static str> {
            self.gpu
                .lock()
                .flush(rects, &mut || deadline.keep_waiting())
                .map_err(virtio::Error::description)
        }

        fn draws_pointer(&self) -> bool {
            self.cursor
        }

        fn pointer_image(&mut self) -> Option<&mut [u32]> {
            let mut gpu = self.gpu.lock();
            let image = gpu.cursor_pixels()?;
            let (start, length) = (image.as_mut_ptr(), image.len());
            drop(gpu);
            // SAFETY: the cursor image stays attached for the scanout's life; `&mut self` owns it.
            Some(unsafe { core::slice::from_raw_parts_mut(start, length) })
        }

        fn show_pointer(
            &mut self,
            hotspot: (u32, u32),
            at: (u32, u32),
            deadline: &mut Deadline,
        ) -> Result<(), &'static str> {
            self.gpu
                .lock()
                .show_cursor(hotspot, at, &mut || deadline.keep_waiting())
                .map_err(virtio::Error::description)
        }

        fn move_pointer(
            &mut self,
            at: (u32, u32),
            deadline: &mut Deadline,
        ) -> Result<(), &'static str> {
            self.gpu
                .lock()
                .move_cursor(at, &mut || deadline.keep_waiting())
                .map_err(virtio::Error::description)
        }

        fn hide_pointer(&mut self, deadline: &mut Deadline) -> Result<(), &'static str> {
            self.gpu
                .lock()
                .hide_cursor(&mut || deadline.keep_waiting())
                .map_err(virtio::Error::description)
        }

        fn can_change_mode(&self) -> bool {
            true
        }

        fn flush_events(&self) -> Option<&'static DeviceEvents> {
            self.events
        }

        fn start_flush(&mut self, rects: &[Rect]) -> Result<usize, &'static str> {
            self.gpu
                .lock()
                .start_flush(rects)
                .map_err(virtio::Error::description)
        }

        fn finish_flush(&mut self) -> Result<Option<usize>, &'static str> {
            self.gpu
                .lock()
                .finish_flush()
                .map_err(virtio::Error::description)
        }

        fn abandon_flush(&mut self) {
            self.gpu.lock().abandon_flush();
        }

        fn renderer(&mut self) -> Option<&mut dyn Renderer> {
            match self.three_d {
                true => Some(self),
                false => None,
            }
        }

        fn preferred_mode(&mut self, deadline: &mut Deadline) -> Option<Mode> {
            let mut gpu = self.gpu.lock();
            if !gpu.display_event_pending() {
                return Some(gpu.display_mode());
            }
            gpu.clear_display_event();
            let _ = gpu.follow_scanouts(&mut || deadline.keep_waiting());
            gpu.preferred_mode(&mut || deadline.keep_waiting()).ok()
        }

        fn change_mode(&mut self, mode: Mode, deadline: &mut Deadline) -> Result<(), &'static str> {
            if mode == self.mode {
                return Ok(());
            }
            let framebuffer = match self.spare.take() {
                Some(spare) if eggos_drivers::dma::DmaMemory::len(&spare) >= mode.bytes() => spare,
                spare => {
                    self.spare = spare;
                    DmaRegion::allocate(mode.bytes())
                        .map_err(|_| "no memory for the framebuffer")?
                }
            };
            let replaced = self
                .gpu
                .lock()
                .replace_framebuffer(framebuffer, mode, &mut || deadline.keep_waiting());
            match replaced {
                Ok(old) => {
                    match old.is_mapped() {
                        true => self.spare = Some(old),
                        // SAFETY: handed back by `replace_framebuffer` after the device detached
                        // and destroyed the resource it backed, so the device no longer reads it.
                        false => unsafe { old.free() },
                    }
                    self.mode = mode;
                    Ok(())
                }
                Err((error, framebuffer)) => {
                    if let Some(framebuffer) = framebuffer {
                        match framebuffer.is_mapped() {
                            true => self.spare = Some(framebuffer),
                            // SAFETY: handed back by `replace_framebuffer`, which does so only
                            // when the device was never given it.
                            false => unsafe { framebuffer.free() },
                        }
                    }
                    Err(error.description())
                }
            }
        }
    }

    fn probe_gpu(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
        let node = *probe
            .table()
            .get(id)
            .ok_or(ProbeError::Refused("no such device"))?;
        if node.dma != DmaCoherence::Coherent {
            return Err(ProbeError::Refused(
                "the device's DMA is not coherent, which the kernel does not support yet",
            ));
        }
        if crate::display::mode().is_some() {
            return Err(ProbeError::Refused("a display is already in use"));
        }
        let transport =
            take_transport(&node.identity).ok_or(ProbeError::Refused("no transport"))?;
        let control = DmaRegion::allocate(MEMORY_BYTES)
            .map_err(|_| ProbeError::Refused("no memory for the device's queue"))?;
        let mut deadline = probe.deadline(ANSWER_TIMEOUT_MS);
        let mut gpu = match VirtioGpu::new(transport, control, &mut || deadline.keep_waiting()) {
            Ok(gpu) => gpu,
            Err((error, transport, control)) => {
                if let Some(control) = control {
                    // SAFETY: `VirtioGpu::new` hands the memory back only when the device never
                    // had it or was reset after.
                    unsafe { control.free() };
                }
                give_back_transport(&node.identity, transport);
                return Err(ProbeError::Refused(error.description()));
            }
        };
        let shown = attach_framebuffer(probe, &mut gpu, &mut deadline);
        let cursor = shown.is_ok() && attach_cursor(&mut gpu, &mut deadline);
        let three_d = shown.is_ok() && attach_three_d(&mut gpu);
        let events = shown
            .is_ok()
            .then(|| connect_interrupt(probe, id, gpu.transport(), &GPU_EVENTS).is_ok())
            .filter(|connected| *connected)
            .map(|_| {
                gpu.interrupt_on_answers();
                gpu.interrupt_on_cursor_answers();
                &GPU_EVENTS
            });
        let shared: SharedGpu = Arc::new(SleepLock::new(gpu, Sleeping::spinning()));
        let installed = |gpu, mode| GpuScanout {
            gpu,
            mode,
            cursor,
            events,
            three_d,
            spare: None,
        };
        let refused = match shown {
            Ok(mode) => match crate::display::install(installed(shared.clone(), mode)) {
                Ok(()) => {
                    if three_d {
                        crate::rendering::set_present();
                    }
                    register_scanout_connectors(&shared, probe.deadline(0));
                    return Ok(());
                }
                Err(scanout) => {
                    drop(scanout);
                    (unshared(shared), "a display is already in use")
                }
            },
            Err(reason) => (unshared(shared), reason),
        };
        if let Some(gpu) = refused.0 {
            release(gpu, &node.identity, &mut probe.deadline(ANSWER_TIMEOUT_MS));
        }
        Err(ProbeError::Refused(refused.1))
    }

    fn unshared(shared: SharedGpu) -> Option<Gpu> {
        Arc::try_unwrap(shared).ok().map(SleepLock::into_inner)
    }

    struct ExtendedScanout {
        gpu: SharedGpu,
        index: usize,
        mode: Mode,
    }

    impl Scanout for ExtendedScanout {
        fn mode(&self) -> Mode {
            self.mode
        }

        fn pixels(&mut self) -> &mut [u32] {
            let mut gpu = self.gpu.lock();
            let Some(pixels) = gpu.extended_pixels(self.index) else {
                return &mut [];
            };
            let (start, length) = (pixels.as_mut_ptr(), pixels.len());
            drop(gpu);
            // SAFETY: the framebuffer stays attached until this scanout is given back.
            unsafe { core::slice::from_raw_parts_mut(start, length) }
        }

        fn flush(
            &mut self,
            rects: &[Rect],
            deadline: &mut Deadline,
        ) -> Result<usize, &'static str> {
            self.gpu
                .lock()
                .flush_extended(self.index, rects, &mut || deadline.keep_waiting())
                .map_err(virtio::Error::description)
        }
    }

    struct ScanoutConnector {
        gpu: SharedGpu,
        index: usize,
        template: Deadline,
    }

    impl ScanoutConnector {
        fn monitor_mode(&mut self) -> Option<Mode> {
            let mut deadline = self.template.again_after(ANSWER_TIMEOUT_MS);
            let modes = self
                .gpu
                .lock()
                .scanout_modes(&mut || deadline.keep_waiting())
                .ok()?;
            modes.get(self.index).copied().flatten()
        }

        fn retract(&mut self) {
            let mut deadline = self.template.again_after(ANSWER_TIMEOUT_MS);
            let retracted = self
                .gpu
                .lock()
                .retract(self.index, &mut || deadline.keep_waiting());
            if let Ok(Some(framebuffer)) = retracted {
                // SAFETY: `retract` hands it back once the device destroyed its resource.
                unsafe { framebuffer.free() };
            }
        }
    }

    impl Connector for ScanoutConnector {
        fn name(&self) -> alloc::string::String {
            alloc::format!("Virtual {}", self.index + 1)
        }

        fn sink_present(&mut self) -> bool {
            self.monitor_mode().is_some()
        }

        fn light(&mut self) -> Option<alloc::boxed::Box<dyn Scanout>> {
            let mode = self.monitor_mode()?;
            let framebuffer = DmaRegion::allocate(mode.bytes()).ok()?;
            let mut deadline = self.template.again_after(ANSWER_TIMEOUT_MS);
            let extended = self
                .gpu
                .lock()
                .extend(self.index, framebuffer, mode, &mut || {
                    deadline.keep_waiting()
                });
            if let Err((_, framebuffer)) = extended {
                match framebuffer {
                    // SAFETY: `extend` hands it back only when the device never had it.
                    Some(framebuffer) => unsafe { framebuffer.free() },
                    None => self.retract(),
                }
                return None;
            }
            Some(alloc::boxed::Box::new(ExtendedScanout {
                gpu: self.gpu.clone(),
                index: self.index,
                mode,
            }))
        }

        fn dark(&mut self, scanout: alloc::boxed::Box<dyn Scanout>) {
            drop(scanout);
            self.retract();
        }
    }

    fn register_scanout_connectors(gpu: &SharedGpu, template: Deadline) {
        let count = gpu.lock().scanout_count();
        for index in 1..count {
            let connector = ScanoutConnector {
                gpu: gpu.clone(),
                index,
                template,
            };
            crate::display::hot_plug::register(alloc::boxed::Box::new(connector), None);
        }
    }

    fn attach_framebuffer(
        probe: &mut dyn Probe,
        gpu: &mut Gpu,
        deadline: &mut Deadline,
    ) -> Result<Mode, &'static str> {
        let display = gpu.display_mode();
        let (framebuffer, mode) = [display, FALLBACK_MODE]
            .into_iter()
            .find_map(|mode| Some((probe.allocate_framebuffer(mode.bytes()).ok()?, mode)))
            .ok_or("no memory for the framebuffer")?;
        gpu.attach_framebuffer(framebuffer, mode, &mut || deadline.keep_waiting())
            .map(|()| mode)
            .map_err(|(error, framebuffer)| {
                if let Some(framebuffer) = framebuffer {
                    // SAFETY: handed back by `attach_framebuffer`, which does so only when the
                    // device was never given it.
                    unsafe { framebuffer.free() };
                }
                error.description()
            })
    }

    fn attach_cursor(gpu: &mut Gpu, deadline: &mut Deadline) -> bool {
        if !gpu.has_cursor_queue() {
            return false;
        }
        let Ok(image) = DmaRegion::allocate(CURSOR_BYTES) else {
            return false;
        };
        match gpu.attach_cursor(image, &mut || deadline.keep_waiting()) {
            Ok(()) => true,
            Err((_, image)) => {
                if let Some(image) = image {
                    // SAFETY: handed back by `attach_cursor`, which does so only when the device
                    // was never given it.
                    unsafe { image.free() };
                }
                false
            }
        }
    }

    fn attach_three_d(gpu: &mut Gpu) -> bool {
        if !gpu.takes_three_d() {
            return false;
        }
        let Ok(memory) = DmaRegion::allocate(THREE_D_BYTES) else {
            return false;
        };
        match gpu.attach_three_d(memory) {
            Ok(()) => true,
            Err((_, memory)) => {
                // SAFETY: handed back by `attach_three_d`, which never gives it to the device.
                unsafe { memory.free() };
                false
            }
        }
    }

    fn release(gpu: Gpu, identity: &Identity, deadline: &mut Deadline) {
        match gpu.reset(&mut || deadline.keep_waiting()) {
            Ok(Released {
                transport,
                control,
                framebuffer,
                cursor,
                three_d,
                reset,
            }) => {
                control.free_after_reset(&reset);
                if let Some(framebuffer) = framebuffer {
                    framebuffer.free_after_reset(&reset);
                }
                if let Some(cursor) = cursor {
                    cursor.free_after_reset(&reset);
                }
                if let Some(three_d) = three_d {
                    three_d.free_after_reset(&reset);
                }
                give_back_transport(identity, transport);
            }
            Err((_, transport)) => give_back_transport(identity, transport),
        }
    }
}

#[cfg(any(test, feature = "virtio-input"))]
pub use input::INPUT_DRIVER;

#[cfg(any(test, feature = "virtio-input"))]
mod input {
    use super::*;
    use crate::input::InputDevice;
    use eggos_drivers::input::{Capabilities, LockLights, RawEvent};
    use eggos_drivers::virtio::input::{MEMORY_BYTES, VirtioInput};

    type Input = VirtioInput<AnyTransport, DmaRegion>;

    const ANSWER_TIMEOUT_MS: u64 = 1000;

    /// The virtio input device (virtio 1.2, 5.8): a keyboard, a mouse or a tablet, installed as
    /// one of the kernel's input devices ([`crate::input`]), on interrupts where the machine
    /// routes them (D184), polled otherwise.
    pub static INPUT_DRIVER: DriverDescriptor = DriverDescriptor {
        name: "virtio-input",
        pass: ProbePass::Device,
        matches: &[Match::VirtioId(virtio::device_type::INPUT)],
        probe: probe_input,
    };

    struct VirtioInputDevice(Input);

    impl InputDevice for VirtioInputDevice {
        fn capabilities(&self) -> Capabilities {
            self.0.capabilities()
        }

        fn poll(&mut self, budget: usize, event: &mut dyn FnMut(RawEvent)) -> usize {
            self.0.poll(budget, &mut |raw| event(raw))
        }

        fn set_lock_lights(&mut self, lights: LockLights) -> bool {
            self.0.set_lock_lights(lights)
        }

        fn is_gone(&self) -> bool {
            let status = self.0.transport().status();
            status == u8::MAX || status & virtio::status::DEVICE_NEEDS_RESET != 0
        }
    }

    fn probe_input(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
        let node = *probe
            .table()
            .get(id)
            .ok_or(ProbeError::Refused("no such device"))?;
        if node.dma != DmaCoherence::Coherent {
            return Err(ProbeError::Refused(
                "the device's DMA is not coherent, which the kernel does not support yet",
            ));
        }
        let transport =
            take_transport(&node.identity).ok_or(ProbeError::Refused("no transport"))?;
        let memory = DmaRegion::allocate(MEMORY_BYTES)
            .map_err(|_| ProbeError::Refused("no memory for the device's queue"))?;
        let mut deadline = probe.deadline(ANSWER_TIMEOUT_MS);
        let mut input = match VirtioInput::new(transport, memory, &mut || deadline.keep_waiting()) {
            Ok(input) => input,
            Err((error, transport, memory)) => {
                if let Some(memory) = memory {
                    // SAFETY: `VirtioInput::new` hands the memory back only when the device
                    // never had it or was reset after.
                    unsafe { memory.free() };
                }
                give_back_transport(&node.identity, transport);
                return Err(ProbeError::Refused(error.description()));
            }
        };
        let capabilities = input.capabilities();
        let refusal = if !capabilities.keyboard && !capabilities.is_pointer() {
            "neither a keyboard nor a pointer"
        } else if !crate::input::has_room() {
            "no room for another input device"
        } else {
            let interrupting =
                connect_interrupt(probe, id, input.transport(), &crate::input::DEVICE_EVENTS)
                    .is_ok();
            if interrupting {
                input.enable_interrupts();
            }
            let device = Box::new(VirtioInputDevice(input));
            let installed = if interrupting {
                crate::input::install_interrupting(device)
            } else {
                crate::input::install(device)
            };
            return installed.map_err(|_| ProbeError::Refused("no room for another input device"));
        };
        release(
            input,
            &node.identity,
            &mut probe.deadline(ANSWER_TIMEOUT_MS),
        );
        Err(ProbeError::Refused(refusal))
    }

    fn release(input: Input, identity: &Identity, deadline: &mut Deadline) {
        match input.reset(&mut || deadline.keep_waiting()) {
            Ok((transport, memory, reset)) => {
                memory.free_after_reset(&reset);
                give_back_transport(identity, transport);
            }
            Err((_, transport)) => give_back_transport(identity, transport),
        }
    }
}

#[cfg(any(test, feature = "virtio-blk"))]
pub use disk::BLOCK_DRIVER;

#[cfg(any(test, feature = "virtio-blk"))]
mod disk {
    use super::*;
    use crate::block::{BlockDevice, BlockError};
    use core::sync::atomic::{AtomicUsize, Ordering};
    use eggos_drivers::virtio::block::{MEMORY_BYTES, VirtioBlock};

    type Disk = VirtioBlock<AnyTransport, DmaRegion>;

    const ANSWER_TIMEOUT_MS: u64 = 1000;

    /// The virtio block device (virtio 1.2, 5.2), installed as one of the kernel's disks
    /// ([`crate::block`]), with several requests in flight; a request's caller sleeps until the
    /// device interrupts where the machine routes its interrupt (D220), polls otherwise.
    pub static BLOCK_DRIVER: DriverDescriptor = DriverDescriptor {
        name: "virtio-blk",
        pass: ProbePass::Device,
        matches: &[Match::VirtioId(virtio::device_type::BLOCK)],
        probe: probe_block,
    };

    static DISK_EVENTS: [DeviceEvents; crate::block::MAX_DISKS] =
        [const { DeviceEvents::new() }; crate::block::MAX_DISKS];

    static DISK_EVENTS_TAKEN: AtomicUsize = AtomicUsize::new(0);

    struct VirtioDisk {
        disk: Disk,
        events: Option<&'static DeviceEvents>,
    }

    fn block_error(error: virtio::Error) -> BlockError {
        match error {
            virtio::Error::ReadOnly => BlockError::ReadOnly,
            virtio::Error::PartialSector | virtio::Error::BeyondCapacity => BlockError::OutOfRange,
            error => BlockError::Device(error.description()),
        }
    }

    impl BlockDevice for VirtioDisk {
        fn sectors(&self) -> u64 {
            self.disk.sectors()
        }

        fn is_read_only(&self) -> bool {
            self.disk.is_read_only()
        }

        fn read(
            &mut self,
            sector: u64,
            buffer: &mut [u8],
            deadline: &mut Deadline,
        ) -> Result<(), BlockError> {
            let mut waiting = waiting_for(self.events, deadline);
            self.disk
                .read(sector, buffer, &mut waiting)
                .map_err(block_error)
        }

        fn read_many(
            &mut self,
            reads: &mut [(u64, &mut [u8])],
            deadline: &mut Deadline,
        ) -> Result<(), BlockError> {
            let mut waiting = waiting_for(self.events, deadline);
            self.disk
                .read_many(reads, &mut waiting)
                .map_err(block_error)
        }

        fn write(
            &mut self,
            sector: u64,
            buffer: &[u8],
            deadline: &mut Deadline,
        ) -> Result<(), BlockError> {
            let mut waiting = waiting_for(self.events, deadline);
            self.disk
                .write(sector, buffer, &mut waiting)
                .map_err(block_error)
        }

        fn flush(&mut self, deadline: &mut Deadline) -> Result<(), BlockError> {
            let mut waiting = waiting_for(self.events, deadline);
            self.disk.flush(&mut waiting).map_err(block_error)
        }
    }

    fn take_disk_events() -> Option<&'static DeviceEvents> {
        let taken = DISK_EVENTS_TAKEN
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |taken| {
                (taken < DISK_EVENTS.len()).then_some(taken + 1)
            })
            .ok()?;
        DISK_EVENTS.get(taken)
    }

    fn probe_block(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
        let node = *probe
            .table()
            .get(id)
            .ok_or(ProbeError::Refused("no such device"))?;
        if !crate::block::has_room() {
            return Err(ProbeError::Refused("no room for another disk"));
        }
        let transport =
            take_transport(&node.identity).ok_or(ProbeError::Refused("no transport"))?;
        let memory = DmaRegion::allocate_for(MEMORY_BYTES, node.dma)
            .ok_or(ProbeError::Refused(
                "the device's DMA is not coherent and this CPU cannot keep its caches in step",
            ))?
            .map_err(|_| ProbeError::Refused("no memory for the device's queue"))?;
        let mut deadline = probe.deadline(ANSWER_TIMEOUT_MS);
        let mut disk = match VirtioBlock::new(transport, memory, &mut || deadline.keep_waiting()) {
            Ok(disk) => disk,
            Err((error, transport, memory)) => {
                if let Some(memory) = memory {
                    // SAFETY: `VirtioBlock::new` hands the memory back only when the device
                    // never had it or was reset after.
                    unsafe { memory.free() };
                }
                give_back_transport(&node.identity, transport);
                return Err(ProbeError::Refused(error.description()));
            }
        };
        let events = take_disk_events()
            .filter(|events| connect_interrupt(probe, id, disk.transport(), events).is_ok());
        if events.is_some() {
            disk.enable_interrupts();
        }
        crate::block::install(
            Box::new(VirtioDisk { disk, events }),
            crate::block::DiskKind::Virtio,
        )
        .map(|_| ())
        .map_err(|_| ProbeError::Refused("no room for another disk"))
    }
}

#[cfg(any(test, feature = "virtio-console"))]
pub use agent::{CONSOLE_DRIVER, start_host_console};

#[cfg(any(test, feature = "virtio-console"))]
mod agent {
    use super::*;
    use crate::agent_channel::{self, AgentPort};
    use eggos_drivers::virtio::console::{MEMORY_BYTES, VirtioConsole};

    type Console = VirtioConsole<AnyTransport, DmaRegion>;

    const ANSWER_TIMEOUT_MS: u64 = 1000;
    const HOST_CONSOLE_POLL: core::time::Duration = core::time::Duration::from_millis(20);
    const HOST_CONSOLE_CHUNK: usize = 64;

    static HOST_CONSOLE: LeafSpinLock<Option<Box<Console>>> = LeafSpinLock::new_leaf(None);
    static HOST_CONSOLE_EVENTS: DeviceEvents = DeviceEvents::new();
    static HOST_CONSOLE_INTERRUPTING: core::sync::atomic::AtomicBool =
        core::sync::atomic::AtomicBool::new(false);

    fn host_console_write(bytes: &[u8]) {
        let mut console = HOST_CONSOLE.lock();
        let Some(console) = console.as_mut() else {
            return;
        };
        let mut rest = bytes;
        while !rest.is_empty() {
            let staged = console.stage(rest);
            if console.send_staged().is_err() || staged == 0 {
                return;
            }
            rest = &rest[staged..];
        }
    }

    /// Starts the thread that passes what the host types into the host console to the console's
    /// input (D310); whether there is a host console.
    pub fn start_host_console<P: eggos_hal::Platform>() -> bool {
        if HOST_CONSOLE.lock().is_none() {
            return false;
        }
        crate::console::mirror_output(host_console_write);
        crate::thread::spawn::<P, _>(|| {
            loop {
                let seen = HOST_CONSOLE_EVENTS.raised();
                let mut bytes = [0u8; HOST_CONSOLE_CHUNK];
                let read = {
                    let mut console = HOST_CONSOLE.lock();
                    match console.as_mut() {
                        Some(console) => {
                            console.poll_control();
                            match console.has_input() {
                                true => console.receive(&mut bytes),
                                false => 0,
                            }
                        }
                        None => 0,
                    }
                };
                if read > 0 {
                    crate::console::receive_from_keyboard::<P>(&bytes[..read]);
                    continue;
                }
                match HOST_CONSOLE_INTERRUPTING.load(core::sync::atomic::Ordering::Relaxed) {
                    true => {
                        HOST_CONSOLE_EVENTS.wait::<P>(seen, u64::MAX);
                    }
                    false => crate::thread::sleep::<P>(HOST_CONSOLE_POLL),
                }
            }
        })
        .is_ok()
    }

    /// The virtio console device (virtio 1.2, 5.3) with multiple ports, whose port named
    /// [`agent_channel::PORT_NAME`] becomes the agent channel (D136), on interrupts where the
    /// machine routes them (D220).
    pub static CONSOLE_DRIVER: DriverDescriptor = DriverDescriptor {
        name: "virtio-console",
        pass: ProbePass::Device,
        matches: &[Match::VirtioId(virtio::device_type::CONSOLE)],
        probe: probe_console,
    };

    struct AgentConsole(Console);

    impl AgentPort for AgentConsole {
        fn has_input(&mut self) -> bool {
            self.0.has_input()
        }
        fn receive(&mut self, bytes: &mut [u8]) -> usize {
            self.0.receive(bytes)
        }
        fn host_connected(&self) -> bool {
            self.0.host_connected()
        }
        fn poll_control(&mut self) -> bool {
            self.0.poll_control()
        }
        fn is_sending(&mut self) -> bool {
            self.0.is_sending()
        }
        fn stage(&mut self, bytes: &[u8]) -> usize {
            self.0.stage(bytes)
        }
        fn send_staged(&mut self) -> Result<(), &'static str> {
            self.0.send_staged().map_err(virtio::Error::description)
        }
    }

    fn probe_console(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
        let node = *probe
            .table()
            .get(id)
            .ok_or(ProbeError::Refused("no such device"))?;
        if node.dma != DmaCoherence::Coherent {
            return Err(ProbeError::Refused(
                "the device's DMA is not coherent, which the kernel does not support yet",
            ));
        }
        if agent_channel::is_present() {
            return Err(ProbeError::Refused("an agent channel is already in use"));
        }
        let transport =
            take_transport(&node.identity).ok_or(ProbeError::Refused("no transport"))?;
        let memory = DmaRegion::allocate(MEMORY_BYTES)
            .map_err(|_| ProbeError::Refused("no memory for the device's queues"))?;
        let mut deadline = probe.deadline(ANSWER_TIMEOUT_MS);
        let mut console =
            match VirtioConsole::new(transport, memory, &mut || deadline.keep_waiting()) {
                Ok(console) => console,
                Err((error, transport, memory)) => {
                    if let Some(memory) = memory {
                        // SAFETY: `VirtioConsole::new` hands the memory back only when the device
                        // never had it or was reset after.
                        unsafe { memory.free() };
                    }
                    give_back_transport(&node.identity, transport);
                    return Err(ProbeError::Refused(error.description()));
                }
            };
        if console.name() != agent_channel::PORT_NAME {
            if HOST_CONSOLE.lock().is_some() {
                return Err(ProbeError::Refused("a host console is already in use"));
            }
            let interrupting =
                connect_interrupt(probe, id, console.transport(), &HOST_CONSOLE_EVENTS).is_ok();
            if interrupting {
                console.enable_interrupts();
            }
            HOST_CONSOLE_INTERRUPTING.store(interrupting, core::sync::atomic::Ordering::Relaxed);
            *HOST_CONSOLE.lock() = Some(Box::new(console));
            return Ok(());
        }
        let interrupting = connect_interrupt(
            probe,
            id,
            console.transport(),
            &agent_channel::DEVICE_EVENTS,
        )
        .is_ok();
        if interrupting {
            console.enable_interrupts();
        }
        let port = Box::new(AgentConsole(console));
        let installed = match interrupting {
            true => agent_channel::install_interrupting(port),
            false => agent_channel::install(port),
        };
        installed.map_err(|_| ProbeError::Refused("an agent channel is already in use"))
    }
}

#[cfg(any(test, feature = "virtio-net"))]
pub use network::NET_DRIVER;

#[cfg(any(test, feature = "virtio-net"))]
mod network {
    use super::*;
    use crate::net::NetDevice;
    use eggos_drivers::virtio::net::{MEMORY_BYTES, VirtioNet};
    use eggos_net::ethernet::MacAddress;

    type Net = VirtioNet<AnyTransport, DmaRegion>;

    const ANSWER_TIMEOUT_MS: u64 = 1000;

    /// The virtio network device (virtio 1.2, 5.1), the stack's adapter (D157,
    /// [`crate::net`]), on interrupts where the machine routes them (D220).
    pub static NET_DRIVER: DriverDescriptor = DriverDescriptor {
        name: "virtio-net",
        pass: ProbePass::Device,
        matches: &[Match::VirtioId(virtio::device_type::NETWORK)],
        probe: probe_net,
    };

    struct VirtioAdapter(Net);

    impl NetDevice for VirtioAdapter {
        fn mac(&self) -> MacAddress {
            MacAddress(self.0.mac())
        }
        fn mtu(&self) -> usize {
            usize::from(self.0.mtu())
        }
        fn is_link_up(&self) -> bool {
            self.0.is_link_up()
        }
        fn receive(&mut self, frame: &mut [u8]) -> Option<usize> {
            self.0.receive(frame)
        }
        fn transmit(&mut self, frame: &[u8]) -> Result<(), &'static str> {
            self.0.transmit(frame).map_err(virtio::Error::description)
        }
        fn completes_checksums(&self) -> bool {
            self.0.completes_checksums()
        }
        fn segmentation_limit(&self) -> Option<usize> {
            self.0.segmentation_limit()
        }
        fn transmit_segmented(
            &mut self,
            frame: &[u8],
            segment_size: u16,
        ) -> Result<(), &'static str> {
            self.0
                .transmit_segmented(frame, segment_size)
                .map_err(virtio::Error::description)
        }
    }

    const MAX_QUEUE_PAIRS: usize = 8;

    fn probe_net(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
        let node = *probe
            .table()
            .get(id)
            .ok_or(ProbeError::Refused("no such device"))?;
        if crate::net::is_present() {
            return Err(ProbeError::Refused("a network adapter is already in use"));
        }
        let transport =
            take_transport(&node.identity).ok_or(ProbeError::Refused("no transport"))?;
        let memory = DmaRegion::allocate_for(MEMORY_BYTES, node.dma)
            .ok_or(ProbeError::Refused(
                "the device's DMA is not coherent and this CPU cannot keep its caches in step",
            ))?
            .map_err(|_| ProbeError::Refused("no memory for the device's queues"))?;
        let wanted_pairs = crate::cpu::CPUS.all().len().clamp(1, MAX_QUEUE_PAIRS);
        let mut more = Vec::new();
        for _ in 1..wanted_pairs {
            match DmaRegion::allocate_for(MEMORY_BYTES, node.dma) {
                Some(Ok(region)) => more.push(region),
                _ => break,
            }
        }
        let mut deadline = probe.deadline(ANSWER_TIMEOUT_MS);
        let mut net = match VirtioNet::new(transport, memory, more, &mut || deadline.keep_waiting())
        {
            Ok(net) => net,
            Err((error, transport, memory)) => {
                if let Some(memory) = memory {
                    // SAFETY: `VirtioNet::new` hands the memory back only when the device
                    // never had it or was reset after.
                    unsafe { memory.free() };
                }
                give_back_transport(&node.identity, transport);
                return Err(ProbeError::Refused(error.description()));
            }
        };
        net.set_lane_chooser(crate::heap::calling_cpu);
        let interrupting =
            connect_interrupt(probe, id, net.transport(), &crate::net::DEVICE_EVENTS).is_ok();
        if interrupting {
            net.enable_interrupts();
        }
        let adapter = Box::new(VirtioAdapter(net));
        let installed = match interrupting {
            true => crate::net::install_interrupting(adapter),
            false => crate::net::install(adapter),
        };
        installed.map_err(|_| ProbeError::Refused("a network adapter is already in use"))
    }
}

#[cfg(any(test, feature = "virtio-sound"))]
pub use sound_device::SOUND_DRIVER;

#[cfg(any(test, feature = "virtio-sound"))]
mod sound_device {
    use super::*;
    use crate::sound::SoundOutput;
    use eggos_drivers::sound::PcmFormat;
    use eggos_drivers::virtio::sound::{MEMORY_BYTES, VirtioSound};

    const ANSWER_TIMEOUT_MS: u64 = 1000;
    const COMMAND_SPINS: u32 = 1 << 20;

    struct VirtioOutput(VirtioSound<AnyTransport, DmaRegion>);

    impl SoundOutput for VirtioOutput {
        fn id(&self) -> &'static str {
            "virtio0-out"
        }

        fn name(&self) -> &'static str {
            "virtio sound"
        }

        fn format(&self) -> PcmFormat {
            self.0.format()
        }

        fn write(&mut self, samples: &[u8]) -> usize {
            let mut spins = 0;
            let mut keep_waiting = || {
                spins += 1;
                spins < COMMAND_SPINS
            };
            self.0.write(samples, &mut keep_waiting).unwrap_or(0)
        }
    }

    /// The virtio sound device (virtio 1.2, 5.14), installed as the sound output (D773).
    pub static SOUND_DRIVER: DriverDescriptor = DriverDescriptor {
        name: "virtio-sound",
        pass: ProbePass::Device,
        matches: &[Match::VirtioId(virtio::device_type::SOUND)],
        probe: probe_sound,
    };

    fn probe_sound(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
        let node = *probe
            .table()
            .get(id)
            .ok_or(ProbeError::Refused("no such device"))?;
        if node.dma != DmaCoherence::Coherent {
            return Err(ProbeError::Refused("the device's DMA is not coherent"));
        }
        if crate::sound::is_present() {
            return Err(ProbeError::Refused("a sound output is already in use"));
        }
        let transport =
            take_transport(&node.identity).ok_or(ProbeError::Refused("no transport"))?;
        let memory = DmaRegion::allocate(MEMORY_BYTES)
            .map_err(|_| ProbeError::Refused("no memory for the device's queues"))?;
        let mut deadline = probe.deadline(ANSWER_TIMEOUT_MS);
        match VirtioSound::new(transport, memory, &mut || deadline.keep_waiting()) {
            Ok(sound) => crate::sound::install(Box::new(VirtioOutput(sound)))
                .map_err(|_| ProbeError::Refused("a sound output is already in use")),
            Err((error, transport, memory)) => {
                if let Some(memory) = memory {
                    // SAFETY: handed back only when the device never had it or was reset.
                    unsafe { memory.free() };
                }
                give_back_transport(&node.identity, transport);
                Err(ProbeError::Refused(error.description()))
            }
        }
    }
}

#[cfg(any(test, feature = "virtio-rng"))]
pub use entropy::{RESEED_INTERVAL, RNG_DRIVER, read_random, reseed_periodically, seed_random};

#[cfg(any(test, feature = "virtio-rng"))]
pub(crate) use entropy::{put_rng, take_rng};

#[cfg(any(test, feature = "virtio-rng"))]
mod entropy {
    use super::*;
    use core::sync::atomic::{AtomicBool, Ordering};
    use eggos_drivers::virtio::rng::{MEMORY_BYTES, VirtioRng};

    pub(crate) type Rng = VirtioRng<AnyTransport, DmaRegion>;

    static RNG: LeafSpinLock<Option<Box<Rng>>> = LeafSpinLock::new_leaf(None);

    static RNG_EVENTS: DeviceEvents = DeviceEvents::new();

    static INTERRUPTING: AtomicBool = AtomicBool::new(false);

    const ANSWER_TIMEOUT_MS: u64 = 1000;

    /// The virtio entropy device (virtio 1.2, 5.4), on interrupts where the machine routes them
    /// (D220); the kernel's generator is reseeded from it at boot ([`seed_random`]).
    pub static RNG_DRIVER: DriverDescriptor = DriverDescriptor {
        name: "virtio-rng",
        pass: ProbePass::Device,
        matches: &[Match::VirtioId(virtio::device_type::ENTROPY)],
        probe: probe_rng,
    };

    fn probe_rng(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
        let node = *probe
            .table()
            .get(id)
            .ok_or(ProbeError::Refused("no such device"))?;
        if node.dma != DmaCoherence::Coherent {
            return Err(ProbeError::Refused(
                "the device's DMA is not coherent, which the kernel does not support yet",
            ));
        }
        if RNG.lock().is_some() {
            return Err(ProbeError::Refused("an entropy device is already in use"));
        }
        let transport =
            take_transport(&node.identity).ok_or(ProbeError::Refused("no transport"))?;
        let memory = DmaRegion::allocate(MEMORY_BYTES)
            .map_err(|_| ProbeError::Refused("no memory for the device's queue"))?;
        let mut deadline = probe.deadline(ANSWER_TIMEOUT_MS);
        match VirtioRng::new(transport, memory, &mut || deadline.keep_waiting()) {
            Ok(mut rng) => {
                if connect_interrupt(probe, id, rng.transport(), &RNG_EVENTS).is_ok() {
                    rng.enable_interrupts();
                    INTERRUPTING.store(true, Ordering::Release);
                }
                *RNG.lock() = Some(Box::new(rng));
                Ok(())
            }
            Err((error, transport, memory)) => {
                if let Some(memory) = memory {
                    // SAFETY: `VirtioRng::new` hands the memory back only when the device never
                    // had it or was reset after.
                    unsafe { memory.free() };
                }
                give_back_transport(&node.identity, transport);
                Err(ProbeError::Refused(error.description()))
            }
        }
    }

    /// Fills the start of `bytes` with random bytes from the virtio entropy device, sleeping
    /// until it interrupts, or polling it, until `deadline`, and returns how many; `None` when
    /// there is no such device, another read has it, or it did not answer in time. Call it with
    /// no lock held.
    pub fn read_random(bytes: &mut [u8], deadline: &mut Deadline) -> Option<usize> {
        let mut rng = RNG.lock().take()?;
        let events = INTERRUPTING.load(Ordering::Acquire).then_some(&RNG_EVENTS);
        let read = rng.read(bytes, &mut waiting_for(events, deadline)).ok();
        *RNG.lock() = Some(rng);
        read
    }

    /// Reseeds the kernel's generator with [`crate::random::DEVICE_SEED_BYTES`] from the virtio
    /// entropy device (D220): whether the generator is seeded then, `None` without a device or
    /// an answer within a second.
    pub fn seed_random<P: eggos_hal::Platform>() -> Option<bool> {
        let mut bytes = [0u8; crate::random::DEVICE_SEED_BYTES];
        let mut deadline = Deadline::after::<P>(ANSWER_TIMEOUT_MS);
        let read = read_random(&mut bytes, &mut deadline).filter(|&read| read > 0);
        let seeded = read.map(|read| crate::random::reseed_from_device::<P>(&bytes[..read]));
        eggos_hal::random::wipe(&mut bytes);
        seeded
    }

    /// How often the kernel's generator is reseeded from the device after boot (D282).
    pub const RESEED_INTERVAL: core::time::Duration = core::time::Duration::from_secs(300);

    /// Starts the thread that reseeds the kernel's generator from the virtio entropy device every
    /// [`RESEED_INTERVAL`] (D282); whether there is a device to read.
    pub fn reseed_periodically<P: eggos_hal::Platform>() -> bool {
        if RNG.lock().is_none() {
            return false;
        }
        crate::thread::spawn::<P, _>(|| {
            loop {
                crate::thread::sleep::<P>(RESEED_INTERVAL);
                let _ = seed_random::<P>();
                let _ = crate::random::reseed_from_cpu::<P>();
            }
        })
        .is_ok()
    }

    pub(crate) fn take_rng() -> Option<Rng> {
        RNG.lock().take().map(|boxed| *boxed)
    }

    pub(crate) fn put_rng(rng: Rng) {
        *RNG.lock() = Some(Box::new(rng));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{DeviceTable, Probe};
    use eggos_drivers::pci::ConfigSpace;
    use eggos_hal::PhysicalRange;

    struct NoMapping(DeviceTable);

    impl Probe for NoMapping {
        fn table(&mut self) -> &mut DeviceTable {
            &mut self.0
        }
        fn map_window(&mut self, _: PhysicalRange) -> Result<usize, ProbeError> {
            panic!("a refused device is never mapped")
        }
        fn pci_config(&self) -> Option<&dyn ConfigSpace> {
            None
        }
        fn deadline(&self, _: u64) -> crate::devices::Deadline {
            unreachable!()
        }
    }

    #[test]
    fn a_virtio_mmio_slot_shorter_than_its_registers_is_refused_unmapped() {
        let mut node = DeviceNode::new(Identity::DeviceTree {
            name: b"virtio_mmio@a000000",
            compatible: b"virtio,mmio\0",
        });
        node.regions[0] = PhysicalRange::from_start_length(0xa00_0000, 0x10);
        let mut probe = NoMapping(DeviceTable::new());
        let id = probe.0.add(node).unwrap();
        assert!(matches!(
            probe_mmio(&mut probe, id),
            Err(ProbeError::Refused(_))
        ));
    }

    #[test]
    fn virtio_pci_capabilities_too_short_for_their_registers_are_refused() {
        let capability = |cfg_type, length| VirtioPciCapability {
            cfg_type,
            bar: 4,
            offset: 0,
            length,
            notify_off_multiplier: 4,
        };
        let common = capability(virtio_pci::COMMON, 0x38);
        let notify = capability(virtio_pci::NOTIFY, 2);
        assert!(usable_capabilities(Some(common), Some(notify)).is_ok());
        for (common, notify) in [
            (Some(capability(virtio_pci::COMMON, 0x37)), Some(notify)),
            (Some(common), Some(capability(virtio_pci::NOTIFY, 1))),
            (None, Some(notify)),
            (Some(common), None),
        ] {
            assert!(matches!(
                usable_capabilities(common, notify),
                Err(ProbeError::Refused(_))
            ));
        }
    }
}

#[cfg(any(test, feature = "virtio-iommu"))]
pub use translation::IOMMU_DRIVER;

#[cfg(any(test, feature = "virtio-iommu"))]
mod translation {
    use super::*;
    use crate::devices::dma::{self, DmaTranslation};
    use eggos_drivers::virtio::iommu::{MEMORY_BYTES, VirtioIommu, access};
    use eggos_hal::fdt;

    type Iommu = VirtioIommu<AnyTransport, DmaRegion>;

    static IOMMU: LeafSpinLock<Option<Box<Iommu>>> = LeafSpinLock::new_leaf(None);

    const ANSWER_SPINS: u32 = 1_000_000;

    /// The virtio IOMMU (virtio 1.2, 5.13, D563): every endpoint the device tree puts behind
    /// it (`iommus` on a node, `iommu-map` on a PCI host) goes into one kernel domain, which
    /// maps every DMA region at its physical address, so the devices reach their buffers and
    /// nothing else.
    pub static IOMMU_DRIVER: DriverDescriptor = DriverDescriptor {
        name: "virtio-iommu",
        pass: ProbePass::Device,
        matches: &[Match::VirtioId(virtio::device_type::IOMMU)],
        probe: probe_iommu,
    };

    struct KernelDomain {
        domain: u32,
    }

    fn spin_waiting() -> impl FnMut() -> bool {
        let mut spins = 0u32;
        move || {
            spins += 1;
            core::hint::spin_loop();
            spins < ANSWER_SPINS
        }
    }

    impl DmaTranslation for KernelDomain {
        fn map(&self, start: u64, length: u64) {
            if let Some(iommu) = IOMMU.lock().as_mut() {
                let _ = iommu.map(
                    self.domain,
                    start,
                    start,
                    length,
                    access::READ | access::WRITE,
                    &mut spin_waiting(),
                );
            }
        }

        fn unmap(&self, start: u64, length: u64) {
            if let Some(iommu) = IOMMU.lock().as_mut() {
                let _ = iommu.unmap(self.domain, start, length, &mut spin_waiting());
            }
        }
    }

    fn probe_iommu(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
        let node = *probe
            .table()
            .get(id)
            .ok_or(ProbeError::Refused("no such device"))?;
        if IOMMU.lock().is_some() {
            return Err(ProbeError::Refused("an IOMMU is already in use"));
        }
        let endpoints = endpoints_behind(probe);
        if endpoints.is_empty() {
            return Err(ProbeError::Refused(
                "the device tree puts no device behind the IOMMU",
            ));
        }
        let transport =
            take_transport(&node.identity).ok_or(ProbeError::Refused("no transport"))?;
        let memory = DmaRegion::allocate_for(MEMORY_BYTES, node.dma)
            .ok_or(ProbeError::Refused(
                "the device's DMA is not coherent and this CPU cannot keep its caches in step",
            ))?
            .map_err(|_| ProbeError::Refused("no memory for the device's queue"))?;
        let mut deadline = probe.deadline(1000);
        let mut iommu = match Iommu::new(transport, memory, &mut || deadline.keep_waiting()) {
            Ok(iommu) => iommu,
            Err((error, transport, memory)) => {
                if let Some(memory) = memory {
                    // SAFETY: `VirtioIommu::new` hands the memory back only when the device
                    // never had it or was reset after.
                    unsafe { memory.free() };
                }
                give_back_transport(&node.identity, transport);
                return Err(ProbeError::Refused(error.description()));
            }
        };
        let limits = iommu.limits();
        if limits.page_sizes & 0x1fff == 0 {
            return Err(ProbeError::Refused("the IOMMU maps no 4 KiB pages"));
        }
        let domain = limits.domains.0.max(1);
        if domain > limits.domains.1 {
            return Err(ProbeError::Refused("the IOMMU has no domain to give"));
        }
        *IOMMU.lock() = Some(Box::new(iommu));
        let kernel_domain: &'static KernelDomain = Box::leak(Box::new(KernelDomain { domain }));
        dma::translate_through(kernel_domain);
        let mut attached = 0usize;
        for endpoint in endpoints {
            let mut guard = IOMMU.lock();
            let Some(iommu) = guard.as_mut() else {
                break;
            };
            if iommu.attach(domain, endpoint, &mut spin_waiting()).is_ok() {
                attached += 1;
            }
        }
        match attached {
            0 => Err(ProbeError::Refused("no endpoint could be attached")),
            _ => Ok(()),
        }
    }

    fn endpoints_behind(probe: &dyn Probe) -> Vec<u32> {
        let Some(tree) = probe.device_tree() else {
            return Vec::new();
        };
        let Ok(parsed) = fdt::Fdt::new(tree) else {
            return Vec::new();
        };
        let mut endpoints = Vec::new();
        let cell = |bytes: &[u8], at: usize| {
            bytes
                .get(at..at + 4)
                .and_then(|word| word.try_into().ok())
                .map(u32::from_be_bytes)
        };
        let mut maps = Vec::new();
        for node in parsed.nodes().map_while(Result::ok) {
            if let (Some(_), Some(endpoint)) = (cell(node.iommus, 0), cell(node.iommus, 4)) {
                endpoints.push(endpoint);
            }
            for entry in node.iommu_map.chunks_exact(16) {
                if let (Some(base), Some(first), Some(length)) =
                    (cell(entry, 0), cell(entry, 8), cell(entry, 12))
                {
                    maps.push((base, first, length));
                }
            }
        }
        for (_, device) in probe.table().iter() {
            let Identity::Pci(function) = device.identity else {
                continue;
            };
            let address = function.address;
            let requester = u32::from(address.bus) << 8
                | u32::from(address.device) << 3
                | u32::from(address.function);
            if let Some(&(base, first, _)) = maps.iter().find(|&&(base, _, length)| {
                (base..base.saturating_add(length)).contains(&requester)
            }) {
                endpoints.push(first + (requester - base));
            }
        }
        endpoints.sort_unstable();
        endpoints.dedup();
        endpoints
    }
}
