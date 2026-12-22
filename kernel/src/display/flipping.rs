//! A display engine's plane shown from two framebuffers in turn (D548): the kernel draws into
//! ordinary memory, and a flush copies the damage into whichever buffer the engine is not
//! showing, through a write-combining window, and flips the plane to it, so a frame is never
//! shown half drawn. The first buffer is the one the firmware lit, the second the kernel's own.

use super::{Mode, Rect, Scanout, ScreenKind};
use crate::devices::dma::DmaRegion;
use crate::devices::{Deadline, Probe, ProbeError};
use alloc::vec;
use alloc::vec::Vec;
use eggos_hal::PhysicalRange;

const MAX_PENDING: usize = 16;
const FOUR_GIGABYTES: u64 = 1 << 32;
const FRAME_ALIGNMENT: u64 = 64 << 10;

/// A display engine that shows a frame at a device address and says when it does.
pub trait FlipEngine: Send {
    /// Shows the frame at `address` from the next frame on.
    fn flip(&mut self, address: u64);
    /// Whether the engine shows what the last flip named.
    fn flipped(&mut self) -> bool;
    /// The engine's cursor image, [`eggos_drivers::desktop::CURSOR_SIDE`] rows of as many
    /// `0xAARRGGBB` pixels, when it has a cursor plane (#197); `None` by default.
    fn cursor_image(&mut self) -> Option<&mut [u32]> {
        None
    }
    /// Shows the cursor image as it is now with its top left at `at` (which may lie off the
    /// picture's top or left).
    fn show_cursor(&mut self, _at: (i32, i32)) {}
    /// Moves the shown cursor's top left to `at`.
    fn move_cursor(&mut self, _at: (i32, i32)) {}
    /// Hides the cursor.
    fn hide_cursor(&mut self) {}
}

/// One of the two framebuffers: where the engine reads it, and where the CPU writes it.
#[derive(Debug, Clone, Copy)]
pub struct Buffer {
    pub address: u64,
    pub window: usize,
    pub cached: bool,
}

impl Buffer {
    /// Blanks the buffer's first `bytes` bytes, before the engine shows it.
    pub fn clear(&self, bytes: usize) {
        // SAFETY: the window maps a frame of at least `bytes` bytes for good, no engine reading it.
        unsafe { core::ptr::write_bytes(self.window as *mut u8, 0, bytes) };
        if self.cached {
            // SAFETY: the bytes just written are mapped.
            unsafe { eggos_hal::cache::write_back_for_device(self.window as *const u8, bytes) };
        }
    }
}

/// The scanout over a [`FlipEngine`].
pub struct FlippingScanout<E: FlipEngine> {
    engine: E,
    mode: Mode,
    stride: usize,
    frame: Vec<u32>,
    buffers: [Buffer; 2],
    front: usize,
    flipped_once: bool,
    missing: [Vec<Rect>; 2],
    draws_cursor: bool,
    hotspot: (u32, u32),
}

impl<E: FlipEngine> core::fmt::Debug for FlippingScanout<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FlippingScanout")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl<E: FlipEngine> FlippingScanout<E> {
    /// The scanout of `engine` showing `mode`, rows `stride` bytes apart, from `buffers[0]`
    /// (the firmware's, shown now) and `buffers[1]`. `None` when the frame's memory is not
    /// free.
    pub fn new(mut engine: E, mode: Mode, stride: usize, buffers: [Buffer; 2]) -> Option<Self> {
        let draws_cursor = engine.cursor_image().is_some();
        let pixels = mode.width as usize * mode.height as usize;
        let mut frame = Vec::new();
        frame.try_reserve_exact(pixels).ok()?;
        frame.resize(pixels, 0);
        let whole = Rect {
            x: 0,
            y: 0,
            width: mode.width,
            height: mode.height,
        };
        Some(Self {
            engine,
            mode,
            stride,
            frame,
            buffers,
            front: 0,
            flipped_once: false,
            missing: [vec![whole], vec![whole]],
            draws_cursor,
            hotspot: (0, 0),
        })
    }

    fn copy(&self, buffer: usize, rect: Rect) {
        let rect = rect.clipped(self.mode.width, self.mode.height);
        for y in rect.y..rect.y + rect.height {
            let start = (y * self.mode.width + rect.x) as usize;
            let row = &self.frame[start..start + rect.width as usize];
            let at = self.buffers[buffer].window + y as usize * self.stride + rect.x as usize * 4;
            for (index, pixel) in row.iter().enumerate() {
                let place = (at + index * 4) as *mut u32;
                // SAFETY: `window` maps the whole buffer for this scanout alone; `rect` is clipped.
                unsafe { place.write_volatile(pixel.to_le()) };
            }
            if self.buffers[buffer].cached {
                // SAFETY: the row's bytes lie inside the buffer, which this scanout alone uses.
                unsafe { eggos_hal::cache::write_back_for_device(at as *const u8, row.len() * 4) };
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
}

impl<E: FlipEngine> Scanout for FlippingScanout<E> {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn draws_pointer(&self) -> bool {
        self.draws_cursor
    }

    fn pointer_image(&mut self) -> Option<&mut [u32]> {
        self.engine.cursor_image()
    }

    fn show_pointer(
        &mut self,
        hotspot: (u32, u32),
        at: (u32, u32),
        _deadline: &mut Deadline,
    ) -> Result<(), &'static str> {
        self.hotspot = hotspot;
        let corner = (
            at.0 as i32 - hotspot.0 as i32,
            at.1 as i32 - hotspot.1 as i32,
        );
        self.engine.show_cursor(corner);
        Ok(())
    }

    fn move_pointer(
        &mut self,
        at: (u32, u32),
        _deadline: &mut Deadline,
    ) -> Result<(), &'static str> {
        let corner = (
            at.0 as i32 - self.hotspot.0 as i32,
            at.1 as i32 - self.hotspot.1 as i32,
        );
        self.engine.move_cursor(corner);
        Ok(())
    }

    fn hide_pointer(&mut self, _deadline: &mut Deadline) -> Result<(), &'static str> {
        self.engine.hide_cursor();
        Ok(())
    }

    fn pixels(&mut self) -> &mut [u32] {
        &mut self.frame
    }

    fn flush(&mut self, rects: &[Rect], deadline: &mut Deadline) -> Result<usize, &'static str> {
        while self.flipped_once && !self.engine.flipped() {
            if !deadline.keep_waiting() {
                return Err("the display engine did not take the last frame");
            }
            core::hint::spin_loop();
        }
        let hidden = 1 - self.front;
        let missing = core::mem::take(&mut self.missing[hidden]);
        for rect in missing.iter().chain(rects) {
            self.copy(hidden, *rect);
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        Self::remember(&mut self.missing[self.front], rects);
        self.engine.flip(self.buffers[hidden].address);
        self.front = hidden;
        self.flipped_once = true;
        Ok(rects.len())
    }
}

/// A framebuffer of the kernel's own of `bytes`, physically contiguous and mapped
/// write-combining (#197); `below_4_gib` engines get one in the first 4 GiB or none.
pub fn own_buffer(
    probe: &mut dyn Probe,
    bytes: u64,
    below_4_gib: bool,
) -> Result<Buffer, ProbeError> {
    let region = DmaRegion::allocate_physically_contiguous(bytes as usize)
        .map_err(|_| ProbeError::Refused("no memory for a framebuffer"))?;
    let physical = region.physical();
    let window = match below_4_gib && physical + bytes > FOUR_GIGABYTES {
        true => Err(ProbeError::Refused("the framebuffer lies past 4 GiB")),
        false => probe.map_write_combining(PhysicalRange::from_start_length(physical, bytes)),
    };
    match window {
        Ok(window) => Ok(Buffer {
            address: physical,
            window,
            cached: false,
        }),
        Err(error) => {
            // SAFETY: no device was given the region.
            unsafe { region.free() };
            Err(error)
        }
    }
}

/// Two framebuffers of `bytes` each as [`own_buffer`] gives one, together in one piece of
/// memory, so that a machine without room for both loses none of it.
///
/// # Errors
/// Without the memory, or past 4 GiB for `below_4_gib` engines.
pub fn own_buffers(
    probe: &mut dyn Probe,
    bytes: u64,
    below_4_gib: bool,
) -> Result<[Buffer; 2], ProbeError> {
    let bytes = bytes.next_multiple_of(FRAME_ALIGNMENT);
    own_buffer(probe, 2 * bytes, below_4_gib).map(|both| in_halves(both, bytes))
}

fn in_halves(both: Buffer, bytes: u64) -> [Buffer; 2] {
    let second = Buffer {
        address: both.address + bytes,
        window: both.window + bytes as usize,
        cached: both.cached,
    };
    [both, second]
}

/// The two framebuffers of an output lit after boot (#231), when no write-combining window can
/// be mapped: one piece of physically contiguous memory reached through the direct map, its rows
/// written back from the caches as they are copied, kept from one screen to the next.
#[derive(Default)]
pub struct LateFrames {
    held: Option<(u64, DmaRegion, [Buffer; 2])>,
}

impl LateFrames {
    /// Two framebuffers of `bytes` each for an output that is dark: those held when they are
    /// large enough, else new ones, the old given back. `None` without the memory, or past
    /// 4 GiB for `below_4_gib` engines.
    pub fn of(&mut self, bytes: u64, below_4_gib: bool) -> Option<[Buffer; 2]> {
        if let Some((held, _, buffers)) = &self.held
            && *held >= bytes
        {
            return Some(*buffers);
        }
        let bytes = bytes.next_multiple_of(FRAME_ALIGNMENT);
        let region = DmaRegion::allocate_physically_contiguous(2 * bytes as usize).ok()?;
        let physical = region.physical();
        if below_4_gib && physical + 2 * bytes > FOUR_GIGABYTES {
            // SAFETY: no device was given the region.
            unsafe { region.free() };
            return None;
        }
        let both = Buffer {
            address: physical,
            window: eggos_drivers::dma::DmaMemory::as_mut_ptr(&region) as usize,
            cached: true,
        };
        let buffers = in_halves(both, bytes);
        if let Some((_, outgrown, _)) = self.held.replace((bytes, region, buffers)) {
            // SAFETY: frames are asked for while the output is dark, so nothing reads them.
            unsafe { outgrown.free() };
        }
        Some(buffers)
    }
}

/// The scanout of `engine` flipping between `buffers` of a `width` by `height` picture, rows
/// `stride` bytes apart, for a screen added after boot (#231); `None` without memory for its
/// frame.
pub fn flipping_scanout<E: FlipEngine + 'static>(
    engine: E,
    (width, height, stride): (u32, u32, u32),
    buffers: [Buffer; 2],
) -> Option<alloc::boxed::Box<dyn Scanout>> {
    let scanout = FlippingScanout::new(engine, Mode::new(width, height), stride as usize, buffers)?;
    Some(alloc::boxed::Box::new(scanout))
}

/// Installs the kernel's display over `engine`, flipping between `buffers` of a `width` by
/// `height` picture, rows `stride` bytes apart; the engine shows the first.
pub fn install_flipping<E: FlipEngine + 'static>(
    engine: E,
    (width, height, stride): (u32, u32, u32),
    buffers: [Buffer; 2],
) -> Result<(), ProbeError> {
    let scanout = FlippingScanout::new(engine, Mode::new(width, height), stride as usize, buffers)
        .ok_or(ProbeError::Refused("no memory for the frame"))?;
    super::install(scanout).map_err(|_| ProbeError::Refused("a display is already in use"))
}

/// Installs `engine`'s scanout as [`install_flipping`] does, its screen called `name`; when
/// another display is in use already, as a further screen of the desktop (#236).
pub fn install_beside<E: FlipEngine + 'static>(
    engine: E,
    (width, height, stride): (u32, u32, u32),
    buffers: [Buffer; 2],
    (name, kind): (&str, ScreenKind),
) -> Result<(), ProbeError> {
    let scanout = FlippingScanout::new(engine, Mode::new(width, height), stride as usize, buffers)
        .ok_or(ProbeError::Refused("no memory for the frame"))?;
    match super::install(scanout) {
        Ok(()) => super::name_main_screen(name, kind),
        Err(scanout) => {
            let screen = super::late::LitScreen::new(name, kind, alloc::boxed::Box::new(scanout));
            super::hot_plug::register(alloc::boxed::Box::new(screen), None);
        }
    }
    Ok(())
}

/// Takes over the plane the firmware lit (its physical address, size and row bytes) with
/// `engine` (D548): a second framebuffer of the kernel's, both mapped write-combining, and the
/// kernel's display flipping between them. `below_4_gib` engines get a second framebuffer in
/// the first 4 GiB or none.
pub fn take_over<E: FlipEngine + 'static>(
    probe: &mut dyn Probe,
    engine: E,
    plane: (u64, u32, u32, u32),
    below_4_gib: bool,
) -> Result<(), ProbeError> {
    let buffers = plane_buffers(probe, plane, below_4_gib)?;
    install_flipping(engine, (plane.1, plane.2, plane.3), buffers)
}

/// Takes over the plane the firmware lit as [`take_over`] does, its screen called and joining a
/// display already in use as [`install_beside`]'s.
pub fn take_over_beside<E: FlipEngine + 'static>(
    probe: &mut dyn Probe,
    engine: E,
    plane: (u64, u32, u32, u32),
    below_4_gib: bool,
    screen: (&str, ScreenKind),
) -> Result<(), ProbeError> {
    let buffers = plane_buffers(probe, plane, below_4_gib)?;
    install_beside(engine, (plane.1, plane.2, plane.3), buffers, screen)
}

fn plane_buffers(
    probe: &mut dyn Probe,
    (address, width, height, stride): (u64, u32, u32, u32),
    below_4_gib: bool,
) -> Result<[Buffer; 2], ProbeError> {
    let bytes = u64::from(stride) * u64::from(height);
    if stride < width * 4 || bytes == 0 {
        return Err(ProbeError::Refused(
            "the lit plane's rows are shorter than its width",
        ));
    }
    let firmware = probe.map_write_combining(PhysicalRange::from_start_length(address, bytes))?;
    let own = own_buffer(probe, bytes, below_4_gib)?;
    Ok([
        Buffer {
            address,
            window: firmware,
            cached: false,
        },
        own,
    ])
}
