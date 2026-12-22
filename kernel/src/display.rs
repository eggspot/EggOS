//! The display (D112): the framebuffer a display driver set up, which the kernel draws into and
//! shows. The virtio GPU's driver installs it ([`crate::devices::virtio`], feature
//! `virtio-gpu`), or, with no display device and `eggos.display=offscreen` on the kernel command
//! line, the kernel makes one in memory ([`offscreen`], D144); the graphical terminal and the
//! desktop (v0.3.0 items 13 and 14) draw through it.
//!
//! [`draw`] lends the [`Framebuffer`] under the display's lock; what it changes is recorded as
//! damage ([`Framebuffer::damage`], [`Framebuffer::fill`]), and [`flush`] shows the damage and
//! nothing else. Nothing reaches the device while nothing is damaged.
//!
//! The first frame is the boot screen (D186), whose progress lights as the boot passes its
//! stages ([`light_boot_stages`]) until the desktop replaces it ([`Framebuffer::end_boot_screen`]).
//! A display that draws the pointer itself, a GPU's cursor, shows the desktop's pointer through
//! [`show_pointer`], so moving it redraws nothing.
//!
//! At scale 2 (`display.scale`, D195, set at boot before the desktop starts: [`set_scale`]) the
//! kernel and every program draw into a framebuffer of half the device's width and height, and
//! a flush doubles each damaged pixel onto the device, so the desktop, its apps and the terminal
//! show twice as large, as every 2x rule in the designs asks.
//!
//! Several screens show one desktop (#231): the first display installed is the main screen,
//! and screens a connector lights later ([`hot_plug`]) are added beside it, or show its
//! picture scaled to fit, as `display.arrangement`, `display.main`, `display.others` and
//! `display.placement` say ([`screens`]).
//! With more than one screen the desktop is drawn into a framebuffer of its own, and a flush
//! copies each screen's part onto its device.

use crate::devices::Deadline;
use crate::devices::interrupts::DeviceEvents;
use crate::sync::LeafSpinLock;
use alloc::boxed::Box;
use alloc::vec::Vec;
use eggos_drivers::desktop::boot_screen::BootScreen;
use eggos_drivers::desktop::protocol::PointerShape;
use eggos_drivers::desktop::write_cursor_image;
pub use eggos_drivers::display::{Damage, Mode, Rect};
use eggos_hal::Platform;
use eggos_settings_file::placement::Placement;

pub mod blank;
pub mod boot_framebuffer;
pub mod flipping;
pub mod hot_plug;
pub mod late;
pub mod offscreen;
pub mod screens;

pub use screens::{Arrangement, MainChoice, ScreenKind, Side};

/// The boot screen's background, `0x00RRGGBB`: the design's `wallpaper.top` (docs/ux/
/// desktop-v0.3.md, sections 1 and 2), and the whole first frame of a display too small for the
/// boot screen.
pub const FIRST_FRAME_COLOUR: u32 = 0x000e_1726;

/// The [`pixel_hash`] of a 1280x800 frame ([`offscreen::DEFAULT_MODE`], the mode xtask asks QEMU
/// for) all in [`FIRST_FRAME_COLOUR`].
pub const FIRST_FRAME_HASH_1280X800: u64 = 0x1125_09e9_e81d_2325;

/// The boot screen's stage lit once the input devices were looked for, found or not.
pub const BOOT_STAGE_INPUT: u8 = 2;

/// The boot screen's stage lit once init is starting.
pub const BOOT_STAGE_INIT: u8 = 3;

/// Where [`pixel_hash`] starts: FNV-1a's offset basis.
pub const PIXEL_HASH_START: u64 = 0xcbf2_9ce4_8422_2325;

/// How long a flush polls the device before giving up.
pub const FLUSH_TIMEOUT_MS: u64 = 1000;

const OTHER_SCREEN_TIMEOUT_MS: u64 = 250;
const MOST_SKIPS_LOG2: u8 = 6;

const RENDER_TIMEOUT_MS: u64 = 5000;

/// What a display driver lends the kernel: a framebuffer shown on a display output.
pub trait Scanout: Send {
    /// The framebuffer's mode.
    fn mode(&self) -> Mode;
    /// The framebuffer's pixels: `mode().width` per row, row after row, each `0x00RRGGBB`.
    fn pixels(&mut self) -> &mut [u32];
    /// Shows the pixels inside `rects` on the display, polling the device until `deadline`, and
    /// returns how many rectangles were shown.
    fn flush(&mut self, rects: &[Rect], deadline: &mut Deadline) -> Result<usize, &'static str>;
    /// Whether the display draws a pointer over the framebuffer itself, from the image
    /// [`Self::pointer_image`] lends: a GPU's cursor. No by default.
    fn draws_pointer(&self) -> bool {
        false
    }
    /// The pointer's image, [`eggos_drivers::desktop::CURSOR_SIDE`] rows of as many
    /// `0xAARRGGBB` pixels; `None` when the display draws no pointer.
    fn pointer_image(&mut self) -> Option<&mut [u32]> {
        None
    }
    /// Shows the pointer's image as it is now, with the pixel `hotspot` of it at `at`.
    fn show_pointer(
        &mut self,
        _hotspot: (u32, u32),
        _at: (u32, u32),
        _deadline: &mut Deadline,
    ) -> Result<(), &'static str> {
        Err("the display draws no pointer")
    }
    /// Moves the shown pointer's hotspot to `at`.
    fn move_pointer(
        &mut self,
        _at: (u32, u32),
        _deadline: &mut Deadline,
    ) -> Result<(), &'static str> {
        Err("the display draws no pointer")
    }
    /// Hides the pointer.
    fn hide_pointer(&mut self, _deadline: &mut Deadline) -> Result<(), &'static str> {
        Err("the display draws no pointer")
    }
    /// Whether [`Self::change_mode`] can work (D287): no for a firmware's framebuffer.
    fn can_change_mode(&self) -> bool {
        false
    }
    /// The size the display itself prefers, asked again when it says it changed; `None` when
    /// it has no say.
    fn preferred_mode(&mut self, _deadline: &mut Deadline) -> Option<Mode> {
        None
    }
    /// Shows a new, blank framebuffer of `mode` in place of the one shown.
    fn change_mode(&mut self, _mode: Mode, _deadline: &mut Deadline) -> Result<(), &'static str> {
        Err("this display keeps the size the firmware set")
    }
    /// The device's scanouts showing the picture, a bit each (D584): the first only by
    /// default; a device that mirrors it on others says so.
    fn shown_scanouts(&self) -> u16 {
        1
    }
    /// The events the device's interrupt raises, when it has one connected (D414); a display
    /// without them flushes by polling.
    fn flush_events(&self) -> Option<&'static DeviceEvents> {
        None
    }
    /// Posts the flush of `rects` without waiting ([`Self::finish_flush`] collects it): how
    /// many rectangles it posted. Not supported by default.
    fn start_flush(&mut self, _rects: &[Rect]) -> Result<usize, &'static str> {
        Err("this display flushes only by waiting")
    }
    /// The count of a started flush once the device answered it, `None` while it has not.
    fn finish_flush(&mut self) -> Result<Option<usize>, &'static str> {
        Ok(Some(0))
    }
    /// Gives up on a started flush the device never answered.
    fn abandon_flush(&mut self) {}
    /// What the device found connected (D445): one line per screen; empty by default.
    fn sinks(&self) -> alloc::string::String {
        alloc::string::String::new()
    }
    /// Hands the device firmware it runs on its own (Intel's DMC, D444). Not taken by default.
    fn load_firmware(&mut self, _bytes: &[u8]) -> Result<(), &'static str> {
        Err("this display takes no firmware")
    }
    /// The device's 3D commands, when it takes them (D415).
    fn renderer(&mut self) -> Option<&mut dyn crate::rendering::Renderer> {
        None
    }
}

/// What [`Display::start_flush`] did.
#[derive(Debug, Clone, Copy)]
pub enum FlushStart {
    /// The flush is done (or there was nothing to show): this many rectangles.
    Done(usize),
    /// The device has the flush; wait for its interrupt, then [`Display::finish_flush`].
    Posted(&'static DeviceEvents),
}

/// A screen's name and kind, and the number it is known by while it is connected.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    id: u16,
    name: alloc::string::String,
    kind: ScreenKind,
}

/// A screen beside the main one.
struct Screen {
    identity: Identity,
    scanout: Box<dyn Scanout>,
    place: Rect,
    scale: u32,
    rotation: Rotation,
    blank: bool,
    failed_flushes: u8,
    flushes_to_skip: u8,
}

impl Screen {
    fn new(identity: Identity, scanout: Box<dyn Scanout>) -> Self {
        let place = scanout.mode().rect();
        Self {
            identity,
            scanout,
            place,
            scale: 1,
            rotation: Rotation::Upright,
            blank: true,
            failed_flushes: 0,
            flushes_to_skip: 0,
        }
    }

    fn is_behind(&self) -> bool {
        self.failed_flushes > 0
    }

    fn sits_out(&mut self) -> bool {
        let is_waiting = self.flushes_to_skip > 0;
        self.flushes_to_skip = self.flushes_to_skip.saturating_sub(1);
        is_waiting
    }

    fn record(&mut self, flushed: Result<usize, &'static str>) -> usize {
        match flushed {
            Ok(shown) => {
                self.failed_flushes = 0;
                shown
            }
            Err(_) => {
                self.blank = true;
                self.flushes_to_skip = (1 << self.failed_flushes.min(MOST_SKIPS_LOG2)) - 1;
                self.failed_flushes = self.failed_flushes.saturating_add(1);
                0
            }
        }
    }
}

/// A screen as `GET_SCREENS`, Settings and `/proc/driver/display` list it (#231): its number,
/// name and kind, its device's size, its place on the desktop and whether it is the main one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenInfo {
    pub id: u16,
    pub name: alloc::string::String,
    pub kind: ScreenKind,
    pub device: Mode,
    pub place: Rect,
    pub main: bool,
    pub scale: u32,
    pub rotation: Rotation,
}

/// A display: a driver's [`Scanout`], the damage drawn on it since its last flush, the boot
/// screen while it shows, and the pointer it draws, if it draws one; and the other screens
/// showing the desktop beside it (#231).
pub struct Display {
    scanout: Box<dyn Scanout>,
    identity: Identity,
    main_place: Rect,
    is_vacant: bool,
    others: Vec<Screen>,
    placement: Placement,
    mirrors: bool,
    canvas: Mode,
    next_id: u16,
    damage: Damage,
    flushes: u64,
    boot: Option<BootScreen>,
    pointer: Option<(u32, u32, PointerShape)>,
    scale: u32,
    rotation: Rotation,
    logical: Vec<u32>,
    in_flight: Damage,
    posted: bool,
}

/// How far the picture turns clockwise on the device (`display.rotation`, D330): the desktop
/// draws upright at its own size, the device's with width and height swapped for a quarter or
/// three quarters, and each flush turns what changed onto the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    #[default]
    Upright,
    Quarter,
    Half,
    ThreeQuarters,
}

impl Rotation {
    /// The rotation of `degrees` (0, 90, 180 or 270).
    pub const fn of_degrees(degrees: u32) -> Option<Self> {
        match degrees {
            0 => Some(Self::Upright),
            90 => Some(Self::Quarter),
            180 => Some(Self::Half),
            270 => Some(Self::ThreeQuarters),
            _ => None,
        }
    }

    /// How many degrees clockwise it is.
    pub const fn degrees(self) -> u32 {
        self as u32 * 90
    }

    /// Whether it swaps width and height.
    pub const fn swaps(self) -> bool {
        matches!(self, Self::Quarter | Self::ThreeQuarters)
    }

    /// The point (`x`, `y`) of an upright picture `width` by `height` once turned: where it
    /// shows on the device.
    pub const fn turn(self, x: u32, y: u32, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::Upright => (x, y),
            Self::Quarter => (height - 1 - y, x),
            Self::Half => (width - 1 - x, height - 1 - y),
            Self::ThreeQuarters => (y, width - 1 - x),
        }
    }

    /// The point of the upright picture `width` by `height` that shows at device point
    /// (`x`, `y`): [`Self::turn`] undone.
    pub const fn unturn(self, x: u32, y: u32, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::Upright => (x, y),
            Self::Quarter => (y, height - 1 - x),
            Self::Half => (width - 1 - x, height - 1 - y),
            Self::ThreeQuarters => (width - 1 - y, x),
        }
    }

    /// A movement (`dx`, `dy`) on the device as it reads in the upright picture.
    pub const fn unturn_delta(self, dx: i32, dy: i32) -> (i32, i32) {
        match self {
            Self::Upright => (dx, dy),
            Self::Quarter => (dy, -dx),
            Self::Half => (-dx, -dy),
            Self::ThreeQuarters => (-dy, dx),
        }
    }

    /// `rect` of the upright picture `width` by `height` once turned.
    pub fn turn_rect(self, rect: Rect, width: u32, height: u32) -> Rect {
        let (x, y, w, h) = (rect.x, rect.y, rect.width, rect.height);
        match self {
            Self::Upright => rect,
            Self::Quarter => Rect::new(height - (y + h), x, h, w),
            Self::Half => Rect::new(width - (x + w), height - (y + h), w, h),
            Self::ThreeQuarters => Rect::new(y, width - (x + w), h, w),
        }
    }
}

/// The largest scale a display takes.
pub const MAX_SCALE: u32 = 2;

/// The smallest size [`Display::change_mode`] sets: the desktop's smallest screen.
pub const MIN_MODE: Mode = Mode::new(1024, 768);

/// The most bytes [`Display::change_mode`] gives a framebuffer: 3840x2160 at 4 bytes a pixel.
pub const MAX_MODE_BYTES: usize = 3840 * 2160 * 4;

impl Display {
    /// The display `scanout` shows, nothing damaged yet.
    pub fn new(scanout: Box<dyn Scanout>) -> Self {
        let mode = scanout.mode();
        Self {
            scanout,
            identity: Identity {
                id: 0,
                name: alloc::string::String::from("Screen 1"),
                kind: ScreenKind::External,
            },
            main_place: mode.rect(),
            is_vacant: false,
            others: Vec::new(),
            placement: Placement::AUTOMATIC,
            mirrors: false,
            canvas: mode,
            next_id: 1,
            damage: Damage::new(),
            flushes: 0,
            boot: None,
            pointer: None,
            scale: 1,
            rotation: Rotation::Upright,
            logical: Vec::new(),
            in_flight: Damage::new(),
            posted: false,
        }
    }

    /// Starts showing what was drawn (D414): on a device with its interrupt connected, upright
    /// and unscaled, the damage moves to the flush in flight and the device gets it without the
    /// caller waiting; otherwise the flush runs to its end here.
    pub fn start_flush(&mut self, deadline: &mut Deadline) -> Result<FlushStart, &'static str> {
        self.settle(deadline)?;
        let events = self.scanout.flush_events();
        let Some(events) = events.filter(|_| !self.draws_off_device()) else {
            return self.flush(deadline).map(FlushStart::Done);
        };
        if self.damage.is_empty() {
            return Ok(FlushStart::Done(0));
        }
        match self.scanout.start_flush(self.damage.rects()) {
            Ok(0) => {
                self.damage.clear();
                Ok(FlushStart::Done(0))
            }
            Ok(_) => {
                self.in_flight = core::mem::replace(&mut self.damage, Damage::new());
                self.posted = true;
                Ok(FlushStart::Posted(events))
            }
            Err(_) => self.flush(deadline).map(FlushStart::Done),
        }
    }

    /// Collects a posted flush: `Some` with its count once the device answered. A failed flush
    /// puts its damage back for the next one.
    pub fn finish_flush(&mut self) -> Result<Option<usize>, &'static str> {
        if !self.posted {
            return Ok(Some(0));
        }
        match self.scanout.finish_flush() {
            Ok(None) => Ok(None),
            Ok(Some(shown)) => {
                self.posted = false;
                self.in_flight.clear();
                self.flushes += 1;
                Ok(Some(shown))
            }
            Err(error) => {
                self.posted = false;
                for rect in self.in_flight.rects().to_vec() {
                    self.damage.add(rect);
                }
                self.in_flight.clear();
                Err(error)
            }
        }
    }

    fn settle(&mut self, deadline: &mut Deadline) -> Result<(), &'static str> {
        while self.posted {
            if self.finish_flush()?.is_some() {
                return Ok(());
            }
            if !deadline.keep_waiting() {
                self.scanout.abandon_flush();
                self.posted = false;
                for rect in self.in_flight.rects().to_vec() {
                    self.damage.add(rect);
                }
                self.in_flight.clear();
                return Err("the display did not answer a flush");
            }
        }
        Ok(())
    }

    fn draws_off_device(&self) -> bool {
        self.scale > 1 || self.rotation != Rotation::Upright || !self.others.is_empty()
    }

    fn main_mode(&self) -> Mode {
        let device = self.scanout.mode();
        let (width, height) = (device.width / self.scale, device.height / self.scale);
        match self.rotation.swaps() {
            true => Mode::new(height, width),
            false => Mode::new(width, height),
        }
    }

    fn lay_out(&mut self) {
        let main = self.main_mode();
        if self.others.is_empty() {
            self.main_place = main.rect();
            self.canvas = main;
            return;
        }
        for screen in &mut self.others {
            let own = self.placement.of(screen.identity.name.as_bytes());
            screen.scale = own.and_then(|own| own.scale).unwrap_or(self.scale);
            screen.rotation = own
                .and_then(|own| Rotation::of_degrees(own.degrees))
                .unwrap_or_default();
            screen.blank = true;
        }
        let modes: Vec<Mode> = self
            .others
            .iter()
            .map(|screen| {
                let device = screen.scanout.mode();
                let degrees = screen.rotation.degrees();
                let (width, height) = eggos_settings_file::placement::picture_size(
                    (device.width, device.height),
                    screen.scale,
                    degrees,
                );
                Mode::new(width as u32, height as u32)
            })
            .collect();
        let names: Vec<&[u8]> = self
            .others
            .iter()
            .map(|screen| screen.identity.name.as_bytes())
            .collect();
        let chosen = arrangement();
        let (canvas, main_place, places) = screens::arrange(
            main,
            &modes,
            (chosen, side()),
            &screens::Names {
                placement: &self.placement,
                main: self.identity.name.as_bytes(),
                others: &names,
            },
        );
        self.mirrors = chosen == Arrangement::Mirror;
        self.canvas = canvas;
        self.main_place = main_place;
        for (screen, place) in self.others.iter_mut().zip(places) {
            screen.place = place;
        }
    }

    fn keep_picture(&mut self) {
        self.lay_out();
        if !self.others.is_empty() {
            let rows = self.logical.len() / self.canvas.width.max(1) as usize;
            let height = u32::try_from(rows).unwrap_or(u32::MAX);
            self.canvas = Mode::new(self.canvas.width, self.canvas.height.min(height));
        }
        let whole = self.mode().rect();
        if !whole.is_empty() {
            self.damage.add(whole);
        }
    }

    fn choose_main(&mut self) -> Option<usize> {
        let kinds: Vec<ScreenKind> = core::iter::once(self.identity.kind)
            .chain(self.others.iter().map(|screen| screen.identity.kind))
            .collect();
        let index = screens::main_index(&kinds, main_choice()).checked_sub(1)?;
        self.swap_main_with(index);
        self.rotation = Rotation::Upright;
        Some(index)
    }

    fn swap_main_with(&mut self, index: usize) {
        let other = &mut self.others[index];
        core::mem::swap(&mut self.scanout, &mut other.scanout);
        core::mem::swap(&mut self.identity, &mut other.identity);
    }

    fn screens_changed(&mut self, deadline: &mut Deadline) -> bool {
        let _ = self.settle(deadline);
        if self.pointer.is_some() && self.scanout.draws_pointer() {
            let _ = self.scanout.hide_pointer(deadline);
        }
        self.pointer = None;
        let (scale, rotation) = (self.scale, self.rotation);
        let swapped = self.choose_main();
        if self.reallocate_logical() {
            return true;
        }
        if self.others.is_empty() {
            self.scale = 1;
            self.rotation = Rotation::Upright;
            return self.reallocate_logical();
        }
        if let Some(index) = swapped {
            self.swap_main_with(index);
        }
        (self.scale, self.rotation) = (scale, rotation);
        self.keep_picture();
        false
    }

    /// Adds the screen `scanout` shows, named `name` (#231): beside the main one or showing its
    /// picture, as the settings say; the number it is known by.
    ///
    /// # Errors
    /// The scanout again, without memory for the desktop's new size.
    pub fn add_screen(
        &mut self,
        name: &str,
        kind: ScreenKind,
        scanout: Box<dyn Scanout>,
        deadline: &mut Deadline,
    ) -> Result<u16, Box<dyn Scanout>> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let identity = Identity {
            id,
            name: alloc::string::String::from(name),
            kind,
        };
        if self.is_vacant {
            let blank = core::mem::replace(&mut self.scanout, scanout);
            self.is_vacant = false;
            if !self.screens_changed(deadline) {
                self.is_vacant = true;
                let refused = core::mem::replace(&mut self.scanout, blank);
                self.screens_changed(deadline);
                return Err(refused);
            }
            self.identity = identity;
            self.damage.add(self.mode().rect());
            return Ok(id);
        }
        self.others.push(Screen::new(identity, scanout));
        if self.screens_changed(deadline) {
            return Ok(id);
        }
        let refused = self.others.pop();
        self.keep_picture();
        refused.map_or(Ok(id), |screen| Err(screen.scanout))
    }

    /// Takes screen `id` away, its connector's sink gone (#231): the scanout that showed it,
    /// for its driver to turn off. When it was the main screen, another becomes the main one;
    /// after the last, the desktop keeps its size in memory until a screen comes. `None` when
    /// there is no such screen, or no memory for that.
    pub fn remove_screen(&mut self, id: u16, deadline: &mut Deadline) -> Option<Box<dyn Scanout>> {
        let _ = self.settle(deadline);
        let removed = self.take_out(id)?;
        self.screens_changed(deadline);
        Some(removed)
    }

    fn take_out(&mut self, id: u16) -> Option<Box<dyn Scanout>> {
        if !self.has_screen(id) {
            return None;
        }
        if self.identity.id != id {
            let index = self
                .others
                .iter()
                .position(|screen| screen.identity.id == id)?;
            return Some(self.others.remove(index).scanout);
        }
        self.pointer = None;
        if self.others.is_empty() {
            let blank = blank::Blank::new(self.scanout.mode())?;
            self.is_vacant = true;
            return Some(core::mem::replace(&mut self.scanout, Box::new(blank)));
        }
        let next = self.others.remove(0);
        self.identity = next.identity;
        self.rotation = Rotation::Upright;
        Some(core::mem::replace(&mut self.scanout, next.scanout))
    }

    /// Whether screen `id` is one of the screens.
    pub fn has_screen(&self, id: u16) -> bool {
        !self.is_vacant
            && core::iter::once(&self.identity)
                .chain(self.others.iter().map(|screen| &screen.identity))
                .any(|identity| identity.id == id)
    }

    /// Names the main screen and says what it is: what its driver knows of the scanout it
    /// installed.
    pub fn name_main_screen(&mut self, name: &str, kind: ScreenKind) {
        self.identity.name = alloc::string::String::from(name);
        self.identity.kind = kind;
    }

    /// Lays the screens out again after their settings changed (#231).
    pub fn rearrange(&mut self, deadline: &mut Deadline) -> bool {
        self.screens_changed(deadline)
    }

    /// Gives the screens the places, scales and rotations `placement` says (#236) and lays them
    /// out again: `false`, the old ones kept, without memory for the desktop's new size.
    pub fn set_placement(&mut self, placement: Placement) -> bool {
        let previous = core::mem::replace(&mut self.placement, placement);
        if self.others.is_empty() || self.reallocate_logical() {
            return true;
        }
        self.placement = previous;
        self.keep_picture();
        false
    }

    /// The screens, the main one first; none while the desktop waits for one.
    pub fn screens(&self) -> Vec<ScreenInfo> {
        if self.is_vacant {
            return Vec::new();
        }
        let main = ScreenInfo {
            id: self.identity.id,
            name: self.identity.name.clone(),
            kind: self.identity.kind,
            device: self.scanout.mode(),
            place: self.main_place,
            main: true,
            scale: self.scale,
            rotation: self.rotation,
        };
        core::iter::once(main)
            .chain(self.others.iter().map(|screen| ScreenInfo {
                id: screen.identity.id,
                name: screen.identity.name.clone(),
                kind: screen.identity.kind,
                device: screen.scanout.mode(),
                place: screen.place,
                main: false,
                scale: screen.scale,
                rotation: screen.rotation,
            }))
            .collect()
    }

    /// The main screen's place on the desktop.
    pub fn main_place(&self) -> Rect {
        self.main_place
    }

    fn reallocate_logical(&mut self) -> bool {
        self.lay_out();
        if !self.draws_off_device() {
            self.logical = Vec::new();
            return true;
        }
        let mode = self.mode();
        let pixels = mode.width as usize * mode.height as usize;
        let is_too_small = self.logical.capacity() < pixels;
        if is_too_small || self.logical.capacity() / 2 > pixels {
            let mut fitting = Vec::new();
            match fitting.try_reserve_exact(pixels) {
                Ok(()) => self.logical = fitting,
                Err(_) if is_too_small => return false,
                Err(_) => {}
            }
        }
        self.logical.clear();
        self.logical.resize(pixels, 0);
        self.boot = None;
        self.damage.add(mode.rect());
        true
    }

    /// Turns the picture `rotation` clockwise (D330): the framebuffer is new and blank, at the
    /// size the turn gives; the caller resizes the desktop to [`Self::mode`]. `false` without
    /// memory for it, the rotation unchanged.
    pub fn set_rotation(&mut self, rotation: Rotation) -> bool {
        let previous = self.rotation;
        self.rotation = rotation;
        if !self.reallocate_logical() {
            self.rotation = previous;
            self.keep_picture();
            return false;
        }
        true
    }

    /// The rotation in force.
    pub fn rotation(&self) -> Rotation {
        self.rotation
    }

    /// Makes the display show at `scale` (1 or 2), drawn at its device's size divided by it;
    /// whether it could (the device's size must divide, and memory for the smaller
    /// framebuffer be found). The framebuffer is new and blank: call it before the desktop
    /// starts.
    pub fn set_scale(&mut self, scale: u32) -> bool {
        let device = self.scanout.mode();
        if scale != 1
            && (scale != MAX_SCALE
                || !device.width.is_multiple_of(scale)
                || !device.height.is_multiple_of(scale))
        {
            return false;
        }
        let previous = self.scale;
        self.scale = scale;
        if !self.reallocate_logical() {
            self.scale = previous;
            self.keep_picture();
            return false;
        }
        true
    }

    /// The scale the display shows at.
    pub fn scale(&self) -> u32 {
        self.scale
    }

    /// Makes the device show `mode` (D287), before the desktop starts: the framebuffer is new and
    /// blank, at the scale in force when `mode` divides by it, else at scale 1; the boot screen
    /// is drawn again if it showed. Refused when the device cannot change or `mode` is outside
    /// [`MIN_MODE`] and [`MAX_MODE_BYTES`].
    pub fn change_mode(&mut self, mode: Mode, deadline: &mut Deadline) -> Result<(), &'static str> {
        if !self.scanout.can_change_mode() {
            return Err("this display keeps the size the firmware set");
        }
        if mode.width < MIN_MODE.width
            || mode.height < MIN_MODE.height
            || mode.bytes() > MAX_MODE_BYTES
        {
            return Err("a size this display does not take");
        }
        self.scanout.change_mode(mode, deadline)?;
        let booting = self.boot.is_some();
        let scale = self.scale;
        self.scale = 1;
        if scale > 1
            && eggos_drivers::desktop::Desktop::fits(mode.width / scale, mode.height / scale)
        {
            self.scale = scale;
        }
        if !self.reallocate_logical() {
            if self.others.is_empty() {
                self.scale = 1;
                self.rotation = Rotation::Upright;
                self.logical = Vec::new();
            }
            self.keep_picture();
        }
        self.damage.add(self.mode().rect());
        if booting {
            self.draw(|framebuffer| framebuffer.show_boot_screen());
        }
        Ok(())
    }

    /// Whether the device can change size ([`Scanout::can_change_mode`]).
    pub fn can_change_mode(&self) -> bool {
        self.scanout.can_change_mode()
    }

    /// The size the device prefers ([`Scanout::preferred_mode`]).
    pub fn preferred_mode(&mut self, deadline: &mut Deadline) -> Option<Mode> {
        self.scanout.preferred_mode(deadline)
    }

    /// The device's own size, before the scale divides it.
    pub fn device_mode(&self) -> Mode {
        self.scanout.mode()
    }

    /// Whether the display draws the pointer itself ([`Scanout::draws_pointer`]): only while
    /// it is the only screen, as the pointer may be on another.
    pub fn draws_pointer(&self) -> bool {
        self.others.is_empty() && self.scanout.draws_pointer()
    }

    /// Has the display show the pointer `wanted`, its hotspot and shape, or none: nothing when it
    /// shows that already or draws no pointer; a new image only when the shape changed, else a
    /// move.
    pub fn show_pointer(
        &mut self,
        wanted: Option<(u32, u32, PointerShape)>,
        deadline: &mut Deadline,
    ) -> Result<(), &'static str> {
        if wanted == self.pointer || !self.draws_pointer() {
            return Ok(());
        }
        let shown = self.pointer.map(|(_, _, shape)| shape);
        match wanted {
            None | Some((_, _, PointerShape::Hidden)) => {
                if shown.is_some_and(|shape| shape != PointerShape::Hidden) {
                    self.scanout.hide_pointer(deadline)?;
                }
            }
            Some((x, y, shape)) if shown == Some(shape) => {
                let at = self.device_point(x, y);
                self.scanout.move_pointer(at, deadline)?;
            }
            Some((x, y, shape)) => {
                let image = self
                    .scanout
                    .pointer_image()
                    .ok_or("the display draws no pointer")?;
                let hotspot =
                    write_cursor_image(shape, image).ok_or("the pointer's image is too small")?;
                let at = self.device_point(x, y);
                self.scanout.show_pointer(hotspot, at, deadline)?;
            }
        }
        self.pointer = wanted;
        Ok(())
    }

    /// The [`pixel_hash`] of the boot screen as it shows now, computed a row at a time; `None`
    /// once the desktop replaced it, or without memory for a row.
    pub fn boot_screen_hash(&self) -> Option<u64> {
        let screen = self.boot?;
        let mode = self.mode();
        let mut row = Vec::new();
        row.try_reserve_exact(mode.width as usize).ok()?;
        row.resize(mode.width as usize, 0);
        let mut hash = PIXEL_HASH_START;
        for y in 0..mode.height {
            screen.draw_span(y, 0, &mut row);
            hash = continue_pixel_hash(hash, &row);
        }
        Some(hash)
    }

    /// The framebuffer's mode, as the kernel and programs draw in it: the device's divided by
    /// the scale, width and height swapped when the rotation turns a quarter.
    pub fn mode(&self) -> Mode {
        match self.others.is_empty() {
            true => self.main_mode(),
            false => self.canvas,
        }
    }

    fn device_point(&self, x: u32, y: u32) -> (u32, u32) {
        let mode = self.mode();
        let (x, y) = self.rotation.turn(
            x.min(mode.width - 1),
            y.min(mode.height - 1),
            mode.width,
            mode.height,
        );
        (x * self.scale, y * self.scale)
    }

    /// How many flushes have shown something.
    pub fn flushes(&self) -> u64 {
        self.flushes
    }

    /// Lends `draw` the framebuffer and returns what it returns.
    pub fn draw<R>(&mut self, draw: impl FnOnce(&mut Framebuffer<'_>) -> R) -> R {
        let mode = self.mode();
        let pixels = match self.draws_off_device() {
            false => self.scanout.pixels(),
            true => &mut self.logical[..],
        };
        let mut framebuffer = Framebuffer {
            pixels,
            mode,
            damage: &mut self.damage,
            boot: &mut self.boot,
        };
        draw(&mut framebuffer)
    }

    /// Shows what was drawn since the last flush, polling the device until `deadline`, and
    /// returns how many rectangles that took: 0 when nothing was drawn. When the device fails,
    /// the damage stays for the next flush.
    pub fn flush(&mut self, deadline: &mut Deadline) -> Result<usize, &'static str> {
        if self.posted {
            self.settle(deadline)?;
        }
        if self.damage.is_empty() {
            return Ok(0);
        }
        if !self.others.is_empty() {
            return self.flush_screens(deadline);
        }
        if self.rotation != Rotation::Upright {
            return self.flush_turned(deadline);
        }
        if self.scale > 1 {
            return self.flush_scaled(deadline);
        }
        let shown = self.scanout.flush(self.damage.rects(), deadline)?;
        self.damage.clear();
        self.flushes += 1;
        Ok(shown)
    }
}

impl Display {
    fn renderer(&mut self) -> Option<&mut dyn crate::rendering::Renderer> {
        core::iter::once(&mut self.scanout)
            .chain(self.others.iter_mut().map(|screen| &mut screen.scanout))
            .find_map(|scanout| scanout.renderer())
    }

    fn load_firmware(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        let main = self.scanout.load_firmware(bytes);
        if main.is_ok() {
            return main;
        }
        self.others
            .iter_mut()
            .find_map(|screen| screen.scanout.load_firmware(bytes).ok())
            .map_or(main, Ok)
    }

    fn flush_screens(&mut self, deadline: &mut Deadline) -> Result<usize, &'static str> {
        let canvas_width = self.canvas.width as usize;
        let damage = self.damage.rects().to_vec();
        let (scale, rotation) = (self.scale, self.rotation);
        let mut shown = 0;
        let local = screens::local_damage(&damage, self.main_place);
        if !local.is_empty() {
            let mut device_damage = Damage::new();
            let mode = self.scanout.mode();
            let origin = (self.main_place.x, self.main_place.y);
            for rect in local {
                let device = screens::Device {
                    pixels: self.scanout.pixels(),
                    mode,
                };
                let changed = screens::copy_part(
                    &self.logical,
                    canvas_width,
                    origin,
                    rect,
                    device,
                    (scale, rotation),
                );
                device_damage.add(changed);
            }
            shown += self.scanout.flush(device_damage.rects(), deadline)?;
        }
        for screen in &mut self.others {
            let local = match screen.is_behind() {
                true => Vec::from([Rect::new(0, 0, screen.place.width, screen.place.height)]),
                false => screens::local_damage(&damage, screen.place),
            };
            if local.is_empty() || screen.sits_out() {
                continue;
            }
            let mut device_damage = Damage::new();
            let mode = screen.scanout.mode();
            if core::mem::take(&mut screen.blank) {
                screen.scanout.pixels().fill(0);
                device_damage.add(mode.rect());
            }
            for rect in local {
                let device = screens::Device {
                    pixels: screen.scanout.pixels(),
                    mode,
                };
                let changed = match self.mirrors {
                    true => screens::copy_fitted(
                        &self.logical,
                        canvas_width,
                        self.main_place,
                        rect,
                        device,
                        screen.rotation,
                    ),
                    false => screens::copy_part(
                        &self.logical,
                        canvas_width,
                        (screen.place.x, screen.place.y),
                        rect,
                        device,
                        (screen.scale, screen.rotation),
                    ),
                };
                device_damage.add(changed);
            }
            let mut own_deadline = deadline.again_after(OTHER_SCREEN_TIMEOUT_MS);
            let flushed = screen
                .scanout
                .flush(device_damage.rects(), &mut own_deadline);
            shown += screen.record(flushed);
        }
        self.damage.clear();
        self.flushes += 1;
        Ok(shown)
    }

    fn flush_turned(&mut self, deadline: &mut Deadline) -> Result<usize, &'static str> {
        let scale = self.scale;
        let rotation = self.rotation;
        let mode = self.mode();
        let device_width = self.scanout.mode().width as usize;
        let mut device_damage = Damage::new();
        let device = self.scanout.pixels();
        for rect in self.damage.rects() {
            for y in rect.y..rect.bottom().min(mode.height) {
                for x in rect.x..rect.right().min(mode.width) {
                    let pixel = self.logical[(y * mode.width + x) as usize];
                    let (turned_x, turned_y) = rotation.turn(x, y, mode.width, mode.height);
                    for row in 0..scale {
                        let start = (turned_y * scale + row) as usize * device_width
                            + (turned_x * scale) as usize;
                        if let Some(target) = device.get_mut(start..start + scale as usize) {
                            target.fill(pixel);
                        }
                    }
                }
            }
            let turned = rotation.turn_rect(*rect, mode.width, mode.height);
            device_damage.add(Rect::new(
                turned.x * scale,
                turned.y * scale,
                turned.width * scale,
                turned.height * scale,
            ));
        }
        let shown = self.scanout.flush(device_damage.rects(), deadline)?;
        self.damage.clear();
        self.flushes += 1;
        Ok(shown)
    }

    fn flush_scaled(&mut self, deadline: &mut Deadline) -> Result<usize, &'static str> {
        let scale = self.scale;
        let logical_width = self.mode().width as usize;
        let device_width = self.scanout.mode().width as usize;
        let mut device_damage = Damage::new();
        let device = self.scanout.pixels();
        for rect in self.damage.rects() {
            double_into(
                &self.logical,
                logical_width,
                device,
                device_width,
                *rect,
                scale,
            );
            device_damage.add(Rect::new(
                rect.x * scale,
                rect.y * scale,
                rect.width * scale,
                rect.height * scale,
            ));
        }
        let shown = self.scanout.flush(device_damage.rects(), deadline)?;
        self.damage.clear();
        self.flushes += 1;
        Ok(shown)
    }
}

/// Copies `rect` of `logical` (rows of `logical_width`) into `device` (rows of
/// `device_width`), each pixel as a `scale` by `scale` square.
pub fn double_into(
    logical: &[u32],
    logical_width: usize,
    device: &mut [u32],
    device_width: usize,
    rect: Rect,
    scale: u32,
) {
    let scale = scale as usize;
    for y in rect.y as usize..rect.bottom() as usize {
        let Some(source) = logical
            .get(y * logical_width + rect.x as usize..y * logical_width + rect.right() as usize)
        else {
            continue;
        };
        for row in 0..scale {
            let start = (y * scale + row) * device_width + rect.x as usize * scale;
            let Some(target) = device.get_mut(start..start + source.len() * scale) else {
                continue;
            };
            for (pair, &pixel) in target.chunks_exact_mut(scale).zip(source) {
                pair.fill(pixel);
            }
        }
    }
}

impl core::fmt::Debug for Display {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Display")
            .field("mode", &self.mode())
            .field("damage", &self.damage)
            .field("flushes", &self.flushes)
            .finish()
    }
}

static DISPLAY: LeafSpinLock<Option<Box<Display>>> = LeafSpinLock::new_leaf(None);

static FOLLOWS_DEVICE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Makes the display follow the device's size, or keep the one chosen.
pub fn set_follows_device(follows: bool) {
    FOLLOWS_DEVICE.store(follows, core::sync::atomic::Ordering::Relaxed);
}

/// When the device asked for another size since the last look (virtio-gpu's display event)
/// and no size is chosen, changes to it; the new mode, as the desktop sees it (D311).
pub fn follow_device<P: Platform>() -> Option<Mode> {
    if !FOLLOWS_DEVICE.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let mut display = DISPLAY.lock();
    let display = display.as_mut()?;
    if !display.can_change_mode() {
        return None;
    }
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    let wanted = display.preferred_mode(&mut deadline)?;
    if wanted == display.device_mode() {
        return None;
    }
    display.change_mode(wanted, &mut deadline).ok()?;
    Some(display.mode())
}

/// Makes `scanout` the kernel's display. Refused, and handed back, when there is one already.
pub fn install<S: Scanout + 'static>(scanout: S) -> Result<(), S> {
    let placement = chosen_placement();
    let mut display = DISPLAY.lock();
    if display.is_some() {
        return Err(scanout);
    }
    let mut first = Display::new(Box::new(scanout));
    first.placement = placement;
    *display = Some(Box::new(first));
    Ok(())
}

/// Hands the display over to `scanout`, a driver that took the device the current scanout
/// drew through (NVIDIA's after GSP-RM lit its screens, D792): the picture carries over when
/// both modes match, and all of it is flushed again. Installs it when there is no display.
pub fn hand_over<S: Scanout + 'static>(scanout: S) {
    let placement = chosen_placement();
    let mut display = DISPLAY.lock();
    let mut scanout: Box<dyn Scanout> = Box::new(scanout);
    let Some(current) = display.as_mut() else {
        let mut first = Display::new(scanout);
        first.placement = placement;
        *display = Some(Box::new(first));
        return;
    };
    if scanout.mode() == current.scanout.mode() {
        let old = current.scanout.pixels();
        let new = scanout.pixels();
        let shared = old.len().min(new.len());
        new[..shared].copy_from_slice(&old[..shared]);
    }
    current.scanout = scanout;
    current.is_vacant = false;
    current.in_flight = Damage::new();
    current.posted = false;
    if !current.others.is_empty() && !current.reallocate_logical() {
        current.keep_picture();
    }
    let whole = current.mode().rect();
    current.damage.add(whole);
}

static PLACEMENT: LeafSpinLock<Placement> = LeafSpinLock::new_leaf(Placement::AUTOMATIC);

fn chosen_placement() -> Placement {
    *PLACEMENT.lock()
}

/// Gives the screens the places, scales and rotations `placement` says (`display.placement`,
/// #236), those plugged in later too; an error without memory for the desktop's new size.
pub fn set_placement(placement: Placement) -> Result<(), &'static str> {
    let previous = core::mem::replace(&mut *PLACEMENT.lock(), placement);
    let mut display = DISPLAY.lock();
    let Some(display) = display.as_mut() else {
        return Ok(());
    };
    match display.set_placement(placement) {
        true => Ok(()),
        false => {
            *PLACEMENT.lock() = previous;
            Err("no memory for the screens' new size")
        }
    }
}

static ARRANGEMENT: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
static MAIN_CHOICE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
static SIDE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

const OTHERS_KEY: u32 = 2;

/// `display.arrangement` in force (#231).
pub fn arrangement() -> Arrangement {
    Arrangement::of_index(
        ARRANGEMENT
            .load(core::sync::atomic::Ordering::Relaxed)
            .into(),
    )
    .unwrap_or_default()
}

/// `display.main` in force (#231).
pub fn main_choice() -> MainChoice {
    MainChoice::of_index(
        MAIN_CHOICE
            .load(core::sync::atomic::Ordering::Relaxed)
            .into(),
    )
    .unwrap_or_default()
}

/// `display.others` in force (#231).
pub fn side() -> Side {
    Side::of_index(SIDE.load(core::sync::atomic::Ordering::Relaxed).into()).unwrap_or_default()
}

/// The several-screens setting `key` (0 `display.arrangement`, 1 `display.main`, 2
/// `display.others`) as its value's number.
pub fn screens_setting(key: u32) -> u32 {
    let setting = match key {
        0 => &ARRANGEMENT,
        1 => &MAIN_CHOICE,
        _ => &SIDE,
    };
    setting.load(core::sync::atomic::Ordering::Relaxed).into()
}

/// Makes the several-screens setting `key` its value numbered `value` and lays the screens out
/// again (#231): the desktop's new size when it changed, `Ok(None)` when it did not; refused
/// for a key or value that does not exist, or without memory for the new size.
pub fn set_screens_setting<P: Platform>(
    key: u32,
    value: u32,
) -> Result<Option<Mode>, &'static str> {
    let (setting, valid) = match key {
        0 => (&ARRANGEMENT, Arrangement::of_index(value).is_some()),
        1 => (&MAIN_CHOICE, MainChoice::of_index(value).is_some()),
        OTHERS_KEY => (&SIDE, Side::of_index(value).is_some()),
        _ => return Err("no such screens setting"),
    };
    if !valid {
        return Err("no such value");
    }
    let previous = setting.swap(value as u8, core::sync::atomic::Ordering::Relaxed);
    let placed = chosen_placement();
    if key == OTHERS_KEY {
        *PLACEMENT.lock() = placed.without_places();
    }
    let mut display = DISPLAY.lock();
    let Some(display) = display.as_mut() else {
        return Ok(None);
    };
    let before = (display.mode(), display.main_place());
    if key == OTHERS_KEY {
        display.placement = display.placement.without_places();
    }
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    if !display.rearrange(&mut deadline) {
        setting.store(previous, core::sync::atomic::Ordering::Relaxed);
        *PLACEMENT.lock() = placed;
        display.placement = placed;
        display.keep_picture();
        return Err("no memory for the screens' new size");
    }
    Ok(((display.mode(), display.main_place()) != before).then(|| display.mode()))
}

/// Adds the screen `scanout` shows (#231, [`Display::add_screen`]); installs it as the display
/// when there is none. Its number.
///
/// # Errors
/// The scanout again, when it could not be added.
pub fn add_screen<P: Platform>(
    name: &str,
    kind: ScreenKind,
    scanout: Box<dyn Scanout>,
) -> Result<u16, Box<dyn Scanout>> {
    let placement = chosen_placement();
    let mut display = DISPLAY.lock();
    let Some(current) = display.as_mut() else {
        let mut first = Display::new(scanout);
        first.placement = placement;
        first.name_main_screen(name, kind);
        *display = Some(Box::new(first));
        return Ok(0);
    };
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    current.add_screen(name, kind, scanout, &mut deadline)
}

/// Takes screen `id` away ([`Display::remove_screen`]): its scanout, for its driver to turn
/// off.
pub fn remove_screen<P: Platform>(id: u16) -> Option<Box<dyn Scanout>> {
    let mut display = DISPLAY.lock();
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    display.as_mut()?.remove_screen(id, &mut deadline)
}

/// Whether screen `id` is one of the desktop's.
pub fn has_screen(id: u16) -> bool {
    DISPLAY
        .lock()
        .as_ref()
        .is_some_and(|display| display.has_screen(id))
}

/// Names the main screen ([`Display::name_main_screen`]).
pub fn name_main_screen(name: &str, kind: ScreenKind) {
    if let Some(display) = DISPLAY.lock().as_mut() {
        display.name_main_screen(name, kind);
    }
}

/// The screens, the main one first; none without a display.
pub fn screens() -> Vec<ScreenInfo> {
    DISPLAY
        .lock()
        .as_ref()
        .map_or_else(Vec::new, |display| display.screens())
}

/// The main screen's place on the desktop; `None` without a display.
pub fn main_place() -> Option<Rect> {
    DISPLAY.lock().as_ref().map(|display| display.main_place())
}

static ROTATION: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// The rotation in force (D330).
pub fn rotation() -> Rotation {
    match ROTATION.load(core::sync::atomic::Ordering::Relaxed) {
        1 => Rotation::Quarter,
        2 => Rotation::Half,
        3 => Rotation::ThreeQuarters,
        _ => Rotation::Upright,
    }
}

/// Turns the display's picture ([`Display::set_rotation`]): the mode the desktop now draws at,
/// `None` without a display or when it already turned so; an error without memory for it.
pub fn set_rotation(rotation: Rotation) -> Result<Option<Mode>, &'static str> {
    let mut display = DISPLAY.lock();
    let Some(display) = display.as_mut() else {
        return Ok(None);
    };
    if display.rotation() == rotation {
        return Ok(None);
    }
    if !display.set_rotation(rotation) {
        return Err("no memory to turn the screen");
    }
    ROTATION.store(rotation as u8, core::sync::atomic::Ordering::Relaxed);
    Ok(Some(display.mode()))
}

/// The scanouts showing the desktop, a bit each (D584); none without a display.
pub fn shown_scanouts() -> u16 {
    DISPLAY
        .lock()
        .as_ref()
        .map_or(0, |display| display.scanout.shown_scanouts())
}

/// Makes the display show at `scale` ([`Display::set_scale`]); whether it could.
pub fn set_scale(scale: u32) -> bool {
    DISPLAY
        .lock()
        .as_mut()
        .is_some_and(|display| display.set_scale(scale))
}

/// Makes the display show `mode`, or its preferred size for `None` ([`Display::change_mode`]),
/// before the desktop starts (D287).
pub fn change_mode<P: Platform>(mode: Option<Mode>) -> Result<(), &'static str> {
    let mut display = DISPLAY.lock();
    let display = display.as_mut().ok_or("no display")?;
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    let mode = match mode {
        Some(mode) => mode,
        None => display
            .preferred_mode(&mut deadline)
            .ok_or("the display prefers no size")?,
    };
    if mode == display.device_mode() {
        return Ok(());
    }
    display.change_mode(mode, &mut deadline)
}

/// Whether the display can change size; false without one.
pub fn can_change_mode() -> bool {
    DISPLAY
        .lock()
        .as_ref()
        .is_some_and(|display| display.can_change_mode())
}

/// The device's own size, before the scale divides it; `None` without a display.
pub fn device_mode() -> Option<Mode> {
    DISPLAY.lock().as_ref().map(|display| display.device_mode())
}

/// `/proc/driver/display` (D287): `<width>x<height> scale <n> changeable yes|no`, the device's
/// size, or `none` without a display.
pub fn status_text() -> alloc::string::String {
    let display = DISPLAY.lock();
    let Some(display) = display.as_ref() else {
        return alloc::string::String::from("none");
    };
    let mode = display.device_mode();
    let changeable = match display.can_change_mode() {
        true => "yes",
        false => "no",
    };
    let mut sinks = display.scanout.sinks();
    let listed = match display.others.is_empty() {
        true => Vec::new(),
        false => display.screens(),
    };
    for screen in &listed {
        let role = match screen.main {
            true => "main",
            false => "beside",
        };
        let own = match (screen.main, screen.scale, screen.rotation) {
            (true, _, _) | (_, 1, Rotation::Upright) => alloc::string::String::new(),
            (_, scale, turned) => {
                alloc::format!(" scale {scale} rotated {}", turned.degrees())
            }
        };
        sinks.push_str(&alloc::format!(
            "screen {} {} {}x{} at {},{} {role}{own}\n",
            screen.id,
            screen.name,
            screen.device.width,
            screen.device.height,
            screen.place.x,
            screen.place.y,
        ));
    }
    sinks.push_str(&crate::devices::display_hardware_text());
    match sinks.is_empty() {
        true => alloc::format!(
            "{}x{} scale {} changeable {changeable}",
            mode.width,
            mode.height,
            display.scale()
        ),
        false => alloc::format!(
            "{}x{} scale {} changeable {changeable}\n{sinks}",
            mode.width,
            mode.height,
            display.scale()
        ),
    }
}

/// The scale the display shows at; 1 without a display.
pub fn scale() -> u32 {
    DISPLAY.lock().as_ref().map_or(1, |display| display.scale())
}

/// The display's mode; `None` without a display.
pub fn mode() -> Option<Mode> {
    DISPLAY.lock().as_ref().map(|display| display.mode())
}

/// How many flushes have shown something on the display.
pub fn flushes() -> u64 {
    DISPLAY
        .lock()
        .as_ref()
        .map_or(0, |display| display.flushes())
}

/// Lends `draw` the display's framebuffer and returns what it returns; `None` without a
/// display.
pub fn draw<R>(draw: impl FnOnce(&mut Framebuffer<'_>) -> R) -> Option<R> {
    DISPLAY.lock().as_mut().map(|display| display.draw(draw))
}

/// Lends `work` the display device's 3D commands (D415) once any posted flush is answered,
/// with the deadline its commands wait until; the display's lock is held meanwhile. Refused
/// without a display or when its device takes no 3D commands.
pub fn with_renderer<P: Platform, R>(
    work: impl FnOnce(&mut dyn crate::rendering::Renderer, &mut Deadline) -> R,
) -> Result<R, &'static str> {
    let mut display = DISPLAY.lock();
    let display = display.as_mut().ok_or("no display")?;
    let mut deadline = Deadline::after::<P>(RENDER_TIMEOUT_MS);
    display.settle(&mut deadline)?;
    let renderer = display
        .renderer()
        .ok_or("the display's device takes no 3D commands")?;
    Ok(work(renderer, &mut deadline))
}

/// Lends `work` the display device's 3D commands as they are, posted flushes and command
/// streams left in flight (D460): for collecting answers and posting streams. Refused as
/// [`with_renderer`] is.
pub fn with_renderer_now<R>(
    work: impl FnOnce(&mut dyn crate::rendering::Renderer) -> R,
) -> Result<R, &'static str> {
    let mut display = DISPLAY.lock();
    let display = display.as_mut().ok_or("no display")?;
    let renderer = display
        .renderer()
        .ok_or("the display's device takes no 3D commands")?;
    Ok(work(renderer))
}

/// Hands the display's device `bytes` of its firmware (D444).
pub fn load_firmware(bytes: &[u8]) -> Result<(), &'static str> {
    let mut display = DISPLAY.lock();
    let display = display.as_mut().ok_or("no display")?;
    display.load_firmware(bytes)
}

/// The panic band's colours.
const PANIC_BACKGROUND: u32 = 0x00a0_1818;
const PANIC_FOREGROUND: u32 = 0x00ff_ffff;

/// Shows a kernel panic's `text` on the display at once (D583), from the panicking CPU: the
/// display's lock is taken only if it is free (the panic may have struck while it was held),
/// and the flush polls the device. Nothing without a display or with its lock held.
pub fn show_panic<P: Platform>(text: &str) {
    let Some(mut display) = DISPLAY.try_lock() else {
        return;
    };
    let Some(display) = display.as_mut() else {
        return;
    };
    display.draw(|framebuffer| framebuffer.show_panic(text));
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    let _ = display.flush(&mut deadline);
}

/// Shows what was drawn on the display since the last flush ([`Display::flush`]); 0 without a
/// display.
pub fn flush<P: Platform>() -> Result<usize, &'static str> {
    let mut display = DISPLAY.lock();
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    display
        .as_mut()
        .map_or(Ok(0), |display| display.flush(&mut deadline))
}

/// Shows what was drawn as [`flush`] does, but with the display's lock let go while the
/// device works: the flush is posted, the caller sleeps until the device's interrupt (or the
/// deadline), and the answer is collected (D414). Polls as [`flush`] on a display without an
/// interrupt. Call it with no lock held, from a thread that may sleep.
pub fn flush_sleeping<P: Platform>() -> Result<usize, &'static str> {
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    let started = {
        let mut display = DISPLAY.lock();
        match display.as_mut() {
            Some(display) => display.start_flush(&mut deadline)?,
            None => return Ok(0),
        }
    };
    let events = match started {
        FlushStart::Done(shown) => return Ok(shown),
        FlushStart::Posted(events) => events,
    };
    let mut seen = events.raised();
    loop {
        let finished = DISPLAY
            .lock()
            .as_mut()
            .map_or(Ok(Some(0)), |display| display.finish_flush())?;
        if let Some(shown) = finished {
            return Ok(shown);
        }
        if !deadline.sleep_until_raised(events, &mut seen) {
            let mut display = DISPLAY.lock();
            return match display.as_mut() {
                Some(display) => display.settle(&mut deadline).map(|()| 0),
                None => Ok(0),
            };
        }
    }
}

/// Draws the first frame, the boot screen with its first stage lit ([`BootScreen`]), or the
/// whole screen in [`FIRST_FRAME_COLOUR`] on a display too small for it, and shows it. Returns the
/// display's mode; `None` without a display.
pub fn show_first_frame<P: Platform>() -> Result<Option<Mode>, &'static str> {
    let Some(mode) = draw(|framebuffer| {
        framebuffer.show_boot_screen();
        framebuffer.mode()
    }) else {
        return Ok(None);
    };
    flush::<P>().map(|_| Some(mode))
}

/// Lights the boot screen's first `lit` stages and shows the segments that changed; nothing
/// without a display or once the desktop replaced the boot screen.
pub fn light_boot_stages<P: Platform>(lit: u8) -> Result<(), &'static str> {
    if draw(|framebuffer| framebuffer.light_boot_stages(lit)).is_none() {
        return Ok(());
    }
    flush::<P>().map(|_| ())
}

/// The [`pixel_hash`] the display would have if it showed the boot screen as it is now
/// ([`Display::boot_screen_hash`]); `None` without a display or once the desktop replaced it.
pub fn boot_screen_hash() -> Option<u64> {
    DISPLAY.lock().as_ref()?.boot_screen_hash()
}

/// Whether the display draws the pointer itself ([`Scanout::draws_pointer`]).
pub fn draws_pointer() -> bool {
    DISPLAY
        .lock()
        .as_ref()
        .is_some_and(|display| display.draws_pointer())
}

/// Has the next [`show_pointer`] write the pointer's image again: its size changed (D602).
pub fn forget_pointer_image() {
    if let Some(display) = DISPLAY.lock().as_mut() {
        display.pointer = None;
    }
}

/// Has the display show the pointer `wanted` ([`Display::show_pointer`]); nothing without a
/// display.
pub fn show_pointer<P: Platform>(
    wanted: Option<(u32, u32, PointerShape)>,
) -> Result<(), &'static str> {
    let mut display = DISPLAY.lock();
    let mut deadline = Deadline::after::<P>(FLUSH_TIMEOUT_MS);
    display.as_mut().map_or(Ok(()), |display| {
        display.show_pointer(wanted, &mut deadline)
    })
}

/// The display's framebuffer, lent by [`draw`].
pub struct Framebuffer<'a> {
    pixels: &'a mut [u32],
    mode: Mode,
    damage: &'a mut Damage,
    boot: &'a mut Option<BootScreen>,
}

impl Framebuffer<'_> {
    /// Its mode: `mode().width` pixels per row.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The pixels, row after row, each `0x00RRGGBB`. What is written here shows only once
    /// marked with [`Self::damage`] and flushed.
    pub fn pixels(&mut self) -> &mut [u32] {
        self.pixels
    }

    /// Records that the pixels inside `rect` changed.
    pub fn damage(&mut self, rect: Rect) {
        self.damage
            .add(rect.clipped(self.mode.width, self.mode.height));
    }

    /// Fills the part of `rect` on the screen with `colour` and records it as damaged.
    pub fn fill(&mut self, rect: Rect, colour: u32) {
        let rect = rect.clipped(self.mode.width, self.mode.height);
        let width = self.mode.width as usize;
        for row in rect.y..rect.bottom() {
            let start = row as usize * width + rect.x as usize;
            if let Some(pixels) = self.pixels.get_mut(start..start + rect.width as usize) {
                pixels.fill(colour);
            }
        }
        self.damage.add(rect);
    }

    /// Draws a kernel panic's `text` on a band across the top of the screen (D583): white on
    /// red in the Egg Mono font, a line per `\n`, cut at the screen's width, as many lines as
    /// fit in a quarter of its height.
    pub fn show_panic(&mut self, text: &str) {
        use eggos_drivers::font::{GLYPH_HEIGHT, GLYPH_WIDTH, draw_glyph, glyph_id};
        let width = self.mode.width as usize;
        let columns = (width / GLYPH_WIDTH).saturating_sub(2);
        let most_lines = (self.mode.height as usize / 4 / GLYPH_HEIGHT).max(1);
        let lines = text.split('\n').take(most_lines);
        let shown = text.split('\n').take(most_lines).count();
        let band = Rect::new(0, 0, self.mode.width, ((shown + 1) * GLYPH_HEIGHT) as u32);
        self.fill(band, PANIC_BACKGROUND);
        for (row, line) in lines.enumerate() {
            let top = GLYPH_HEIGHT / 2 + row * GLYPH_HEIGHT;
            for (column, character) in line.chars().take(columns).enumerate() {
                let at = top * width + (column + 1) * GLYPH_WIDTH;
                draw_glyph(
                    self.pixels,
                    width,
                    at,
                    glyph_id(character as u32),
                    PANIC_FOREGROUND,
                    PANIC_BACKGROUND,
                    false,
                );
            }
        }
        self.damage(band);
    }

    /// Makes the boot screen of the framebuffer's size, its first stage lit, what it shows, and
    /// draws it all; fills it with [`FIRST_FRAME_COLOUR`] when it is too small for one.
    pub fn show_boot_screen(&mut self) {
        *self.boot = BootScreen::new(self.mode.width, self.mode.height);
        self.redraw_boot_screen(self.mode.rect());
    }

    /// Draws the part of the boot screen inside `rect` again, or fills it with
    /// [`FIRST_FRAME_COLOUR`] when no boot screen shows, and records it as damaged.
    pub fn redraw_boot_screen(&mut self, rect: Rect) {
        let Some(screen) = *self.boot else {
            self.fill(rect, FIRST_FRAME_COLOUR);
            return;
        };
        screen.draw(self.pixels, self.mode.width as usize, rect);
        self.damage(rect);
    }

    /// Lights the boot screen's first `lit` stages and redraws the segments that changed;
    /// nothing when no boot screen shows.
    pub fn light_boot_stages(&mut self, lit: u8) {
        if let Some(changed) = self.boot.as_mut().and_then(|screen| screen.light(lit)) {
            self.redraw_boot_screen(changed);
        }
    }

    /// Whether the boot screen still shows.
    pub fn boot_screen_shown(&self) -> bool {
        self.boot.is_some()
    }

    /// The desktop or the console replaced the boot screen: from now on nothing lights it.
    pub fn end_boot_screen(&mut self) {
        *self.boot = None;
    }
}

impl core::fmt::Debug for Framebuffer<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Framebuffer")
            .field("mode", &self.mode)
            .field("damage", &self.damage)
            .finish()
    }
}

/// FNV-1a, 64 bits, over the pixels' little-endian bytes: the hash the display tests compare a
/// frame by (docs/ux/desktop-v0.3.md, section 8).
pub fn pixel_hash(pixels: &[u32]) -> u64 {
    continue_pixel_hash(PIXEL_HASH_START, pixels)
}

/// [`pixel_hash`] of the pixels hashed into `hash` followed by `pixels`: a frame hashed a row at
/// a time.
pub fn continue_pixel_hash(hash: u64, pixels: &[u32]) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    pixels
        .iter()
        .flat_map(|pixel| pixel.to_le_bytes())
        .fold(hash, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(PRIME)
        })
}

#[cfg(test)]
mod tests;
