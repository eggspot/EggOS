//! The `intel-display` driver module (#221): Intel's integrated display engine (D268), built as
//! a relocatable object the kernel loads while it boots when it finds Intel graphics. It takes
//! over the plane the firmware lit at its mode: the kernel draws into a frame in ordinary
//! memory, a flush copies the damage into whichever of two buffers the plane is not showing,
//! writes those lines back from the caches (the engine does not snoop them) and flips the plane
//! to it. The pointer is the engine's 64x64 cursor plane. It finds the screens on the other
//! ports, mirrors the first screen on a second one over DisplayPort or HDMI, and loads the
//! display microcontroller's firmware once the kernel can read it.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::fmt::Write;
use core::sync::atomic::{AtomicPtr, Ordering};
use eggos_drivers::display::Rect;
use eggos_drivers::gpu::intel::{self, DisplayEngine, LitPlane, Refusal};
use eggos_drivers::io::Mmio;
use eggos_drivers::module::abi::{
    self, Device, DeviceKind, Driver, Host, Module, Outcome, ProbeCalls, ScanoutPort,
};

const CHUNK_BYTES: usize = 4 << 20;
const MAX_PENDING: usize = 16;
const DIGITAL_PORTS: usize = 4;
const SINK_ANSWER_MS: u64 = 50;
const MODE_SET_MS: u64 = 500;
const UNPLUG_CHECK_FLUSHES: u32 = 64;
const RELEASE_SPINS: u32 = 100_000;
const BITS_PER_PIXEL: u32 = 24;
const FIRMWARE_FOLDER: &str = "/usr/lib/firmware/i915";
const PCI_COMMAND: u16 = 0x04;
const MEMORY_AND_BUS_MASTER: u32 = 1 << 1 | 1 << 2;

static HOST: AtomicPtr<Host> = AtomicPtr::new(core::ptr::null_mut());

fn host() -> Option<&'static Host> {
    let host = HOST.load(Ordering::Acquire);
    // SAFETY: the pointer is null or the kernel's host table, which lives as long as the kernel.
    unsafe { host.as_ref() }
}

struct HostAllocator;

// SAFETY: the host's heap hands out memory of the size and alignment asked, or null.
unsafe impl GlobalAlloc for HostAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        host().map_or(core::ptr::null_mut(), |host| {
            (host.allocate)(layout.size(), layout.align())
        })
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        if let Some(host) = host() {
            (host.release)(at, layout.size(), layout.align());
        }
    }
}

#[cfg(not(test))]
#[global_allocator]
static ALLOCATOR: HostAllocator = HostAllocator;

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    if let Some(host) = host() {
        let text = "the intel-display module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

fn dma(host: &Host, bytes: usize) -> Option<abi::DmaBlock> {
    let mut block = abi::DmaBlock {
        cpu: core::ptr::null_mut(),
        device: 0,
        bytes: 0,
        physical: 0,
    };
    (host.dma_allocate)(bytes, &mut block).then_some(block)
}

fn waiting(host: &'static Host, milliseconds: u64) -> impl FnMut() -> bool {
    let end = (host.ticks)() + milliseconds * host.ticks_per_second / 1000;
    move || (host.ticks)() < end
}

fn fence() {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
}

struct Buffer {
    chunks: Vec<abi::DmaBlock>,
    surface: u32,
}

impl Buffer {
    fn allocate(host: &Host, bytes: usize) -> Option<Self> {
        let mut chunks = Vec::new();
        let mut left = bytes;
        while left > 0 {
            let size = left.min(CHUNK_BYTES);
            chunks.push(dma(host, size)?);
            left -= size;
        }
        Some(Self { chunks, surface: 0 })
    }

    fn pages(&self, bytes: usize) -> impl Iterator<Item = u64> + '_ {
        let pages = bytes.div_ceil(intel::GTT_PAGE as usize);
        self.chunks
            .iter()
            .flat_map(|chunk| {
                (0..chunk.bytes as u64 / intel::GTT_PAGE)
                    .map(move |page| chunk.device + page * intel::GTT_PAGE)
            })
            .take(pages)
    }

    fn write(&self, host: &Host, mut offset: usize, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let chunk = &self.chunks[offset / CHUNK_BYTES];
            let within = offset % CHUNK_BYTES;
            let length = bytes.len().min(CHUNK_BYTES - within);
            let target = chunk.cpu.wrapping_add(within);
            // SAFETY: the chunk is this buffer's DMA memory, `within + length` bytes at least.
            unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), target, length) };
            (host.write_back)(target, length);
            offset += length;
            bytes = &bytes[length..];
        }
    }
}

struct IntelDisplay {
    host: &'static Host,
    engine: DisplayEngine<Mmio>,
    width: u32,
    height: u32,
    stride: u32,
    frame: Vec<u32>,
    buffers: [Buffer; 2],
    missing: [Vec<Rect>; 2],
    front: Option<usize>,
    cursor: abi::DmaBlock,
    cursor_surface: u32,
    hotspot: (u32, u32),
    posted_rects: usize,
    sinks: String,
    flushes: u32,
}

impl IntelDisplay {
    fn check_unplugged(&mut self) {
        self.flushes = self.flushes.wrapping_add(1);
        if self.flushes % UNPLUG_CHECK_FLUSHES != 0 {
            return;
        }
        let mut spins = RELEASE_SPINS;
        self.engine.release_unplugged_type_c(&mut || {
            spins = spins.saturating_sub(1);
            spins > 0
        });
    }

    fn copy(&self, buffer: usize, rect: Rect) {
        let rect = rect.clipped(self.width, self.height);
        let mut row = vec![0u8; rect.width as usize * 4];
        for y in rect.y..rect.y + rect.height {
            let start = (y * self.width + rect.x) as usize;
            for (bytes, pixel) in row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(&self.frame[start..start + rect.width as usize])
            {
                bytes.copy_from_slice(&pixel.to_le_bytes());
            }
            let offset = y as usize * self.stride as usize + rect.x as usize * 4;
            self.buffers[buffer].write(self.host, offset, &row);
        }
    }

    fn remember(missing: &mut Vec<Rect>, rects: &[Rect]) {
        missing.extend_from_slice(rects);
        if missing.len() > MAX_PENDING
            && let Some(first) = missing.first().copied()
        {
            let all = missing.iter().fold(first, |all, rect| all.union(*rect));
            missing.clear();
            missing.push(all);
        }
    }

    fn post(&mut self, rects: &[Rect]) -> usize {
        let hidden = self.front.map_or(0, |front| 1 - front);
        let missing = core::mem::take(&mut self.missing[hidden]);
        for rect in missing.iter().chain(rects) {
            self.copy(hidden, *rect);
        }
        fence();
        Self::remember(&mut self.missing[1 - hidden], rects);
        self.engine.flip(self.buffers[hidden].surface, self.stride);
        self.front = Some(hidden);
        rects.len()
    }

    fn showing_front(&self) -> bool {
        self.front
            .is_none_or(|front| self.engine.showing(self.buffers[front].surface))
    }

    fn cursor_corner(&self, x: u32, y: u32) -> (i32, i32) {
        (
            x as i32 - self.hotspot.0 as i32,
            y as i32 - self.hotspot.1 as i32,
        )
    }
}

fn display(context: usize) -> &'static mut IntelDisplay {
    // SAFETY: `context` is this module's leaked display; the display's lock serializes calls.
    unsafe { &mut *(context as *mut IntelDisplay) }
}

fn rects(rects: *const abi::Rect, count: usize) -> Vec<Rect> {
    if rects.is_null() || count == 0 {
        return Vec::new();
    }
    // SAFETY: the kernel passes `count` rectangles at `rects` for the call.
    let given = unsafe { core::slice::from_raw_parts(rects, count) };
    given
        .iter()
        .map(|rect| Rect::new(rect.x, rect.y, rect.width, rect.height))
        .collect()
}

extern "C" fn port_mode(context: usize, width: *mut u32, height: *mut u32) {
    let display = display(context);
    // SAFETY: the kernel passes writable `u32`s for the answer.
    unsafe {
        width.write(display.width);
    }
    // SAFETY: as above.
    unsafe {
        height.write(display.height);
    }
}

extern "C" fn port_pixels(context: usize) -> *mut u32 {
    display(context).frame.as_mut_ptr()
}

extern "C" fn port_flush(
    context: usize,
    given: *const abi::Rect,
    count: usize,
    keep_waiting: extern "C" fn(usize) -> bool,
    deadline: usize,
) -> i64 {
    let display = display(context);
    while !display.showing_front() {
        if !keep_waiting(deadline) {
            return abi::FLUSH_FAILED;
        }
        core::hint::spin_loop();
    }
    display.check_unplugged();
    display.post(&rects(given, count)) as i64
}

extern "C" fn port_start_flush(context: usize, given: *const abi::Rect, count: usize) -> i64 {
    let display = display(context);
    if !display.showing_front() {
        return abi::FLUSH_FAILED;
    }
    display.posted_rects = display.post(&rects(given, count));
    display.posted_rects as i64
}

extern "C" fn port_finish_flush(context: usize) -> i64 {
    let display = display(context);
    display.engine.acknowledge_vblank();
    display.check_unplugged();
    match display.showing_front() {
        true => display.posted_rects as i64,
        false => abi::FLUSH_PENDING,
    }
}

extern "C" fn port_pointer_image(context: usize) -> *mut u32 {
    display(context).cursor.cpu.cast::<u32>()
}

extern "C" fn port_show_pointer(context: usize, hot_x: u32, hot_y: u32, x: u32, y: u32) -> bool {
    let display = display(context);
    display.hotspot = (hot_x, hot_y);
    (display.host.write_back)(display.cursor.cpu, intel::CURSOR_BYTES);
    fence();
    let (x, y) = display.cursor_corner(x, y);
    display.engine.show_cursor(display.cursor_surface, x, y);
    true
}

extern "C" fn port_move_pointer(context: usize, x: u32, y: u32) -> bool {
    let display = display(context);
    let (x, y) = display.cursor_corner(x, y);
    display.engine.show_cursor(display.cursor_surface, x, y);
    true
}

extern "C" fn port_hide_pointer(context: usize) -> bool {
    let display = display(context);
    display.engine.hide_cursor(display.cursor_surface);
    true
}

extern "C" fn port_load_firmware(context: usize, bytes: *const u8, count: usize) -> bool {
    if bytes.is_null() {
        return false;
    }
    // SAFETY: the kernel passes `count` readable bytes at `bytes` for the call.
    let bytes = unsafe { core::slice::from_raw_parts(bytes, count) };
    match eggos_drivers::gpu::intel_dmc::parse(bytes, 0, 0) {
        Some(dmc) => {
            display(context).engine.load_dmc(&dmc);
            true
        }
        None => false,
    }
}

extern "C" fn port_sinks(context: usize, out: *mut u8, capacity: usize) -> usize {
    let text = display(context).sinks.as_bytes();
    let count = text.len().min(capacity);
    // SAFETY: the kernel passes `capacity` writable bytes at `out` for the call.
    unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), out, count) };
    count
}

extern "C" fn port_change_mode(
    _context: usize,
    _width: u32,
    _height: u32,
    _keep_waiting: extern "C" fn(usize) -> bool,
    _deadline: usize,
) -> bool {
    false
}

extern "C" fn port_preferred_mode(_context: usize, _width: *mut u32, _height: *mut u32) -> bool {
    false
}

/// Where the driver puts its surfaces in a global GTT translating `span` bytes, below its top:
/// the cursor, then the two buffers of `buffer_bytes` each, all aligned for the planes; `None`
/// when they would reach the firmware's surface, which ends at `firmware_end`.
pub fn surfaces(span: u64, buffer_bytes: u64, firmware_end: u64) -> Option<(u32, [u32; 2])> {
    let align_down = |at: u64| at & !(intel::SURFACE_ALIGNMENT - 1);
    let cursor = span.checked_sub(intel::SURFACE_ALIGNMENT)?;
    let second = align_down(cursor.checked_sub(buffer_bytes)?);
    let first = align_down(second.checked_sub(buffer_bytes)?);
    if first < firmware_end || span > 1 << 32 {
        return None;
    }
    Some((cursor as u32, [first as u32, second as u32]))
}

fn describe_sink(
    sinks: &mut String,
    edid: Option<&eggos_drivers::edid::Edid>,
    link: Option<&eggos_drivers::gpu::intel_aux::LinkCapabilities>,
    with_preferred: bool,
) {
    if let Some(edid) = edid {
        let maker = core::str::from_utf8(&edid.maker).unwrap_or("?");
        let _ = write!(sinks, " {maker} {}", edid.name());
        if let Some(mode) = edid.preferred.filter(|_| with_preferred) {
            let _ = write!(
                sinks,
                " preferred {}x{}@{}",
                mode.width,
                mode.height,
                mode.refresh_mhz() / 1000
            );
        }
    }
    if let Some(link) = link {
        let _ = write!(
            sinks,
            " dp {}.{} x{}",
            link.rate_centigbps / 100,
            link.rate_centigbps % 100,
            link.lanes
        );
    }
    sinks.push('\n');
}

fn take(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Result<Outcome, &'static str> {
    if device.kind != DeviceKind::Pci {
        return Err("not a PCI function");
    }
    if device.vendor != intel::VENDOR_INTEL || !intel::is_supported(device.device) {
        return Err(Refusal::UnknownDevice.description());
    }
    if !device.coherent {
        return Err("the device's DMA is not coherent");
    }
    let region = device.regions[0];
    if device.region_count == 0 || region.mapped == 0 {
        return Err("the engine's registers are not mapped");
    }
    let length = region.bytes as usize;
    let graphics_control = (calls.config_read)(calls.context, intel::GRAPHICS_CONTROL) as u16;
    let opregion = (calls.config_read)(
        calls.context,
        eggos_drivers::gpu::intel_vbt::OPREGION_ADDRESS_REGISTER,
    );
    let command = (calls.config_read)(calls.context, PCI_COMMAND);
    (calls.config_write)(calls.context, PCI_COMMAND, command | MEMORY_AND_BUS_MASTER);
    // SAFETY: the kernel mapped BAR 0 (registers and global GTT) as device memory for good.
    let regs = unsafe { Mmio::new(region.mapped, length) };
    let (mut engine, plane) = DisplayEngine::take(regs, length, device.device)
        .map_err(Refusal::description)?;
    if let Some(wiring) = board_wiring(calls, u64::from(opregion), engine.port_names()) {
        engine.use_wiring(wiring);
    }
    let LitPlane {
        width,
        height,
        stride_bytes,
        surface,
        ..
    } = plane;
    let stride = intel::stride_for(width);
    let buffer_bytes = (stride as u64 * u64::from(height)).next_multiple_of(intel::GTT_PAGE);
    let firmware_end = u64::from(surface) + u64::from(stride_bytes) * u64::from(height);
    let (cursor_surface, [first, second]) = surfaces(
        intel::gtt_span(graphics_control),
        buffer_bytes,
        firmware_end,
    )
    .ok_or(Refusal::NoGttSpace.description())?;
    let no_memory = "no memory for the display's buffers";
    let mut buffers = [
        Buffer::allocate(host, buffer_bytes as usize).ok_or(no_memory)?,
        Buffer::allocate(host, buffer_bytes as usize).ok_or(no_memory)?,
    ];
    for (buffer, at) in buffers.iter_mut().zip([first, second]) {
        buffer.surface = at;
        engine.map(u64::from(at), &mut buffer.pages(buffer_bytes as usize));
    }
    let cursor = dma(host, intel::CURSOR_BYTES).ok_or("no memory for the cursor")?;
    engine.map(
        u64::from(cursor_surface),
        &mut (0..intel::CURSOR_BYTES as u64 / intel::GTT_PAGE)
            .map(|page| cursor.device + page * intel::GTT_PAGE),
    );
    let whole = Rect::new(0, 0, width, height);
    let mut display = IntelDisplay {
        host,
        engine,
        width,
        height,
        stride,
        frame: vec![0; width as usize * height as usize],
        buffers,
        missing: [vec![whole], vec![whole]],
        front: None,
        cursor,
        cursor_surface,
        hotspot: (0, 0),
        posted_rects: 0,
        sinks: String::new(),
        flushes: 0,
    };
    find_screens(host, &mut display, device.device);
    display
        .engine
        .release_unused_type_c(&mut waiting(host, SINK_ANSWER_MS));
    if (calls.connect_display_interrupt)(calls.context) {
        display.engine.interrupt_on_vblank(device.device);
    }
    let mut firmware = [0u8; abi::PATH_BYTES];
    if let Some(file) = eggos_drivers::gpu::intel_dmc::file_for(device.device) {
        let mut path = String::from(FIRMWARE_FOLDER);
        path.push('/');
        path.push_str(file);
        let kept = path.len().min(abi::PATH_BYTES - 1);
        firmware[..kept].copy_from_slice(&path.as_bytes()[..kept]);
    }
    let leaked: &'static mut IntelDisplay = Box::leak(Box::new(display));
    let port = ScanoutPort {
        context: leaked as *mut IntelDisplay as usize,
        mode: port_mode,
        pixels: port_pixels,
        flush: port_flush,
        start_flush: port_start_flush,
        finish_flush: port_finish_flush,
        pointer_image: port_pointer_image,
        show_pointer: port_show_pointer,
        move_pointer: port_move_pointer,
        hide_pointer: port_hide_pointer,
        load_firmware: port_load_firmware,
        sinks: port_sinks,
        firmware,
        can_change_mode: false,
        change_mode: port_change_mode,
        preferred_mode: port_preferred_mode,
    };
    Ok((calls.install_scanout)(calls.context, &port))
}

/// How the board wires its ports, from the VBT in the OpRegion at `opregion` (`ASLS`).
fn board_wiring(
    calls: &ProbeCalls,
    opregion: u64,
    names: eggos_drivers::gpu::intel_vbt::PortNames,
) -> Option<eggos_drivers::gpu::intel_vbt::Wiring> {
    use eggos_drivers::gpu::intel_vbt::{self, OPREGION_BYTES, VbtPlace};
    if opregion == 0 {
        return None;
    }
    let mapped = |start: u64, bytes: u64| -> Option<&'static [u8]> {
        match (calls.map_window)(calls.context, start, bytes) {
            0 => None,
            // SAFETY: the window maps `bytes` of firmware tables for good; nothing writes them.
            at => Some(unsafe { core::slice::from_raw_parts(at as *const u8, bytes as usize) }),
        }
    };
    let region = mapped(opregion, OPREGION_BYTES)?;
    let vbt = match intel_vbt::vbt_place(region, opregion)? {
        VbtPlace::Inside { offset, bytes } => region.get(offset..offset + bytes)?,
        VbtPlace::Outside { physical, bytes } => mapped(physical, bytes)?,
    };
    intel_vbt::wiring(vbt, names)
}

fn find_screens(host: &'static Host, display: &mut IntelDisplay, device: u16) {
    let lit_ports = display.engine.lit_ports();
    let mut second_screen = None;
    let mut hdmi_screen = None;
    let mut mirrored = false;
    for port in 0..DIGITAL_PORTS {
        if display.engine.is_type_c(port) {
            continue;
        }
        let (link, edid) = display
            .engine
            .probe_sink(port, &mut waiting(host, SINK_ANSWER_MS));
        let (edid, hdmi) = match (link, edid) {
            (None, None) => match display
                .engine
                .probe_hdmi_sink(port, &mut waiting(host, SINK_ANSWER_MS))
            {
                Some((edid, sink)) => (Some(edid), Some(sink)),
                None => continue,
            },
            (_, edid) => (edid, None),
        };
        if let Some(sink) = hdmi
            && lit_ports & 1 << port == 0
            && hdmi_screen.is_none()
            && let Some(timing) = edid.and_then(|edid| edid.preferred)
        {
            hdmi_screen = Some((port, timing, sink));
        }
        if let (Some(link), Some(timing)) = (link, edid.and_then(|edid| edid.preferred))
            && lit_ports & 1 << port == 0
            && second_screen.is_none()
        {
            second_screen = Some((port, link, timing));
        }
        let port_name = (b'A' + port as u8) as char;
        let kind = if hdmi.is_some() { " hdmi" } else { "" };
        let _ = write!(display.sinks, "port {port_name}{kind}");
        describe_sink(&mut display.sinks, edid.as_ref(), link.as_ref(), true);
    }
    for index in 0..display.engine.type_c_ports() {
        let connected = display
            .engine
            .connect_type_c(index, &mut waiting(host, SINK_ANSWER_MS));
        let Ok(connected) = connected else {
            continue;
        };
        let port_name = (b'A' + connected.port as u8) as char;
        let _ = write!(display.sinks, "port {port_name} type-c");
        match connected.mode {
            eggos_drivers::gpu::intel_type_c::Mode::Thunderbolt => {
                display.sinks.push_str(" thunderbolt");
            }
            eggos_drivers::gpu::intel_type_c::Mode::Legacy => {
                display.sinks.push_str(" legacy");
            }
            eggos_drivers::gpu::intel_type_c::Mode::DisplayPortAlternate => {
                let pin = match connected.pin_assignment {
                    0 => '-',
                    pin => (b'A' + pin - 1) as char,
                };
                let _ = write!(display.sinks, " dp-alt x{} pin {pin}", connected.lanes);
            }
        }
        let (link, edid) = display
            .engine
            .probe_sink(connected.port, &mut waiting(host, SINK_ANSWER_MS));
        describe_sink(&mut display.sinks, edid.as_ref(), link.as_ref(), false);
        if let (Some(mut link), Some(timing)) = (link, edid.and_then(|edid| edid.preferred))
            && second_screen.is_none()
        {
            link.lanes = link.lanes.min(connected.lanes);
            second_screen = Some((connected.port, link, timing));
        }
    }
    let (width, height, stride) = (display.width, display.height, display.stride);
    let first_surface = display.buffers[0].surface;
    if let Some((port, link, timing)) = second_screen
        && intel::sets_modes(device)
        && let Some(pipe) = display.engine.free_pipe()
        && eggos_drivers::gpu::intel_modeset::fits_link(
            timing.clock_khz,
            BITS_PER_PIXEL,
            link.rate_centigbps,
            u32::from(link.lanes),
        )
    {
        let lit = display.engine.set_mode(
            pipe,
            port,
            &timing,
            usize::from(link.lanes),
            link.rate_code(),
            first_surface,
            stride,
            &mut waiting(host, MODE_SET_MS),
        );
        if lit.is_ok() {
            mirrored = true;
            display.engine.mirror(pipe, (width, height), &timing);
            let port_name = (b'A' + port as u8) as char;
            let _ = writeln!(
                display.sinks,
                "port {port_name} mirrors the first screen on pipe {pipe}"
            );
        }
    }
    if let Some((port, timing, sink)) = hdmi_screen
        && !mirrored
        && let Some(pipe) = display.engine.free_pipe()
    {
        let lit = display.engine.set_mode_hdmi(
            pipe,
            port,
            &timing,
            &sink,
            first_surface,
            stride,
            &mut waiting(host, MODE_SET_MS),
        );
        if lit.is_ok() {
            display.engine.mirror(pipe, (width, height), &timing);
            let port_name = (b'A' + port as u8) as char;
            let _ = writeln!(
                display.sinks,
                "port {port_name} (hdmi) mirrors the first screen on pipe {pipe}"
            );
        }
    }
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    take(host, calls, device).unwrap_or_else(Outcome::refused)
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("intel-display"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("intel-display"),
    drivers: DRIVERS.as_ptr(),
    driver_count: DRIVERS.len(),
    shutdown: None,
};

/// The module's entry ([`abi::ENTRY`]): keeps the kernel's host table and lists the driver.
#[unsafe(no_mangle)]
pub extern "C" fn eggos_module_entry(host: &'static Host) -> &'static Module {
    HOST.store(host as *const Host as *mut Host, Ordering::Release);
    &MODULE
}
