//! Several screens showing one desktop (#231): where each screen sits on the desktop, as
//! `display.arrangement`, `display.main` and `display.others` say, which screen is the main
//! one, and how a screen's part of the desktop is copied onto its device.

use super::{Mode, Rect, Rotation};
use alloc::vec::Vec;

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

/// Places the main screen, `main` pixels as the desktop draws it, and the others, `others`,
/// on the desktop: the desktop's size, the main screen's place and each other's place.
/// Extended, the others sit in a row on `side` of the main screen, aligned to its top or left
/// edge; mirrored, every screen shows the main screen's picture from its top-left corner.
pub fn arrange(
    main: Mode,
    others: &[Mode],
    arrangement: Arrangement,
    side: Side,
) -> (Mode, Rect, Vec<Rect>) {
    if arrangement == Arrangement::Mirror {
        let places = others
            .iter()
            .map(|other| {
                Rect::new(
                    0,
                    0,
                    other.width.min(main.width),
                    other.height.min(main.height),
                )
            })
            .collect();
        return (main, main.rect(), places);
    }
    let mut corners: Vec<(i64, i64)> = Vec::with_capacity(others.len());
    let (mut along_x, mut along_y) = (i64::from(main.width), i64::from(main.height));
    let (mut back_x, mut back_y) = (0i64, 0i64);
    for other in others {
        let (width, height) = (i64::from(other.width), i64::from(other.height));
        let corner = match side {
            Side::Right => {
                along_x += width;
                (along_x - width, 0)
            }
            Side::Left => {
                back_x -= width;
                (back_x, 0)
            }
            Side::Below => {
                along_y += height;
                (0, along_y - height)
            }
            Side::Above => {
                back_y -= height;
                (0, back_y)
            }
        };
        corners.push(corner);
    }
    let left = corners.iter().map(|&(x, _)| x).min().unwrap_or(0).min(0);
    let top = corners.iter().map(|&(_, y)| y).min().unwrap_or(0).min(0);
    let place = |(x, y): (i64, i64), mode: Mode| {
        Rect::new((x - left) as u32, (y - top) as u32, mode.width, mode.height)
    };
    let main_place = place((0, 0), main);
    let places: Vec<Rect> = corners
        .iter()
        .zip(others)
        .map(|(&corner, &mode)| place(corner, mode))
        .collect();
    let width = places
        .iter()
        .chain([&main_place])
        .map(Rect::right)
        .max()
        .unwrap_or(main.width);
    let height = places
        .iter()
        .chain([&main_place])
        .map(Rect::bottom)
        .max()
        .unwrap_or(main.height);
    (Mode::new(width, height), main_place, places)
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

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn extended_screens_sit_in_a_row_beside_the_main_one() {
        let main = Mode::new(1920, 1200);
        let others = [Mode::new(2560, 1440), Mode::new(1280, 1024)];
        let (desktop, main_place, places) =
            arrange(main, &others, Arrangement::Extend, Side::Right);
        assert_eq!(desktop, Mode::new(1920 + 2560 + 1280, 1440));
        assert_eq!(main_place, Rect::new(0, 0, 1920, 1200));
        assert_eq!(
            places,
            [
                Rect::new(1920, 0, 2560, 1440),
                Rect::new(4480, 0, 1280, 1024)
            ]
        );
        let (desktop, main_place, places) =
            arrange(main, &others[..1], Arrangement::Extend, Side::Above);
        assert_eq!(desktop, Mode::new(2560, 1440 + 1200));
        assert_eq!(main_place, Rect::new(0, 1440, 1920, 1200));
        assert_eq!(places, [Rect::new(0, 0, 2560, 1440)]);
        let (desktop, _, places) = arrange(main, &others, Arrangement::Mirror, Side::Left);
        assert_eq!(desktop, main);
        assert_eq!(places[0], Rect::new(0, 0, 1920, 1200));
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
