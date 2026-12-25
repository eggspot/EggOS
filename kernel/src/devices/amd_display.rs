//! AMD's display engine on PCI, DCN 3.x (D496): the pipe the firmware lit, taken over at its
//! mode. The kernel draws into a framebuffer in ordinary cached memory; a flush copies the
//! damage into whichever of two surfaces in video memory the pipe is not showing (the
//! firmware's own and one right after it, written through a write-combining mapping of the
//! aperture), drains the writes and flips the pipe to it at the next vertical update, so a
//! frame is never shown half drawn. The pointer is the hub's 64x64 ARGB cursor, in video memory
//! after the second surface. A surface's GPU address is the firmware's plus its distance from
//! the firmware's framebuffer in the aperture, which maps video memory in order.
//!
//! DMCUB (D514): 2 MiB of video memory after the cursor, 1 MiB aligned, are kept for the
//! display microcontroller; once the file systems are mounted a thread waits for the
//! `display-firmware` component's DMCUB file for this DCN version, copies its instructions and
//! data there, and starts it ([`eggos_drivers::gpu::amd_dmcub`]).
//!
//! Modes (D521): when the lit pipe drives a DisplayPort stream on the DTO, the display can
//! change size: the new size's CVT reduced blanking timing at 60 Hz, up to the firmware mode's
//! pixel rate and the bytes of the firmware's framebuffer, shown blank from both surfaces.
//!
//! Once DMCUB runs (D790), outbox 1 is turned on and the lit DisplayPort output's sink is read
//! through AUX on the channel of its DIG back end: its receiver capabilities, its EDID (its
//! name in the sinks text, its preferred timing used for a mode of that size) and its link
//! status; a link that lost clock recovery, equalisation or alignment is trained again at the
//! sink's highest rate and lanes.
//!
//! Scaled modes (D791): a size the output's timing cannot change to (no DisplayPort DTO, as on
//! HDMI, or beyond what the link and the firmware's clocks carry) is shown through the scaler
//! over the screen's own timing, so every lit output changes size; DMCUB is loaded on DCN 3
//! only.
//!
//! Further screens (#236): every DisplayPort, USB-C, HDMI and DVI connector the video BIOS lists
//! beside the first screen's is a hot-plug output, lit on a pipe of its own from frames in video
//! memory after DMCUB's block ([`eggos_drivers::gpu::amd_outputs`]), once DMCUB runs. The
//! display's clocks are raised for a mode faster than the firmware's
//! ([`eggos_drivers::gpu::amd_clock`]).

use super::{Deadline, Probe, ProbeError};
use crate::display::{Mode, Rect, Scanout, ScreenKind};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use eggos_drivers::display_port::{LANE_STATUS, link_holds};
use eggos_drivers::edid::Timing;
use eggos_drivers::gpu::amd_atom::{DisplayPath, MOST_PATHS};
use eggos_drivers::gpu::amd_clock::DisplayClock;
use eggos_drivers::gpu::amd_dcn::{self, DisplayEngine, LitOutput, Refusal};
use eggos_drivers::gpu::amd_discovery::{dmcub_file_name, dmcub_firmware};
use eggos_drivers::gpu::amd_dmcub::{self, Dmcub, Mailbox};
use eggos_drivers::gpu::amd_dmub_command::{self, Transmitter};
use eggos_drivers::gpu::amd_dp::{self, AuxChannel, Wait};
use eggos_drivers::gpu::amd_outputs::{
    Board, FirmwareLink, FirstScreenLink, FramePool, SharedFirmware,
};
use eggos_drivers::gpu::amd_pipe::Segments;
use eggos_drivers::gpu::shared::Shared;
use eggos_drivers::io::Mmio;
use eggos_hal::PhysicalRange;
use eggos_hal::handoff::pixel_format;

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

// SAFETY: the registers and the surfaces belong to this scanout alone once installed, and the
// display's lock serializes every use.
unsafe impl Send for AmdDisplay {}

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
            // SAFETY: the surface maps `stride * height` bytes write-combining for good and the
            // clipped row lies inside it; only this scanout writes there.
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

impl Scanout for AmdDisplay {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn pixels(&mut self) -> &mut [u32] {
        &mut self.frame
    }

    fn flush(&mut self, rects: &[Rect], deadline: &mut Deadline) -> Result<usize, &'static str> {
        while !self.engine.flip_done() {
            if !deadline.keep_waiting() {
                return Err(Refusal::FlipTimedOut.description());
            }
            core::hint::spin_loop();
        }
        Ok(self.post(rects))
    }

    fn sinks(&self) -> String {
        self.sinks.clone()
    }

    fn draws_pointer(&self) -> bool {
        true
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
        // SAFETY: the block maps `DMCUB_BYTES` of video memory write-combining for good, kept
        // for the microcontroller, which is stopped while this writes; the layout fits it.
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

    fn pointer_image(&mut self) -> Option<&mut [u32]> {
        // SAFETY: the cursor maps `CURSOR_BYTES` of video memory write-combining for good,
        // aligned for its pixels; `&mut self` makes the borrow unique.
        Some(unsafe {
            core::slice::from_raw_parts_mut(
                self.cursor.pixels as *mut u32,
                amd_dcn::CURSOR_BYTES / 4,
            )
        })
    }

    fn show_pointer(
        &mut self,
        hotspot: (u32, u32),
        at: (u32, u32),
        deadline: &mut Deadline,
    ) -> Result<(), &'static str> {
        self.hotspot = hotspot;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.move_pointer(at, deadline)
    }

    fn move_pointer(
        &mut self,
        at: (u32, u32),
        _deadline: &mut Deadline,
    ) -> Result<(), &'static str> {
        let x = at.0 as i32 - self.hotspot.0 as i32;
        let y = at.1 as i32 - self.hotspot.1 as i32;
        self.engine.show_cursor(self.cursor.address, x, y);
        Ok(())
    }

    fn hide_pointer(&mut self, _deadline: &mut Deadline) -> Result<(), &'static str> {
        self.engine.hide_cursor();
        Ok(())
    }

    fn can_change_mode(&self) -> bool {
        true
    }

    fn change_mode(&mut self, mode: Mode, deadline: &mut Deadline) -> Result<(), &'static str> {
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
            // SAFETY: each surface maps `surface_bytes` of video memory write-combining for
            // good and `bytes` fits in it; only this scanout writes there.
            unsafe { core::ptr::write_bytes(surface.pixels as *mut u8, 0, bytes) };
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        let address = self.surfaces[0].address;
        let direct = match timing {
            Some(timing) if self.engine.output().is_some() => {
                self.engine
                    .set_mode(&timing, address, pitch, &mut || deadline.keep_waiting())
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
const LARGEST_FIRMWARE: u64 = 1 << 20;
const FIRMWARE_RETRY: core::time::Duration = core::time::Duration::from_secs(10);

static FIRMWARE_VERSION: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static SCREENS_END: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Where in the aperture `aperture` the memory of the screens ends: what this driver took, or
/// else the firmware's framebuffer, where it lies there.
pub fn screens_end(probe: &mut dyn Probe, aperture: PhysicalRange) -> u64 {
    let inside = |end: u64| match end > aperture.start && end <= aperture.end {
        true => end - aperture.start,
        false => 0,
    };
    let taken = inside(SCREENS_END.load(core::sync::atomic::Ordering::Acquire));
    let firmware = probe.boot_framebuffer().map_or(0, |framebuffer| {
        let bytes = u64::from(framebuffer.stride_pixels) * 4 * u64::from(framebuffer.height);
        inside(framebuffer.address + bytes)
    });
    taken.max(firmware)
}

/// Starts the thread that loads DMCUB's firmware once the `display-firmware` component's file
/// for the taken engine's DCN version is there (D514); whether an AMD display was taken.
pub fn start_firmware<P: eggos_hal::Platform>() -> bool {
    let packed = FIRMWARE_VERSION.load(core::sync::atomic::Ordering::Acquire);
    if packed == 0 {
        return false;
    }
    let version = ((packed >> 16) as u8, (packed >> 8) as u8, packed as u8);
    let path = alloc::format!("{FIRMWARE_FOLDER}/{}", dmcub_file_name(version));
    crate::thread::spawn::<P, _>(move || {
        let bytes = loop {
            if let Some(bytes) = super::read_firmware(&path, LARGEST_FIRMWARE) {
                break bytes;
            }
            crate::thread::sleep::<P>(FIRMWARE_RETRY);
        };
        let _ = crate::display::load_firmware(&bytes);
    })
    .is_ok()
}

/// Takes the pipe the firmware lit on the AMD GPU whose display block (DCN `version`, its
/// register segments at `segments`, its connectors `paths`) is behind the register BAR
/// `registers`, when the firmware's framebuffer lies in its video memory aperture `aperture`
/// with room after it for a second surface and the cursor; installs it as the display. Why not,
/// otherwise.
pub fn take(
    probe: &mut dyn Probe,
    version: (u8, u8, u8),
    segments: Segments,
    paths: &[Option<DisplayPath>; MOST_PATHS],
    registers: PhysicalRange,
    aperture: PhysicalRange,
) -> Result<String, ProbeError> {
    if !amd_dcn::knows(version) {
        return Err(ProbeError::Refused(Refusal::UnknownVersion.description()));
    }
    if crate::display::mode().is_some() {
        return Err(ProbeError::Refused("a display is already in use"));
    }
    let framebuffer = probe
        .boot_framebuffer()
        .ok_or(ProbeError::Refused("the firmware left no framebuffer"))?;
    if framebuffer.format != pixel_format::BGRX {
        return Err(ProbeError::Refused(
            "the firmware's framebuffer is not in BGRX order",
        ));
    }
    let stride = u64::from(framebuffer.stride_pixels) * 4;
    let bytes = stride * u64::from(framebuffer.height);
    let (second, cursor, dmcub) = placement(bytes);
    let end = dmcub + DMCUB_BYTES;
    if framebuffer.address < aperture.start || framebuffer.address + end > aperture.end {
        return Err(ProbeError::Refused(
            "no room in the aperture after the firmware's framebuffer",
        ));
    }
    let pool = end.next_multiple_of(amd_dcn::SURFACE_ALIGNMENT);
    let room = aperture.end.saturating_sub(framebuffer.address + pool);
    let mapped_bytes = pool + FramePool::bytes_of(room);
    let length = usize::try_from(registers.len())
        .map_err(|_| ProbeError::Refused("the register block is too large"))?;
    let base = probe.map_window(registers)?;
    // SAFETY: `map_window` mapped the register BAR, `length` bytes, as device memory for good,
    // and only this driver uses the display block's registers.
    let regs = Arc::new(unsafe { Mmio::new(base, length) });
    let (engine, lit) = DisplayEngine::take(
        Arc::clone(&regs),
        version,
        (segments.pipes, segments.clocks),
        (framebuffer.width, framebuffer.height),
    )
    .map_err(|refusal| ProbeError::Refused(refusal.description()))?;
    if u64::from(lit.pitch_pixels) != u64::from(framebuffer.stride_pixels) {
        return Err(ProbeError::Refused(
            "the pipe's pitch is not the framebuffer's",
        ));
    }
    let surfaces = PhysicalRange::from_start_length(framebuffer.address, mapped_bytes);
    let mapped = probe.map_write_combining(surfaces)?;
    SCREENS_END.store(surfaces.end, core::sync::atomic::Ordering::Release);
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
    let mut frame = Vec::new();
    frame
        .try_reserve_exact(mode.width as usize * mode.height as usize)
        .map_err(|_| ProbeError::Refused("no memory for the display's frame"))?;
    frame.resize(mode.width as usize * mode.height as usize, 0);
    let mut sinks = alloc::format!(
        "amd dcn {}.{}.{} pipe {} {}x{} at the firmware's mode\n",
        version.0,
        version.1,
        version.2,
        lit.pipe,
        mode.width,
        mode.height
    );
    if let Some(output) = engine.output() {
        sinks.push_str(&alloc::format!(
            "amd dp stream {} on timing generator {}, modes up to {} kHz\n",
            output.stream,
            output.timing_generator,
            output.link_pixel_hz / 1000
        ));
    }
    for (free, _) in &outputs {
        sinks.push_str(free);
        sinks.push_str(": lit when a screen is plugged in\n");
    }
    let first_link = FirstScreenLink::of(&engine, &firmware);
    let scanout = AmdDisplay {
        engine,
        firmware,
        dmcub_block: surface(dmcub),
        preferred: None,
        mode,
        stride: stride as usize,
        frame,
        surfaces: [surface(0), surface(second)],
        surface_bytes: bytes as usize,
        missing: [Vec::new(), vec![Rect::new(0, 0, mode.width, mode.height)]],
        front: Some(0),
        cursor: surface(cursor),
        hotspot: (0, 0),
        sinks: sinks.clone(),
    };
    crate::display::install(scanout)
        .map_err(|_| ProbeError::Refused("a display is already in use"))?;
    let kind = match built_in {
        true => ScreenKind::BuiltIn,
        false => ScreenKind::External,
    };
    crate::display::name_main_screen(&name, kind);
    if let Some(link) = first_link {
        let link = crate::display::late::BootLink::new(Box::new(link), probe.deadline(0));
        crate::display::hot_plug::look_after(Box::new(link));
    }
    for (name, output) in outputs {
        let connector = crate::display::late::LateConnector::new(
            &name,
            ScreenKind::External,
            Box::new(output),
            probe.deadline(0),
        );
        crate::display::hot_plug::register(Box::new(connector), None);
    }
    if amd_dcn::Generation::of(version).is_some_and(amd_dcn::Generation::runs_firmware) {
        let packed = u32::from(version.0) << 16 | u32::from(version.1) << 8 | u32::from(version.2);
        FIRMWARE_VERSION.store(packed, core::sync::atomic::Ordering::Release);
    }
    Ok(sinks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_surface_and_the_cursor_follow_the_firmware_s_aligned() {
        assert_eq!(
            placement(1920 * 4 * 1080),
            (0x7f_0000, 0xfe_0000, 0x100_0000)
        );
        assert_eq!(placement(0x10000), (0x10000, 0x20000, 0x10_0000));
    }
}
