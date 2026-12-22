//! What a driver module and the kernel that loads it share (#192). Modules are build-locked:
//! one loads only into the kernel built with it, whose index holds its hash, so this is not a
//! stable interface; it is plain C-ABI data and function pointers so that a module needs none
//! of the kernel's symbols. The kernel calls the module's entry ([`ENTRY`]) with its [`Host`]
//! and gets the module's [`Module`]: its drivers, each a name and a probe taking a [`Device`]
//! whose registers the kernel mapped already, and [`ProbeCalls`] for the device's
//! configuration space and interrupt. A network adapter's module hands the kernel a
//! [`NetworkPort`].

/// The interface's version; a module of another is refused.
pub const VERSION: u32 = 5;
/// The symbol of a module's entry, an [`Entry`].
pub const ENTRY: &[u8] = b"eggos_module_entry";
/// The bytes of a name: a module's or a driver's, UTF-8, zero-padded.
pub const NAME_BYTES: usize = 24;
/// The bytes of a refusal's reason.
pub const REASON_BYTES: usize = 64;
/// The most register regions a device lists.
pub const MOST_REGIONS: usize = 6;
/// The bytes of a device's identifying string.
pub const IDENTIFIER_BYTES: usize = 64;

/// A module's entry: called once, after linking, with the kernel's services.
pub type Entry = extern "C" fn(host: &'static Host) -> &'static Module;

/// The kernel's services to modules.
#[repr(C)]
#[derive(Debug)]
pub struct Host {
    pub version: u32,
    /// Writes `bytes` of UTF-8 at `text` to the kernel's log.
    pub log: extern "C" fn(text: *const u8, bytes: usize),
    /// Kernel heap memory, or null.
    pub allocate: extern "C" fn(bytes: usize, align: usize) -> *mut u8,
    /// Gives back what [`Self::allocate`] gave, with the same size and alignment.
    pub release: extern "C" fn(at: *mut u8, bytes: usize, align: usize),
    /// Memory a device can reach by DMA, zeroed, into `block`; false when there is none.
    pub dma_allocate: extern "C" fn(bytes: usize, block: *mut DmaBlock) -> bool,
    /// The platform clock's count and its ticks a second.
    pub ticks: extern "C" fn() -> u64,
    pub ticks_per_second: u64,
    /// Installs a network adapter as the network stack's; false when one is in use.
    pub install_network: extern "C" fn(port: *const NetworkPort) -> bool,
    /// Installs a sound output as the machine's; false when one is in use.
    pub install_sound: extern "C" fn(port: *const SoundPort) -> bool,
    /// What the kernel adds to a physical address to reach RAM through its direct map.
    pub direct_map_offset: usize,
    /// Writes `bytes` at `at` back from the CPU's caches, for a device that does not snoop.
    pub write_back: extern "C" fn(at: *const u8, bytes: usize),
    /// Starts a kernel thread running `run(context)`; false when it could not.
    pub spawn: extern "C" fn(run: extern "C" fn(context: usize), context: usize) -> bool,
    /// Puts the calling thread to sleep for `microseconds`.
    pub sleep: extern "C" fn(microseconds: u64),
    /// The regular file at the `path_bytes` of path at `path`, whole, when it is there and at
    /// most `largest` bytes, into `file` (heap memory the module gives back with `release`,
    /// alignment 8); false otherwise.
    pub read_file: extern "C" fn(
        path: *const u8,
        path_bytes: usize,
        largest: u64,
        file: *mut FileBytes,
    ) -> bool,
    /// Adds a line to what `/proc/driver/display` says about the GPUs.
    pub summary: extern "C" fn(text: *const u8, bytes: usize),
    /// Hands the kernel's display over to `port` from a module's thread after boot (a GPU whose
    /// firmware took time to start): the picture carries over when the modes match.
    pub hand_over_scanout: extern "C" fn(port: *const ScanoutPort) -> bool,
    /// Fills `bytes` at `out` from the kernel's random number generator.
    pub random: extern "C" fn(out: *mut u8, bytes: usize),
    /// The wall clock's seconds since 1970.
    pub wall_seconds: extern "C" fn() -> i64,
    /// A new count of events a thread can sleep on, or 0 when the host has none left.
    pub event_new: extern "C" fn() -> usize,
    /// How many times `event` was raised.
    pub event_raised: extern "C" fn(event: usize) -> u64,
    /// Raises `event`, waking the thread sleeping on it.
    pub event_raise: extern "C" fn(event: usize),
    /// Sleeps until `event` was raised past `seen` or `microseconds` passed; the count then.
    pub event_wait: extern "C" fn(event: usize, seen: u64, microseconds: u64) -> u64,
    /// Tells the network stack frames arrived on the module's adapter.
    pub network_received: extern "C" fn(),
    /// Installs a Wi-Fi station as the network stack's wireless adapter; false when one is in use.
    pub install_wireless: extern "C" fn(port: *const NetworkPort) -> bool,
    /// Gives the kernel what `/proc/driver/wifi` reads: `status` writes the text's bytes into
    /// `out`, at most `capacity`, and returns all of its bytes.
    pub publish_wireless_status:
        extern "C" fn(status: extern "C" fn(out: *mut u8, capacity: usize) -> usize),
    /// Installs one of the kernel's input devices; false when there is no room for another.
    pub install_input: extern "C" fn(port: *const InputPort) -> bool,
    /// Gives back DMA memory [`Self::dma_allocate`] gave, by the block's physical address,
    /// once no device reaches it; false when the host gave no such block.
    pub dma_release: extern "C" fn(physical: u64) -> bool,
    /// The plug a USB-C port manager reported on the port whose DisplayPort PHY's registers
    /// start at `phy_start`, into `plug`; false when none reported one (#235).
    pub type_c_plug: extern "C" fn(phy_start: u64, plug: *mut TypeCPlugState) -> bool,
    /// Whether it reported a screen on that port: [`SCREEN_PLUGGED`], [`SCREEN_UNPLUGGED`], or
    /// [`SCREEN_UNREPORTED`] before the port's first report.
    pub display_port_hot_plug: extern "C" fn(phy_start: u64) -> u32,
    /// Calls `work` with `context` while no other driver changes the registers USB3 and
    /// DisplayPort share on a combined PHY; `work` only accesses registers.
    pub with_type_c_phys: extern "C" fn(work: extern "C" fn(context: usize), context: usize),
}

/// No screen is plugged into a USB-C port.
pub const SCREEN_UNPLUGGED: u32 = 0;
/// A screen is plugged into a USB-C port.
pub const SCREEN_PLUGGED: u32 = 1;
/// Nothing was reported about a USB-C port yet.
pub const SCREEN_UNREPORTED: u32 = 2;

/// A file's bytes the host read.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FileBytes {
    pub data: *mut u8,
    pub bytes: usize,
}

/// The framebuffer the firmware left lit.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BootFramebuffer {
    pub address: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub stride_pixels: u32,
    /// The handoff's pixel format code.
    pub format: u32,
}

/// DMA memory: where the CPU reaches it, the device's address of it, and its bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DmaBlock {
    pub cpu: *mut u8,
    pub device: u64,
    pub bytes: usize,
    /// Its physical address, for devices behind an IOMMU the driver programs itself.
    pub physical: u64,
}

/// One register region of a device: its physical place and bytes, and where the kernel mapped
/// it as device memory (0 when it could not).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Region {
    pub physical: u64,
    pub bytes: u64,
    pub mapped: usize,
}

/// What kind of device a [`Device`] is.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Pci = 1,
    Acpi = 2,
    DeviceTree = 3,
}

/// A device the kernel found and a module's driver may take.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Device {
    pub kind: DeviceKind,
    /// The PCI function's ids and class, zero for other kinds.
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    /// Whether the device's DMA is coherent with the CPU's caches.
    pub coherent: bool,
    pub region_count: u32,
    pub regions: [Region; MOST_REGIONS],
    /// A device-tree node's first `compatible` string, an ACPI device's `_HID`, zero-padded.
    pub identifier: [u8; IDENTIFIER_BYTES],
    /// The PCI function's bus, device and function (`bus << 8 | device << 3 | function`).
    pub pci_address: u32,
}

impl Device {
    /// [`Self::identifier`]'s bytes, up to its first zero byte.
    pub fn identifier(&self) -> &[u8] {
        let end = self
            .identifier
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(IDENTIFIER_BYTES);
        &self.identifier[..end]
    }
}

/// The kernel's calls about the one device being probed; `context` goes back with each.
#[repr(C)]
#[derive(Debug)]
pub struct ProbeCalls {
    pub context: usize,
    /// Reads and writes a dword of the PCI function's configuration space.
    pub config_read: extern "C" fn(context: usize, offset: u16) -> u32,
    pub config_write: extern "C" fn(context: usize, offset: u16, value: u32),
    /// The kernel's deadline polling: whether `milliseconds` from the probe's start remain.
    pub within: extern "C" fn(context: usize, milliseconds: u64) -> bool,
    /// Maps `bytes` of registers at `physical` as device memory; where, or 0 when the kernel
    /// cannot now (a module loaded after boot gets only the regions [`Device`] lists).
    pub map_window: extern "C" fn(context: usize, physical: u64, bytes: u64) -> usize,
    /// Takes over the plane the firmware lit with the engine `port` flips: a second
    /// framebuffer, both mapped write-combining, the kernel's display flipping between them.
    pub install_flipping_display: extern "C" fn(context: usize, port: *const FlipPort) -> Outcome,
    /// Maps `bytes` at `physical` write-combining (a framebuffer); where, or 0.
    pub map_write_combining: extern "C" fn(context: usize, physical: u64, bytes: u64) -> usize,
    /// The device tree the firmware gave, its bytes into `bytes`; null without one.
    pub device_tree: extern "C" fn(context: usize, bytes: *mut usize) -> *const u8,
    /// Installs as the kernel's display a framebuffer the device shows as it is written:
    /// `width` by `height` pixels of 4 bytes, rows `stride` bytes apart, at `pixels`.
    pub install_framebuffer_display: FramebufferInstall,
    /// Connects the device's message interrupt to the display's flushes; false without one.
    pub connect_display_interrupt: extern "C" fn(context: usize) -> bool,
    /// Installs `port` as the kernel's display.
    pub install_scanout: extern "C" fn(context: usize, port: *const ScanoutPort) -> Outcome,
    /// The framebuffer the firmware lit, into `framebuffer`; false without one.
    pub boot_framebuffer: extern "C" fn(context: usize, framebuffer: *mut BootFramebuffer) -> bool,
    /// The ACPI device's place on its I2C bus, into `target`; false when it names none.
    pub i2c_target: extern "C" fn(context: usize, target: *mut I2cTarget) -> bool,
    /// The I2C controller the ACPI device is on, its PCI function enabled, into `bus`.
    pub i2c_bus: extern "C" fn(context: usize, bus: *mut I2cBus) -> bool,
    /// Arms the GPIO pin the ACPI device interrupts through to raise the host event `event`
    /// and wake the input thread; false when no GPIO controller serves the pin.
    pub bind_pin_interrupt: extern "C" fn(context: usize, event: usize) -> bool,
    /// Registers an output `port` lights when a screen is plugged in, beside the first screen
    /// (#236); false once the machine has booted.
    pub register_connector: extern "C" fn(context: usize, port: *const ConnectorPort) -> bool,
    /// Names the screen the module just installed, zero-padded, and says whether it is the
    /// built-in panel.
    pub name_screen: extern "C" fn(context: usize, name: *const [u8; NAME_BYTES], built_in: bool),
    /// Has `port`'s link looked after from now on (#237); false once the machine has booted.
    pub register_link: extern "C" fn(context: usize, port: *const LinkPort) -> bool,
}

/// The kernel allocates an output's frames.
pub const FRAMES_KERNEL: u32 = 0;
/// An output's frames are in its device's memory.
pub const FRAMES_OWN: u32 = 1;
/// The device's memory has no room for an output's frames.
pub const FRAMES_FULL: u32 = 2;

/// A frame in a device's own memory: where the pipe reads it and where the kernel writes it.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FramePlace {
    pub address: u64,
    pub window: usize,
}

/// An output a module lights while the machine runs. `context` goes back with the calls about
/// the output, and what `light` returned with those about the pipe showing its frames, which
/// the kernel may make at the same time.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConnectorPort {
    pub context: usize,
    /// What the screen on it is called, zero-padded.
    pub name: [u8; NAME_BYTES],
    /// Whether it is the built-in panel's.
    pub built_in: bool,
    /// Whether the engine reaches only the first 4 GiB.
    pub below_4_gib: bool,
    /// What a frame's row length is a multiple of, in bytes.
    pub stride_alignment: u32,
    /// Whether a screen is connected now.
    pub sink_present: extern "C" fn(context: usize) -> bool,
    /// The size the connected screen is shown at; false when it does not answer.
    pub preferred_size: extern "C" fn(context: usize, width: *mut u32, height: *mut u32) -> bool,
    /// Where the two frames of `bytes` each are for that size: [`FRAMES_KERNEL`],
    /// [`FRAMES_OWN`] with their places in `places`, or [`FRAMES_FULL`].
    pub frames: extern "C" fn(context: usize, bytes: u64, places: *mut [FramePlace; 2]) -> u32,
    /// Shows the frame at `address`, rows `stride` bytes apart, at that size: the pipe, or 0.
    pub light: extern "C" fn(context: usize, address: u64, stride: u32) -> usize,
    /// Shows the frame at `address` on the pipe from the next frame on.
    pub flip: extern "C" fn(pipe: usize, address: u64),
    /// Whether the pipe shows what the last flip named.
    pub flipped: extern "C" fn(pipe: usize) -> bool,
    /// Gives the pipe back, no flip under way.
    pub release: extern "C" fn(pipe: usize),
    /// Turns the output off, its pipe given back.
    pub dark: extern "C" fn(context: usize),
    /// Looks after the lit output's link to its screen: whether it must be looked at again
    /// within a quarter of a second.
    pub keep_link: extern "C" fn(context: usize) -> bool,
    /// Told that there was no memory for the preferred size's frames: whether the next
    /// [`Self::preferred_size`] may be smaller.
    pub prefer_smaller: extern "C" fn(context: usize) -> bool,
}

/// The link of the screen a module lights itself, which wants looking after while it is shown.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LinkPort {
    pub context: usize,
    /// Looks after the link: whether it must be looked at again within a quarter of a second.
    pub keep: extern "C" fn(context: usize) -> bool,
}

/// A USB-C plug as a port manager reports it: turned over or not, and the DisplayPort lanes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct TypeCPlugState {
    pub reversed: bool,
    pub lanes: u8,
}

/// What [`I2cTarget::descriptor_register`] holds when the firmware names no register.
pub const NO_REGISTER: u32 = u32::MAX;

/// A device's place on an I2C bus, as its ACPI `I2cSerialBus` connection says.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct I2cTarget {
    pub address: u16,
    pub ten_bit: bool,
    pub speed_hz: u32,
    /// The HID descriptor's register its `_DSM` returns, or [`NO_REGISTER`].
    pub descriptor_register: u32,
    /// Whether its resources name an interrupt through a GPIO pin.
    pub has_pin_interrupt: bool,
}

/// The I2C controller a device is on: its registers, and whether it is one of Intel's LPSS
/// controllers, whose reset the driver releases first.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct I2cBus {
    pub physical: u64,
    pub bytes: u64,
    pub intel: bool,
}

/// What an input device reports: keys, the left button, relative motion, the wheel, and
/// absolute X and Y with their ranges when `absolute` is set.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InputCapabilities {
    pub keyboard: bool,
    pub buttons: bool,
    pub relative: bool,
    pub wheel: bool,
    pub absolute: bool,
    pub x_min: i32,
    pub x_max: i32,
    pub y_min: i32,
    pub y_max: i32,
}

/// Takes one event a device reported: its type, code and value.
pub type EventSink = extern "C" fn(sink_context: usize, kind: u16, code: u16, value: i32);

/// An input device a module drives, as the kernel's input thread polls it; `context` goes back
/// with each call.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct InputPort {
    pub context: usize,
    pub capabilities: InputCapabilities,
    pub poll: InputPoll,
}

/// Hands `sink` the device's new events, oldest first, at most `budget`; how many it took.
pub type InputPoll =
    extern "C" fn(context: usize, budget: usize, sink: EventSink, sink_context: usize) -> usize;

/// A rectangle of a frame, in pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// What a scanout's flush answers past the rectangles it showed: still under way, or failed.
pub const FLUSH_PENDING: i64 = -1;
pub const FLUSH_FAILED: i64 = -2;
/// The bytes of a firmware file's path.
pub const PATH_BYTES: usize = 96;

/// A display a module drives whole, as the kernel's display uses it; `context` goes back with
/// each call. Flushes answer the rectangles shown, or [`FLUSH_PENDING`] or [`FLUSH_FAILED`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ScanoutPort {
    pub context: usize,
    /// The frame's size now.
    pub mode: extern "C" fn(context: usize, width: *mut u32, height: *mut u32),
    /// The frame the kernel draws into: width times height `0x00RRGGBB` pixels.
    pub pixels: extern "C" fn(context: usize) -> *mut u32,
    /// Shows `count` rectangles at `rects`, polling while `keep_waiting(deadline)` says so.
    pub flush: extern "C" fn(
        context: usize,
        rects: *const Rect,
        count: usize,
        keep_waiting: extern "C" fn(deadline: usize) -> bool,
        deadline: usize,
    ) -> i64,
    /// Starts showing rectangles without waiting, then answers whether the flip finished.
    pub start_flush: extern "C" fn(context: usize, rects: *const Rect, count: usize) -> i64,
    pub finish_flush: extern "C" fn(context: usize) -> i64,
    /// The pointer's image (64 rows of 64 `0xAARRGGBB` pixels), or null when it draws none.
    pub pointer_image: extern "C" fn(context: usize) -> *mut u32,
    pub show_pointer: extern "C" fn(context: usize, hot_x: u32, hot_y: u32, x: u32, y: u32) -> bool,
    pub move_pointer: extern "C" fn(context: usize, x: u32, y: u32) -> bool,
    pub hide_pointer: extern "C" fn(context: usize) -> bool,
    /// Takes the firmware file [`Self::firmware`] names.
    pub load_firmware: extern "C" fn(context: usize, bytes: *const u8, count: usize) -> bool,
    /// Writes what it found on its outputs, as text, into `out`; how many bytes.
    pub sinks: extern "C" fn(context: usize, out: *mut u8, capacity: usize) -> usize,
    /// The firmware file it wants once the file systems are mounted, zero-padded; empty for none.
    pub firmware: [u8; PATH_BYTES],
    /// Whether [`Self::change_mode`] can work.
    pub can_change_mode: bool,
    /// Shows a new, blank frame of `width` by `height`, polling while `keep_waiting(deadline)`.
    pub change_mode: extern "C" fn(
        context: usize,
        width: u32,
        height: u32,
        keep_waiting: extern "C" fn(deadline: usize) -> bool,
        deadline: usize,
    ) -> bool,
    /// The size the screen prefers, into `width` and `height`; false when it has no say.
    pub preferred_mode: extern "C" fn(context: usize, width: *mut u32, height: *mut u32) -> bool,
}

/// The call installing a framebuffer display: the context, where the pixels are mapped, the
/// width and height, and the row bytes.
pub type FramebufferInstall =
    extern "C" fn(context: usize, pixels: usize, width: u32, height: u32, stride: u32) -> Outcome;

/// A display engine that shows one of two framebuffers, and the plane the firmware lit on it:
/// its physical address, size and row bytes; `context` goes back with each call.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FlipPort {
    pub context: usize,
    /// Shows the frame at `address` from the next frame on.
    pub flip: extern "C" fn(context: usize, address: u64),
    /// Whether the engine shows what the last flip named.
    pub flipped: extern "C" fn(context: usize) -> bool,
    pub address: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Whether the engine reaches only the first 4 GiB.
    pub below_4_gib: bool,
    /// When set, the kernel gives the engine two framebuffers of its own of `width` by
    /// `height`, rows `stride` bytes apart, and calls `light` with the first one's address
    /// before taking over (`address` is then unused): an engine the module sets a mode on.
    pub own_buffers: bool,
    pub light: extern "C" fn(context: usize, address: u64) -> bool,
    /// The engine's cursor image ([`CURSOR_SIDE_PIXELS`] rows of as many `0xAARRGGBB`
    /// pixels), null when it has no cursor plane.
    pub cursor_image: extern "C" fn(context: usize) -> *mut u32,
    /// Shows the cursor with its top left at (`x`, `y`), moves it there, or hides it
    /// ([`CURSOR_SHOW`], [`CURSOR_MOVE`], [`CURSOR_HIDE`]).
    pub cursor: extern "C" fn(context: usize, action: u32, x: i32, y: i32),
    /// What the screen is called, zero-padded: a named one joins a display already in use as a
    /// further screen, one without a name is refused then.
    pub screen_name: [u8; NAME_BYTES],
    /// Whether it is the built-in panel.
    pub built_in: bool,
}

/// The side of a flip port's cursor image, in pixels.
pub const CURSOR_SIDE_PIXELS: u32 = 64;
/// What a flip port's `cursor` call does.
pub const CURSOR_SHOW: u32 = 0;
pub const CURSOR_MOVE: u32 = 1;
pub const CURSOR_HIDE: u32 = 2;

/// How a probe ended.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Outcome {
    /// [`Outcome::BOUND`], [`Outcome::ABSENT`] or [`Outcome::REFUSED`].
    pub status: u32,
    pub reason: [u8; REASON_BYTES],
}

impl Outcome {
    pub const BOUND: u32 = 0;
    pub const ABSENT: u32 = 1;
    pub const REFUSED: u32 = 2;

    pub fn bound() -> Self {
        Self {
            status: Self::BOUND,
            reason: [0; REASON_BYTES],
        }
    }

    pub fn refused(reason: &str) -> Self {
        let mut out = Self {
            status: Self::REFUSED,
            reason: [0; REASON_BYTES],
        };
        let bytes = reason.as_bytes();
        let kept = bytes.len().min(REASON_BYTES);
        out.reason[..kept].copy_from_slice(&bytes[..kept]);
        out
    }

    /// The reason's text, up to its first zero byte.
    pub fn reason(&self) -> &str {
        text(&self.reason)
    }
}

/// A module's driver.
#[repr(C)]
#[derive(Debug)]
pub struct Driver {
    pub name: [u8; NAME_BYTES],
    pub probe: extern "C" fn(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome,
}

/// What a module's entry returns.
#[repr(C)]
#[derive(Debug)]
pub struct Module {
    pub version: u32,
    pub name: [u8; NAME_BYTES],
    pub drivers: *const Driver,
    pub driver_count: usize,
    /// Hands its devices back as the firmware left them, as the machine goes down.
    pub shutdown: Option<extern "C" fn()>,
}

// SAFETY: a module's descriptor and its drivers are immutable statics of the module, kept loaded.
unsafe impl Sync for Module {}

impl Module {
    /// Its drivers.
    pub fn drivers(&self) -> &[Driver] {
        if self.drivers.is_null() || self.driver_count == 0 {
            return &[];
        }
        // SAFETY: a module's entry hands out `driver_count` drivers at `drivers`, kept loaded.
        unsafe { core::slice::from_raw_parts(self.drivers, self.driver_count) }
    }
}

/// A network adapter a module drives, as the network stack uses it; `context` goes back with
/// each call.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NetworkPort {
    pub context: usize,
    pub mac: [u8; 6],
    pub mtu: u32,
    pub link_up: extern "C" fn(context: usize) -> bool,
    /// Copies the next received frame into `buffer` (`capacity` bytes); its bytes, 0 for none.
    pub receive: extern "C" fn(context: usize, buffer: *mut u8, capacity: usize) -> usize,
    /// Sends `bytes` at `frame`; false when the adapter could not.
    pub transmit: extern "C" fn(context: usize, frame: *const u8, bytes: usize) -> bool,
    /// The largest MTU it takes, and a new MTU (false when refused).
    pub max_mtu: u32,
    pub set_mtu: extern "C" fn(context: usize, mtu: u32) -> bool,
    /// Wakes the machine on a magic packet, or not; false when it cannot.
    pub set_wake: extern "C" fn(context: usize, on: bool) -> bool,
}

/// What a sound output plugs into, as the person calls it.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jack {
    LineOut = 0,
    Speaker = 1,
    Headphone = 2,
    Hdmi = 3,
}

/// A sound output a module drives; `context` goes back with each call.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SoundPort {
    pub context: usize,
    /// Its id, `<driver><index>-out`, zero-padded.
    pub id: [u8; NAME_BYTES],
    pub jack: Jack,
    /// The format it plays: frames a second and channels of 16-bit samples.
    pub rate: u32,
    pub channels: u8,
    /// Queues the start of `bytes` of samples at `samples`; how many it took.
    pub write: extern "C" fn(context: usize, samples: *const u8, bytes: usize) -> usize,
}

/// A name or reason's text, up to its first zero byte (empty when not UTF-8).
pub fn text(bytes: &[u8]) -> &str {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end]).unwrap_or("")
}

/// `name` as a zero-padded name field.
pub const fn name(name: &str) -> [u8; NAME_BYTES] {
    let bytes = name.as_bytes();
    let mut out = [0u8; NAME_BYTES];
    let mut index = 0;
    while index < bytes.len() && index < NAME_BYTES {
        out[index] = bytes[index];
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_reasons_are_zero_padded_text() {
        assert_eq!(text(&name("ethernet")), "ethernet");
        let refused = Outcome::refused("no rings");
        assert_eq!(refused.status, Outcome::REFUSED);
        assert_eq!(refused.reason(), "no rings");
    }
}
