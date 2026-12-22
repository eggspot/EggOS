//! The Display and Mouse panes and the Keyboard pane's key repeat rows (D195,
//! docs/ux/displays-mouse-v0.3.md): the display's scale for the next restart, the mouse's
//! buttons, scrolling and pointer speed, and how a held key repeats. Each change is one
//! [`Request`] the program saves, then applies; the window shows the outcome.

use crate::agents_pane::show_line;
use crate::facts::Facts;
use crate::keys::InputChange;
use crate::settings_window::{CAPACITY, Request};
use core::fmt::Write;
use eggos_runtime::errno::Errno;
use eggos_settings_file::InputPreferences;
use eggos_settings_file::placement::{self, Area, PlacedScreen, Placement};
use eggos_toolkit::boxes::{Boxes, PlacedBox};
use eggos_toolkit::geometry::Rect;
use eggos_toolkit::screen_names::ScreenName;
use eggos_toolkit::text::Text;
use eggos_toolkit::theme::Token;
use eggos_toolkit::tree::{Response, WidgetId, WidgetTree};
use eggos_toolkit::widget::{CONTROL_HEIGHT, Horizontal, Kind, Length, Place};

const PADDING: i32 = 16;
const STATUS_LINE: i32 = 316;

const SCALES: [&str; 2] = ["1x", "2x"];
const HANDS: [&str; 2] = ["Right-handed", "Left-handed"];
const SCROLLING: [&str; 2] = ["Traditional", "Natural"];

const SCALE_HINT: &str = "Takes effect at the next restart";
const RESOLUTION_WIDTH: i32 = 160;
const ROTATION_TOP: i32 = 236;
const SCREENS_TOP: i32 = 316;
const SCREENS_ROW: i32 = 40;
const ONE_SCREEN_POINTER_TOP: i32 = 356;
const PICTURE_TOP: i32 = 484;
const PICTURE_HEIGHT: i32 = 132;
const PICTURE_WIDTH: i32 = 432;
const OWN_SCALE_TOP: i32 = 636;
const OWN_ROTATION_TOP: i32 = 676;
const SEVERAL_SCREENS_POINTER_TOP: i32 = 716;
/// `display.others` among the several-screens settings.
pub const OTHERS_KEY: u32 = 2;
const OWN_SCALES: [&str; 3] = ["As the main screen", "1x", "2x"];
const OWN_ROTATIONS: [&str; 4] = [
    "Upright",
    "90° clockwise",
    "Upside down",
    "90° counter-clockwise",
];
const LINE_UP_DIVISOR: i32 = 20;
const ARRANGEMENT_OPTIONS: [&str; 2] = ["Extend", "Mirror"];
const MAIN_OPTIONS: [&str; 3] = ["Automatic", "Built-in", "External"];
const MAIN_WITHOUT_BUILT_IN: [&str; 2] = ["Automatic", "External"];
const MAIN_WITHOUT_EXTERNAL: [&str; 2] = ["Automatic", "Built-in"];
const OTHERS_OPTIONS: [&str; 4] = ["Right of main", "Left of main", "Above main", "Below main"];
const OTHERS_PLACED: [&str; 5] = [
    "Right of main",
    "Left of main",
    "Above main",
    "Below main",
    "As placed below",
];
const PLACED: usize = 4;
const SIDE_WORDS: [&str; 4] = ["Right of it", "Left of it", "Above it", "Below it"];
/// The Display pane's height with one screen and with several (#231).
pub const DISPLAY_PANE_HEIGHTS: (i32, i32) = (468, 828);
const ROTATION_OPTIONS: [&str; 5] = [
    "Automatic",
    "Upright",
    "90° clockwise",
    "Upside down",
    "90° counter-clockwise",
];
const ROTATION_WIDTH: i32 = 160;
const LAYOUT_OPTIONS: [&str; 5] = ["Automatic", "Desktop", "Tablet", "Phone", "TV"];
const AUTOMATIC: &str = "Automatic";
/// The smallest screen the desktop is laid out for, which a size at 2x must not go under.
pub const DESKTOP_MINIMUM: (u32, u32) = (640, 400);
const RESOLUTION_OPTIONS: [&str; 13] = [
    AUTOMATIC,
    "1024 \u{d7} 768",
    "1280 \u{d7} 720",
    "1280 \u{d7} 800",
    "1366 \u{d7} 768",
    "1440 \u{d7} 900",
    "1600 \u{d7} 900",
    "1680 \u{d7} 1050",
    "1920 \u{d7} 1080",
    "1920 \u{d7} 1200",
    "2560 \u{d7} 1440",
    "2560 \u{d7} 1600",
    "3840 \u{d7} 2160",
];
const RESOLUTION_OPTIONS_AT_2X: [&str; 10] = [
    AUTOMATIC,
    "1280 \u{d7} 800",
    "1440 \u{d7} 900",
    "1600 \u{d7} 900",
    "1680 \u{d7} 1050",
    "1920 \u{d7} 1080",
    "1920 \u{d7} 1200",
    "2560 \u{d7} 1440",
    "2560 \u{d7} 1600",
    "3840 \u{d7} 2160",
];
const FIXED_SIZE: &str = "This display's size is set by the computer and cannot be changed.";
const NO_DISK_FOR_RESOLUTION: &str =
    "No disk attached: the resolution cannot be saved for a restart.";
const RESTING: &str = "Automatic uses the display's own size.";
const SMALL_SIZES_LEFT_OUT: &str = "Scale 2x leaves out the smallest sizes. Choose 1x to use them.";
const NO_DISK_FOR_SCALE: &str = "No disk attached: the scale cannot be saved for a restart.";
const NO_DISK: &str = "No disk attached: this choice lasts until power-off.";
const NOT_TAKEN: &str = "Saved for the next boot, but the window server did not take it.";

/// What a pane did with a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// It was not for the pane.
    NotMine,
    /// The pane acted on it, and the program must do this, if anything.
    Done(Option<Request>),
}

fn add(tree: &mut WidgetTree<CAPACITY>, parent: WidgetId, place: Place, kind: Kind) -> WidgetId {
    tree.add(Some(parent), place, kind)
        .expect("the Settings window fits its tree")
}

fn label(
    tree: &mut WidgetTree<CAPACITY>,
    parent: WidgetId,
    x: i32,
    y: i32,
    text: &str,
) -> WidgetId {
    add(
        tree,
        parent,
        Place::at(x, y, Length::Content, Length::Content),
        Kind::label(text, Token::Text),
    )
}

fn from_right(margin: i32, top: i32, width: i32, height: i32) -> Place {
    Place {
        horizontal: Horizontal::Right(margin),
        top,
        width: Length::Px(width),
        height: Length::Px(height),
    }
}

fn show_status(tree: &mut WidgetTree<CAPACITY>, id: WidgetId, text: Option<(&str, Token)>) {
    match text {
        Some((words, ink)) => {
            show_line(tree, id, words, ink);
            tree.set_shown(id, true);
        }
        None => tree.set_shown(id, false),
    }
}

/// A preference's range, as its slider sets it (docs/ux/toolkit-v0.4.md section 2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    /// What an agent calls it, the words of the label before it.
    pub name: &'static str,
    /// The smallest value.
    pub low: u32,
    /// The largest value.
    pub high: u32,
    /// How far a key moves it.
    pub step: u32,
    /// What follows the number: `""`, `" ms"`, `"/s"`.
    pub unit: &'static str,
}

/// The pointer speed's range.
pub const SPEED: Range = Range {
    name: "Pointer speed",
    low: 1,
    high: 10,
    step: 1,
    unit: "",
};
/// The repeat delay's range.
pub const DELAY: Range = Range {
    name: "Repeat delay",
    low: 150,
    high: 2000,
    step: 50,
    unit: " ms",
};
/// The repeat rate's range.
pub const RATE: Range = Range {
    name: "Repeat rate",
    low: 2,
    high: 60,
    step: 1,
    unit: "/s",
};

const SLIDER_WIDTH: i32 = 216;
const TOUCH_CONTROL: i32 = 48;

fn slider(
    tree: &mut WidgetTree<CAPACITY>,
    pane: WidgetId,
    y: i32,
    range: Range,
    value: u32,
) -> WidgetId {
    add(
        tree,
        pane,
        from_right(PADDING, y - 6, SLIDER_WIDTH, CONTROL_HEIGHT),
        Kind::slider(
            range.name,
            range.low as i32,
            range.high as i32,
            range.step as i32,
            value as i32,
            range.unit,
        ),
    )
}

fn halvable(resolution: (u32, u32)) -> bool {
    resolution.0.is_multiple_of(2) && resolution.1.is_multiple_of(2)
}

/// Whether size `size` is offered at scale `scale` (docs/ux/display-resolution-v0.4.md): whole
/// when divided by it and not under [`DESKTOP_MINIMUM`].
pub fn offered(size: (u32, u32), scale: u32) -> bool {
    let scale = scale.max(1);
    size.0.is_multiple_of(scale)
        && size.1.is_multiple_of(scale)
        && size.0 / scale >= DESKTOP_MINIMUM.0
        && size.1 / scale >= DESKTOP_MINIMUM.1
}

fn sizes_offered(scale: u32) -> impl Iterator<Item = (u32, u32)> {
    eggos_settings_file::RESOLUTIONS
        .into_iter()
        .filter(move |size| offered(*size, scale))
}

fn options_for(scale: u32) -> &'static [&'static str] {
    match scale {
        2 => &RESOLUTION_OPTIONS_AT_2X,
        _ => &RESOLUTION_OPTIONS,
    }
}

fn size_at_next_restart(facts: &Facts) -> (u32, u32) {
    facts.resolution_choice.unwrap_or(facts.resolution)
}

/// The resolution line for `facts` (the design's section 3), and whether the user caused it.
pub fn resolution_line(facts: &Facts) -> (Text<96>, bool) {
    let mut text = Text::new();
    if !facts.resolution_changeable {
        let _ = text.write_str(FIXED_SIZE);
        return (text, false);
    }
    if !facts.on_disk {
        let _ = text.write_str(NO_DISK_FOR_RESOLUTION);
        return (text, false);
    }
    if let Some(size) = facts.resolution_choice
        && size != facts.resolution
    {
        let _ = text.write_str("From the next restart the display is ");
        size_text(&mut text, size);
        let _ = text.write_str(".");
        return (text, true);
    }
    let left_out =
        facts.scale == 2 && sizes_offered(2).count() < eggos_settings_file::RESOLUTIONS.len();
    let _ = text.write_str(if left_out {
        SMALL_SIZES_LEFT_OUT
    } else {
        RESTING
    });
    (text, false)
}

fn size_text(text: &mut Text<96>, (width, height): (u32, u32)) {
    let _ = write!(text, "{width} \u{d7} {height}");
}

/// The Display pane's status line for `facts` (section 2.3), and whether it is a result the
/// user caused (drawn in `text` rather than `text.dim`).
pub fn scale_line(facts: &Facts) -> (Text<96>, bool) {
    let device = facts.resolution;
    let next = size_at_next_restart(facts);
    let half = (device.0 / 2, device.1 / 2);
    let next_half = (next.0 / 2, next.1 / 2);
    let mut text = Text::new();
    if facts.scale != 2 && !offered(next, 2) && halvable(device) && facts.on_disk {
        let _ = text.write_str("2x is not available at ");
        size_text(&mut text, next);
        let _ = text.write_str(": choose a larger size first.");
        return (text, false);
    }
    if !halvable(device) {
        let _ = text.write_str("2x is not available: ");
        size_text(&mut text, device);
        let _ = text.write_str(" cannot be halved.");
        return (text, false);
    }
    if !facts.on_disk {
        let _ = text.write_str(NO_DISK_FOR_SCALE);
        return (text, false);
    }
    let caused = facts.scale != facts.scale_in_force;
    match (facts.scale, facts.scale_in_force) {
        (2, 2) => {
            let _ = text.write_str("Drawn like ");
            size_text(&mut text, half);
            let _ = text.write_str(" and doubled to ");
            size_text(&mut text, device);
            let _ = text.write_str(".");
        }
        (2, _) => {
            let _ = text.write_str("From the next restart the desktop looks like ");
            size_text(&mut text, next_half);
            let _ = text.write_str(".");
        }
        (_, 2) => {
            let _ = text.write_str("From the next restart the desktop looks like ");
            size_text(&mut text, next);
            let _ = text.write_str(".");
        }
        _ => {
            let _ = text.write_str("At 2x the desktop looks like ");
            size_text(&mut text, next_half);
            let _ = text.write_str(".");
        }
    }
    (text, caused || next != device)
}

/// The Display pane's several-screens rows (#231): the three labels and dropdowns and the
/// two lines.
#[derive(Debug, Clone, Copy)]
struct ScreenRows {
    arrangement_label: WidgetId,
    arrangement: WidgetId,
    main_label: WidgetId,
    main: WidgetId,
    others_label: WidgetId,
    others: WidgetId,
    first_line: WidgetId,
    second_line: WidgetId,
    picture: WidgetId,
    own_scale_label: WidgetId,
    own_scale: WidgetId,
    own_rotation_label: WidgetId,
    own_rotation: WidgetId,
}

fn is_placed(facts: &Facts) -> bool {
    let placed = |screen: &ScreenName| {
        facts
            .placement
            .of(screen.name.as_str().as_bytes())
            .is_some_and(|own| own.at.is_some())
    };
    facts
        .screens()
        .iter()
        .any(|screen| !screen.main && placed(screen))
}

fn main_index(facts: &Facts) -> usize {
    facts
        .screens()
        .iter()
        .position(|screen| screen.main)
        .unwrap_or(0)
}

/// Where the screens sit on the desktop, in the order of `facts`, the main one's corner at the
/// start: the places the kernel gives them.
fn screen_areas(facts: &Facts) -> alloc::vec::Vec<Area> {
    let screens = facts.screens();
    let main_index = main_index(facts);
    let size = |index: usize| {
        let screen = &screens[index];
        let own = facts.placement.of(screen.name.as_str().as_bytes());
        let (scale, degrees) = match index == main_index {
            true => (
                facts.scale_in_force,
                eggos_settings_file::rotation_degrees(facts.rotation),
            ),
            false => (
                own.and_then(|own| own.scale)
                    .unwrap_or(facts.scale_in_force),
                own.map_or(0, |own| own.degrees),
            ),
        };
        placement::picture_size((screen.width, screen.height), scale, degrees)
    };
    if screens.is_empty() {
        return alloc::vec::Vec::new();
    }
    let others = || (0..screens.len()).filter(|&index| index != main_index);
    let names: alloc::vec::Vec<&[u8]> = others()
        .map(|index| screens[index].name.as_str().as_bytes())
        .collect();
    let mut areas: alloc::vec::Vec<Area> = others().map(|index| Area::sized(size(index))).collect();
    let main = size(main_index);
    placement::place_beside(
        &facts.placement,
        (screens[main_index].name.as_str().as_bytes(), main),
        &names,
        &mut areas,
        facts.screen_settings[2],
    );
    areas.insert(main_index, Area::sized(main));
    areas
}

/// The placement once screen `moved` was dropped with its corner at `corner`: it lines up with
/// the nearest screen, and every connected screen keeps the place it now has.
fn placement_after_move(facts: &Facts, moved: usize, corner: (i32, i32)) -> Option<Placement> {
    let mut areas = screen_areas(facts);
    let near = |value: i32| value.clamp(-placement::FARTHEST, placement::FARTHEST);
    let dropped = Area {
        x: near(corner.0),
        y: near(corner.1),
        ..*areas.get(moved)?
    };
    let main_index = main_index(facts);
    let still = areas
        .iter()
        .enumerate()
        .filter(|&(index, _)| index != moved)
        .map(|(_, area)| *area);
    let pull = areas[main_index].width / LINE_UP_DIVISOR;
    let landed = placement::snapped(dropped, still, pull);
    areas[moved] = landed;
    let main_name = facts.screens()[main_index].name;
    let main_corner = facts
        .placement
        .of(main_name.as_str().as_bytes())
        .and_then(|own| own.at)
        .unwrap_or((0, 0));
    let origin = (
        areas[main_index].x - main_corner.0,
        areas[main_index].y - main_corner.1,
    );
    let mut placement = facts.placement;
    for (screen, area) in facts.screens().iter().zip(&areas) {
        let name = screen.name.as_str().as_bytes();
        let own = match placement.of(name) {
            Some(own) => *own,
            None => PlacedScreen::named(name)?,
        };
        let at = Some((near(area.x - origin.0), near(area.y - origin.1)));
        placement = with_room_for(facts, placement, PlacedScreen { at, ..own })?;
    }
    Some(placement)
}

/// `placement` with what `own` says, forgetting screens that are not connected when it is full.
fn with_room_for(facts: &Facts, mut placement: Placement, own: PlacedScreen) -> Option<Placement> {
    while !placement.set(own) {
        let connected = |name: &[u8]| {
            facts
                .screens()
                .iter()
                .any(|screen| screen.name.as_str().as_bytes() == name)
        };
        if !placement.forget_first(|screen| !connected(screen.name())) {
            return None;
        }
    }
    Some(placement)
}

fn own_words(label: &str, screen: Option<&ScreenName>) -> Text<64> {
    let mut words = Text::<64>::new();
    let _ = match screen {
        Some(screen) => write!(words, "{label} of {}", screen.name.as_str()),
        None => words.write_str(label),
    };
    words
}

/// The `display.main` values the `Main screen` dropdown offers, as its options name them:
/// `Built-in` only with a built-in screen, `External` only with an external one.
fn main_values(facts: &Facts) -> (&'static [&'static str], &'static [usize]) {
    let built_in = facts.screens().iter().any(|screen| screen.built_in);
    let external = facts.screens().iter().any(|screen| !screen.built_in);
    match (built_in, external) {
        (true, false) => (&MAIN_WITHOUT_EXTERNAL, &[0, 1]),
        (false, true) => (&MAIN_WITHOUT_BUILT_IN, &[0, 2]),
        _ => (&MAIN_OPTIONS, &[0, 1, 2]),
    }
}

fn screen_text(text: &mut Text<160>, screen: &ScreenName) {
    let _ = write!(
        text,
        "{} {} \u{d7} {}",
        screen.name.as_str(),
        screen.width,
        screen.height
    );
}

/// The screens lines (displays-multiple-v0.6.md section 3): the first, and the second when
/// there are several screens.
fn screens_lines(facts: &Facts) -> (Text<160>, Text<160>) {
    let mut first = Text::<160>::new();
    let mut second = Text::<160>::new();
    let screens = facts.screens();
    let Some(main) = screens
        .iter()
        .find(|screen| screen.main)
        .or(screens.first())
    else {
        let _ = first.write_str("No screen is connected.");
        return (first, second);
    };
    if !facts.on_disk {
        let _ = first.write_str("No disk attached: the screen settings last until power-off.");
    } else if screens.len() == 1 {
        let _ = first.write_str("One screen: ");
        screen_text(&mut first, main);
        let _ = first.write_str(". Plug in a monitor to use two.");
        return (first, second);
    } else {
        let _ = first.write_str("Main: ");
        screen_text(&mut first, main);
        let _ = first.write_str(", with the panel and new windows.");
    }
    let others: alloc::vec::Vec<_> = screens.iter().filter(|screen| !screen.main).collect();
    let [arrangement, chosen_main, side] = facts.screen_settings;
    let has_built_in = screens.iter().any(|screen| screen.built_in);
    if chosen_main == 1 && !has_built_in {
        let _ = second.write_str("Automatic is in force: there is no built-in screen.");
        return (first, second);
    }
    if chosen_main == 2 && screens.iter().all(|screen| screen.built_in) {
        let _ = second.write_str("Automatic is in force: there is no external screen.");
        return (first, second);
    }
    if arrangement == 1 {
        for (index, other) in others.iter().enumerate() {
            if index > 0 {
                let _ = second.write_str(" and ");
            }
            screen_text(&mut second, other);
        }
        let verb = if others.len() > 1 { "show" } else { "shows" };
        let _ = write!(second, " {verb} the same picture");
        let only = others.first().filter(|_| others.len() == 1);
        match only {
            Some(other) if (other.width, other.height) == (main.width, main.height) => {
                let _ = second.write_str(".");
            }
            Some(other)
                if u64::from(other.width) * u64::from(main.height)
                    == u64::from(main.width) * u64::from(other.height) =>
            {
                let _ = second.write_str(", scaled to its size.");
            }
            Some(_) => {
                let _ = second.write_str(", with black beside it.");
            }
            _ => {
                let _ = second.write_str(".");
            }
        }
        return (first, second);
    }
    let _ = match (is_placed(facts), others.len() > 1) {
        (true, _) => second.write_str("Placed as drawn: "),
        (false, true) => write!(second, "{}, in a row: ", SIDE_WORDS[side.min(3)]),
        (false, false) => write!(second, "{}: ", SIDE_WORDS[side.min(3)]),
    };
    for (index, other) in others.iter().enumerate() {
        if index > 0 {
            let _ = second.write_str(", ");
        }
        screen_text(&mut second, other);
    }
    let _ = second.write_str(".");
    (first, second)
}

const SCREEN_PLACES: [&str; 4] = ["right of main", "left of main", "above main", "below main"];

/// Writes the `Screens` list (#236): a `list` valued with the count, under element `parent`,
/// and one `list-item` a screen, named for it and valued with its size and its place (`main`,
/// `mirroring`, or where it sits from the main screen); nothing with one screen.
pub fn describe_screens(
    facts: &Facts,
    parent: u32,
    tree: &mut eggos_toolkit::elements::TreeWriter<'_>,
) {
    use eggos_toolkit::elements::{Bounds, Element, Role};
    use eggos_toolkit::tree::EXTRA_ELEMENTS;
    let screens = facts.screens();
    if screens.len() < 2 {
        return;
    }
    let nowhere = Bounds::new(0, 0, 0, 0);
    let mut count = Text::<32>::new();
    let _ = write!(count, "{} screens", screens.len());
    let list = Element::new(EXTRA_ELEMENTS, parent, Role::List, nowhere)
        .named(b"Screens")
        .valued(count.as_str().as_bytes());
    if !tree.push(&list) {
        return;
    }
    let [arrangement, _, side] = facts.screen_settings;
    let areas = screen_areas(facts);
    let placed = is_placed(facts);
    for (index, screen) in screens.iter().enumerate() {
        let mut value = Text::<64>::new();
        let _ = write!(value, "{} \u{d7} {}, ", screen.width, screen.height);
        let _ = match (screen.main, arrangement) {
            (true, _) => value.write_str("main"),
            (false, 1) => value.write_str("mirroring"),
            (false, _) if placed => {
                write!(value, "at {},{} from main", areas[index].x, areas[index].y)
            }
            (false, _) => value.write_str(SCREEN_PLACES[side.min(3)]),
        };
        let id = EXTRA_ELEMENTS + 1 + index as u32;
        let item = Element::new(id, EXTRA_ELEMENTS, Role::ListItem, nowhere)
            .named(screen.name.as_str().as_bytes())
            .valued(value.as_str().as_bytes());
        if !tree.push(&item) {
            return;
        }
    }
}

/// The Display pane's height on a desktop page with `facts`' screens (#231).
pub fn display_pane_height(facts: &Facts) -> i32 {
    match facts.screens().len() > 1 {
        true => DISPLAY_PANE_HEIGHTS.1,
        false => DISPLAY_PANE_HEIGHTS.0,
    }
}

/// The Display pane's widgets.
#[derive(Debug)]
pub struct DisplayPane {
    labels: [WidgetId; 7],
    screens: ScreenRows,
    narrow: Option<i32>,
    layout: WidgetId,
    layout_status: WidgetId,
    resolution: WidgetId,
    choice: WidgetId,
    resolution_status: WidgetId,
    scales: WidgetId,
    status: WidgetId,
    rotation: WidgetId,
    rotation_status: WidgetId,
}

impl DisplayPane {
    /// The control that sets `key` on this pane, for a lock (D666).
    pub fn control(&self, key: crate::keys::Key) -> Option<WidgetId> {
        use crate::keys::Key;
        match key {
            Key::DisplayScale => Some(self.scales),
            Key::DisplayResolution => Some(self.choice),
            Key::DisplayRotation => Some(self.rotation),
            Key::DisplayArrangement => Some(self.screens.arrangement),
            Key::DisplayMain => Some(self.screens.main),
            Key::DisplayOthers => Some(self.screens.others),
            Key::DisplayPlacement => Some(self.screens.picture),
            _ => None,
        }
    }

    /// The other controls that change the setting `key`.
    pub fn further_controls(&self, key: crate::keys::Key) -> [Option<WidgetId>; 2] {
        match key {
            crate::keys::Key::DisplayPlacement => [
                Some(self.screens.own_scale),
                Some(self.screens.own_rotation),
            ],
            _ => [None; 2],
        }
    }

    /// Builds the pane's rows in `pane` under its heading, showing `facts`.
    pub fn build(tree: &mut WidgetTree<CAPACITY>, pane: WidgetId, facts: &Facts) -> Self {
        let resolution_label = label(tree, pane, PADDING, 76, "Resolution");
        let resolution = add(
            tree,
            pane,
            Place::right(PADDING, 76),
            Kind::label("", Token::Text),
        );
        let choice = add(
            tree,
            pane,
            from_right(PADDING, 70, RESOLUTION_WIDTH, CONTROL_HEIGHT),
            Kind::dropdown("Resolution", &RESOLUTION_OPTIONS, 0),
        );
        let resolution_status = label(tree, pane, PADDING, 116, "");
        let scale_label = label(tree, pane, PADDING, 156, "Scale");
        let radios = Kind::radios(&SCALES, 0, true);
        let radios_width = radios.content_size().0;
        let scales = add(tree, pane, Place::right(PADDING, 150), radios);
        let hint = add(
            tree,
            pane,
            Place::right(PADDING + radios_width + PADDING, 156),
            Kind::label(SCALE_HINT, Token::TextDim),
        );
        let status = label(tree, pane, PADDING, 196, "");
        let rotation_label = label(tree, pane, PADDING, ROTATION_TOP, "Rotation");
        let rotation = add(
            tree,
            pane,
            from_right(PADDING, ROTATION_TOP - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
            Kind::dropdown("Rotation", &ROTATION_OPTIONS, 0),
        );
        let rotation_status = label(tree, pane, PADDING, ROTATION_TOP + 40, "");
        let row = |index: i32| SCREENS_TOP + index * SCREENS_ROW;
        let arrangement_label = label(tree, pane, PADDING, row(0), "Arrangement");
        let arrangement = add(
            tree,
            pane,
            from_right(PADDING, row(0) - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
            Kind::dropdown("Arrangement", &ARRANGEMENT_OPTIONS, 0),
        );
        let main_label = label(tree, pane, PADDING, row(1), "Main screen");
        let main = add(
            tree,
            pane,
            from_right(PADDING, row(1) - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
            Kind::dropdown("Main screen", &MAIN_OPTIONS, 0),
        );
        let others_label = label(tree, pane, PADDING, row(2), "Other screens");
        let others = add(
            tree,
            pane,
            from_right(PADDING, row(2) - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
            Kind::dropdown("Other screens", &OTHERS_OPTIONS, 0),
        );
        let first_line = label(tree, pane, PADDING, row(3), "");
        let second_line = label(tree, pane, PADDING, row(3) + 20, "");
        let picture = add(
            tree,
            pane,
            Place::at(
                PADDING,
                PICTURE_TOP,
                Length::Px(PICTURE_WIDTH),
                Length::Px(PICTURE_HEIGHT),
            ),
            Kind::Boxes(Boxes::new("Screen positions")),
        );
        let own_scale_label = label(tree, pane, PADDING, OWN_SCALE_TOP, "");
        let own_scale = add(
            tree,
            pane,
            from_right(PADDING, OWN_SCALE_TOP - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
            Kind::dropdown("Scale of the chosen screen", &OWN_SCALES, 0),
        );
        let own_rotation_label = label(tree, pane, PADDING, OWN_ROTATION_TOP, "");
        let own_rotation = add(
            tree,
            pane,
            from_right(
                PADDING,
                OWN_ROTATION_TOP - 6,
                ROTATION_WIDTH,
                CONTROL_HEIGHT,
            ),
            Kind::dropdown("Rotation of the chosen screen", &OWN_ROTATIONS, 0),
        );
        let screens = ScreenRows {
            arrangement_label,
            arrangement,
            main_label,
            main,
            others_label,
            others,
            first_line,
            second_line,
            picture,
            own_scale_label,
            own_scale,
            own_rotation_label,
            own_rotation,
        };
        let pointer_top = ONE_SCREEN_POINTER_TOP;
        let pointer_label = label(tree, pane, PADDING, pointer_top, "Pointer");
        let pointer = add(
            tree,
            pane,
            Place::right(PADDING, pointer_top),
            Kind::label("Software", Token::Text),
        );
        let layout_top = pointer_top + 40;
        let layout_label = label(tree, pane, PADDING, layout_top, "Layout");
        let layout = add(
            tree,
            pane,
            from_right(PADDING, layout_top - 6, RESOLUTION_WIDTH, CONTROL_HEIGHT),
            Kind::dropdown("Layout", &LAYOUT_OPTIONS, 0),
        );
        let layout_status = label(tree, pane, PADDING, layout_top + 40, "");
        let display = Self {
            screens,
            labels: [
                resolution_label,
                scale_label,
                hint,
                rotation_label,
                pointer_label,
                pointer,
                layout_label,
            ],
            narrow: None,
            layout,
            layout_status,
            resolution,
            choice,
            resolution_status,
            scales,
            status,
            rotation,
            rotation_status,
        };
        display.place_screen_rows(tree, facts);
        display.show(tree, facts);
        display
    }

    fn several_screens(facts: &Facts) -> bool {
        facts.screens().len() > 1
    }

    /// Places the several-screens rows and the rows under them for `facts`' screens: the
    /// rows shown with several screens, one line in their place with one (#231).
    fn place_screen_rows(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        let several = Self::several_screens(facts);
        let rows = self.screens;
        for widget in [
            rows.arrangement_label,
            rows.arrangement,
            rows.main_label,
            rows.main,
            rows.others_label,
            rows.others,
            rows.second_line,
            rows.picture,
            rows.own_scale_label,
            rows.own_scale,
            rows.own_rotation_label,
            rows.own_rotation,
        ] {
            tree.set_shown(widget, several);
        }
        let [_, _, _, _, pointer_label, pointer, layout] = self.labels;
        let line = |y: i32| Place::at(PADDING, y, Length::Content, Length::Content);
        match self.narrow {
            None => {
                let row = |index: i32| SCREENS_TOP + index * SCREENS_ROW;
                tree.set_place(rows.arrangement_label, line(row(0)));
                tree.set_place(
                    rows.arrangement,
                    from_right(PADDING, row(0) - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
                );
                tree.set_place(rows.main_label, line(row(1)));
                tree.set_place(
                    rows.main,
                    from_right(PADDING, row(1) - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
                );
                tree.set_place(rows.others_label, line(row(2)));
                tree.set_place(
                    rows.others,
                    from_right(PADDING, row(2) - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
                );
                let sized = |y: i32| {
                    Place::at(
                        PADDING,
                        y,
                        Length::Px(PICTURE_WIDTH),
                        Length::Px(PICTURE_HEIGHT),
                    )
                };
                let chooser = |y: i32| from_right(PADDING, y - 6, ROTATION_WIDTH, CONTROL_HEIGHT);
                tree.set_place(rows.picture, sized(PICTURE_TOP));
                tree.set_place(rows.own_scale_label, line(OWN_SCALE_TOP));
                tree.set_place(rows.own_scale, chooser(OWN_SCALE_TOP));
                tree.set_place(rows.own_rotation_label, line(OWN_ROTATION_TOP));
                tree.set_place(rows.own_rotation, chooser(OWN_ROTATION_TOP));
                let (first_top, pointer_top) = match several {
                    true => (row(3), SEVERAL_SCREENS_POINTER_TOP),
                    false => (SCREENS_TOP, ONE_SCREEN_POINTER_TOP),
                };
                tree.set_place(rows.first_line, line(first_top));
                tree.set_place(rows.second_line, line(first_top + 20));
                tree.set_place(pointer_label, line(pointer_top));
                tree.set_place(pointer, Place::right(PADDING, pointer_top));
                let layout_top = pointer_top + 40;
                tree.set_place(layout, line(layout_top));
                tree.set_place(
                    self.layout,
                    from_right(PADDING, layout_top - 6, RESOLUTION_WIDTH, CONTROL_HEIGHT),
                );
                tree.set_place(self.layout_status, line(layout_top + 40));
            }
            Some(c) => {
                let control =
                    |y: i32| Place::at(PADDING, y, Length::Px(c), Length::Px(TOUCH_CONTROL));
                tree.set_place(rows.arrangement_label, line(416));
                tree.set_place(rows.arrangement, control(440));
                tree.set_place(rows.main_label, line(500));
                tree.set_place(rows.main, control(524));
                tree.set_place(rows.others_label, line(584));
                tree.set_place(rows.others, control(608));
                tree.set_place(
                    rows.picture,
                    Place::at(PADDING, 716, Length::Px(c), Length::Px(PICTURE_HEIGHT)),
                );
                tree.set_place(rows.own_scale_label, line(868));
                tree.set_place(rows.own_scale, control(892));
                tree.set_place(rows.own_rotation_label, line(952));
                tree.set_place(rows.own_rotation, control(976));
                let (first_top, pointer_top) = match several {
                    true => (668, 1044),
                    false => (416, 456),
                };
                tree.set_place(rows.first_line, line(first_top));
                tree.set_place(rows.second_line, line(first_top + 20));
                tree.set_place(pointer_label, line(pointer_top));
                tree.set_place(pointer, Place::right(PADDING, pointer_top));
                tree.set_place(layout, line(pointer_top + 40));
                tree.set_place(self.layout, control(pointer_top + 64));
                tree.set_place(self.layout_status, line(pointer_top + 124));
            }
        }
    }

    /// The pane's height for `facts`' screens, on a narrow page or a desktop one.
    pub fn height(&self, facts: &Facts) -> i32 {
        match self.narrow {
            Some(_) => Self::narrow_height(facts),
            None => display_pane_height(facts),
        }
    }

    /// The pane's height on a narrow page with `facts`' screens.
    fn narrow_height(facts: &Facts) -> i32 {
        match Self::several_screens(facts) {
            true => 1200,
            false => 612,
        }
    }

    fn show_screens(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        let rows = self.screens;
        let [arrangement, chosen_main, side] = facts.screen_settings;
        tree.set_selected(rows.arrangement, arrangement.min(1));
        let placed = is_placed(facts);
        tree.change(rows.others, |kind| {
            if let Kind::Dropdown(dropdown) = kind {
                dropdown.options = match placed {
                    true => &OTHERS_PLACED,
                    false => &OTHERS_OPTIONS,
                };
                dropdown.selected = dropdown.selected.min(dropdown.options.len() - 1);
            }
        });
        tree.set_selected(rows.others, if placed { PLACED } else { side.min(3) });
        tree.set_enabled(rows.others, arrangement == 0);
        let (options, values) = main_values(facts);
        tree.change(rows.main, |kind| {
            if let Kind::Dropdown(dropdown) = kind {
                dropdown.options = options;
            }
        });
        let shown = values
            .iter()
            .position(|&value| value == chosen_main)
            .unwrap_or(0);
        tree.set_selected(rows.main, shown);
        self.show_picture(tree, facts);
        let (first, second) = screens_lines(facts);
        show_status(
            tree,
            rows.first_line,
            Some((first.as_str(), Token::TextDim)),
        );
        show_status(
            tree,
            rows.second_line,
            Some((second.as_str(), Token::TextDim)),
        );
    }

    fn show_picture(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        let main = main_index(facts);
        let mirrored = facts.screen_settings[0] == 1;
        let boxes: alloc::vec::Vec<PlacedBox> = facts
            .screens()
            .iter()
            .zip(screen_areas(facts))
            .map(|(screen, area)| PlacedBox {
                label: screen.name,
                place: Rect::new(area.x, area.y, area.width, area.height),
            })
            .collect();
        let untouched = tree
            .kind(self.screens.picture)
            .is_some_and(|kind| matches!(kind, Kind::Boxes(held) if held.boxes().is_empty()));
        tree.show_boxes(self.screens.picture, &boxes, main);
        if untouched && boxes.len() > 1 {
            tree.set_selected(self.screens.picture, usize::from(main == 0));
        }
        tree.set_enabled(self.screens.picture, !mirrored);
        self.show_own(tree, facts);
    }

    fn chosen_screen(&self, tree: &WidgetTree<CAPACITY>) -> usize {
        tree.selected(self.screens.picture).unwrap_or(0)
    }

    /// The scale and rotation of the screen chosen in the picture; the main screen's are the
    /// pane's own rows above.
    fn show_own(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        let rows = self.screens;
        let chosen = self.chosen_screen(tree);
        let screen = facts.screens().get(chosen);
        let own = screen.and_then(|screen| facts.placement.of(screen.name.as_str().as_bytes()));
        let is_main = chosen == main_index(facts);
        let mirrored = facts.screen_settings[0] == 1;
        tree.set_text(rows.own_scale_label, own_words("Scale", screen).as_str());
        tree.set_text(
            rows.own_rotation_label,
            own_words("Rotation", screen).as_str(),
        );
        let (scale, degrees) = match is_main {
            true => (
                facts.scale_in_force as usize,
                eggos_settings_file::rotation_degrees(facts.rotation),
            ),
            false => (
                own.and_then(|own| own.scale).unwrap_or(0) as usize,
                own.map_or(0, |own| own.degrees),
            ),
        };
        tree.set_selected(rows.own_scale, scale.min(OWN_SCALES.len() - 1));
        tree.set_selected(rows.own_rotation, (degrees / 90) as usize);
        tree.set_enabled(rows.own_scale, !is_main && !mirrored);
        tree.set_enabled(rows.own_rotation, !is_main);
    }

    fn own_change(
        &self,
        tree: &WidgetTree<CAPACITY>,
        facts: &Facts,
        change: impl FnOnce(PlacedScreen) -> PlacedScreen,
    ) -> Option<Request> {
        let screen = facts.screens().get(self.chosen_screen(tree))?;
        let name = screen.name.as_str().as_bytes();
        let own = match facts.placement.of(name) {
            Some(own) => *own,
            None => PlacedScreen::named(name)?,
        };
        with_room_for(facts, facts.placement, change(own))
            .filter(|placement| *placement != facts.placement)
            .map(Request::SetScreenPlacement)
    }

    /// What a response of the screens' picture or of the chosen screen's rows asks for (#236);
    /// `None` when the response is another widget's.
    pub fn respond_to_picture(
        &self,
        tree: &mut WidgetTree<CAPACITY>,
        response: Response,
        facts: &Facts,
    ) -> Option<Option<Request>> {
        let rows = self.screens;
        match response {
            Response::Chosen(id, _) if id == rows.picture => {
                self.show_own(tree, facts);
                Some(None)
            }
            Response::Moved(id, index, corner) if id == rows.picture => Some(
                placement_after_move(facts, index, corner)
                    .filter(|placement| *placement != facts.placement)
                    .map(Request::SetScreenPlacement),
            ),
            Response::Chosen(id, choice) if id == rows.own_scale => {
                let scale = (choice > 0).then_some(choice as u32);
                Some(self.own_change(tree, facts, |own| PlacedScreen { scale, ..own }))
            }
            Response::Chosen(id, choice) if id == rows.own_rotation => {
                let degrees = choice.min(3) as u32 * 90;
                Some(self.own_change(tree, facts, |own| PlacedScreen { degrees, ..own }))
            }
            _ => None,
        }
    }

    /// The screens changed (#231): the rows show or hide and move, and say what is on the
    /// screens now.
    pub fn screens_changed(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        self.place_screen_rows(tree, facts);
        self.show_screens(tree, facts);
    }

    /// How choosing a several-screens setting went: saved, then applied (the design's section
    /// 2).
    pub fn screens_saved(
        &self,
        tree: &mut WidgetTree<CAPACITY>,
        facts: &Facts,
        saved: Result<(), Errno>,
        applied: Result<(), Errno>,
    ) {
        self.show_screens(tree, facts);
        let refusal = match (saved, applied) {
            (Err(Errno::EPERM | Errno::EACCES), _) => {
                "Not allowed: this user may not arrange the screens."
            }
            (Err(_), _) => "No disk attached: the screen settings could not be saved.",
            (Ok(()), Err(_)) => "Saved for the next boot, but the window server did not take it.",
            (Ok(()), Ok(())) => return,
        };
        show_status(tree, self.screens.first_line, Some((refusal, Token::Text)));
    }

    /// Moves the pane to one column `content` wide on a narrow page (display-rotation-v0.5.md
    /// section 5's phone places, R2 for the rows above them), or back to the desktop's; returns
    /// the narrow pane's height.
    pub fn reflow(
        &mut self,
        tree: &mut WidgetTree<CAPACITY>,
        content: Option<i32>,
        facts: &Facts,
    ) -> i32 {
        self.narrow = content;
        let [resolution, scale, hint, rotation, _, _, _] = self.labels;
        let line = |y: i32| Place::at(PADDING, y, Length::Content, Length::Content);
        let height = match content {
            None => {
                tree.set_place(resolution, line(76));
                tree.set_place(
                    self.choice,
                    from_right(PADDING, 70, RESOLUTION_WIDTH, CONTROL_HEIGHT),
                );
                tree.set_place(self.resolution_status, line(116));
                tree.set_place(scale, line(156));
                tree.set_place(self.scales, Place::right(PADDING, 150));
                let radios_width = tree.rect(self.scales).map_or(0, |rect| rect.width);
                tree.set_place(hint, Place::right(PADDING + radios_width + PADDING, 156));
                tree.set_place(self.status, line(196));
                tree.set_place(rotation, line(ROTATION_TOP));
                tree.set_place(
                    self.rotation,
                    from_right(PADDING, ROTATION_TOP - 6, ROTATION_WIDTH, CONTROL_HEIGHT),
                );
                tree.set_place(self.rotation_status, line(ROTATION_TOP + 40));
                0
            }
            Some(c) => {
                let control =
                    |y: i32| Place::at(PADDING, y, Length::Px(c), Length::Px(TOUCH_CONTROL));
                tree.set_place(resolution, line(64));
                tree.set_place(self.choice, control(88));
                tree.set_place(self.resolution_status, line(144));
                tree.set_place(scale, line(176));
                tree.set_place(
                    self.scales,
                    Place::at(PADDING, 200, Length::Content, Length::Content),
                );
                tree.set_place(hint, line(232));
                tree.set_place(self.status, line(256));
                tree.set_place(rotation, line(296));
                tree.set_place(self.rotation, control(320));
                tree.set_place(self.rotation_status, line(380));
                Self::narrow_height(facts)
            }
        };
        self.place_screen_rows(tree, facts);
        self.show_resolution(tree, facts);
        height
    }

    /// Shows `facts`: the device's size, the saved scale, the state line.
    pub fn show(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        let mut size = Text::<96>::new();
        size_text(&mut size, facts.resolution);
        tree.set_text(self.resolution, size.as_str());
        self.show_resolution(tree, facts);
        let next = size_at_next_restart(facts);
        let choosable =
            facts.on_disk && halvable(facts.resolution) && (facts.scale == 2 || offered(next, 2));
        let shown = match choosable {
            true => facts.scale,
            false => facts.scale_in_force,
        };
        tree.set_selected(self.scales, usize::from(shown == 2));
        tree.set_enabled(self.scales, choosable);
        let (line, caused) = scale_line(facts);
        let ink = match caused {
            true => Token::Text,
            false => Token::TextDim,
        };
        show_status(tree, self.status, Some((line.as_str(), ink)));
        self.show_rotation(tree, facts);
        self.show_screens(tree, facts);
        self.show_layout(tree, facts);
    }

    fn show_rotation(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        tree.set_selected(
            self.rotation,
            facts.rotation.min(ROTATION_OPTIONS.len() - 1),
        );
        let line = match (facts.on_disk, facts.rotation) {
            (false, _) => "No disk attached: the rotation lasts until power-off.",
            (_, 0) => {
                "Automatic follows the device's orientation; with no sensor it stays upright."
            }
            (_, 1) => "The screen is upright.",
            (_, 2) => "The screen is turned 90° clockwise.",
            (_, 3) => "The screen is upside down.",
            _ => "The screen is turned 90° counter-clockwise.",
        };
        show_status(tree, self.rotation_status, Some((line, Token::TextDim)));
    }

    /// How choosing a rotation went: saved, then applied (the design's section 3).
    pub fn rotation_saved(
        &self,
        tree: &mut WidgetTree<CAPACITY>,
        facts: &Facts,
        saved: Result<(), Errno>,
        applied: Result<(), Errno>,
    ) {
        self.show_rotation(tree, facts);
        let refusal = match (saved, applied) {
            (Err(Errno::EPERM | Errno::EACCES), _) => {
                "Not allowed: this user may not turn the screen."
            }
            (Err(_), _) => "No disk attached: the rotation could not be saved.",
            (Ok(()), Err(Errno::ENOMEM)) => {
                "Saved, but there is not enough memory to turn the screen now."
            }
            (Ok(()), Err(_)) => "Saved for the next boot, but the window server did not take it.",
            (Ok(()), Ok(())) => return,
        };
        show_status(tree, self.rotation_status, Some((refusal, Token::Text)));
    }

    fn show_layout(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        tree.set_selected(
            self.layout,
            facts.form_setting.min(LAYOUT_OPTIONS.len() - 1),
        );
        let shown = crate::facts::FORMS_IN_USE
            .get(facts.form_in_use)
            .copied()
            .unwrap_or("desktop");
        let mut line = Text::<96>::new();
        let _ = write!(line, "Now: {shown}.");
        let ink = match facts.form_setting {
            0 => Token::TextDim,
            setting if crate::facts::FORM_SETTINGS[setting.min(4)] == shown => Token::TextDim,
            _ => Token::Text,
        };
        show_status(tree, self.layout_status, Some((line.as_str(), ink)));
    }

    /// How setting `shell.form` went: the form now shown, or why it did not change (D303).
    pub fn layout_saved(
        &self,
        tree: &mut WidgetTree<CAPACITY>,
        facts: &Facts,
        saved: Result<(), Errno>,
    ) {
        self.show_layout(tree, facts);
        let refusal = match saved {
            Ok(()) => return,
            Err(Errno::EPERM | Errno::EACCES) => "Not allowed: this user may not set the layout.",
            Err(_) => "The layout could not be saved.",
        };
        show_status(tree, self.layout_status, Some((refusal, Token::Text)));
    }

    fn show_resolution(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        let changeable = facts.resolution_changeable;
        tree.set_shown(self.choice, changeable);
        let size_right = match changeable {
            true => PADDING + RESOLUTION_WIDTH + PADDING,
            false => PADDING,
        };
        let size_right = match self.narrow {
            Some(_) => PADDING,
            None => size_right,
        };
        let size_top = if self.narrow.is_some() { 64 } else { 76 };
        tree.set_place(self.resolution, Place::right(size_right, size_top));
        let scale = facts.scale.max(1);
        let options = options_for(scale);
        tree.change(self.choice, |kind| {
            if let Kind::Dropdown(dropdown) = kind {
                dropdown.options = options;
            }
        });
        let selected = match facts.resolution_choice {
            Some(size) if offered(size, scale) => sizes_offered(scale)
                .position(|offered| offered == size)
                .map_or(0, |index| index + 1),
            _ => 0,
        };
        tree.set_selected(self.choice, selected);
        tree.set_enabled(self.choice, facts.on_disk);
        let (line, caused) = resolution_line(facts);
        let ink = match caused {
            true => Token::Text,
            false => Token::TextDim,
        };
        show_status(tree, self.resolution_status, Some((line.as_str(), ink)));
    }

    /// How saving the size went: `facts` hold the saved size when it worked.
    pub fn resolution_saved(
        &self,
        tree: &mut WidgetTree<CAPACITY>,
        facts: &Facts,
        saved: Result<(), Errno>,
    ) {
        self.show(tree, facts);
        let refusal = match saved {
            Ok(()) => return,
            Err(Errno::EPERM | Errno::EACCES) => {
                "Not allowed: this user may not set the resolution."
            }
            Err(Errno::EINVAL) => "This size cannot be used with the scale chosen below.",
            Err(_) => "No disk attached: the resolution could not be saved.",
        };
        show_status(tree, self.resolution_status, Some((refusal, Token::Text)));
    }

    /// How saving the scale went: `facts` hold the saved scale when it worked.
    pub fn saved(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts, saved: Result<(), Errno>) {
        self.show(tree, facts);
        let refusal = match saved {
            Ok(()) => return,
            Err(Errno::EPERM | Errno::EACCES) => "Not allowed: this user may not set the scale.",
            Err(_) => "No disk attached: the scale could not be saved.",
        };
        show_status(tree, self.status, Some((refusal, Token::Text)));
    }

    /// The device's size as shown.
    pub fn resolution_shown<'a>(&self, tree: &'a WidgetTree<CAPACITY>) -> Option<&'a str> {
        tree.text_of(self.resolution)
    }

    /// The radios' selection and the state line, for tests.
    pub fn state<'a>(&self, tree: &'a WidgetTree<CAPACITY>) -> (Option<usize>, Option<&'a str>) {
        (tree.selected(self.scales), tree.text_of(self.status))
    }

    /// Acts on a response.
    pub fn respond(&self, response: Response, facts: &Facts) -> Reply {
        match response {
            Response::Chosen(id, choice) if id == self.scales => {
                let scale = if choice == 1 { 2 } else { 1 };
                Reply::Done((scale != facts.scale).then_some(Request::SetDisplayScale(scale)))
            }
            Response::Chosen(id, choice) if id == self.rotation => Reply::Done(
                (choice != facts.rotation).then_some(Request::SetDisplayRotation(choice)),
            ),
            Response::Chosen(id, choice) if id == self.screens.arrangement => Reply::Done(
                (choice != facts.screen_settings[0])
                    .then_some(Request::SetDisplayScreens(0, choice)),
            ),
            Response::Chosen(id, choice) if id == self.screens.main => {
                let (_, values) = main_values(facts);
                let value = values.get(choice).copied().unwrap_or(0);
                Reply::Done(
                    (value != facts.screen_settings[1])
                        .then_some(Request::SetDisplayScreens(1, value)),
                )
            }
            Response::Chosen(id, choice) if id == self.screens.others => Reply::Done(
                (choice < PLACED && (choice != facts.screen_settings[2] || is_placed(facts)))
                    .then_some(Request::SetDisplayScreens(OTHERS_KEY, choice)),
            ),
            Response::Chosen(id, choice) if id == self.layout => {
                Reply::Done((choice != facts.form_setting).then_some(Request::SetShellForm(choice)))
            }
            Response::Chosen(id, choice) if id == self.choice => {
                let size = match choice {
                    0 => None,
                    index => sizes_offered(facts.scale.max(1)).nth(index - 1),
                };
                Reply::Done(
                    (size != facts.resolution_choice)
                        .then_some(Request::SetDisplayResolution(size)),
                )
            }
            _ => Reply::NotMine,
        }
    }
}

/// The Mouse pane's widgets and the Keyboard pane's repeat rows.
#[derive(Debug)]
pub struct InputPanes {
    labels: [WidgetId; 5],
    hands: WidgetId,
    scrolling: WidgetId,
    speed: WidgetId,
    mouse_status: WidgetId,
    delay: WidgetId,
    rate: WidgetId,
    keyboard_status: WidgetId,
}

impl InputPanes {
    /// The control that sets `key` on the Mouse or Keyboard pane, for a lock (D666).
    pub fn control(&self, key: crate::keys::Key) -> Option<WidgetId> {
        use crate::keys::Key;
        match key {
            Key::MouseButtons => Some(self.hands),
            Key::MouseScrolling => Some(self.scrolling),
            Key::MouseSpeed => Some(self.speed),
            Key::KeyboardRepeatDelay => Some(self.delay),
            Key::KeyboardRepeatRate => Some(self.rate),
            _ => None,
        }
    }

    /// Builds the Mouse pane's rows in `mouse` and the repeat rows in `keyboard`, whose status
    /// line is `keyboard_status`, showing `input`.
    pub fn build(
        tree: &mut WidgetTree<CAPACITY>,
        mouse: WidgetId,
        keyboard: WidgetId,
        keyboard_status: WidgetId,
        input: InputPreferences,
    ) -> Self {
        let buttons_label = label(tree, mouse, PADDING, 76, "Buttons");
        let hands = add(
            tree,
            mouse,
            Place::right(PADDING, 70),
            Kind::radios(&HANDS, 0, true),
        );
        let scrolling_label = label(tree, mouse, PADDING, 116, "Scrolling");
        let scrolling = add(
            tree,
            mouse,
            Place::right(PADDING, 110),
            Kind::radios(&SCROLLING, 0, true),
        );
        let speed_label = label(tree, mouse, PADDING, 156, "Pointer speed");
        let speed = slider(tree, mouse, 156, SPEED, input.pointer_speed);
        let mouse_status = label(tree, mouse, PADDING, STATUS_LINE, "");
        let delay_label = label(tree, keyboard, 240, 188, "Repeat delay");
        let delay = slider(tree, keyboard, 188, DELAY, input.repeat_delay_ms);
        let rate_label = label(tree, keyboard, 240, 228, "Repeat rate");
        let rate = slider(tree, keyboard, 228, RATE, input.repeat_rate);
        let panes = Self {
            labels: [
                buttons_label,
                scrolling_label,
                speed_label,
                delay_label,
                rate_label,
            ],
            hands,
            scrolling,
            speed,
            mouse_status,
            delay,
            rate,
            keyboard_status,
        };
        panes.show(tree, input);
        tree.set_shown(mouse_status, false);
        panes
    }

    /// Moves the Mouse pane's rows, and the Keyboard pane's repeat rows from `keyboard_top`, to
    /// one column `content` wide on a narrow page (settings-forms-v0.5.md 2, R2: each label
    /// over its control, controls 48 tall, blocks 80 apart), or back to the desktop's.
    /// Returns the Mouse pane's height and the Keyboard pane's bottom.
    pub fn reflow(
        &self,
        tree: &mut WidgetTree<CAPACITY>,
        content: Option<i32>,
        keyboard_top: i32,
    ) -> (i32, i32) {
        let [buttons, scrolling, speed, delay, rate] = self.labels;
        let line = |x: i32, y: i32| Place::at(x, y, Length::Content, Length::Content);
        let Some(c) = content else {
            tree.set_place(buttons, line(PADDING, 76));
            tree.set_place(self.hands, Place::right(PADDING, 70));
            tree.set_place(scrolling, line(PADDING, 116));
            tree.set_place(self.scrolling, Place::right(PADDING, 110));
            tree.set_place(speed, line(PADDING, 156));
            tree.set_place(
                self.speed,
                from_right(PADDING, 150, SLIDER_WIDTH, CONTROL_HEIGHT),
            );
            tree.set_place(self.mouse_status, line(PADDING, STATUS_LINE));
            tree.set_place(delay, line(240, 188));
            tree.set_place(
                self.delay,
                from_right(PADDING, 182, SLIDER_WIDTH, CONTROL_HEIGHT),
            );
            tree.set_place(rate, line(240, 228));
            tree.set_place(
                self.rate,
                from_right(PADDING, 222, SLIDER_WIDTH, CONTROL_HEIGHT),
            );
            return (0, 0);
        };
        let control = |y: i32| Place::at(PADDING, y, Length::Px(c), Length::Px(TOUCH_CONTROL));
        let radios = |y: i32| Place::at(PADDING, y, Length::Content, Length::Content);
        tree.set_place(buttons, line(PADDING, 64));
        tree.set_place(self.hands, radios(88));
        tree.set_place(scrolling, line(PADDING, 144));
        tree.set_place(self.scrolling, radios(168));
        tree.set_place(speed, line(PADDING, 224));
        tree.set_place(self.speed, control(248));
        tree.set_place(self.mouse_status, line(PADDING, 308));
        tree.set_place(delay, line(PADDING, keyboard_top));
        tree.set_place(self.delay, control(keyboard_top + 24));
        tree.set_place(rate, line(PADDING, keyboard_top + 80));
        tree.set_place(self.rate, control(keyboard_top + 104));
        (344, keyboard_top + 104 + TOUCH_CONTROL)
    }

    /// Shows `input` in the controls.
    pub fn show(&self, tree: &mut WidgetTree<CAPACITY>, input: InputPreferences) {
        tree.set_selected(self.hands, usize::from(input.left_handed));
        tree.set_selected(self.scrolling, usize::from(input.natural_scrolling));
        tree.set_value(self.speed, input.pointer_speed as i32);
        tree.set_value(self.delay, input.repeat_delay_ms as i32);
        tree.set_value(self.rate, input.repeat_rate as i32);
    }

    /// Shows the panes afresh: the controls at `facts`, the status lines at their "shown" state.
    pub fn reset(&self, tree: &mut WidgetTree<CAPACITY>, facts: &Facts) {
        self.show(tree, facts.input);
        let line = (!facts.on_disk).then_some((NO_DISK, Token::TextDim));
        show_status(tree, self.mouse_status, line);
        show_status(tree, self.keyboard_status, line);
    }

    /// How a change went: `input` are the preferences in force after it (the old ones when
    /// the save failed), `saved` the save's outcome and `applied` the window server's.
    pub fn changed(
        &self,
        tree: &mut WidgetTree<CAPACITY>,
        change: InputChange,
        input: InputPreferences,
        saved: Result<(), Errno>,
        applied: Result<(), Errno>,
    ) {
        self.show(tree, input);
        let keyboard = matches!(
            change,
            InputChange::RepeatDelayMs(_) | InputChange::RepeatRate(_)
        );
        let (status, refused, failed) = match keyboard {
            true => (
                self.keyboard_status,
                "Not allowed: this user may not change the keyboard settings.",
                "No disk attached: the keyboard settings could not be saved.",
            ),
            false => (
                self.mouse_status,
                "Not allowed: this user may not change the mouse settings.",
                "No disk attached: the mouse settings could not be saved.",
            ),
        };
        let line = match (saved, applied) {
            (Err(Errno::EPERM | Errno::EACCES), _) => refused,
            (Err(_), _) => failed,
            (Ok(()), Err(_)) => NOT_TAKEN,
            (Ok(()), Ok(())) => return,
        };
        show_status(tree, status, Some((line, Token::Text)));
    }

    /// The Mouse pane's global rows and status line, which the device rows place and hide
    /// (D601).
    pub fn mouse_rows(&self) -> crate::mouse_devices::GlobalRows {
        crate::mouse_devices::GlobalRows {
            labels: [self.labels[0], self.labels[1], self.labels[2]],
            controls: [self.hands, self.scrolling, self.speed],
            status: self.mouse_status,
        }
    }

    /// The Mouse pane's status line when shown.
    pub fn mouse_status<'a>(&self, tree: &'a WidgetTree<CAPACITY>) -> Option<&'a str> {
        tree.is_shown(self.mouse_status)
            .then(|| tree.text_of(self.mouse_status))
            .flatten()
    }

    /// The three sliders' values as shown: speed, delay, rate.
    pub fn values(&self, tree: &WidgetTree<CAPACITY>) -> [Option<i32>; 3] {
        [self.speed, self.delay, self.rate].map(|slider| tree.value(slider))
    }

    /// Acts on a response, the preferences in force being `input`.
    pub fn respond(&self, response: Response, input: InputPreferences) -> Reply {
        let change = match response {
            Response::Chosen(id, choice) if id == self.hands => {
                InputChange::LeftHanded(choice == 1)
            }
            Response::Chosen(id, choice) if id == self.scrolling => {
                InputChange::NaturalScrolling(choice == 1)
            }
            Response::Adjusted(id, value) if id == self.speed => {
                InputChange::PointerSpeed(value as u32)
            }
            Response::Adjusted(id, value) if id == self.delay => {
                InputChange::RepeatDelayMs(value as u32)
            }
            Response::Adjusted(id, value) if id == self.rate => {
                InputChange::RepeatRate(value as u32)
            }
            _ => return Reply::NotMine,
        };
        let unchanged = change.applied_to(input) == input;
        Reply::Done((!unchanged).then_some(Request::ChangeInput(change)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_screen_is_placed_against_the_main_one() {
        let facts = Facts {
            screen_count: 2,
            scale_in_force: 1,
            rotation: 0,
            ..Facts::example()
        };
        let areas = screen_areas(&facts);
        assert_eq!((areas[1].x, areas[1].y), (1280, 0));
        let placement = placement_after_move(&facts, 1, (-1900, 20)).unwrap();
        assert_eq!(placement.of(b"HDMI 1").unwrap().at, Some((-1920, 0)));
        assert_eq!(placement.of(b"Built-in").unwrap().at, Some((0, 0)));
        let placed = Facts { placement, ..facts };
        assert!(is_placed(&placed));
        let (_, second) = screens_lines(&placed);
        assert_eq!(second.as_str(), "Placed as drawn: HDMI 1 1920 \u{d7} 1080.");
        let main_moved = placement_after_move(&placed, 0, (-3200, 0)).unwrap();
        assert_eq!(main_moved.of(b"HDMI 1").unwrap().at, Some((1280, 0)));
        assert!(placement_after_move(&placed, 1, (i32::MAX, i32::MIN)).is_some());
    }

    #[test]
    fn a_full_placement_forgets_a_screen_that_is_not_connected() {
        let full = b"A=auto,2,0;B=auto,2,0;C=auto,2,0;D=auto,2,0;E=auto,2,0;F=auto,2,0;\
                     G=auto,2,0;Built-in=70,50,auto,0";
        let facts = Facts {
            screen_count: 2,
            scale_in_force: 1,
            rotation: 0,
            placement: Placement::parse(full).unwrap(),
            ..Facts::example()
        };
        let placement = placement_after_move(&facts, 1, (1300, 10)).unwrap();
        assert_eq!(placement.of(b"Built-in").unwrap().at, Some((70, 50)));
        assert_eq!(placement.of(b"HDMI 1").unwrap().at, Some((1350, 50)));
        assert!(placement.of(b"A").is_none() && placement.of(b"B").is_some());
    }

    #[test]
    fn a_mirror_of_another_shape_is_said_to_have_black_beside_it() {
        let facts = Facts {
            screen_count: 2,
            screen_settings: [1, 0, 0],
            ..Facts::example()
        };
        let (_, second) = screens_lines(&facts);
        assert_eq!(
            second.as_str(),
            "HDMI 1 1920 \u{d7} 1080 shows the same picture, with black beside it."
        );
    }

    #[test]
    fn two_screens_are_listed_for_an_agent_with_their_sizes_and_places() {
        use alloc::string::String;
        use eggos_toolkit::elements::{MAX_TREE_BYTES, Role, TreeWriter, elements};
        let facts = Facts {
            screen_count: 2,
            ..Facts::example()
        };
        let mut bytes = alloc::vec![0u8; MAX_TREE_BYTES];
        let mut writer = TreeWriter::new(&mut bytes);
        describe_screens(&facts, 300, &mut writer);
        let found: alloc::vec::Vec<_> = elements(writer.bytes())
            .map(|element| {
                let element = element.unwrap();
                (
                    element.role,
                    String::from_utf8(element.name.to_vec()).unwrap(),
                    String::from_utf8(element.value.to_vec()).unwrap(),
                )
            })
            .collect();
        assert_eq!(found[0], (Role::List, "Screens".into(), "2 screens".into()));
        assert_eq!(
            found[2],
            (
                Role::ListItem,
                "HDMI 1".into(),
                "1920 \u{d7} 1080, right of main".into()
            )
        );
        let one = Facts {
            screen_count: 1,
            ..Facts::example()
        };
        let mut writer = TreeWriter::new(&mut bytes);
        describe_screens(&one, 300, &mut writer);
        assert_eq!(writer.count(), 0);
    }

    #[test]
    fn the_scale_line_says_what_the_next_restart_brings() {
        let line = |scale, scale_in_force, resolution, on_disk| {
            let facts = Facts {
                scale,
                scale_in_force,
                resolution,
                on_disk,
                ..Facts::example()
            };
            let (text, caused) = scale_line(&facts);
            (String::from(text.as_str()), caused)
        };
        assert_eq!(
            line(1, 1, (1280, 800), true),
            ("At 2x the desktop looks like 640 \u{d7} 400.".into(), false)
        );
        assert_eq!(
            line(2, 2, (1280, 800), true),
            (
                "Drawn like 640 \u{d7} 400 and doubled to 1280 \u{d7} 800.".into(),
                false
            )
        );
        assert_eq!(
            line(2, 1, (1280, 800), true),
            (
                "From the next restart the desktop looks like 640 \u{d7} 400.".into(),
                true
            )
        );
        assert_eq!(
            line(1, 2, (1280, 800), true),
            (
                "From the next restart the desktop looks like 1280 \u{d7} 800.".into(),
                true
            )
        );
        assert_eq!(
            line(1, 1, (1280, 800), false),
            (NO_DISK_FOR_SCALE.into(), false)
        );
        assert_eq!(
            line(1, 1, (1281, 801), true),
            (
                "2x is not available: 1281 \u{d7} 801 cannot be halved.".into(),
                false
            )
        );
    }
}
