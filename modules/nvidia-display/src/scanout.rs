//! NVIDIA's screens through GSP-RM as the kernel's display (D530, part 4): every connected
//! screen with a preferred mode gets a head of its own (head `i`, window `2i`), each trained and
//! lit at its own mode and showing the same picture, scaled by its window when the sizes
//! differ. Past the firmware's framebuffer GSP-RM reserves video memory at a fixed offset for a
//! second surface, the cursor's image and the flip notifiers, so the kernel draws into the
//! surface not shown, through the framebuffer BAR the firmware mapped in order, and flips every
//! window to it; a flush waits for the last flip's notifiers to say finished. The cursor's image
//! goes to the core channel, its position to each head's cursor channel. A new size takes the
//! sink's own timing (or CVT reduced blanking) on the first head when its link carries it, and is
//! scaled into the timing otherwise.

use super::{
    Deadline, DisplayCore, DmaRegion, FirmwareSurface, GSP_MEMORY, GspRm, GspTarget, SpinLock,
    allocate, device_address, host, push_methods, write_video_memory,
};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;
use eggos_drivers::display::{Mode, Rect};
use eggos_drivers::edid::{Edid, Timing};
use eggos_drivers::module::abi::{self, ScanoutPort};
use eggos_drivers::gpu::nvidia_display_mode as methods;
use eggos_drivers::gpu::nvidia_gsp_boot;
use eggos_drivers::gpu::nvidia_gsp_display::{self as gsp_display, CORE_GET, CORE_PUT, Sink};
use eggos_drivers::io::{Mmio, RegisterIo};

const SURFACE_ALIGNMENT: u64 = 1 << 16;
const NOTIFIER_AREA_BYTES: u64 = 4096;
const MOST_HEADS: usize = 4;
const REFRESH_HZ: u32 = 60;
const PITCH_ALIGNMENT: u32 = 256;
const CURSOR_SLOTS_NEEDED: u32 = 2;
const CURSOR_FREE_MASK: u32 = 0x3f;
const CURSOR_RELEASE: u32 = 1;
const MOST_PENDING: usize = 16;

static GSP_RM: SpinLock<Option<GspRm>> = SpinLock::new(None);

/// Keeps GSP-RM for the calls a mode change makes later.
pub(super) fn keep(gsp_rm: GspRm) {
    *GSP_RM.lock() = Some(gsp_rm);
}

/// Takes GSP-RM back for the shutdown's unload; mode changes find it gone after.
pub(super) fn take() -> Option<GspRm> {
    GSP_RM.lock().take()
}

/// Where the second surface, the cursor's image and the notifiers go after a firmware
/// framebuffer: their offsets from its start, and the bytes of the whole run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Placement {
    pub second: u64,
    pub cursor: u64,
    pub notifiers: u64,
    pub total: u64,
}

/// The placement after a firmware framebuffer of `bytes`.
pub(super) fn placement(bytes: u64) -> Placement {
    let second = bytes.next_multiple_of(SURFACE_ALIGNMENT);
    let cursor = (second + bytes).next_multiple_of(SURFACE_ALIGNMENT);
    let notifiers = cursor + u64::from(methods::CURSOR_BYTES);
    let total = (notifiers + NOTIFIER_AREA_BYTES).next_multiple_of(SURFACE_ALIGNMENT);
    Placement {
        second,
        cursor,
        notifiers,
        total,
    }
}

#[derive(Clone, Copy)]
struct Link {
    lanes: u32,
    rate: u8,
    enhanced: bool,
}

impl Link {
    fn symbol_khz(self) -> u32 {
        u32::from(self.rate) * 27_000
    }
}

struct Head {
    index: u32,
    window: u32,
    sor: u32,
    timing: Timing,
    preferred: Timing,
    link: Link,
    push: DmaRegion,
    put: u32,
    cursor: bool,
    bound_width: u32,
}

fn retire(regions: impl IntoIterator<Item = DmaRegion>) {
    GSP_MEMORY.lock().extend(regions);
}

/// Lights every connected screen GSP-RM found (up to the engine's heads), then, when the
/// firmware's framebuffer is mapped and GSP-RM reserved the memory after it, hands the kernel's
/// display to the flipping scanout; the summary's words.
pub(super) fn light(
    gsp_rm: &mut GspRm,
    target: &GspTarget,
    mut core: DisplayCore,
    sinks: &[Sink],
    (delay, later_delay): (&mut dyn FnMut(u32), fn(u32)),
) -> Result<String, &'static str> {
    let Some(surface) = target.surface else {
        retire([core.push]);
        return Err("no firmware framebuffer to show");
    };
    let bytes = u64::from(surface.pitch) * u64::from(surface.height);
    let place = placement(bytes);
    let reserved = surface.mapped.is_some()
        && gsp_display::reserve_video_memory(
            &mut |function, payload| gsp_rm.call(function, payload, delay),
            surface.offset + place.second,
            place.total - place.second,
        )
        .is_ok_and(|given| given == surface.offset + place.second);
    write_context_dmas(&gsp_rm.regs, &core, surface, place, reserved);
    let screens: Vec<(u32, Timing)> = sinks
        .iter()
        .filter_map(|sink| {
            let edid = Edid::parse(sink.edid.as_deref()?)?;
            Some((sink.display, edid.preferred?))
        })
        .take((core.engine.heads as usize).min(MOST_HEADS))
        .collect();
    let mut heads = Vec::new();
    let mut line = String::new();
    for (index, (display, timing)) in screens.into_iter().enumerate() {
        match light_head(gsp_rm, &mut core, (index as u32, display, timing), surface, delay) {
            Ok(head) => {
                let _ = write!(
                    line,
                    ", display {display} lit on head {index} at {}x{}",
                    timing.width, timing.height
                );
                heads.push(head);
            }
            Err(reason) => {
                let _ = write!(line, ", display {display} not lit: {reason}");
            }
        }
    }
    if heads.is_empty() {
        retire([core.push]);
        return Err("no screen with a preferred mode could be lit");
    }
    let Some(run) = surface.mapped.filter(|_| reserved) else {
        line.push_str(", the firmware's framebuffer stays the display");
        retire(heads.into_iter().map(|head| head.push).chain([core.push]));
        return Ok(line);
    };
    // SAFETY: the probe mapped BAR 0, `length` bytes, as device memory for good.
    let regs = unsafe { Mmio::new(target.registers, target.length) };
    let mode = Mode::new(surface.width, surface.height);
    let pixels = mode.width as usize * mode.height as usize;
    let mut frame = Vec::new();
    if frame.try_reserve_exact(pixels).is_err() {
        retire(heads.into_iter().map(|head| head.push).chain([core.push]));
        return Ok(line + ", no memory for a frame, the firmware's framebuffer stays");
    }
    frame.resize(pixels, 0);
    line.push_str(", flipping between two surfaces in video memory");
    hand_over(NvidiaDisplay {
        regs,
        core_push: core.push,
        core_put: core.put,
        heads,
        run,
        place,
        mode,
        pitch: surface.pitch,
        frame,
        missing: [Vec::new(), vec![Rect::new(0, 0, mode.width, mode.height)]],
        front: 0,
        flipping: false,
        hotspot: (0, 0),
        delay: later_delay,
        sinks: line.clone(),
    });
    Ok(line)
}

fn write_context_dmas(
    regs: &Mmio,
    core: &DisplayCore,
    surface: FirmwareSurface,
    place: Placement,
    reserved: bool,
) {
    let instance = core.setup.instance_memory;
    let shown = match reserved {
        true => place.cursor,
        false => u64::from(surface.pitch) * u64::from(surface.height),
    };
    let surfaces = methods::context_dma(surface.offset, shown);
    write_video_memory(regs, instance, methods::CONTEXT_DMA_OFFSET, &surfaces);
    if !reserved {
        return;
    }
    let cursor = methods::context_dma(
        surface.offset + place.cursor,
        u64::from(methods::CURSOR_BYTES),
    );
    write_video_memory(regs, instance, methods::CURSOR_DMA_OFFSET, &cursor);
    let notifiers = methods::context_dma(surface.offset + place.notifiers, NOTIFIER_AREA_BYTES);
    write_video_memory(regs, instance, methods::NOTIFIER_DMA_OFFSET, &notifiers);
    let entry = hash_entry(
        methods::CURSOR_HANDLE,
        methods::CORE_CHANNEL,
        methods::CURSOR_DMA_OFFSET,
    );
    write_video_memory(regs, instance, entry.0, &entry.1);
}

fn hash_entry(handle: u32, channel: u32, offset: u32) -> (u32, [u32; 2]) {
    let slot = methods::hash_slot(handle, channel);
    let context = methods::hash_context(channel, offset, gsp_display::CLIENT);
    (slot * 8, [handle, context])
}

fn light_head(
    gsp_rm: &mut GspRm,
    core: &mut DisplayCore,
    (head, display, timing): (u32, u32, Timing),
    surface: FirmwareSurface,
    delay: &mut dyn FnMut(u32),
) -> Result<Head, &'static str> {
    let refused = |_| "GSP-RM refused to light the screen";
    let window = methods::window_of(head);
    let channel = methods::window_channel(window);
    let instance = core.setup.instance_memory;
    for (handle, offset) in [
        (methods::SURFACE_HANDLE, methods::CONTEXT_DMA_OFFSET),
        (methods::NOTIFIER_HANDLE, methods::NOTIFIER_DMA_OFFSET),
    ] {
        let entry = hash_entry(handle, channel, offset);
        write_video_memory(&gsp_rm.regs, instance, entry.0, &entry.1);
    }
    let mut push = allocate(nvidia_gsp_boot::PAGE_BYTES as usize)?;
    let push_address = device_address(&push);
    let setup = core.setup;
    let lit = {
        let mut call = |function: u32, payload: &[u8]| gsp_rm.call(function, payload, delay);
        (|| -> Result<(u32, Link, bool), &'static str> {
            let sor = gsp_display::assign_sor(&mut call, display).map_err(refused)?;
            let dpcd = gsp_display::read_dpcd(&mut call, display, 0, 3).map_err(refused)?;
            let link = Link {
                rate: dpcd[1],
                lanes: u32::from(dpcd[2] & 0x1f),
                enhanced: dpcd[2] & 0x80 != 0,
            };
            let symbols =
                methods::stream_symbols(&timing, link.symbol_khz(), link.lanes, link.enhanced)
                    .ok_or("the mode does not fit the link")?;
            gsp_display::train_link(
                &mut call,
                display,
                (link.lanes, u32::from(link.rate)),
                link.enhanced,
            )
            .map_err(|_| "GSP-RM could not train the link")?;
            gsp_display::configure_stream(&mut call, (head, sor), link.enhanced, symbols)
                .map_err(refused)?;
            gsp_display::bring_up_window(
                &mut call,
                &setup,
                (push_address, nvidia_gsp_boot::PAGE_BYTES),
                window,
            )
            .map_err(refused)?;
            let cursor = gsp_display::bring_up_cursor(&mut call, &setup, head).is_ok();
            Ok((sor, link, cursor))
        })()
    };
    let (sor, link, cursor) = match lit {
        Ok(lit) => lit,
        Err(reason) => {
            retire([push]);
            return Err(reason);
        }
    };
    let shown = (surface.width, surface.height, surface.pitch);
    let window_push = methods::window_methods(
        shown,
        (timing.width, timing.height),
        methods::SURFACE_HANDLE,
    );
    let put = methods::window_put(window);
    let pushed = push_methods(&gsp_rm.regs, &mut push, (put, put + 4), (0, &window_push.words));
    let put_after = match pushed {
        Ok(end) => end,
        Err(reason) => {
            retire([push]);
            return Err(reason);
        }
    };
    let core_push = methods::core_methods(head, sor, &timing, (surface.width, surface.height));
    core.put = push_methods(
        &gsp_rm.regs,
        &mut core.push,
        (CORE_PUT, CORE_GET),
        (core.put, &core_push.words),
    )?;
    Ok(Head {
        index: head,
        window,
        sor,
        timing,
        preferred: timing,
        link,
        push,
        put: put_after,
        cursor,
        bound_width: surface.width,
    })
}

struct NvidiaDisplay {
    regs: Mmio,
    core_push: DmaRegion,
    core_put: u32,
    heads: Vec<Head>,
    run: usize,
    place: Placement,
    mode: Mode,
    pitch: u32,
    frame: Vec<u32>,
    missing: [Vec<Rect>; 2],
    front: usize,
    flipping: bool,
    hotspot: (u32, u32),
    delay: fn(u32),
    sinks: String,
}


impl NvidiaDisplay {
    fn surface_offset(&self, surface: usize) -> u64 {
        match surface {
            0 => 0,
            _ => self.place.second,
        }
    }

    fn notifier_address(&self, window: u32) -> usize {
        self.run
            + self.place.notifiers as usize
            + (methods::NOTIFIER_BYTES * window) as usize
    }

    fn flip_finished(&self) -> bool {
        self.heads.iter().all(|head| {
            // SAFETY: the notifier lies in the mapped run, kept for good; the display writes it.
            let word = unsafe {
                core::ptr::read_volatile(self.notifier_address(head.window) as *const u32)
            };
            methods::notifier_finished(word)
        })
    }

    fn copy(&self, surface: usize, rect: Rect) {
        let rect = rect.clipped(self.mode.width, self.mode.height);
        let base = self.run + self.surface_offset(surface) as usize;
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
            let offset = y as usize * self.pitch as usize + rect.x as usize * 4;
            // SAFETY: the clipped row lies inside the surface, mapped for good in the run.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    row.as_ptr(),
                    (base + offset) as *mut u8,
                    row.len(),
                );
            }
        }
    }

    fn remember(missing: &mut Vec<Rect>, rects: &[Rect]) {
        missing.extend_from_slice(rects);
        if missing.len() > MOST_PENDING
            && let Some(first) = missing.first().copied()
        {
            let all = missing.iter().fold(first, |all, rect| all.union(*rect));
            missing.clear();
            missing.push(all);
        }
    }

    fn flip_to(&mut self, surface: usize) -> Result<(), &'static str> {
        let offset = self.surface_offset(surface);
        for index in 0..self.heads.len() {
            let window = self.heads[index].window;
            let notifier = self.notifier_address(window);
            for word in 0..4 {
                // SAFETY: the notifier's 16 bytes lie in the mapped run, kept for good.
                unsafe { core::ptr::write_volatile((notifier + 4 * word) as *mut u32, 0) };
            }
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            let push = methods::flip_methods(offset, methods::NOTIFIER_BYTES * window);
            let put = methods::window_put(window);
            let head = &mut self.heads[index];
            head.put = push_methods(
                &self.regs,
                &mut head.push,
                (put, put + 4),
                (head.put, &push.words),
            )?;
        }
        self.flipping = true;
        Ok(())
    }

    fn push_core(&mut self, words: &[u32]) -> Result<(), &'static str> {
        self.core_put = push_methods(
            &self.regs,
            &mut self.core_push,
            (CORE_PUT, CORE_GET),
            (self.core_put, words),
        )?;
        Ok(())
    }

    fn wait_for_flip(&mut self, deadline: &mut Deadline) -> Result<(), &'static str> {
        while self.flipping && !self.flip_finished() {
            if !deadline.keep_waiting() {
                return Err("the display did not take the last frame in time");
            }
            core::hint::spin_loop();
        }
        self.flipping = false;
        Ok(())
    }

    fn timing_for(&self, mode: Mode) -> Option<Timing> {
        let first = self.heads.first()?;
        let timing = Some(first.preferred)
            .filter(|timing| (timing.width, timing.height) == (mode.width, mode.height))
            .or_else(|| Timing::reduced_blanking(mode.width, mode.height, REFRESH_HZ))?;
        let link = first.link;
        methods::stream_symbols(&timing, link.symbol_khz(), link.lanes, link.enhanced)
            .map(|_| timing)
    }

    fn retime_first_head(&mut self, timing: Timing) -> Result<(), &'static str> {
        let first = self.heads.first().ok_or("no head is lit")?;
        let (index, sor, link) = (first.index, first.sor, first.link);
        let symbols =
            methods::stream_symbols(&timing, link.symbol_khz(), link.lanes, link.enhanced)
                .ok_or("the mode does not fit the link")?;
        let mut gsp_rm = GSP_RM.lock();
        let gsp_rm = gsp_rm.as_mut().ok_or("GSP-RM is not running")?;
        let later = self.delay;
        let mut delay = |microseconds: u32| later(microseconds);
        gsp_display::configure_stream(
            &mut |function, payload| gsp_rm.call(function, payload, &mut delay),
            (index, sor),
            link.enhanced,
            symbols,
        )
        .map_err(|_| "GSP-RM refused the new stream")?;
        self.heads[0].timing = timing;
        Ok(())
    }
}

impl NvidiaDisplay {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn pixels(&mut self) -> &mut [u32] {
        &mut self.frame
    }

    fn flush(&mut self, rects: &[Rect], deadline: &mut Deadline) -> Result<usize, &'static str> {
        self.wait_for_flip(deadline)?;
        let hidden = 1 - self.front;
        let missing = core::mem::take(&mut self.missing[hidden]);
        for rect in missing.iter().chain(rects) {
            self.copy(hidden, *rect);
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        Self::remember(&mut self.missing[self.front], rects);
        self.flip_to(hidden)?;
        self.front = hidden;
        Ok(rects.len())
    }

    fn sinks(&self) -> String {
        self.sinks.clone()
    }

    fn draws_pointer(&self) -> bool {
        self.heads.iter().any(|head| head.cursor)
    }

    fn pointer_image(&mut self) -> Option<&mut [u32]> {
        let image = self.run + self.place.cursor as usize;
        // SAFETY: the image lies in the run, mapped for good and aligned; `&mut self` is unique.
        Some(unsafe {
            core::slice::from_raw_parts_mut(image as *mut u32, (methods::CURSOR_BYTES / 4) as usize)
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
        let shown: Vec<u32> = self
            .heads
            .iter()
            .filter(|head| head.cursor)
            .map(|head| head.index)
            .collect();
        for index in shown {
            let push = methods::cursor_methods(index, Some((0, hotspot)));
            self.push_core(&push.words)?;
        }
        self.move_pointer(at, deadline)
    }

    fn move_pointer(
        &mut self,
        at: (u32, u32),
        deadline: &mut Deadline,
    ) -> Result<(), &'static str> {
        for head in self.heads.iter().filter(|head| head.cursor) {
            let x = (u64::from(at.0) * u64::from(head.timing.width)
                / u64::from(self.mode.width.max(1))) as u32;
            let y = (u64::from(at.1) * u64::from(head.timing.height)
                / u64::from(self.mode.height.max(1))) as u32;
            let area = methods::cursor_area(head.index);
            while self.regs.read32(area + methods::CURSOR_FREE) & CURSOR_FREE_MASK
                < CURSOR_SLOTS_NEEDED
            {
                if !deadline.keep_waiting() {
                    return Err("the cursor channel stayed full");
                }
                core::hint::spin_loop();
            }
            self.regs
                .write32(area + methods::CURSOR_POINT, methods::cursor_point(x, y));
            self.regs
                .write32(area + methods::CURSOR_UPDATE, CURSOR_RELEASE);
        }
        Ok(())
    }

    fn hide_pointer(&mut self, _deadline: &mut Deadline) -> Result<(), &'static str> {
        let shown: Vec<u32> = self
            .heads
            .iter()
            .filter(|head| head.cursor)
            .map(|head| head.index)
            .collect();
        for index in shown {
            let push = methods::cursor_methods(index, None);
            self.push_core(&push.words)?;
        }
        Ok(())
    }

    fn preferred_mode(&mut self, _deadline: &mut Deadline) -> Option<Mode> {
        let first = self.heads.first()?;
        Some(Mode::new(first.preferred.width, first.preferred.height))
    }

    fn change_mode(&mut self, mode: Mode, deadline: &mut Deadline) -> Result<(), &'static str> {
        let pitch = (mode.width * 4).next_multiple_of(PITCH_ALIGNMENT);
        let bytes = u64::from(pitch) * u64::from(mode.height);
        if mode.width == 0 || mode.height == 0 || bytes > self.place.second {
            return Err("the mode does not fit the display's surfaces");
        }
        let pixels = mode.width as usize * mode.height as usize;
        let mut frame = Vec::new();
        frame
            .try_reserve_exact(pixels)
            .map_err(|_| "no memory for the display's frame")?;
        frame.resize(pixels, 0);
        self.wait_for_flip(deadline)?;
        for surface in 0..2 {
            let start = self.run + self.surface_offset(surface) as usize;
            // SAFETY: `bytes` fits each surface's `place.second` bytes in the mapped run.
            unsafe { core::ptr::write_bytes(start as *mut u8, 0, bytes as usize) };
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        if let Some(timing) = self.timing_for(mode)
            && self.heads.first().is_some_and(|first| first.timing != timing)
        {
            self.retime_first_head(timing)?;
        }
        for index in 0..self.heads.len() {
            let head = &self.heads[index];
            let retimed = index == 0 && head.timing.width == mode.width;
            if retimed || mode.width > head.bound_width {
                let head_methods = methods::core_methods(
                    head.index,
                    head.sor,
                    &head.timing,
                    (mode.width, mode.height),
                );
                self.push_core(&head_methods.words)?;
                let bound = self.heads[index].bound_width.max(mode.width);
                self.heads[index].bound_width = bound;
            }
            let head = &self.heads[index];
            let window = methods::window_methods(
                (mode.width, mode.height, pitch),
                (head.timing.width, head.timing.height),
                methods::SURFACE_HANDLE,
            );
            let put = methods::window_put(head.window);
            let head = &mut self.heads[index];
            head.put = push_methods(
                &self.regs,
                &mut head.push,
                (put, put + 4),
                (head.put, &window.words),
            )?;
        }
        self.mode = mode;
        self.pitch = pitch;
        self.frame = frame;
        self.front = 0;
        self.missing = [Vec::new(), vec![Rect::new(0, 0, mode.width, mode.height)]];
        Ok(())
    }
}


fn display(context: usize) -> &'static mut NvidiaDisplay {
    // SAFETY: `context` is this module's leaked display; the display's lock serializes calls.
    unsafe { &mut *(context as *mut NvidiaDisplay) }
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
    let mode = display(context).mode();
    // SAFETY: the kernel passes writable `u32`s for the answer.
    unsafe { width.write(mode.width) };
    // SAFETY: as above.
    unsafe { height.write(mode.height) };
}

extern "C" fn port_pixels(context: usize) -> *mut u32 {
    display(context).pixels().as_mut_ptr()
}

extern "C" fn port_flush(
    context: usize,
    given: *const abi::Rect,
    count: usize,
    keep_waiting: extern "C" fn(usize) -> bool,
    deadline: usize,
) -> i64 {
    let mut deadline = Deadline::Kernel(keep_waiting, deadline);
    display(context)
        .flush(&rects(given, count), &mut deadline)
        .map_or(abi::FLUSH_FAILED, |shown| shown as i64)
}

extern "C" fn port_start_flush(_context: usize, _given: *const abi::Rect, _count: usize) -> i64 {
    abi::FLUSH_FAILED
}

extern "C" fn port_finish_flush(_context: usize) -> i64 {
    abi::FLUSH_FAILED
}

extern "C" fn port_pointer_image(context: usize) -> *mut u32 {
    let display = display(context);
    match display.draws_pointer() {
        true => display
            .pointer_image()
            .map_or(core::ptr::null_mut(), |image| image.as_mut_ptr()),
        false => core::ptr::null_mut(),
    }
}

extern "C" fn port_show_pointer(context: usize, hot_x: u32, hot_y: u32, x: u32, y: u32) -> bool {
    let mut deadline = Deadline::after(super::FWSEC_MS);
    display(context)
        .show_pointer((hot_x, hot_y), (x, y), &mut deadline)
        .is_ok()
}

extern "C" fn port_move_pointer(context: usize, x: u32, y: u32) -> bool {
    let mut deadline = Deadline::after(super::FWSEC_MS);
    display(context).move_pointer((x, y), &mut deadline).is_ok()
}

extern "C" fn port_hide_pointer(context: usize) -> bool {
    let mut deadline = Deadline::after(super::FWSEC_MS);
    display(context).hide_pointer(&mut deadline).is_ok()
}

extern "C" fn port_load_firmware(_context: usize, _bytes: *const u8, _count: usize) -> bool {
    false
}

extern "C" fn port_sinks(context: usize, out: *mut u8, capacity: usize) -> usize {
    let text = display(context).sinks();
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
    let mut deadline = Deadline::Kernel(keep_waiting, deadline);
    display(context)
        .change_mode(Mode::new(width, height), &mut deadline)
        .is_ok()
}

extern "C" fn port_preferred_mode(context: usize, width: *mut u32, height: *mut u32) -> bool {
    let mut deadline = Deadline::after(super::FWSEC_MS);
    let Some(mode) = display(context).preferred_mode(&mut deadline) else {
        return false;
    };
    // SAFETY: the kernel passes writable `u32`s for the answer.
    unsafe { width.write(mode.width) };
    // SAFETY: as above.
    unsafe { height.write(mode.height) };
    true
}

/// Hands the kernel's display over to `display`, from the GSP thread.
fn hand_over(display: NvidiaDisplay) {
    let Some(host) = host() else {
        return;
    };
    let leaked: &'static mut NvidiaDisplay = Box::leak(Box::new(display));
    let port = ScanoutPort {
        context: leaked as *mut NvidiaDisplay as usize,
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
        firmware: [0; abi::PATH_BYTES],
        can_change_mode: true,
        change_mode: port_change_mode,
        preferred_mode: port_preferred_mode,
    };
    (host.hand_over_scanout)(&port);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_surface_cursor_and_notifiers_follow_the_firmware_s_aligned() {
        let place = placement(7680 * 1080);
        assert_eq!(place.second, 0x7f_0000);
        assert_eq!(place.cursor, 0xfe_0000);
        assert_eq!(place.notifiers, 0xfe_0000 + 0x4000);
        assert_eq!(place.total % SURFACE_ALIGNMENT, 0);
        assert!(place.total >= place.notifiers + NOTIFIER_AREA_BYTES);
    }
}
