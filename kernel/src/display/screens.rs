//! Several screens showing one desktop (#231): where each screen sits on the desktop, as
//! `display.arrangement`, `display.main`, `display.others` and `display.placement` (#236) say,
//! which screen is the main one, and how a screen's part of the desktop, or a mirror's scaled
//! copy of the main screen, is put onto its device.

use super::{Mode, Rect, Rotation};
use alloc::vec::Vec;
use eggos_settings_file::placement::{self, Area, Placement};

/// What a screen is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenKind {
    /// The panel built into the machine (eDP, DSI, LVDS).
    BuiltIn,
    /// A monitor on a connector (DisplayPort, HDMI, USB-C, VGA).
    External,
}

/// How several screens show the desktop (`display.arrangement`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Arrangement {
    /// One desktop laid across the screens.
    #[default]
    Extend,
    /// Every screen shows the main screen's picture.
    Mirror,
}

/// Which screen is the main one (`display.main`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MainChoice {
    /// The built-in screen when there is one, else the first screen found.
    #[default]
    Automatic,
    BuiltIn,
    /// The first external screen.
    External,
}

/// Where the other screens sit beside the main one (`display.others`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Side {
    #[default]
    Right,
    Left,
    Above,
    Below,
}

impl Arrangement {
    /// The value numbered `index` in [`eggos_settings_file::DISPLAY_ARRANGEMENTS`].
    pub const fn of_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::Extend),
            1 => Some(Self::Mirror),
            _ => None,
        }
    }
}

impl MainChoice {
    /// The value numbered `index` in [`eggos_settings_file::DISPLAY_MAINS`].
    pub const fn of_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::Automatic),
            1 => Some(Self::BuiltIn),
            2 => Some(Self::External),
            _ => None,
        }
    }
}

impl Side {
    /// The value numbered `index` in [`eggos_settings_file::DISPLAY_OTHERS_SIDES`].
    pub const fn of_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::Right),
            1 => Some(Self::Left),
            2 => Some(Self::Above),
            3 => Some(Self::Below),
            _ => None,
        }
    }
}

/// The screen of `kinds` (the main screen's first) that `choice` makes the main one.
pub fn main_index(kinds: &[ScreenKind], choice: MainChoice) -> usize {
    let first_of = |wanted: ScreenKind| kinds.iter().position(|&kind| kind == wanted);
    let found = match choice {
        MainChoice::Automatic | MainChoice::BuiltIn => first_of(ScreenKind::BuiltIn),
        MainChoice::External => first_of(ScreenKind::External),
    };
    found.unwrap_or(0)
}

/// The screens' names, and the places they have of their own.
pub struct Names<'a> {
    pub placement: &'a Placement,
    pub main: &'a [u8],
    pub others: &'a [&'a [u8]],
}

/// Places the main screen, `main` pixels as the desktop draws it, and the others, `others`,
/// on the desktop: the desktop's size, the main screen's place and each other's place.
/// Extended, the others sit where their placement says, else in a row on `side` of the main
/// screen, aligned to its top or left edge; mirrored, every screen shows the main screen's
/// picture.
pub fn arrange(
    main: Mode,
    others: &[Mode],
    (arrangement, side): (Arrangement, Side),
    names: &Names<'_>,
) -> (Mode, Rect, Vec<Rect>) {
    if arrangement == Arrangement::Mirror {
        return (main, main.rect(), alloc::vec![main.rect(); others.len()]);
    }
    let main_size = (main.width as i32, main.height as i32);
    let mut areas: Vec<Area> = others
        .iter()
        .map(|other| Area::sized((other.width as i32, other.height as i32)))
        .collect();
    placement::place_beside(
        names.placement,
        (names.main, main_size),
        names.others,
        &mut areas,
        side as usize,
    );
    let main_area = Area::sized(main_size);
    let every = || areas.iter().chain([&main_area]);
    let left = every().map(|area| area.x).min().unwrap_or(0);
    let top = every().map(|area| area.y).min().unwrap_or(0);
    let width = every().map(Area::right).max().unwrap_or(0) - left;
    let height = every().map(Area::bottom).max().unwrap_or(0) - top;
    let place = |area: &Area| {
        Rect::new(
            (area.x - left) as u32,
            (area.y - top) as u32,
            area.width as u32,
            area.height as u32,
        )
    };
    (
        Mode::new(width as u32, height as u32),
        place(&main_area),
        areas.iter().map(place).collect(),
    )
}

/// Where `a` and `b` overlap, when they do.
pub fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    (right > x && bottom > y).then(|| Rect::new(x, y, right - x, bottom - y))
}

/// The parts of `damage` inside `place`, measured from `place`'s corner.
pub fn local_damage(damage: &[Rect], place: Rect) -> Vec<Rect> {
    damage
        .iter()
        .filter_map(|&rect| intersection(rect, place))
        .map(|rect| Rect::new(rect.x - place.x, rect.y - place.y, rect.width, rect.height))
        .collect()
}

/// A screen's device framebuffer: its pixels, rows `mode.width` long.
pub struct Device<'a> {
    pub pixels: &'a mut [u32],
    pub mode: Mode,
}

/// Copies `local` of the screen whose part of `canvas` (rows `canvas_width` long) starts at
/// `origin` onto `device`, each pixel `scale` by `scale` and the picture turned `rotation`:
/// the device rectangle it changed.
pub fn copy_part(
    canvas: &[u32],
    canvas_width: usize,
    origin: (u32, u32),
    local: Rect,
    device: Device<'_>,
    (scale, rotation): (u32, Rotation),
) -> Rect {
    let scale = scale.max(1);
    let (part_width, part_height) = match rotation.swaps() {
        true => (device.mode.height / scale, device.mode.width / scale),
        false => (device.mode.width / scale, device.mode.height / scale),
    };
    let local = local.clipped(part_width, part_height);
    let device_width = device.mode.width as usize;
    for y in local.y..local.bottom() {
        let start = (origin.1 + y) as usize * canvas_width + (origin.0 + local.x) as usize;
        let Some(source) = canvas.get(start..start + local.width as usize) else {
            continue;
        };
        if rotation == Rotation::Upright {
            for row in 0..scale {
                let at = (y * scale + row) as usize * device_width + (local.x * scale) as usize;
                let Some(target) = device
                    .pixels
                    .get_mut(at..at + source.len() * scale as usize)
                else {
                    continue;
                };
                for (square, &pixel) in target.chunks_exact_mut(scale as usize).zip(source) {
                    square.fill(pixel);
                }
            }
            continue;
        }
        for (offset, &pixel) in source.iter().enumerate() {
            let x = local.x + offset as u32;
            let (turned_x, turned_y) = rotation.turn(x, y, part_width, part_height);
            for row in 0..scale {
                let at =
                    (turned_y * scale + row) as usize * device_width + (turned_x * scale) as usize;
                if let Some(target) = device.pixels.get_mut(at..at + scale as usize) {
                    target.fill(pixel);
                }
            }
        }
    }
    let turned = rotation.turn_rect(local, part_width, part_height);
    Rect::new(
        turned.x * scale,
        turned.y * scale,
        turned.width * scale,
        turned.height * scale,
    )
}

const FRACTION_BITS: u32 = 16;
const HALF: i64 = 1 << (FRACTION_BITS - 1);

/// Where a picture of `source` pixels sits on `screen`, as large as it fits with its shape
/// kept: in the middle, with black beside it or above and below.
pub fn fitted(source: Mode, screen: Mode) -> Rect {
    let (wide, tall) = (
        u64::from(source.width.max(1)),
        u64::from(source.height.max(1)),
    );
    let (room_wide, room_tall) = (u64::from(screen.width), u64::from(screen.height));
    let (width, height) = match room_wide * tall <= room_tall * wide {
        true => (room_wide, room_wide * tall / wide),
        false => (room_tall * wide / tall, room_tall),
    };
    Rect::new(
        ((room_wide - width) / 2) as u32,
        ((room_tall - height) / 2) as u32,
        width as u32,
        height as u32,
    )
}

fn blended(from: u32, to: u32, share: u32) -> u32 {
    const EVEN: u32 = 0x00ff_00ff;
    let mix = |from: u32, to: u32| ((from * (256 - share) + to * share) >> 8) & EVEN;
    mix(from & EVEN, to & EVEN) | mix((from >> 8) & EVEN, (to >> 8) & EVEN) << 8
}

/// The two source pixels target pixel `at` lies between, and how much of the second, of 256.
fn between(at: u32, step: i64, length: u32) -> (u32, u32, u32) {
    let position = (i64::from(at) * step + step / 2 - HALF).max(0);
    let first = ((position >> FRACTION_BITS) as u32).min(length - 1);
    let share = ((position >> (FRACTION_BITS - 8)) & 0xff) as u32;
    (first, (first + 1).min(length - 1), share)
}

fn covering(start: u32, end: u32, source: u32, target: u32) -> (u32, u32) {
    let scaled = |value: u32| u64::from(value) * u64::from(target) / u64::from(source);
    let first = scaled(start).saturating_sub(1) as u32;
    let last = (scaled(end) + 2).min(u64::from(target)) as u32;
    (first, last)
}

/// Copies `local` of the picture at `source` on `canvas` (rows `canvas_width` long) onto
/// `device`, the whole picture scaled to fit it ([`fitted`]) and turned `rotation`: the device
/// rectangle it changed.
pub fn copy_fitted(
    canvas: &[u32],
    canvas_width: usize,
    source: Rect,
    local: Rect,
    device: Device<'_>,
    rotation: Rotation,
) -> Rect {
    let upright = match rotation.swaps() {
        true => Mode::new(device.mode.height, device.mode.width),
        false => device.mode,
    };
    let target = fitted(Mode::new(source.width, source.height), upright);
    let local = local.clipped(source.width, source.height);
    if target.width == 0 || target.height == 0 || local.width == 0 || local.height == 0 {
        return Rect::new(0, 0, 0, 0);
    }
    let step = |source: u32, target: u32| (i64::from(source) << FRACTION_BITS) / i64::from(target);
    let across = step(source.width, target.width);
    let down = step(source.height, target.height);
    let (left, right) = covering(local.x, local.right(), source.width, target.width);
    let (top, bottom) = covering(local.y, local.bottom(), source.height, target.height);
    let device_width = device.mode.width as usize;
    let row_of = |y: u32| {
        let start = (source.y + y) as usize * canvas_width + source.x as usize;
        canvas.get(start..start + source.width as usize)
    };
    for y in top..bottom {
        let (upper, lower, down_share) = between(y, down, source.height);
        let (Some(upper), Some(lower)) = (row_of(upper), row_of(lower)) else {
            continue;
        };
        for x in left..right {
            let (first, second, share) = between(x, across, source.width);
            let (first, second) = (first as usize, second as usize);
            let pixel = blended(
                blended(upper[first], upper[second], share),
                blended(lower[first], lower[second], share),
                down_share,
            );
            let (turned_x, turned_y) =
                rotation.turn(target.x + x, target.y + y, upright.width, upright.height);
            let at = turned_y as usize * device_width + turned_x as usize;
            if let Some(shown) = device.pixels.get_mut(at) {
                *shown = pixel;
            }
        }
    }
    let changed = Rect::new(target.x + left, target.y + top, right - left, bottom - top);
    rotation.turn_rect(changed, upright.width, upright.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn unnamed(placement: &Placement) -> Names<'_> {
        Names {
            placement,
            main: b"Built-in",
            others: &[b"HDMI 1", b"HDMI 2"],
        }
    }

    #[test]
    fn extended_screens_sit_in_a_row_beside_the_main_one() {
        let main = Mode::new(1920, 1200);
        let others = [Mode::new(2560, 1440), Mode::new(1280, 1024)];
        let names = unnamed(&Placement::AUTOMATIC);
        let (desktop, main_place, places) =
            arrange(main, &others, (Arrangement::Extend, Side::Right), &names);
        assert_eq!(desktop, Mode::new(1920 + 2560 + 1280, 1440));
        assert_eq!(main_place, Rect::new(0, 0, 1920, 1200));
        assert_eq!(
            places,
            [
                Rect::new(1920, 0, 2560, 1440),
                Rect::new(4480, 0, 1280, 1024)
            ]
        );
        let (desktop, main_place, places) = arrange(
            main,
            &others[..1],
            (Arrangement::Extend, Side::Above),
            &names,
        );
        assert_eq!(desktop, Mode::new(2560, 1440 + 1200));
        assert_eq!(main_place, Rect::new(0, 1440, 1920, 1200));
        assert_eq!(places, [Rect::new(0, 0, 2560, 1440)]);
        let (desktop, _, places) =
            arrange(main, &others, (Arrangement::Mirror, Side::Left), &names);
        assert_eq!(desktop, main);
        assert_eq!(places, [Rect::new(0, 0, 1920, 1200); 2]);
    }

    #[test]
    fn a_placed_screen_sits_where_its_placement_says() {
        let placement = Placement::parse(b"HDMI 1=-2560,-200,auto,0").unwrap();
        let (desktop, main_place, places) = arrange(
            Mode::new(1920, 1200),
            &[Mode::new(2560, 1440)],
            (Arrangement::Extend, Side::Right),
            &unnamed(&placement),
        );
        assert_eq!(desktop, Mode::new(4480, 1440));
        assert_eq!(main_place, Rect::new(2560, 200, 1920, 1200));
        assert_eq!(places, [Rect::new(0, 0, 2560, 1440)]);
    }

    #[test]
    fn a_mirror_keeps_the_pictures_shape_and_blends_its_pixels() {
        let wide = Mode::new(1920, 1080);
        assert_eq!(
            fitted(wide, Mode::new(1280, 1024)),
            Rect::new(0, 152, 1280, 720)
        );
        assert_eq!(
            fitted(Mode::new(1280, 1024), wide),
            Rect::new(285, 0, 1350, 1080)
        );
        assert_eq!(fitted(wide, wide), wide.rect());
        let row = [0x0000_0000, 0x0080_8080, 0x0000_0000, 0x0080_8080];
        let canvas = [row, row].concat();
        let mut pixels = vec![1u32; 2];
        let changed = copy_fitted(
            &canvas,
            4,
            Rect::new(0, 0, 4, 2),
            Rect::new(0, 0, 4, 2),
            Device {
                pixels: &mut pixels,
                mode: Mode::new(2, 1),
            },
            Rotation::Upright,
        );
        assert_eq!(changed, Rect::new(0, 0, 2, 1));
        assert_eq!(pixels, [0x0040_4040; 2]);
        let square = [0x0010_2030; 4];
        let mut pixels = vec![0u32; 4 * 6];
        let changed = copy_fitted(
            &square,
            2,
            Rect::new(0, 0, 2, 2),
            Rect::new(0, 0, 2, 2),
            Device {
                pixels: &mut pixels,
                mode: Mode::new(4, 6),
            },
            Rotation::Quarter,
        );
        assert_eq!(changed, Rect::new(0, 1, 4, 4));
        assert_eq!(pixels[..4], [0; 4]);
        assert!(pixels[4..20].iter().all(|&pixel| pixel == 0x0010_2030));
    }

    #[test]
    fn the_main_screen_follows_the_choice_and_damage_is_split_per_screen() {
        let kinds = [
            ScreenKind::External,
            ScreenKind::BuiltIn,
            ScreenKind::External,
        ];
        assert_eq!(main_index(&kinds, MainChoice::Automatic), 1);
        assert_eq!(main_index(&kinds, MainChoice::External), 0);
        assert_eq!(main_index(&[ScreenKind::External], MainChoice::BuiltIn), 0);
        let damage = [Rect::new(1900, 10, 40, 10)];
        assert_eq!(
            local_damage(&damage, Rect::new(1920, 0, 2560, 1440)),
            [Rect::new(0, 10, 20, 10)]
        );
        assert!(local_damage(&damage, Rect::new(0, 100, 10, 10)).is_empty());
    }

    #[test]
    fn a_part_is_copied_from_its_place_on_the_desktop() {
        let mut canvas = vec![0u32; 8 * 2];
        canvas[8 + 5] = 7;
        let mut pixels = vec![0u32; 4 * 2];
        let changed = copy_part(
            &canvas,
            8,
            (4, 0),
            Rect::new(0, 0, 4, 2),
            Device {
                pixels: &mut pixels,
                mode: Mode::new(4, 2),
            },
            (1, Rotation::Upright),
        );
        assert_eq!(changed, Rect::new(0, 0, 4, 2));
        assert_eq!(pixels[4 + 1], 7);
    }
}
