//! The `amd-display` driver module (#221): AMD's display engines, DCN 2.0 to 3.5 (D496, D514,
//! D521, D790, D791), built as a relocatable object the kernel loads while it boots when it
//! finds an AMD display controller. It reads the card's ATOM BIOS and IP discovery, takes the
//! pipe the firmware lit at its mode, flips between the firmware's surface and a second one in
//! video memory, drives the hardware cursor, changes modes over DisplayPort or through the
//! scaler, and loads the display microcontroller (DMCUB) once the kernel can read its firmware,
//! then reads the sink's EDID and trains its link again when it must. Its free DisplayPort,
//! USB-C, HDMI and DVI connectors light further screens on pipes of their own, the display
//! clock raised when they need it (#236).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::fmt::Write;
use core::sync::atomic::{AtomicPtr, Ordering};
use eggos_drivers::display::{Mode, Rect};
use eggos_drivers::display_port::{LANE_STATUS, link_holds};
use eggos_drivers::edid::Timing;
use eggos_drivers::gpu::amd_atom::{AtomBios, DisplayPath, MOST_PATHS};
use eggos_drivers::gpu::amd_atom_interpreter::Interpreter;
use eggos_drivers::gpu::amd_clock::DisplayClock;
use eggos_drivers::gpu::amd_dcn::{self, DisplayEngine, LitOutput, Refusal};
use eggos_drivers::gpu::amd_discovery::{
    OFFSET_FROM_TOP, display_block, dmcub_file_name, dmcub_firmware,
};
use eggos_drivers::gpu::amd_dmcub::{self, Dmcub, Mailbox};
use eggos_drivers::gpu::amd_dmub_command::{self, Transmitter};
use eggos_drivers::gpu::amd_dp::{self, AuxChannel, Wait};
use eggos_drivers::gpu::amd_outputs::{
    Board, FirmwareLink, FirstScreenLink, FramePool, SharedFirmware,
};
use eggos_drivers::gpu::amd_pipe::Segments;
use eggos_drivers::gpu::shared::Shared;
use eggos_drivers::io::Mmio;
use eggos_drivers::module::abi::{
    self, BootFramebuffer, Device, DeviceKind, Driver, Host, Module, Outcome, ProbeCalls,
    ScanoutPort,
};
use eggos_drivers::module::connector;

const BGRX: u32 = 2;
const EXPANSION_ROM: u16 = 0x30;
const ROM_ENABLE: u32 = 1;
const ROM_ADDRESS_MASK: u32 = 0xffff_f800;
const ROM_BYTES: usize = 128 << 10;
const REGISTER_BAR: usize = 5;
const ATOM_COMMAND_TABLES: usize = 81;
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
        let text = "the amd-display module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

const MAX_PENDING: usize = 16;
const REFRESH_HZ: u32 = 60;

struct Surface {
    pixels: usize,
    address: u64,
}

struct SharedMailbox {
    base: usize,
}

impl Mailbox for SharedMailbox {
    fn write(&mut self, at: usize, bytes: &[u8]) {
        for (index, byte) in bytes.iter().enumerate() {
            // SAFETY: the mailbox's 16 KiB stay mapped for good and ring offsets stay inside.
            unsafe { core::ptr::write_volatile((self.base + at + index) as *mut u8, *byte) };
        }
    }

    fn read(&self, at: usize, out: &mut [u8]) {
        for (index, byte) in out.iter_mut().enumerate() {
            // SAFETY: the mailbox's 16 KiB stay mapped for good and ring offsets stay inside.
            *byte = unsafe { core::ptr::read_volatile((self.base + at + index) as *const u8) };
        }
    }
}

struct PolledWait {
    polls_left: u32,
}

const SPINS_PER_MICROSECOND: u32 = 1000;

impl Wait for PolledWait {
    fn keep_waiting(&mut self) -> bool {
        self.polls_left = self.polls_left.saturating_sub(1);
        self.polls_left > 0
    }

    fn pause(&mut self, microseconds: u32) {
        for _ in 0..microseconds.saturating_mul(SPINS_PER_MICROSECOND) {
            core::hint::spin_loop();
        }
    }
}

struct AmdDisplay {
    engine: DisplayEngine<Arc<Mmio>>,
    firmware: Arc<SharedFirmware<Arc<Mmio>, SharedMailbox>>,
    dmcub_block: Surface,
    preferred: Option<Timing>,
    mode: Mode,
    stride: usize,
    frame: Vec<u32>,
    surfaces: [Surface; 2],
    surface_bytes: usize,
    missing: [Vec<Rect>; 2],
    front: Option<usize>,
    cursor: Surface,
    hotspot: (u32, u32),
    sinks: String,
}

impl AmdDisplay {
    fn copy(&self, surface: usize, rect: Rect) {
        let rect = rect.clipped(self.mode.width, self.mode.height);
        let mut row = vec![0u8; rect.width as usize * 4];
        for y in rect.y..rect.y + rect.height {
            let start = (y * self.mode.width + rect.x) as usize;
            for (bytes, pixel) in row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(&self.frame[start..start + rect.width as usize])
            {
                bytes.copy_from_slice(&pixel.to_le_bytes());
            }
            let offset = y as usize * self.stride + rect.x as usize * 4;
            // SAFETY: the clipped row lies inside the surface, mapped write-combining for good.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    row.as_ptr(),
                    (self.surfaces[surface].pixels + offset) as *mut u8,
                    row.len(),
                );
            }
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
        let hidden = self.front.map_or(1, |front| 1 - front);
        let missing = core::mem::take(&mut self.missing[hidden]);
        for rect in missing.iter().chain(rects) {
            self.copy(hidden, *rect);
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        Self::remember(&mut self.missing[1 - hidden], rects);
        self.engine.flip(self.surfaces[hidden].address);
        self.front = Some(hidden);
        rects.len()
    }
}

impl AmdDisplay {
    fn bring_up_link(&mut self) {
        let Some(output) = self.engine.output() else {
            return;
        };
        let firmware = Arc::clone(&self.firmware);
        firmware.with(|FirmwareLink { dmcub, mailbox }| {
            if let Some(mailbox) = mailbox {
                self.read_lit_sink(output, dmcub, mailbox);
            }
        });
    }

    fn read_lit_sink(
        &mut self,
        output: LitOutput,
        dmcub: &Dmcub<Arc<Mmio>>,
        mailbox: &mut SharedMailbox,
    ) {
        let mut wait = PolledWait {
            polls_left: DMCUB_POLLS,
        };
        let mut aux = AuxChannel {
            dmcub,
            mailbox,
            instance: output.back_end as u8,
            wait: &mut wait,
        };
        let mut capabilities = [0u8; RECEIVER_CAPABILITY_BYTES];
        if aux.read_dpcd(0, &mut capabilities).is_err() {
            self.sinks.push_str("amd dp sink did not answer on AUX\n");
            return;
        }
        let mut block = [0u8; eggos_drivers::edid::BLOCK_BYTES];
        if aux.read_edid(&mut block).is_ok()
            && let Some(edid) = eggos_drivers::edid::Edid::parse(&block)
        {
            self.sinks.push_str(&alloc::format!(
                "amd dp sink {} {}{}{} {:04x}\n",
                edid.name(),
                edid.maker[0] as char,
                edid.maker[1] as char,
                edid.maker[2] as char,
                edid.product
            ));
            self.preferred = edid.preferred;
        }
        let mut status = [0u8; 3];
        let trained = aux.read_dpcd(LANE_STATUS, &mut status).is_ok()
            && link_holds(&status, output.lanes, false);
        if trained {
            return;
        }
        let rate = match capabilities[1] {
            code @ (0x06 | 0x0a | 0x14 | 0x1e) => code,
            _ => 0x06,
        };
        let lanes = match capabilities[2] & 0x1f {
            4.. => 4,
            2 | 3 => 2,
            _ => 1,
        };
        let transmitter = Transmitter {
            phy: output.back_end as u8,
            hot_plug: output.hot_plug + 1,
            front_end: output.stream as u8,
            connector: match output.embedded {
                true => amd_dmub_command::CONNECTOR_EMBEDDED_DISPLAY_PORT,
                false => amd_dmub_command::CONNECTOR_DISPLAY_PORT,
            },
            lanes: output.lanes as u8,
        };
        let line = match amd_dp::retrain(&mut self.engine, &mut aux, transmitter, rate, lanes) {
            Ok(_) => alloc::format!(
                "amd dp link trained again: {lanes} lanes at {} Mbps\n",
                amd_dp::rate_khz(rate) / 100
            ),
            Err(_) => String::from("amd dp link training failed\n"),
        };
        self.sinks.push_str(&line);
    }
}

const RECEIVER_CAPABILITY_BYTES: usize = 16;

impl AmdDisplay {
    fn flush(
        &mut self,
        rects: &[Rect],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<usize, &'static str> {
        while !self.engine.flip_done() {
            if !keep_waiting() {
                return Err(Refusal::FlipTimedOut.description());
            }
            core::hint::spin_loop();
        }
        Ok(self.post(rects))
    }

    fn load_firmware(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        let firmware = dmcub_firmware(bytes).ok_or("not a display microcontroller firmware")?;
        let (code_start, code_bytes) = firmware.instructions;
        let (data_start, data_bytes) = firmware.data;
        let layout = amd_dmcub::layout(code_bytes as u64, data_bytes as u64, BIOS_BYTES);
        if layout.total > DMCUB_BYTES {
            return Err("the display microcontroller's firmware is too large");
        }
        let block = self.dmcub_block.pixels as *mut u8;
        // SAFETY: the block maps `DMCUB_BYTES` for good; DMCUB is stopped; the layout fits it.
        let memory = unsafe { core::slice::from_raw_parts_mut(block, layout.total as usize) };
        memory.fill(0);
        let code_at = layout.instructions.0 as usize;
        memory[code_at..code_at + code_bytes]
            .copy_from_slice(&bytes[code_start..code_start + code_bytes]);
        let data_at = layout.data.0 as usize;
        memory[data_at..data_at + data_bytes]
            .copy_from_slice(&bytes[data_start..data_start + data_bytes]);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        let mut mailbox = SharedMailbox {
            base: self.dmcub_block.pixels + layout.mailbox.0 as usize,
        };
        let address = self.dmcub_block.address;
        self.firmware
            .with(|link| {
                let mut wait = PolledWait {
                    polls_left: DMCUB_POLLS,
                };
                link.dmcub
                    .start(address, &layout, &mut || wait.keep_waiting())?;
                let mut wait = PolledWait {
                    polls_left: DMCUB_POLLS,
                };
                let enable = amd_dmub_command::outbox1_enable();
                link.dmcub
                    .send(&mut mailbox, &enable, &mut || wait.keep_waiting())?;
                link.mailbox = Some(mailbox);
                Ok(())
            })
            .map_err(amd_dmcub::DmcubError::description)?;
        self.bring_up_link();
        Ok(())
    }

    fn show_pointer(
        &mut self,
        hotspot: (u32, u32),
        at: (u32, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), &'static str> {
        self.hotspot = hotspot;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.move_pointer(at, keep_waiting)
    }

    fn move_pointer(
        &mut self,
        at: (u32, u32),
        _keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), &'static str> {
        let x = at.0 as i32 - self.hotspot.0 as i32;
        let y = at.1 as i32 - self.hotspot.1 as i32;
        self.engine.show_cursor(self.cursor.address, x, y);
        Ok(())
    }

    fn hide_pointer(
        &mut self,
        _keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), &'static str> {
        self.engine.hide_cursor();
        Ok(())
    }

    fn change_mode(
        &mut self,
        mode: Mode,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), &'static str> {
        let timing = self
            .preferred
            .filter(|timing| (timing.width, timing.height) == (mode.width, mode.height))
            .or_else(|| Timing::reduced_blanking(mode.width, mode.height, REFRESH_HZ));
        let pitch = mode.width.next_multiple_of(amd_dcn::PITCH_ALIGNMENT_PIXELS);
        let stride = pitch as usize * 4;
        let bytes = stride
            .checked_mul(mode.height as usize)
            .ok_or("the mode is too large")?;
        if bytes > self.surface_bytes {
            return Err("the mode does not fit the display's surfaces");
        }
        let pixels = mode.width as usize * mode.height as usize;
        let mut frame = Vec::new();
        frame
            .try_reserve_exact(pixels)
            .map_err(|_| "no memory for the display's frame")?;
        frame.resize(pixels, 0);
        for surface in &self.surfaces {
            // SAFETY: `bytes` fits the surface's `surface_bytes`, mapped write-combining for good.
            unsafe { core::ptr::write_bytes(surface.pixels as *mut u8, 0, bytes) };
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        let address = self.surfaces[0].address;
        let direct = match timing {
            Some(timing) if self.engine.output().is_some() => {
                self.engine
                    .set_mode(&timing, address, pitch, &mut || keep_waiting())
            }
            _ => Err(Refusal::NoDisplayPortOutput),
        };
        match direct {
            Ok(()) => {}
            Err(Refusal::BeyondLink | Refusal::NoDisplayPortOutput | Refusal::UnfitTiming) => self
                .engine
                .show_scaled(address, pitch, (mode.width, mode.height))
                .map_err(Refusal::description)?,
            Err(refusal) => return Err(refusal.description()),
        }
        self.mode = mode;
        self.stride = stride;
        self.frame = frame;
        self.front = Some(0);
        self.missing = [Vec::new(), vec![Rect::new(0, 0, mode.width, mode.height)]];
        Ok(())
    }
}

/// Where the second surface, the cursor and DMCUB's block go after the firmware's
/// framebuffer, `bytes` long: their offsets from its start, each aligned for its user.
pub fn placement(bytes: u64) -> (u64, u64, u64) {
    let second = bytes.next_multiple_of(amd_dcn::SURFACE_ALIGNMENT);
    let cursor = (second + bytes).next_multiple_of(amd_dcn::SURFACE_ALIGNMENT);
    let dmcub = (cursor + amd_dcn::CURSOR_BYTES as u64).next_multiple_of(DMCUB_ALIGNMENT);
    (second, cursor, dmcub)
}

const DMCUB_BYTES: u64 = 2 << 20;
const DMCUB_ALIGNMENT: u64 = 1 << 20;
const BIOS_BYTES: u64 = 128 << 10;
const DMCUB_POLLS: u32 = 50_000_000;
const FIRMWARE_FOLDER: &str = "/usr/lib/firmware/amdgpu";

fn display(context: usize) -> &'static mut AmdDisplay {
    // SAFETY: `context` is this module's leaked display; the display's lock serializes calls.
    unsafe { &mut *(context as *mut AmdDisplay) }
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
    let mode = display(context).mode;
    // SAFETY: the kernel passes writable `u32`s for the answer.
    unsafe { width.write(mode.width) };
    // SAFETY: as above.
    unsafe { height.write(mode.height) };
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
    let shown = display(context).flush(&rects(given, count), &mut || keep_waiting(deadline));
    shown.map_or(abi::FLUSH_FAILED, |shown| shown as i64)
}

extern "C" fn port_start_flush(context: usize, given: *const abi::Rect, count: usize) -> i64 {
    let display = display(context);
    match display.engine.flip_done() {
        true => display.post(&rects(given, count)) as i64,
        false => abi::FLUSH_FAILED,
    }
}

extern "C" fn port_finish_flush(context: usize) -> i64 {
    match display(context).engine.flip_done() {
        true => 0,
        false => abi::FLUSH_PENDING,
    }
}

extern "C" fn port_pointer_image(context: usize) -> *mut u32 {
    display(context).cursor.pixels as *mut u32
}

extern "C" fn port_show_pointer(context: usize, hot_x: u32, hot_y: u32, x: u32, y: u32) -> bool {
    display(context)
        .show_pointer((hot_x, hot_y), (x, y), &mut || true)
        .is_ok()
}

extern "C" fn port_move_pointer(context: usize, x: u32, y: u32) -> bool {
    display(context).move_pointer((x, y), &mut || true).is_ok()
}

extern "C" fn port_hide_pointer(context: usize) -> bool {
    display(context).hide_pointer(&mut || true).is_ok()
}

extern "C" fn port_load_firmware(context: usize, bytes: *const u8, count: usize) -> bool {
    if bytes.is_null() {
        return false;
    }
    // SAFETY: the kernel passes `count` readable bytes at `bytes` for the call.
    let bytes = unsafe { core::slice::from_raw_parts(bytes, count) };
    display(context).load_firmware(bytes).is_ok()
}

extern "C" fn port_sinks(context: usize, out: *mut u8, capacity: usize) -> usize {
    let text = display(context).sinks.as_bytes();
    let count = text.len().min(capacity);
    // SAFETY: the kernel passes `capacity` writable bytes at `out` for the call.
    unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), out, count) };
    count
}

extern "C" fn port_change_mode(
    context: usize,
    width: u32,
    height: u32,
    keep_waiting: extern "C" fn(usize) -> bool,
    deadline: usize,
) -> bool {
    display(context)
        .change_mode(Mode::new(width, height), &mut || keep_waiting(deadline))
        .is_ok()
}

extern "C" fn port_preferred_mode(context: usize, width: *mut u32, height: *mut u32) -> bool {
    let Some(timing) = display(context).preferred else {
        return false;
    };
    // SAFETY: the kernel passes writable `u32`s for the answer.
    unsafe { width.write(timing.width) };
    // SAFETY: as above.
    unsafe { height.write(timing.height) };
    true
}

fn read_rom(calls: &ProbeCalls) -> Option<Vec<u8>> {
    let rom = (calls.config_read)(calls.context, EXPANSION_ROM);
    let base = rom & ROM_ADDRESS_MASK;
    if base == 0 {
        return None;
    }
    (calls.config_write)(calls.context, EXPANSION_ROM, rom | ROM_ENABLE);
    let start = (calls.map_window)(calls.context, u64::from(base), ROM_BYTES as u64);
    let image = (start != 0).then(|| {
        (0..ROM_BYTES)
            .map(|offset| {
                // SAFETY: the kernel mapped the ROM's bytes as device memory for good; read only.
                unsafe { core::ptr::read_volatile((start + offset) as *const u8) }
            })
            .collect()
    });
    (calls.config_write)(calls.context, EXPANSION_ROM, rom & !ROM_ENABLE);
    image
}

fn read_discovery(calls: &ProbeCalls, aperture: abi::Region) -> Option<Vec<u8>> {
    if aperture.bytes < OFFSET_FROM_TOP {
        return None;
    }
    let top = aperture.physical + aperture.bytes - OFFSET_FROM_TOP;
    let start = (calls.map_window)(calls.context, top, OFFSET_FROM_TOP);
    (start != 0).then(|| {
        (0..OFFSET_FROM_TOP as usize)
            .map(|offset| {
                // SAFETY: the kernel mapped the aperture's top as device memory for good.
                unsafe { core::ptr::read_volatile((start + offset) as *const u8) }
            })
            .collect()
    })
}

fn take(
    (host, calls): (&'static Host, &ProbeCalls),
    version: (u8, u8, u8),
    segments: Segments,
    paths: &[Option<DisplayPath>; MOST_PATHS],
    (registers, aperture): (abi::Region, abi::Region),
) -> Result<Outcome, &'static str> {
    if !amd_dcn::knows(version) {
        return Err(Refusal::UnknownVersion.description());
    }
    let mut framebuffer = BootFramebuffer::default();
    if !(calls.boot_framebuffer)(calls.context, &mut framebuffer) {
        return Err("the firmware left no framebuffer");
    }
    if framebuffer.format != BGRX {
        return Err("the firmware's framebuffer is not in BGRX order");
    }
    let stride = u64::from(framebuffer.stride_pixels) * 4;
    let bytes = stride * u64::from(framebuffer.height);
    let (second, cursor, dmcub) = placement(bytes);
    let end = dmcub + DMCUB_BYTES;
    let aperture_end = aperture.physical + aperture.bytes;
    if framebuffer.address < aperture.physical || framebuffer.address + end > aperture_end {
        return Err("no room in the aperture after the firmware's framebuffer");
    }
    let pool = end.next_multiple_of(amd_dcn::SURFACE_ALIGNMENT);
    let room = aperture_end.saturating_sub(framebuffer.address + pool);
    let mapped_bytes = pool + FramePool::bytes_of(room);
    let length = registers.bytes as usize;
    let base = match registers.mapped {
        0 => (calls.map_window)(calls.context, registers.physical, registers.bytes),
        mapped => mapped,
    };
    if base == 0 {
        return Err("the register BAR could not be mapped");
    }
    // SAFETY: the kernel mapped the register BAR as device memory for good, for this driver.
    let regs = Arc::new(unsafe { Mmio::new(base, length) });
    let (engine, lit) = DisplayEngine::take(
        Arc::clone(&regs),
        version,
        (segments.pipes, segments.clocks),
        (framebuffer.width, framebuffer.height),
    )
    .map_err(Refusal::description)?;
    if u64::from(lit.pitch_pixels) != u64::from(framebuffer.stride_pixels) {
        return Err("the pipe's pitch is not the framebuffer's");
    }
    let mapped =
        (calls.map_write_combining)(calls.context, framebuffer.address, mapped_bytes) as usize;
    if mapped == 0 {
        return Err("the surfaces could not be mapped");
    }
    let surface = |offset: u64| Surface {
        pixels: mapped + offset as usize,
        address: lit.address + offset,
    };
    let (first_back_end, firmware_pixel_hz) = engine.output().map_or((None, 0), |output| {
        (Some(output.back_end), output.link_pixel_hz)
    });
    let firmware = Arc::new(Shared::new(FirmwareLink {
        dmcub: Dmcub::new(Arc::clone(&regs), segments.pipes),
        mailbox: None::<SharedMailbox>,
    }));
    let clock = DisplayClock::new(
        Arc::clone(&regs),
        length,
        version,
        segments.clocks,
        firmware_pixel_hz.div_ceil(1000),
    );
    let frames = surface(pool);
    let board = Board {
        version,
        segments,
        paths,
        first_back_end,
        firmware_pixel_hz,
        firmware: Arc::clone(&firmware),
        clock: clock.map(|clock| Arc::new(Shared::new(clock))),
        frames: Arc::new(FramePool::new(room, frames.address, frames.pixels)),
    };
    let ((name, built_in), outputs) = board.outputs(&regs);
    let mode = Mode::new(framebuffer.width, framebuffer.height);
    let mut sinks = String::new();
    let _ = writeln!(
        sinks,
        "amd dcn {}.{}.{} pipe {} {}x{} at the firmware's mode",
        version.0, version.1, version.2, lit.pipe, mode.width, mode.height
    );
    if let Some(output) = engine.output() {
        let _ = writeln!(
            sinks,
            "amd dp stream {} on timing generator {}, modes up to {} kHz",
            output.stream,
            output.timing_generator,
            output.link_pixel_hz / 1000
        );
    }
    for (free, _) in &outputs {
        let _ = writeln!(sinks, "{free}: lit when a screen is plugged in");
    }
    let first_link = FirstScreenLink::of(&engine, &firmware);
    let display = AmdDisplay {
        engine,
        firmware,
        dmcub_block: surface(dmcub),
        preferred: None,
        mode,
        stride: stride as usize,
        frame: vec![0; mode.width as usize * mode.height as usize],
        surfaces: [surface(0), surface(second)],
        surface_bytes: bytes as usize,
        missing: [Vec::new(), vec![Rect::new(0, 0, mode.width, mode.height)]],
        front: Some(0),
        cursor: surface(cursor),
        hotspot: (0, 0),
        sinks,
    };
    let mut firmware_path = [0u8; abi::PATH_BYTES];
    if amd_dcn::Generation::of(version).is_some_and(amd_dcn::Generation::runs_firmware) {
        let mut path = String::from(FIRMWARE_FOLDER);
        path.push('/');
        path.push_str(&dmcub_file_name(version));
        let kept = path.len().min(abi::PATH_BYTES - 1);
        firmware_path[..kept].copy_from_slice(&path.as_bytes()[..kept]);
    }
    let leaked: &'static mut AmdDisplay = Box::leak(Box::new(display));
    let port = ScanoutPort {
        context: leaked as *mut AmdDisplay as usize,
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
        firmware: firmware_path,
        can_change_mode: true,
        change_mode: port_change_mode,
        preferred_mode: port_preferred_mode,
    };
    let outcome = (calls.install_scanout)(calls.context, &port);
    if outcome.status == Outcome::BOUND {
        (calls.name_screen)(calls.context, &abi::name(&name), built_in);
        if let Some(link) = first_link {
            connector::look_after(host, calls, Box::new(link));
        }
        for (name, output) in outputs {
            connector::register(host, calls, (&name, false), Box::new(output));
        }
    }
    Ok(outcome)
}

fn probe_card(host: &Host, calls: &ProbeCalls, device: &Device) -> Result<Outcome, &'static str> {
    if device.kind != DeviceKind::Pci || device.class != 0x03 {
        return Err("not a display controller");
    }
    let image = read_rom(calls).ok_or("the expansion ROM could not be read")?;
    let bios = AtomBios::parse(&image).ok_or("the expansion ROM holds no ATOM BIOS")?;
    let mut line = String::new();
    let _ = write!(line, "amd {:04x}", device.device);
    if let Some(revision) = bios.firmware_revision {
        let _ = write!(line, " firmware {revision:08x}");
    }
    if let Some(clock) = bios.boot_engine_khz {
        let _ = write!(line, " engine {} MHz", clock / 1000);
    }
    for path in bios.paths.iter().flatten() {
        let _ = write!(line, " {}", path.connector.name());
    }
    if let Some(interpreter) = Interpreter::new(&image) {
        let tables = (0..ATOM_COMMAND_TABLES)
            .filter(|&table| interpreter.has_table(table))
            .count();
        let _ = write!(line, " {tables} command tables");
    }
    let command = (calls.config_read)(calls.context, PCI_COMMAND);
    (calls.config_write)(calls.context, PCI_COMMAND, command | MEMORY_AND_BUS_MASTER);
    let display = read_discovery(calls, device.regions[0])
        .as_deref()
        .and_then(display_block);
    match display {
        Some(display) => {
            let (major, minor, revision) = display.version;
            let firmware = dmcub_file_name(display.version);
            let _ = write!(line, " dcn {major}.{minor}.{revision} needs {firmware}");
        }
        None => line.push_str(" no IP discovery in the aperture"),
    }
    line.push('\n');
    (host.summary)(line.as_ptr(), line.len());
    let display = display.ok_or("no display block")?;
    if display.base_count <= amd_dcn::SEGMENT {
        return Err("the display block has no register segments");
    }
    let segment_base = u32::try_from(display.bases[amd_dcn::SEGMENT])
        .map_err(|_| "a register segment lies too high")?;
    let clock_segment_base = u32::try_from(display.bases[amd_dcn::CLOCK_SEGMENT])
        .map_err(|_| "a register segment lies too high")?;
    let segments = Segments {
        clocks: clock_segment_base,
        pipes: segment_base,
        blender: u32::try_from(display.bases[amd_dcn::BLENDER_SEGMENT]).unwrap_or(0),
    };
    take(
        (host, calls),
        display.version,
        segments,
        &bios.paths,
        (device.regions[REGISTER_BAR], device.regions[0]),
    )
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    probe_card(host, calls, device).unwrap_or_else(Outcome::refused)
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("amd-display"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("amd-display"),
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
