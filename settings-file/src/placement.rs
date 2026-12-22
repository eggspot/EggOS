//! Where each screen sits on the desktop, and its own scale and rotation (`display.placement`,
//! #236): the setting's text, and the geometry the kernel lays the screens out with and
//! Settings draws them with, so both agree.

use core::fmt::Write;

/// Each screen's place, scale and rotation: `auto` (the default: in a row where
/// `display.others` says), or `<name>=<x>,<y>,<scale>,<degrees>` for each screen, separated by
/// `;`. `auto` stands for `<x>,<y>` where a screen has no place of its own and for `<scale>`
/// where it shows at the main screen's.
pub const DISPLAY_PLACEMENT: &str = "display.placement";

/// The most screens a placement holds.
pub const MOST_PLACED: usize = 8;

/// The longest screen name.
pub const NAME_BYTES: usize = 16;

/// The longest text a placement is written as.
pub const PLACEMENT_CAPACITY: usize = 320;

/// How far from the main screen's corner a screen may be, each way.
pub const FARTHEST: i32 = 65_536;

const AUTOMATIC: &str = "auto";
const LARGEST_SCALE: u32 = 2;
const CONTACT_DIVISOR: i32 = 4;

/// One screen's own place, scale and rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlacedScreen {
    name: [u8; NAME_BYTES],
    name_length: usize,
    /// Its top-left corner, in the desktop's pixels, measured like every other screen's.
    pub at: Option<(i32, i32)>,
    /// How many of its pixels a desktop pixel takes each way; `None` for as many as on the main
    /// screen.
    pub scale: Option<u32>,
    /// How far its picture turns clockwise: 0, 90, 180 or 270.
    pub degrees: u32,
}

impl PlacedScreen {
    /// The screen called `name`, with nothing of its own; `None` for a name a placement cannot
    /// hold.
    pub fn named(name: &[u8]) -> Option<Self> {
        let held = !name.is_empty()
            && name.len() <= NAME_BYTES
            && name
                .iter()
                .all(|byte| matches!(byte, b' '..=b'~') && !matches!(byte, b'=' | b';'));
        held.then(|| {
            let mut screen = Self {
                name_length: name.len(),
                ..Self::default()
            };
            screen.name[..name.len()].copy_from_slice(name);
            screen
        })
    }

    /// Its name.
    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_length]
    }

    fn is_plain(&self) -> bool {
        self.at.is_none() && self.scale.is_none() && self.degrees == 0
    }

    fn parse(text: &str) -> Option<Self> {
        let (name, rest) = text.split_once('=')?;
        let mut screen = Self::named(name.trim().as_bytes())?;
        let mut fields = rest.split(',').map(str::trim);
        let first = fields.next()?;
        if first != AUTOMATIC {
            let corner = (first.parse().ok()?, fields.next()?.parse().ok()?);
            let near = |value: i32| (-FARTHEST..=FARTHEST).contains(&value);
            if !near(corner.0) || !near(corner.1) {
                return None;
            }
            screen.at = Some(corner);
        }
        screen.scale = match fields.next()? {
            AUTOMATIC => None,
            scale => Some(
                scale
                    .parse()
                    .ok()
                    .filter(|scale| (1..=LARGEST_SCALE).contains(scale))?,
            ),
        };
        screen.degrees = fields
            .next()?
            .parse()
            .ok()
            .filter(|degrees| matches!(degrees, 0 | 90 | 180 | 270))?;
        fields.next().is_none().then_some(screen)
    }
}

/// `display.placement`: the screens that have a place, a scale or a rotation of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    screens: [Option<PlacedScreen>; MOST_PLACED],
}

struct Line<'a> {
    out: &'a mut [u8; PLACEMENT_CAPACITY],
    length: usize,
}

impl Write for Line<'_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.length + text.len();
        self.out
            .get_mut(self.length..end)
            .ok_or(core::fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.length = end;
        Ok(())
    }
}

impl Placement {
    /// No screen has anything of its own.
    pub const AUTOMATIC: Self = Self {
        screens: [None; MOST_PLACED],
    };

    /// The placement `value` says; `None` when it is not one.
    pub fn parse(value: &[u8]) -> Option<Self> {
        let value = core::str::from_utf8(value).ok()?.trim();
        let mut placement = Self::AUTOMATIC;
        if value == AUTOMATIC {
            return Some(placement);
        }
        for text in value.split(';').filter(|text| !text.trim().is_empty()) {
            if !placement.set(PlacedScreen::parse(text)?) {
                return None;
            }
        }
        (value.len() <= PLACEMENT_CAPACITY).then_some(placement)
    }

    /// The placement the settings file `file` says; [`Self::AUTOMATIC`] when it says none.
    pub fn of_file(file: &[u8]) -> Self {
        crate::value(file, DISPLAY_PLACEMENT)
            .and_then(Self::parse)
            .unwrap_or(Self::AUTOMATIC)
    }

    /// Writes it as the setting's value; `None` when it does not fit.
    pub fn write<'a>(&self, out: &'a mut [u8; PLACEMENT_CAPACITY]) -> Option<&'a str> {
        let mut line = Line { out, length: 0 };
        for screen in self.screens() {
            let separator = if line.length == 0 { "" } else { ";" };
            let name = core::str::from_utf8(screen.name()).ok()?;
            write!(line, "{separator}{name}=").ok()?;
            match screen.at {
                Some((x, y)) => write!(line, "{x},{y},").ok()?,
                None => write!(line, "{AUTOMATIC},").ok()?,
            }
            match screen.scale {
                Some(scale) => write!(line, "{scale},{}", screen.degrees).ok()?,
                None => write!(line, "{AUTOMATIC},{}", screen.degrees).ok()?,
            }
        }
        if line.length == 0 {
            line.write_str(AUTOMATIC).ok()?;
        }
        let Line { out, length } = line;
        core::str::from_utf8(&out[..length]).ok()
    }

    /// The screens that have something of their own.
    pub fn screens(&self) -> impl Iterator<Item = &PlacedScreen> {
        self.screens.iter().flatten()
    }

    /// What the screen called `name` has of its own.
    pub fn of(&self, name: &[u8]) -> Option<&PlacedScreen> {
        self.screens().find(|screen| screen.name() == name)
    }

    /// Gives a screen what `screen` says, forgetting it when that is nothing; whether there was
    /// room.
    pub fn set(&mut self, screen: PlacedScreen) -> bool {
        let held =
            |slot: &Option<PlacedScreen>| slot.is_some_and(|held| held.name() == screen.name());
        let slot = self
            .screens
            .iter()
            .position(held)
            .or_else(|| self.screens.iter().position(Option::is_none));
        match slot {
            Some(slot) => {
                self.screens[slot] = Some(screen).filter(|screen| !screen.is_plain());
                true
            }
            None => screen.is_plain(),
        }
    }

    /// Forgets the first screen `is_forgotten` picks: whether there was one.
    pub fn forget_first(&mut self, is_forgotten: impl Fn(&PlacedScreen) -> bool) -> bool {
        let slot = self
            .screens
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(&is_forgotten));
        slot.and_then(Option::take).is_some()
    }

    /// The same screens without their places, each keeping its scale and rotation.
    pub fn without_places(mut self) -> Self {
        for slot in &mut self.screens {
            *slot = slot
                .map(|screen| PlacedScreen { at: None, ..screen })
                .filter(|screen| !screen.is_plain());
        }
        self
    }
}

/// A rectangle on the desktop, its corner measured from the main screen's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Area {
    /// An area of `size` at the main screen's corner.
    pub const fn sized(size: (i32, i32)) -> Self {
        Self {
            x: 0,
            y: 0,
            width: size.0,
            height: size.1,
        }
    }

    /// Its right edge.
    pub const fn right(&self) -> i32 {
        self.x + self.width
    }

    /// Its bottom edge.
    pub const fn bottom(&self) -> i32 {
        self.y + self.height
    }

    fn shared(&self, other: &Self) -> (i32, i32) {
        (
            self.right().min(other.right()) - self.x.max(other.x),
            self.bottom().min(other.bottom()) - self.y.max(other.y),
        )
    }

    /// Whether the two share any point.
    pub fn overlaps(&self, other: &Self) -> bool {
        let (wide, tall) = self.shared(other);
        wide > 0 && tall > 0
    }

    /// Whether the pointer can cross from one to the other: they share a part of an edge.
    pub fn touches(&self, other: &Self) -> bool {
        let (wide, tall) = self.shared(other);
        (wide == 0 && tall > 0) || (wide > 0 && tall == 0)
    }
}

/// The size a screen of `device` pixels gives the desktop at `scale`, its picture turned
/// `degrees`.
pub fn picture_size(device: (u32, u32), scale: u32, degrees: u32) -> (i32, i32) {
    let scale = scale.max(1);
    let (width, height) = (
        (device.0 / scale).max(1) as i32,
        (device.1 / scale).max(1) as i32,
    );
    match degrees {
        90 | 270 => (height, width),
        _ => (width, height),
    }
}

fn along_edge(wanted: i32, length: i32, start: i32, span: i32, pull: i32) -> [i32; 3] {
    let contact = (length.min(span) / CONTACT_DIVISOR).max(1);
    let (first, last) = (start, start + span - length);
    let middle = start + (span - length) / 2;
    let near = |edge: i32| (wanted - edge).abs() <= pull;
    let kept = match (near(first), near(last), near(middle)) {
        (true, _, _) => first,
        (_, true, _) => last,
        (_, _, true) => middle,
        _ => wanted.clamp(start - length + contact, start + span - contact),
    };
    [kept, first, last]
}

/// `moved` at the nearest place where it touches a screen of `placed` and covers none; within
/// `pull` pixels of lining up with an edge or the middle of the one it touches, it lines up.
pub fn snapped(moved: Area, placed: impl Iterator<Item = Area> + Clone, pull: i32) -> Area {
    let mut best: Option<(i64, Area)> = None;
    for beside in placed.clone() {
        let rows = along_edge(moved.y, moved.height, beside.y, beside.height, pull);
        let columns = along_edge(moved.x, moved.width, beside.x, beside.width, pull);
        let sideways = rows
            .into_iter()
            .flat_map(|y| [(beside.right(), y), (beside.x - moved.width, y)]);
        let upright = columns
            .into_iter()
            .flat_map(|x| [(x, beside.bottom()), (x, beside.y - moved.height)]);
        for (x, y) in sideways.chain(upright) {
            let place = Area { x, y, ..moved };
            let (over, down) = (i64::from(x - moved.x), i64::from(y - moved.y));
            let distance = over * over + down * down;
            if best.is_none_or(|(nearest, _)| distance < nearest)
                && !placed.clone().any(|other| other.overlaps(&place))
            {
                best = Some((distance, place));
            }
        }
    }
    best.map_or(moved, |(_, place)| place)
}

/// Puts `others`, each of its size, in a row beside a main screen of `main` pixels, on the side
/// numbered as in [`crate::DISPLAY_OTHERS_SIDES`], lined up with its top or left edge.
pub fn in_a_row(main: (i32, i32), others: &mut [Area], side: usize) {
    let (mut right, mut below, mut left, mut above) = (main.0, main.1, 0, 0);
    for other in others {
        (other.x, other.y) = match side {
            1 => {
                left -= other.width;
                (left, 0)
            }
            2 => {
                above -= other.height;
                (0, above)
            }
            3 => {
                below += other.height;
                (0, below - other.height)
            }
            _ => {
                right += other.width;
                (right - other.width, 0)
            }
        };
    }
}

/// Moves `others`, at the places wanted, so that each touches the main screen or another that
/// is placed and none covers another: every screen can be reached and the desktop has no more
/// room than they need. Those that already fit stay.
pub fn settle(main: (i32, i32), others: &mut [Area]) {
    let main = Area::sized(main);
    let mut settled = 0u64;
    let count = others.len().min(u64::BITS as usize);
    for _ in 0..count {
        let snapshot: &[Area] = others;
        let placed = core::iter::once(main).chain(
            snapshot
                .iter()
                .enumerate()
                .filter(|&(index, _)| settled & 1u64.checked_shl(index as u32).unwrap_or(0) != 0)
                .map(|(_, area)| *area),
        );
        let next = (0..count)
            .filter(|index| settled & (1 << index) == 0)
            .map(|index| {
                let wanted = snapshot[index];
                let place = snapped(wanted, placed.clone(), 0);
                let (over, down) = (i64::from(place.x - wanted.x), i64::from(place.y - wanted.y));
                (over * over + down * down, index, place)
            })
            .min_by_key(|&(distance, index, _)| (distance, index));
        let Some((_, index, place)) = next else {
            return;
        };
        others[index] = place;
        settled |= 1 << index;
    }
}

/// Places the screens beside the main one, `main_name` of `main` pixels: `others`, each of its
/// size and called what `names` says, where `placement` puts them, else in a row on `side`.
pub fn place_beside(
    placement: &Placement,
    (main_name, main): (&[u8], (i32, i32)),
    names: &[&[u8]],
    others: &mut [Area],
    side: usize,
) {
    in_a_row(main, others, side);
    let corner = placement
        .of(main_name)
        .and_then(|screen| screen.at)
        .unwrap_or((0, 0));
    let mut any = false;
    for (other, name) in others.iter_mut().zip(names) {
        if let Some((x, y)) = placement.of(name).and_then(|screen| screen.at) {
            (other.x, other.y) = (x - corner.0, y - corner.1);
            any = true;
        }
    }
    if any {
        settle(main, others);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDMI: &[u8] = b"HDMI 1";
    const BUILT_IN: &[u8] = b"Built-in";

    fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_placement_is_read_and_written_the_same() {
        let text = "Built-in=0,0,auto,0;HDMI 1=-1920,40,2,90;USB-C 1=auto,1,180";
        let placement = Placement::parse(text.as_bytes()).unwrap();
        let hdmi = placement.of(HDMI).unwrap();
        assert_eq!(hdmi.at, Some((-1920, 40)));
        assert_eq!((hdmi.scale, hdmi.degrees), (Some(2), 90));
        assert_eq!(placement.of(b"USB-C 1").unwrap().at, None);
        let mut out = [0; PLACEMENT_CAPACITY];
        assert_eq!(placement.write(&mut out), Some(text));
        assert_eq!(Placement::parse(b"auto"), Some(Placement::AUTOMATIC));
        assert_eq!(Placement::AUTOMATIC.write(&mut out), Some("auto"));
    }

    #[test]
    fn the_longest_placement_fits() {
        let mut placement = Placement::AUTOMATIC;
        for letter in b'A'..=b'H' {
            assert!(placement.set(PlacedScreen {
                at: Some((-FARTHEST, -FARTHEST)),
                scale: None,
                degrees: 270,
                ..PlacedScreen::named(&[letter; NAME_BYTES]).unwrap()
            }));
        }
        let mut out = [0; PLACEMENT_CAPACITY];
        let text = placement.write(&mut out).unwrap();
        assert_eq!(Placement::parse(text.as_bytes()), Some(placement));
        assert!(placement.forget_first(|screen| screen.name() == [b'C'; NAME_BYTES]));
        assert_eq!(placement.screens().count(), 7);
    }

    #[test]
    fn what_is_not_a_placement_is_refused() {
        for wrong in [
            &b"HDMI 1"[..],
            b"HDMI 1=10",
            b"HDMI 1=10,20,3,0",
            b"HDMI 1=10,20,1,45",
            b"HDMI 1=10,20,1,90,4",
            b"=0,0,1,0",
            b"HDMI 1=99999999,0,1,0",
        ] {
            assert_eq!(Placement::parse(wrong), None);
        }
    }

    #[test]
    fn a_screen_with_nothing_of_its_own_is_forgotten() {
        let mut placement = Placement::parse(b"HDMI 1=5,0,auto,0;USB-C 1=auto,2,0").unwrap();
        assert_eq!(placement.without_places().screens().count(), 1);
        assert!(placement.set(PlacedScreen::named(HDMI).unwrap()));
        assert_eq!(placement.of(HDMI), None);
    }

    #[test]
    fn a_dropped_screen_touches_another_and_lines_up_when_near() {
        let main = area(0, 0, 1280, 800);
        let dropped = snapped(area(1200, 30, 1920, 1080), [main].into_iter(), 64);
        assert_eq!(dropped, area(1280, 0, 1920, 1080));
        let dropped = snapped(area(1500, 300, 1920, 1080), [main].into_iter(), 64);
        assert_eq!(dropped, area(1280, 300, 1920, 1080));
        let beside = area(1280, 0, 1920, 1080);
        let dropped = snapped(area(1300, 10, 800, 600), [main, beside].into_iter(), 0);
        assert!(!dropped.overlaps(&main) && !dropped.overlaps(&beside));
        assert!(dropped.touches(&main) || dropped.touches(&beside));
    }

    #[test]
    fn screens_that_fit_stay_and_a_chain_keeps_its_order() {
        let mut others = [area(3200, 0, 800, 600), area(1280, 0, 1920, 1080)];
        let wanted = others;
        settle((1280, 800), &mut others);
        assert_eq!(others, wanted);
        let mut far = [area(9000, 9000, 800, 600)];
        settle((1280, 800), &mut far);
        assert!(far[0].touches(&Area::sized((1280, 800))));
    }

    #[test]
    fn places_are_measured_from_whichever_screen_is_the_main_one() {
        let placement = Placement::parse(b"Built-in=0,0,auto,0;HDMI 1=1280,0,auto,0").unwrap();
        let mut others = [Area::sized((1920, 1080))];
        place_beside(&placement, (BUILT_IN, (1280, 800)), &[HDMI], &mut others, 1);
        assert_eq!((others[0].x, others[0].y), (1280, 0));
        let mut others = [Area::sized((1280, 800))];
        place_beside(
            &placement,
            (HDMI, (1920, 1080)),
            &[BUILT_IN],
            &mut others,
            0,
        );
        assert_eq!((others[0].x, others[0].y), (-1280, 0));
        let mut row = [Area::sized((800, 600)), Area::sized((640, 480))];
        let automatic = Placement::AUTOMATIC;
        place_beside(&automatic, (HDMI, (1920, 1080)), &[b"A", b"B"], &mut row, 2);
        assert_eq!((row[0].y, row[1].y), (-600, -1080));
    }
}
