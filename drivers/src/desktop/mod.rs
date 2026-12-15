//! The desktop and its window server's state (D115, D127, D128): the procedural wallpaper, the
//! top bar with the system item, the focused app's main menu (D147), the clock, the chips of
//! minimised windows and the power button and its menu, and the windows: the terminal's and those programs open through
//! `/dev/window` (docs/windows.md), with their stacking, focus, chrome, dragging, resizing,
//! maximising, minimising, close requests, the switcher, the window menu, the server's
//! shortcuts and the pointer (docs/ux/desktop-v0.3-gui.md, sections 2 to 5).
//!
//! [`Desktop`] is pure state and drawing, no device: the kernel feeds it pointer and key
//! events and its clients' requests, it records the rectangles they change in a [`Damage`] and
//! the events its clients get in an [`EventSink`], and [`Desktop::draw`] repaints any
//! rectangle of a framebuffer from scratch, copying each window's content from its buffer
//! through [`Contents`]. Every window table is fixed ([`protocol::MAX_WINDOWS`]); after
//! [`Desktop::new`] only the catalogue of installed apps and the windows' main menus allocate,
//! when the kernel hands the desktop a new catalogue ([`Desktop::set_catalogue`]) or a client
//! sets a menu ([`Desktop::set_menu`]).

mod agent;
pub mod boot_screen;
mod carry;
mod catalogue;
mod desktop_icons;
mod desktops;
mod events;
mod gestures;
pub mod form;
mod hot_keys;
mod icons;
mod injection;
mod keyboard_layout;
mod launcher;
pub mod layout;
mod main_menu;
mod management;
mod network;
mod osk;
mod overview;
mod paint;
mod panel_focus;
mod phone;
mod phone_sheets;
mod pointer;
mod popups;
pub mod power;
pub mod sound;
pub mod protocol;
mod responsiveness;
pub mod screenshots;
mod shell;
mod shell_tree;
mod screen_reader;
mod shell_menu;
pub mod shortcuts;
mod sticky_keys;
mod tablet;
mod tray;
mod tv;
mod updates;
mod windows;
mod zoom;

#[cfg(test)]
mod carry_tests;
#[cfg(test)]
mod injection_tests;
#[cfg(test)]
mod keyboard_layout_tests;
#[cfg(test)]
mod main_menu_tests;
#[cfg(test)]
mod management_tests;
#[cfg(test)]
mod network_tests;
#[cfg(test)]
mod panel_keys_tests;
#[cfg(test)]
mod polish_tests;
#[cfg(test)]
mod shell_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tray_tests;
#[cfg(test)]
mod window_tests;

pub use agent::{AGENT_ACTING_MS, AGENT_LABEL, AGENT_LOG_LINE, AGENT_SUFFIX, AGENT_TOOLTIP};
pub use catalogue::{
    ARGUMENT_SEPARATOR, AppId, COMMAND_CAPACITY, Catalogue, Command, INSTALLER_PROGRAM, Launch,
    MAX_INSTALLED,
};
pub use desktop_icons::{ICON_CELL, ICON_GRID_MARGIN};
pub use events::EventQueue;
pub use form::{Form, FormSetting, InputKinds};
pub use icons::{Icon, IconPixels, IconSize, Source};
pub use injection::{
    ContentLayout, Injected, InjectedInput, PERSON_MOTION_THRESHOLD_PX, PERSON_WINS_MS,
    TerminalInput,
};
pub use keyboard_layout::{
    KEYBOARD_SETTINGS, KeyboardLayoutChoice, LAYOUT_MENU_WIDTH, LayoutMenuRow, MAX_SHOWN_LAYOUTS,
};
pub use launcher::{
    CARET_BLINK_MS, CARET_STEADY_AFTER_MS, FILES_MISSING, LAUNCH_FAILED, LAUNCHER_FOOTER,
    LAUNCHER_ROW_HEIGHT, LAYOUT_HINT_MS, NOTICE_MS, TEXT_EDITOR_MISSING, caret_shown_at,
};
pub use layout::{IconSide, Layout, layout};
pub use management::{CLOSE_TIMEOUT_MS, KEYBOARD_STEP, ListedWindow, NOT_RESPONDING_AFTER_MS};
pub use network::{
    CABLE_UNPLUGGED_TOOLTIP, CONNECTED_TOOLTIP_PREFIX, GETTING_ADDRESS_TOOLTIP, NETWORK_GLYPH_SIDE,
    NO_ADDRESS_TOOLTIP, NetworkState,
};
pub use osk::{EnterWord, FieldKind, FocusCause, LONG_PRESS_MS, OnScreenKeyboardMode, ScreenKey};
pub use pointer::{
    CURSOR_SIDE, POINTER_SIZE_HALVES, area as pointer_area, fits_cursor_image,
    set_size_halves as set_pointer_size_halves, size_halves as pointer_size_halves,
    write_cursor_image,
};
pub use screen_reader::{READER_LOG_ENTRIES, ReaderCommand, ReaderSettings};
pub use shell_tree::SHELL_WINDOW;
pub use zoom::{ZOOM_LEVELS, ZoomView, magnify_rows, view_size as zoom_view_size};
pub use responsiveness::{
    APP_STARTING_MS, END_APP_OFFER_MS, END_APP_SIZE, EndAppButton, UNREAD_EVENTS_BUSY_MS,
};
pub use updates::UPDATES_LABEL;

/// How far a window's content is cut in from each side on its last rows, bottom row first:
/// the pixels its rounded corners take (a maximised window has square corners).
pub const CONTENT_CORNER_INSETS: [u32; 5] = paint::INSET_INSIDE_R6;
pub use popups::{SWITCHER_ROW_HEIGHT, SWITCHER_ROWS, SWITCHER_WIDTH, WINDOW_MENU_ITEMS};
pub use shell::{DOCK_ICON, TASKBAR_ITEM, TOOLTIP_DELAY_MS};
pub use shortcuts::{Profile, Shortcut, shortcut};
pub use sticky_keys::{STICKY_CHIPS, STICKY_KEYS_OFF, STICKY_KEYS_ON};
pub use windows::{
    Bounds, CASCADE_STEP, CHROME, ControlSide, DEFAULT_MARGIN, DOUBLE_CLICK_DISTANCE,
    DOUBLE_CLICK_MS, KERNEL_CLIENT, MINIMUM_OUTSIDE, Part, RESTORE_DRAG_DISTANCE, WindowId,
    clamp_content_size, clamp_resized_content, edge, is_double_click, minimum_outside,
    resize_edges, resize_pointer, resized, slot_of,
};

use crate::display::{Damage, Rect};
use crate::font::{GLYPH_HEIGHT, GLYPH_WIDTH};
use crate::input::keymap::{Modifiers, printable};
use crate::input::{button, key};
use crate::terminal::{PADDING, TERM_BACKGROUND, TextArea};
use alloc::boxed::Box;
use alloc::vec::Vec;
use desktop_icons::DesktopIcons;
use launcher::{Launcher, Notice};
use main_menu::{MainMenu, OpenMainMenu};
use management::Resize;
use paint::{Canvas, egg_half_width, isqrt};
use popups::{Switcher, WindowMenu};
use protocol::{
    EventRecord, EventSink, MAX_WINDOWS, MAX_WINDOWS_PER_CLIENT, PointerShape, Role,
    TITLE_CAPACITY, WindowError, WindowState, event, flags, modifier,
};
use shell::PanelState;
use windows::{SLOT_BITS, Window};

/// The design's colour tokens (`desktop-v0.3.md` section 2, `desktop-v0.3-gui.md` section 1),
/// as `0x00RRGGBB` pixels.
pub mod colour {
    pub const WALLPAPER_TOP: u32 = 0x000e_1726;
    pub const WALLPAPER_BOTTOM: u32 = 0x001b_3a5c;
    pub const WALLPAPER_EGG: u32 = 0x001f_3f63;
    pub const ACCENT: u32 = 0x00f2_b33d;
    pub const BAR: u32 = 0x0014_1b26;
    pub const BAR_EDGE: u32 = 0x0020_2938;
    pub const BAR_HOVER: u32 = 0x0026_303f;
    pub const BAR_PRESSED: u32 = 0x0033_4052;
    pub const MENU: u32 = 0x001c_2430;
    pub const MENU_BORDER: u32 = 0x002a_3340;
    pub const MENU_HOVER: u32 = 0x002a_3440;
    pub const TEXT: u32 = 0x00e6_eaf0;
    pub const TEXT_DIM: u32 = 0x008a_94a6;
    pub const TITLE_ACTIVE: u32 = 0x002a_3340;
    pub const TITLE_INACTIVE: u32 = 0x001f_2630;
    pub const BORDER_ACTIVE: u32 = 0x003a_4454;
    pub const BORDER_INACTIVE: u32 = 0x002a_3340;
    pub const BUTTON_CLOSE: u32 = 0x00e5_534b;
    pub const BUTTON_MINIMISE: u32 = 0x00e8_b33c;
    pub const BUTTON_MAXIMISE: u32 = 0x003d_be5c;
    pub const GLYPH: u32 = 0x0000_0000;
    pub const FOCUS_RING: u32 = 0x00f2_b33d;
    pub const SELECTION: u32 = 0x002e_4a6b;
    pub const DOCK: u32 = 0x001c_2430;
    pub const BUTTON_INACTIVE: u32 = 0x004a_5466;
    pub const WINDOW_BACKGROUND: u32 = 0x0012_161d;
    pub const FIELD: u32 = 0x000b_0e13;
    pub const BUTTON_BORDER: u32 = 0x003a_4454;
    pub const BUTTON: u32 = 0x002a_3440;
    pub const BUTTON_PRESSED: u32 = 0x0020_2833;
    pub const BUTTON_PRIMARY: u32 = 0x00f2_b33d;
    pub const BUTTON_PRIMARY_HOVER: u32 = 0x00f6_c25c;
    pub const ICON_TILE: u32 = 0x0026_303f;
    pub const ICON_TILE_BORDER: u32 = 0x003a_4454;
    pub const ICON_PROMPT: u32 = 0x005f_b865;
    pub const ICON_FOLDER: u32 = 0x00e2_b341;
    pub const ICON_FOLDER_BACK: u32 = 0x00b8_8a24;
    pub const ICON_GEAR: u32 = 0x008a_94a6;
    pub const ICON_GEAR_HOLE: u32 = 0x001f_2630;
    pub const ICON_WINDOWS: u32 = 0x004f_8fe0;
    pub const ICON_MAC: u32 = 0x00c9_d1db;
    pub const ICON_LINUX: u32 = 0x00e2_b341;
    pub const ICON_ANDROID: u32 = 0x003d_dc84;
    pub const ICON_DARK: u32 = 0x000b_0e13;
    pub const ICON_PAGE: u32 = 0x00f6_f1e7;
    pub const ICON_PAGE_EDGE: u32 = 0x00c9_d1db;
    pub const ICON_PAGE_LINE: u32 = 0x004a_5466;

    /// The palette the shell paints with (D610): the desktop's, `theme + 2 x high_contrast`
    /// (D219, D224). The constants above are the dark palette's, for the boot screen, which
    /// comes before the settings file, and for tests.
    pub fn current() -> &'static eggos_palette::Palette {
        eggos_palette::palette_at(painting())
    }

    /// The terminal's sixteen colours in [`current`]'s palette.
    pub fn current_ansi() -> &'static eggos_palette::Ansi {
        eggos_palette::ansi_at(painting())
    }

    #[cfg(not(test))]
    static PAINTING: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

    #[cfg(not(test))]
    fn painting() -> u32 {
        PAINTING.load(core::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(not(test))]
    pub(super) fn set_painting(index: u32) {
        PAINTING.store(index, core::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    std::thread_local! {
        static PAINTING: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
    }

    #[cfg(test)]
    fn painting() -> u32 {
        PAINTING.with(core::cell::Cell::get)
    }

    #[cfg(test)]
    pub(super) fn set_painting(index: u32) {
        PAINTING.with(|painting| painting.set(index));
    }

    /// What an icon shape holds for `icon.page.edge`, whose dark value is `icon.mac`'s.
    pub(super) const PAGE_EDGE_INK: u32 = 0x01c9_d1db;
    /// What an icon shape holds for `icon.badge`, whose dark value is `text`'s.
    pub(super) const BADGE_INK: u32 = 0x01e6_eaf0;

    /// An icon shape's dark colour in [`current`]'s palette: icons are drawn from shapes
    /// holding the dark values, each an icon token's (or [`PAGE_EDGE_INK`], [`BADGE_INK`]).
    pub fn icon_ink(dark: u32) -> u32 {
        let palette = current();
        match dark {
            PAGE_EDGE_INK => palette.icon_page_edge,
            BADGE_INK => palette.icon_badge,
            ACCENT => palette.accent,
            ICON_TILE => palette.icon_tile,
            ICON_TILE_BORDER => palette.icon_tile_border,
            ICON_PROMPT => palette.icon_prompt,
            ICON_FOLDER => palette.icon_folder,
            ICON_FOLDER_BACK => palette.icon_folder_back,
            ICON_GEAR => palette.icon_gear,
            ICON_GEAR_HOLE => palette.icon_gear_hole,
            ICON_WINDOWS => palette.icon_windows,
            ICON_MAC => palette.icon_mac,
            ICON_ANDROID => palette.icon_android,
            ICON_DARK => palette.icon_dark,
            ICON_PAGE => palette.icon_page,
            ICON_PAGE_LINE => palette.icon_page_line,
            TEXT => palette.text,
            other => other,
        }
    }
}

/// The highest stacking level a window can ask for (`SET_LEVEL`, D753): 1, floating.
pub const MOST_LEVEL: u8 = 1;
/// Height of the top bar, the 1 px edge line included.
pub const BAR_HEIGHT: u32 = 28;
/// Height of a window's title bar.
pub const TITLE_HEIGHT: u32 = 28;
/// The terminal window's grid: 80 columns by 24 rows, fixed in 0.3.0.
pub const GRID_COLUMNS: u16 = 80;
/// See [`GRID_COLUMNS`].
pub const GRID_ROWS: u16 = 24;
/// The terminal's grid in pixels, the size of its buffer.
pub const GRID_SIZE: (u32, u32) = (
    GRID_COLUMNS as u32 * GLYPH_WIDTH as u32,
    GRID_ROWS as u32 * GLYPH_HEIGHT as u32,
);
/// The terminal window's width, its 1 px border included.
pub const WINDOW_WIDTH: u32 = GRID_SIZE.0 + 2 * PADDING + 2;
/// The terminal window's height, its 1 px border included.
pub const WINDOW_HEIGHT: u32 = GRID_SIZE.1 + 2 * PADDING + TITLE_HEIGHT + 2;
/// The console terminal window's title, which tells it apart from the terminal program's
/// windows (D187).
pub const WINDOW_TITLE: &str = "Console";
/// The power menu's width.
pub const MENU_WIDTH: u32 = 160;
/// One power menu item's height.
pub const MENU_ITEM_HEIGHT: u32 = 32;
/// Glyphs the clock's rectangle holds, centred on the bar.
pub const CLOCK_GLYPHS: usize = 10;

const SHADOW_RINGS: u32 = 4;
const POWER_BUTTON_MARGIN: u32 = 8;
const POWER_ICON_SIZE: u32 = 13;
const POWER_ICON: [u16; 13] = [
    0b0000001000000,
    0b0000001000000,
    0b0001001001000,
    0b0010001000100,
    0b0100001000010,
    0b0100001000010,
    0b0100000000010,
    0b0100000000010,
    0b0010000000100,
    0b0001000001000,
    0b0000111110000,
    0,
    0,
];
const SYSTEM_NAME: &str = "EggOS";
const SYSTEM_NAME_X: u32 = 28;
const BAR_TEXT_Y: u32 = 6;
const BAR_MARK_X: u32 = 12;
const BAR_MARK_HEIGHT: u32 = 14;
const CHIP_X: u32 = 104;
const CHIP_Y: u32 = 4;
const CHIP_HEIGHT: u32 = 20;
const CHIP_PADDING: u32 = 8;
const CHIP_GAP: u32 = 8;
const CHIP_GLYPHS: usize = 16;
const CHIPS_CLEAR_OF_CLOCK: u32 = 16;
const MENU_GAP: u32 = 4;
pub(crate) const MENU_TEXT_X: u32 = 12;
const MENU_ITEMS: [(&str, Action); 2] = [
    ("Power off", Action::PowerOff),
    ("Restart", Action::Restart),
];
const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3600;
const MINUTES_PER_HOUR: u64 = 60;
const HOURS_PER_DAY: u64 = 24;
const MOST_DAYS_SHOWN: u64 = 999_999;
const TERMINAL_SLOT: usize = 0;
const FIRST_GENERATION: u16 = 1;
const GENERATIONS: u16 = 1 << (16 - SLOT_BITS);
const BUTTON_CODES: [u16; 3] = [button::LEFT, button::RIGHT, button::MIDDLE];
const CONTENT_CORNER_ROWS: u32 = 3;
/// How much of a window's title bar's width a person's move keeps inside the work area.
pub const HANGING_TITLE_KEPT: u32 = 48;

/// What a pointer or key event asks of the machine, beyond redrawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing more.
    None,
    /// Start `/bin/screenshot --notify` for this target (D590).
    Screenshot(screenshots::ScreenshotRequest),
    /// Power the machine off, as `poweroff` does.
    PowerOff,
    /// Restart the machine, as `reboot` does.
    Restart,
    /// Start the app's program as a process ([`Catalogue::launch`]).
    Start(AppId),
    /// Type the app's command in the terminal, as if the user had ([`Catalogue::launch`]).
    Type(AppId),
    /// Start the installer's window to uninstall the app ([`Catalogue::uninstall`]).
    Uninstall(AppId),
    /// Start `sound volume <n>` or `sound mute on|off`: a volume key or the volume popup
    /// (D775).
    Sound(sound::SoundCommand),
    /// Save and apply a setting as `settings set <key> <value>` does: a tile of the phone's
    /// shade (D305).
    SetSetting {
        key: &'static str,
        value: &'static str,
    },
    /// Start `app do --window` for one of the app's own actions, or all of them
    /// ([`Catalogue::app_do`], D301).
    AppDo(AppId, Option<u8>),
    /// Focus the terminal and type `agentlog` in it, as the `Agent` chip's click asks
    /// ([`AGENT_LOG_LINE`]).
    ShowAgentLog,
    /// End the client's process: the person chose `End app` for a window that is not
    /// responding (D222). Its windows are gone already.
    EndClient(u16),
    /// Make keyboard layout number `.0` the one in force, as the switch key does, chosen in
    /// the bar indicator's menu (D221).
    ChooseKeyboardLayout(u8),
    /// Start Settings on this pane ([`Desktop::settings_pane_command`]): no Settings window
    /// is open to focus.
    OpenSettingsPane(SettingsPane),
    /// Turn sticky keys on if they are off and off if they are on, by the command
    /// [`Desktop::sticky_keys_command`] gives: Shift was tapped [`STICKY_TOGGLE_TAPS`] times
    /// (D224).
    ToggleStickyKeys,
    /// Run a screen reader's reading key on the focused window's tree (D603); give back the
    /// Caps Lock toggle first when Caps Lock was held as the reader's modifier.
    Reader {
        command: ReaderCommand,
        undo_caps_lock: bool,
    },
}

/// How many taps of Shift in a row turn sticky keys on or off (D224).
pub const STICKY_TOGGLE_TAPS: u8 = 5;
/// The most milliseconds between two of those taps.
pub const STICKY_TOGGLE_WITHIN_MS: u32 = 2000;

/// A pane of Settings a bar item opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPane {
    /// The Keyboard pane, from the keyboard layout indicator's menu (D221).
    Keyboard,
    /// The Network pane, from the bar's network indicator (D225).
    Network,
    /// The Components pane with the focus on `Update all`, from the bar's `Updates` chip
    /// (D300, D608): `settings open updates`.
    Components,
    /// Any pane by the name `settings open` takes: the TV's `Settings` row (D307).
    Named(&'static str),
}

impl SettingsPane {
    /// The pane's name as `settings open` takes it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Keyboard => "keyboard",
            Self::Network => "network",
            Self::Components => "updates",
            Self::Named(name) => name,
        }
    }
}

/// Where the desktop reads windows' pixels: the buffers the kernel keeps for them.
pub trait Contents {
    /// Copies pixels `x..x + out.len()` of row `y` of window `window`'s buffer into `out`.
    fn copy_row(&self, window: WindowId, x: u32, y: u32, out: &mut [u32]);
}

/// A window the kernel's client asked for and the desktop made ([`Desktop::create`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Created {
    /// Its id.
    pub window: WindowId,
    /// Its content size, which its buffer must have.
    pub width: u32,
    /// See [`Self::width`].
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Drag {
    window: usize,
    from_pointer_x: i64,
    from_pointer_y: i64,
    pressed_at: (u32, u32),
}

const NOT_RESPONDING: &str = " (not responding)";
const CONTROL_GLYPH_SIZE: u32 = 5;
const CONTROL_GLYPH_OFFSET: u32 = 4;
const CLOSE_GLYPH: [u8; 5] = [0b10001, 0b01010, 0b00100, 0b01010, 0b10001];
const MINIMISE_GLYPH: [u8; 5] = [0, 0, 0b11111, 0, 0];
const MAXIMISE_GLYPH: [u8; 5] = [0b11111, 0b10001, 0b10001, 0b10001, 0b11111];
const RESTORE_GLYPH: [u8; 5] = [0b01111, 0b01001, 0b11111, 0b10011, 0b11110];

/// The desktop on a screen of one size, with its windows.
#[derive(Debug)]
pub struct Desktop {
    width: u32,
    height: u32,
    gradient: Vec<u32>,
    egg: Vec<(u32, u32)>,
    yolk: (u32, u32, u32),
    windows: Box<[Option<Window>]>,
    generations: [u16; MAX_WINDOWS],
    stack: [u8; MAX_WINDOWS],
    stack_length: usize,
    created: [u8; MAX_WINDOWS],
    created_length: usize,
    focus: Option<usize>,
    hover: Option<usize>,
    grab: Option<usize>,
    buttons: u8,
    drag: Option<Drag>,
    resize: Option<Resize>,
    last_title_press: Option<(usize, u32, u32, u32)>,
    control_hover: Option<(usize, Part)>,
    control_pressed: Option<(usize, Part)>,
    menu_open: bool,
    menu_hover: Option<usize>,
    switcher: Option<Switcher>,
    window_menu: Option<WindowMenu>,
    main_menus: Box<[Option<Box<MainMenu>>]>,
    open_main_menu: Option<OpenMainMenu>,
    pointer: (u32, u32),
    pointer_visible: bool,
    pointer_drawn: Option<(u32, u32, PointerShape)>,
    pointer_on_display: bool,
    zoom: zoom::Zoom,
    reader: screen_reader::ScreenReader,
    reader_caps: screen_reader::ReaderKeys,
    gesture: gestures::Gesture,
    profile: Profile,
    layout: Layout,
    main_screen: Option<Rect>,
    catalogue: Catalogue,
    catalogue_wanted: bool,
    panels: PanelState,
    launcher: Option<Launcher>,
    notice: Option<Notice>,
    /// A notice's own text (`SHOW_NOTICE`, D590): its bytes and length.
    notice_owned: ([u8; 64], u8),
    /// The screenshot region picker, while its mode lasts (D590).
    picker: Option<screenshots::Picker>,
    overview: Option<overview::Overview>,
    icons: DesktopIcons,
    super_alone: bool,
    shift_taps: (u8, u32),
    typed: u32,
    now_ms: u32,
    person_input_ms: Option<u32>,
    person_pointer: (u32, u32),
    focus_serial: u32,
    dialogs: usize,
    clock: [u8; CLOCK_GLYPHS],
    clock_length: u8,
    clock_shows_time_of_day: bool,
    agent: agent::AgentState,
    form: form::Form,
    phone: phone::PhoneState,
    tablet: tablet::TabletState,
    tv: tv::TvState,
    osk: osk::OskState,
    updates: updates::UpdatesState,
    sticky: sticky_keys::StickyChips,
    panel_focus: Option<panel_focus::PanelFocus>,
    keyboard_layouts: keyboard_layout::KeyboardLayouts,
    network: network::NetworkIndicator,
    battery: power::BatteryIndicator,
    sound: sound::SoundIndicator,
    tray: tray::Tray,
    shell_menu: Option<shell_menu::ShellMenu>,
    carried: Option<carry::Carry>,
    hot_keys: [Option<hot_keys::HotKey>; hot_keys::MOST_HOT_KEYS],
    desktops: u8,
    current_desktop: u8,
    responsiveness: responsiveness::Responsiveness,
    reduce_motion: bool,
    palette: u32,
}

impl Desktop {
    /// Whether a `width` by `height` screen has room for the terminal's window in every
    /// profile's work area, as [`Desktop::new`] needs.
    pub fn fits(width: u32, height: u32) -> bool {
        Profile::ALL.into_iter().all(|profile| {
            let work = layout(width, height, 1, profile).work_area;
            work.width >= WINDOW_WIDTH && work.height >= WINDOW_HEIGHT
        })
    }

    /// The desktop of a `width` by `height` screen in the default profile with the terminal's
    /// window centred in the work area, shown and focused, the clock at `up 0:00`, and only the
    /// built-in apps in the catalogue; `None` when the window does not fit every profile's
    /// work area.
    pub fn new(width: u32, height: u32) -> Option<Self> {
        if !Self::fits(width, height) {
            return None;
        }
        colour::set_painting(0);
        let (gradient, egg, yolk) = Self::wallpaper(width, height);
        let mut windows = Vec::new();
        windows.resize(MAX_WINDOWS, None);
        let mut desktop = Self {
            width,
            height,
            gradient,
            egg,
            yolk,
            windows: windows.into_boxed_slice(),
            generations: [FIRST_GENERATION; MAX_WINDOWS],
            stack: [0; MAX_WINDOWS],
            stack_length: 0,
            created: [0; MAX_WINDOWS],
            created_length: 0,
            focus: None,
            hover: None,
            grab: None,
            buttons: 0,
            drag: None,
            resize: None,
            last_title_press: None,
            control_hover: None,
            control_pressed: None,
            menu_open: false,
            menu_hover: None,
            switcher: None,
            window_menu: None,
            main_menus: (0..MAX_WINDOWS).map(|_| None).collect(),
            open_main_menu: None,
            pointer: (0, 0),
            pointer_visible: false,
            pointer_drawn: None,
            pointer_on_display: false,
            zoom: zoom::Zoom::default(),
            reader: screen_reader::ScreenReader::default(),
            reader_caps: screen_reader::ReaderKeys::default(),
            gesture: gestures::Gesture::default(),
            profile: Profile::default(),
            layout: layout(width, height, 1, Profile::default()),
            main_screen: None,
            catalogue: Catalogue::new(),
            catalogue_wanted: false,
            panels: PanelState::default(),
            launcher: None,
            notice: None,
            notice_owned: ([0; 64], 0),
            picker: None,
            overview: None,
            icons: DesktopIcons::default(),
            super_alone: false,
            shift_taps: (0, 0),
            typed: 0,
            now_ms: 0,
            person_input_ms: None,
            person_pointer: (0, 0),
            focus_serial: 0,
            dialogs: 0,
            clock: [b' '; CLOCK_GLYPHS],
            clock_length: 0,
            clock_shows_time_of_day: false,
            agent: agent::AgentState::default(),
            form: form::Form::Desktop,
            phone: phone::PhoneState::default(),
            tablet: tablet::TabletState::default(),
            tv: tv::TvState::default(),
            osk: osk::OskState::default(),
            updates: updates::UpdatesState::default(),
            sticky: sticky_keys::StickyChips::default(),
            panel_focus: None,
            keyboard_layouts: keyboard_layout::KeyboardLayouts::default(),
            network: network::NetworkIndicator::default(),
            battery: power::BatteryIndicator::default(),
            sound: sound::SoundIndicator::default(),
            tray: tray::Tray::default(),
            shell_menu: None,
            carried: None,
            hot_keys: [None; hot_keys::MOST_HOT_KEYS],
            desktops: 1,
            current_desktop: 0,
            responsiveness: responsiveness::Responsiveness::default(),
            reduce_motion: false,
            palette: 0,
        };
        let content = (WINDOW_WIDTH - CHROME.0, WINDOW_HEIGHT - CHROME.1);
        let mut terminal = Window::new(
            desktop.id_for(TERMINAL_SLOT),
            KERNEL_CLIENT,
            Role::Normal,
            content,
            TERM_BACKGROUND,
        );
        terminal.set_title(WINDOW_TITLE);
        terminal.flags = flags::FIXED_SIZE | flags::TAKES_CTRL_KEYS;
        terminal.closable = false;
        terminal.ready = true;
        terminal.buffer = Rect::new(PADDING, PADDING, GRID_SIZE.0, GRID_SIZE.1);
        desktop.windows[TERMINAL_SLOT] = Some(terminal);
        desktop.created[0] = TERMINAL_SLOT as u8;
        desktop.created_length = 1;
        let mut damage = Damage::new();
        let mut events = protocol::DiscardEvents;
        desktop.show(TERMINAL_SLOT, &mut damage, &mut events);
        desktop.set_uptime(0, &mut damage);
        Some(desktop)
    }

    #[allow(clippy::type_complexity)]
    fn wallpaper(width: u32, height: u32) -> (Vec<u32>, Vec<(u32, u32)>, (u32, u32, u32)) {
        let gradient = (0..height).map(|row| gradient_pixel(row, height)).collect();
        let egg_height = height;
        let egg_top = round_percent(25, height);
        let centre = round_percent(82, width);
        let egg = (0..height)
            .map(|row| match row.checked_sub(egg_top) {
                Some(row) => span(centre, egg_half_width(egg_height, row), width),
                None => (0, 0),
            })
            .collect();
        let yolk = (
            centre,
            egg_top + round_percent(62, height),
            round_percent(9, height),
        );
        (gradient, egg, yolk)
    }

    /// The screen became `width` by `height` (the display changed size, D311): the wallpaper is
    /// drawn for it, the shell is laid out again, maximised windows fill the new work area and
    /// the others move into it, and everything is drawn again. `false`, with nothing changed,
    /// when the terminal's window does not fit.
    pub fn resize(
        &mut self,
        width: u32,
        height: u32,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> bool {
        if !Self::fits(width, height) {
            return false;
        }
        if (width, height) == (self.width, self.height) {
            return true;
        }
        self.close_popups(damage, events);
        let (gradient, egg, yolk) = Self::wallpaper(width, height);
        self.width = width;
        self.height = height;
        self.gradient = gradient;
        self.egg = egg;
        self.yolk = yolk;
        self.main_screen = self
            .main_screen
            .filter(|main| main.right() <= width && main.bottom() <= height);
        self.layout = self.shell_layout(self.profile, self.form);
        self.reset_panels();
        let (x, y) = self.pointer;
        self.pointer = (x.min(width - 1), y.min(height - 1));
        self.refit_windows(damage, events);
        if self.fills_form() {
            for slot in 0..self.windows.len() {
                if self.windows[slot].is_some_and(|window| window.shown && !window.minimised) {
                    self.fit_to_phone(slot, damage, events);
                }
            }
        }
        damage.add(self.screen());
        true
    }

    fn shell_layout(&self, profile: Profile, form: form::Form) -> Layout {
        match self.main_screen {
            Some(main) => layout::layout_in_form(main.width, main.height, 1, profile, form)
                .moved_by(main.x, main.y),
            None => layout::layout_in_form(self.width, self.height, 1, profile, form),
        }
    }

    /// The main screen's place on a desktop laid across several screens (#231): the panels,
    /// the launcher and the work area move onto it, maximised windows fill its work area and
    /// the others move into it. The whole desktop when it is the only screen.
    pub fn set_main_screen(&mut self, main: Rect, damage: &mut Damage, events: &mut dyn EventSink) {
        let fits = main.right() <= self.width && main.bottom() <= self.height;
        let main = (fits && main != self.screen() && Self::fits(main.width, main.height))
            .then_some(main);
        if main == self.main_screen {
            return;
        }
        self.close_popups(damage, events);
        self.main_screen = main;
        self.layout = self.shell_layout(self.profile, self.form);
        self.reset_panels();
        self.refit_windows(damage, events);
        damage.add(self.screen());
    }

    /// The main screen's place on the desktop (#231): the whole desktop on one screen.
    pub fn main_screen(&self) -> Rect {
        self.main_screen.unwrap_or_else(|| self.screen())
    }

    fn id_for(&self, slot: usize) -> WindowId {
        self.generations[slot] << SLOT_BITS | slot as u16
    }

    /// The whole screen.
    pub fn screen(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    /// The work area: the screen less the profile's panels, where windows go.
    pub fn work_area(&self) -> Rect {
        self.layout.work_area
    }

    /// The apps the shell offers.
    pub fn catalogue(&self) -> &Catalogue {
        &self.catalogue
    }

    /// Makes `catalogue` the shell's, redrawing what lists apps if it differs from the one it
    /// had; an open icon menu follows its app, and closes when the app is gone.
    pub fn set_catalogue(
        &mut self,
        catalogue: Catalogue,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) {
        if catalogue == self.catalogue {
            return;
        }
        if let Some(menu) = self.icons.menu {
            let name = self.catalogue.name(menu.app);
            match catalogue
                .desktop_apps()
                .find(|&app| catalogue.name(app) == name)
            {
                Some(app) => {
                    if let Some(open) = self.icons.menu.as_mut() {
                        open.app = app;
                    }
                }
                None => self.close_icon_menu(damage, events),
            }
        }
        self.catalogue = catalogue;
        self.icons_changed(damage);
        self.refilter_launcher(damage);
        self.damage_window_list(damage);
        if let Some(bar) = self.layout.taskbar {
            damage.add(bar);
        }
    }

    /// Whether the shell wants the catalogue read again (the launcher opened since the last
    /// call); clears the request.
    pub fn take_catalogue_request(&mut self) -> bool {
        core::mem::take(&mut self.catalogue_wanted)
    }

    /// What launching `app` asks of the kernel, as [`Action::Start`] and [`Action::Type`]
    /// name it.
    pub fn launch_command(&self, app: AppId) -> Option<Launch> {
        self.catalogue.launch(app)
    }

    /// What [`Action::AppDo`] of `app` and `action` starts: `app do --window` (D301).
    pub fn app_do_command(&self, app: AppId, action: Option<u8>) -> Option<Command> {
        self.catalogue.app_do(app, action)
    }

    /// What [`Action::Uninstall`] of `app` starts: the installer's window and its arguments.
    pub fn uninstall_command(&self, app: AppId) -> Option<Command> {
        self.catalogue.uninstall(app)
    }

    fn terminal(&self) -> &Window {
        self.windows[TERMINAL_SLOT]
            .as_ref()
            .expect("the terminal's window is never destroyed")
    }

    /// The terminal's window's id.
    pub fn terminal_window(&self) -> WindowId {
        self.terminal().id
    }

    /// The terminal window, its border included, wherever it is (also while minimised).
    pub fn window(&self) -> Rect {
        self.terminal().outside()
    }

    /// The terminal window's title bar, its border's top row included.
    pub fn title_bar(&self) -> Rect {
        self.terminal().title_bar()
    }

    /// Where the terminal's grid sits: inside the window's padding, its left edge cut at the
    /// screen's while the window hangs off it ([`Self::grid_on_screen`] places its cells).
    pub fn text_area(&self) -> TextArea {
        let (x, y) = self.terminal().content_origin();
        TextArea {
            x: (x + i64::from(PADDING)).max(0) as u32,
            y: (y + i64::from(PADDING)) as u32,
            columns: GRID_COLUMNS,
            rows: GRID_ROWS,
        }
    }

    /// Where rectangle `rect` of the terminal's grid is on the screen, cut at the screen's left
    /// edge while the window hangs off it (D222).
    pub fn grid_on_screen(&self, rect: Rect) -> Rect {
        let (x, y) = self.terminal().content_origin();
        let padding = i64::from(PADDING);
        Bounds::new(
            (x + padding + i64::from(rect.x)) as i32,
            (y + padding + i64::from(rect.y)) as u32,
            rect.width,
            rect.height,
        )
        .visible()
    }

    /// Whether the terminal's window is on screen.
    pub fn terminal_shown(&self) -> bool {
        self.is_visible(TERMINAL_SLOT)
    }

    /// Whether keys go to the terminal: its window is focused and shown, and no menu or other
    /// popup is open.
    pub fn keys_go_to_terminal(&self) -> bool {
        self.focus == Some(TERMINAL_SLOT)
            && self.is_visible(TERMINAL_SLOT)
            && !self.menu_open
            && !self.keyboard_layout_menu_open()
            && !self.tray_overflow_open()
            && !self.shell_menu_open()
            && self.open_main_menu.is_none()
            && !self.popup_open()
    }

    /// Whether the terminal's window is focused.
    pub fn focused(&self) -> bool {
        self.focus == Some(TERMINAL_SLOT)
    }

    /// Whether the terminal's window is minimised to a chip in the bar.
    pub fn minimised(&self) -> bool {
        self.terminal().minimised
    }

    /// Whether the power menu is open.
    pub fn menu_open(&self) -> bool {
        self.menu_open
    }

    /// The focused window, if one is.
    pub fn focused_window(&self) -> Option<WindowId> {
        self.focus
            .and_then(|slot| self.windows[slot].map(|window| window.id))
    }

    /// The windows on screen, bottom to top.
    pub fn stacking(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.stack[..self.stack_length]
            .iter()
            .map(|&slot| usize::from(slot))
            .filter(|&slot| self.is_visible(slot))
            .filter_map(|slot| self.windows[slot].map(|window| window.id))
    }

    /// Window `id`'s rectangle, its border included, if it exists.
    pub fn window_rect(&self, id: WindowId) -> Option<Rect> {
        self.find(id).map(|slot| self.window_at(slot).outside())
    }

    /// Window `id`'s outside rectangle on the desktop's plane, which may begin left of the
    /// screen (D222), if it exists.
    pub fn window_bounds(&self, id: WindowId) -> Option<Bounds> {
        self.find(id).map(|slot| self.window_at(slot).bounds())
    }

    /// Window `id`'s content on the screen, if it exists.
    pub fn content_rect(&self, id: WindowId) -> Option<Rect> {
        self.find(id).map(|slot| self.window_at(slot).content())
    }

    /// Window `id`'s close control's hit target, if it exists.
    pub fn close_control(&self, id: WindowId) -> Option<Rect> {
        self.control_of(id, Part::Close)
    }

    /// The hit target of window `id`'s control `part`, if the window exists and has it.
    pub fn control_of(&self, id: WindowId, part: Part) -> Option<Rect> {
        self.find(id).and_then(|slot| {
            self.window_at(slot)
                .control(part, self.profile.control_side())
        })
    }

    /// Window `id`'s title bar, its border's top row included, if it exists.
    pub fn title_bar_of(&self, id: WindowId) -> Option<Rect> {
        self.find(id).map(|slot| self.window_at(slot).title_bar())
    }

    /// Whether window `id` exists and is on screen.
    pub fn is_shown(&self, id: WindowId) -> bool {
        self.find(id).is_some_and(|slot| self.is_visible(slot))
    }

    /// Whether window `id` is `client`'s.
    pub fn owns(&self, client: u16, id: WindowId) -> bool {
        self.owned(client, u32::from(id)).is_ok()
    }

    /// The content size [`Self::set_size`] would give `client`'s window `id` for `width` by
    /// `height`.
    pub fn size_for(
        &self,
        client: u16,
        id: u32,
        width: u32,
        height: u32,
    ) -> Result<(u32, u32), WindowError> {
        let slot = self.owned(client, id)?;
        if slot == TERMINAL_SLOT {
            return Err(WindowError::Invalid);
        }
        let (minimum_width, minimum_height) = self.window_at(slot).minimum;
        let work = self.work_area();
        Ok(clamp_resized_content(
            work.width,
            work.height,
            width.max(minimum_width),
            height.max(minimum_height),
        ))
    }

    /// The content size [`Self::create`] gives a window asking for `width` by `height`.
    pub fn created_size(&self, width: u32, height: u32) -> (u32, u32) {
        let work = self.work_area();
        clamp_content_size(work.width, work.height, width, height)
    }

    /// How many windows `client` has.
    pub fn windows_of(&self, client: u16) -> usize {
        self.windows
            .iter()
            .flatten()
            .filter(|window| window.client == client)
            .count()
    }

    fn find(&self, id: WindowId) -> Option<usize> {
        let slot = slot_of(id);
        self.windows
            .get(slot)
            .copied()
            .flatten()
            .filter(|window| window.id == id)
            .map(|_| slot)
    }

    fn owned(&self, client: u16, id: u32) -> Result<usize, WindowError> {
        let id = WindowId::try_from(id).map_err(|_| WindowError::Invalid)?;
        self.find(id)
            .filter(|&slot| self.window_at(slot).client == client)
            .ok_or(WindowError::Invalid)
    }

    fn window_at(&self, slot: usize) -> &Window {
        self.windows[slot].as_ref().expect("a slot in use")
    }

    fn window_mut(&mut self, slot: usize) -> &mut Window {
        self.windows[slot].as_mut().expect("a slot in use")
    }

    fn is_visible(&self, slot: usize) -> bool {
        let Some(window) = self.windows[slot].as_ref() else {
            return false;
        };
        window.shown
            && !window.minimised
            && (window.role != Role::Normal
                || window.parent.is_some()
                || window.desktop == self.current_desktop)
            && window
                .parent
                .is_none_or(|parent| self.is_visible(usize::from(parent)))
    }

    /// The terminal window's minimise control's hit target.
    pub fn minimise_control(&self) -> Rect {
        self.terminal()
            .control(Part::Minimise, self.profile.control_side())
            .expect("the terminal's window is a normal one")
    }

    /// The clock's text: the time of day ([`Self::set_wall_clock`]) or the uptime
    /// ([`Self::set_uptime`]), drawn pixel-centred in its rectangle of [`CLOCK_GLYPHS`] cells.
    pub fn clock_text(&self) -> &str {
        core::str::from_utf8(&self.clock[..usize::from(self.clock_length)]).unwrap_or("")
    }

    /// Whether the clock shows the time of day, drawn in `text`; the uptime is drawn in
    /// `text.dim` (docs/ux/date-time-v0.3.md section 6).
    pub fn clock_shows_time_of_day(&self) -> bool {
        self.clock_shows_time_of_day
    }

    /// The terminal's chip in the bar, where it shows when the terminal is the only window
    /// minimised.
    pub fn chip(&self) -> Rect {
        chip_rect(CHIP_X, WINDOW_TITLE)
    }

    /// Window `id`'s chip in the bar, if it is minimised and its chip fits.
    pub fn chip_of(&self, id: WindowId) -> Option<Rect> {
        let mut found = None;
        self.for_each_chip(|slot, rect| {
            if self.window_at(slot).id == id {
                found = Some(rect);
            }
        });
        found
    }

    pub(super) fn chips_area(&self) -> Rect {
        let end = self.clock_rect().x.saturating_sub(CHIPS_CLEAR_OF_CLOCK);
        Rect::new(CHIP_X, CHIP_Y, end.saturating_sub(CHIP_X), CHIP_HEIGHT)
    }

    pub(super) fn for_each_chip(&self, mut chip: impl FnMut(usize, Rect)) {
        if self.profile != Profile::Linux {
            return;
        }
        let end = self.chips_area().right();
        let mut x = CHIP_X;
        for &slot in &self.created[..self.created_length] {
            let slot = usize::from(slot);
            let window = self.window_at(slot);
            if !window.shown || !window.minimised || window.role != Role::Normal {
                continue;
            }
            let rect = chip_rect(x, window.title());
            if rect.right() > end {
                return;
            }
            chip(slot, rect);
            x = rect.right() + CHIP_GAP;
        }
    }

    fn menu_with_shadow(&self) -> Rect {
        let menu = self.menu();
        Rect::new(
            menu.x - SHADOW_RINGS,
            menu.y,
            menu.width + 2 * SHADOW_RINGS,
            menu.height + SHADOW_RINGS,
        )
    }

    /// Shows `seconds` of uptime on the clock, in at most [`CLOCK_GLYPHS`]: `up m:ss` for the
    /// first hour, then `up h:mm:ss`, `up 10h 05m` from ten hours and `up 4d 03h` from a
    /// hundred hours, `up 100d` from a hundred days. Returns whether its text changed, adding
    /// its rectangle to `damage` if so.
    pub fn set_uptime(&mut self, seconds: u64, damage: &mut Damage) -> bool {
        let mut text = [b' '; CLOCK_GLYPHS];
        let mut written = Writer::new(&mut text);
        written.push_str("up ");
        let (minutes, hours) = (seconds / SECONDS_PER_MINUTE, seconds / SECONDS_PER_HOUR);
        let days = hours / HOURS_PER_DAY;
        let fields: [(u64, usize, &str); 3] = match hours {
            0 => [
                (minutes, 1, ":"),
                (seconds % SECONDS_PER_MINUTE, 2, ""),
                (0, 0, ""),
            ],
            1..10 => [
                (hours, 1, ":"),
                (minutes % MINUTES_PER_HOUR, 2, ":"),
                (seconds % SECONDS_PER_MINUTE, 2, ""),
            ],
            10..100 => [
                (hours, 2, "h "),
                (minutes % MINUTES_PER_HOUR, 2, "m"),
                (0, 0, ""),
            ],
            _ if days < 100 => [(days, 1, "d "), (hours % HOURS_PER_DAY, 2, "h"), (0, 0, "")],
            _ => [(days.min(MOST_DAYS_SHOWN), 1, "d"), (0, 0, ""), (0, 0, "")],
        };
        for (value, digits, unit) in fields.into_iter().filter(|field| field.1 > 0) {
            written.push_number(value, digits);
            written.push_str(unit);
        }
        let length = written.length;
        self.show_clock(text, length, false, damage)
    }

    /// Shows the time of day of the wall clock reading `seconds` since the epoch on the clock,
    /// `HH:MM` (24-hour, UTC), once the wall clock is set (D150, docs/ux/date-time-v0.3.md
    /// section 6). Returns whether its text changed, adding its rectangle to `damage` if so.
    pub fn set_wall_clock(&mut self, seconds: u64, damage: &mut Damage) -> bool {
        let of_day = seconds % (SECONDS_PER_HOUR * HOURS_PER_DAY);
        let mut text = [b' '; CLOCK_GLYPHS];
        let mut written = Writer::new(&mut text);
        written.push_number(of_day / SECONDS_PER_HOUR, 2);
        written.push_str(":");
        written.push_number(of_day % SECONDS_PER_HOUR / SECONDS_PER_MINUTE, 2);
        let length = written.length;
        self.show_clock(text, length, true, damage)
    }

    fn show_clock(
        &mut self,
        text: [u8; CLOCK_GLYPHS],
        length: usize,
        time_of_day: bool,
        damage: &mut Damage,
    ) -> bool {
        if text == self.clock && time_of_day == self.clock_shows_time_of_day {
            return false;
        }
        self.clock = text;
        self.clock_length = length as u8;
        self.clock_shows_time_of_day = time_of_day;
        damage.add(self.clock_rect());
        true
    }

    /// A window for `client`, not shown until its first [`Self::commit`]: `role` and `parent`
    /// as the contract numbers them, a content of `width` by `height` clamped as
    /// [`clamp_content_size`] says, and `window_flags` ([`protocol::flags`]). Clients may make
    /// normal windows and dialogs of their own normal windows and dialogs (D227).
    pub fn create(
        &mut self,
        client: u16,
        role: u32,
        parent: u32,
        width: u32,
        height: u32,
        window_flags: u32,
    ) -> Result<Created, WindowError> {
        let role = Role::from_value(role).ok_or(WindowError::Invalid)?;
        if !matches!(role, Role::Normal | Role::Dialog) {
            return Err(WindowError::NotAllowed);
        }
        if window_flags & !flags::KNOWN != 0 {
            return Err(WindowError::Invalid);
        }
        let parent = match role {
            Role::Dialog => {
                let parent = self.owned(client, parent)?;
                if !matches!(self.window_at(parent).role, Role::Normal | Role::Dialog) {
                    return Err(WindowError::Invalid);
                }
                Some(parent as u8)
            }
            _ => None,
        };
        if self.windows_of(client) >= MAX_WINDOWS_PER_CLIENT {
            return Err(WindowError::TableFull);
        }
        let slot = self
            .windows
            .iter()
            .position(Option::is_none)
            .ok_or(WindowError::TableFull)?;
        let (width, height) = self.created_size(width, height);
        let mut window = Window::new(
            self.id_for(slot),
            client,
            role,
            (width, height),
            colour::current().window_background,
        );
        window.parent = parent;
        window.flags = window_flags;
        window.desktop = self.current_desktop;
        self.dialogs += usize::from(parent.is_some());
        self.windows[slot] = Some(window);
        self.created[self.created_length] = slot as u8;
        self.created_length += 1;
        Ok(Created {
            window: window.id,
            width,
            height,
        })
    }

    /// Gives `client`'s window `id` the title `title` (at most [`TITLE_CAPACITY`] bytes of
    /// UTF-8).
    /// `SET_LAYERED` (D358): how client `client`'s window `id`'s content blends over what is
    /// under it, a constant `alpha` and a colour `key` that shows through, and with
    /// `pixel_alpha` each pixel's own premultiplied alpha (D369); the window damaged.
    pub fn set_layered(
        &mut self,
        client: u16,
        id: u32,
        (alpha, key, pixel_alpha): (Option<u8>, Option<u32>, bool),
        damage: &mut Damage,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        let window = self.windows[slot].as_mut().ok_or(WindowError::Invalid)?;
        window.opacity = alpha.unwrap_or(u8::MAX);
        window.colour_key = key.map(|key| key & 0x00ff_ffff);
        window.pixel_alpha = pixel_alpha;
        let outside = self.window_at(slot).outside();
        damage.add(outside);
        Ok(())
    }

    pub fn set_title(
        &mut self,
        client: u16,
        id: u32,
        title: &[u8],
        damage: &mut Damage,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        if title.len() > TITLE_CAPACITY {
            return Err(WindowError::Invalid);
        }
        let title = core::str::from_utf8(title).map_err(|_| WindowError::Invalid)?;
        if self.window_at(slot).title() == title {
            return Ok(());
        }
        self.window_mut(slot).set_title(title);
        if self.is_visible(slot) {
            damage.add(self.window_at(slot).title_bar());
        }
        let window = self.window_at(slot);
        if window.shown && window.role == Role::Normal {
            self.damage_window_list(damage);
        }
        Ok(())
    }

    /// Gives `client`'s window `id` a buffer of `width` by `height`, clamped to its minimum
    /// and the work area ([`Self::size_for`]), and returns the size it got; its content shows
    /// [`colour::current().window_background`] until the next commit. While a `Resize` the server sent
    /// waits for this answer, the window keeps the size the server gave it (the buffer is shown
    /// clipped to it); otherwise the window takes the new size, keeping its top-left corner
    /// unless the work area's edge moves it, and a maximised window becomes a normal one.
    pub fn set_size(
        &mut self,
        client: u16,
        id: u32,
        width: u32,
        height: u32,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Result<(u32, u32), WindowError> {
        let (width, height) = self.size_for(client, id, width, height)?;
        let slot = self.owned(client, id)?;
        let window = *self.window_at(slot);
        let visible = self.is_visible(slot);
        if visible {
            damage.add(window.content());
        }
        let resized = self.window_mut(slot);
        resized.buffer = Rect::new(0, 0, width, height);
        resized.ready = false;
        if resized.pending_resize == Some((width, height)) {
            resized.pending_resize = None;
        }
        let own_size = (window.content_width, window.content_height) == (width, height);
        if window.pending_resize.is_some() || own_size {
            return Ok((width, height));
        }
        if visible {
            damage.add(window.with_shadow());
        }
        let resized = self.window_mut(slot);
        resized.content_width = width;
        resized.content_height = height;
        resized.maximised = false;
        resized.before_maximised = None;
        resized.square_corners = false;
        self.end_resize_of(slot);
        self.move_window(slot, i64::from(window.x), i64::from(window.y), damage);
        if visible {
            damage.add(self.window_at(slot).with_shadow());
        }
        if window.maximised {
            let state = WindowState::Normal.value();
            self.send(
                slot,
                EventRecord::new(event::STATE_CHANGED, 0, state as i32, 0, 0, 0),
                events,
            );
        }
        self.update_pointer(damage);
        Ok((width, height))
    }

    /// Records the smallest content `client`'s window `id` may be resized to.
    pub fn set_minimum_size(
        &mut self,
        client: u16,
        id: u32,
        width: u32,
        height: u32,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        let work = self.work_area();
        self.window_mut(slot).minimum = (
            width.min(work.width.saturating_sub(CHROME.0)),
            height.min(work.height.saturating_sub(CHROME.1)),
        );
        Ok(())
    }

    /// `client`'s window `id`'s outside rectangle on the screen, its border and title bar
    /// included (D174): where `GetPlacement` says it is, left of the screen while it hangs off
    /// the left edge (D222).
    pub fn placement(&self, client: u16, id: u32) -> Result<Bounds, WindowError> {
        let slot = self.owned(client, id)?;
        Ok(self.window_at(slot).bounds())
    }

    /// Places `client`'s window `id` with its top-left corner at (`x`, `y`) of the work area,
    /// clamped as a person's move is (D222): at once if it is shown, else when it first is.
    pub fn set_position(
        &mut self,
        client: u16,
        id: u32,
        x: i32,
        y: i32,
        damage: &mut Damage,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        self.window_mut(slot).requested_position = Some((x, y));
        if self.window_at(slot).shown {
            let work = self.work_area();
            self.move_window(
                slot,
                i64::from(work.x) + i64::from(x),
                i64::from(work.y) + i64::from(y),
                damage,
            );
        }
        Ok(())
    }

    /// Sets `client`'s window `id`'s flags named in `mask` to their bits in `values`: only
    /// [`flags::CHANGEABLE`] ones, [`WindowError::Invalid`] for any other (D193).
    pub fn change_flags(
        &mut self,
        client: u16,
        id: u32,
        mask: u32,
        values: u32,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        if mask & !flags::CHANGEABLE != 0 || values & !mask != 0 {
            return Err(WindowError::Invalid);
        }
        let window = self.window_mut(slot);
        let was_view_only = window.is_person_view_only();
        window.flags = (window.flags & !mask) | values;
        if !was_view_only && window.is_person_view_only() {
            window.view_only_turns = window.view_only_turns.wrapping_add(1);
        }
        Ok(())
    }

    /// Minimises, maximises or restores `client`'s window `id`, as its controls and chip do.
    /// Only a normal window that is not fixed-size maximises; dialogs do not minimise.
    pub fn set_state(
        &mut self,
        client: u16,
        id: u32,
        state: u32,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        match WindowState::from_value(state).ok_or(WindowError::Invalid)? {
            WindowState::Maximised if !self.window_at(slot).can_maximise() => {
                return Err(WindowError::Invalid);
            }
            WindowState::Maximised => {
                if self.window_at(slot).shown {
                    self.restore(slot, damage, events);
                }
                self.maximise(slot, damage, events);
            }
            WindowState::Minimised if self.window_at(slot).role != Role::Normal => {
                return Err(WindowError::Invalid);
            }
            WindowState::Minimised if self.window_at(slot).shown => {
                self.minimise(slot, damage, events)
            }
            WindowState::Minimised => self.window_mut(slot).minimised = true,
            WindowState::Normal => {
                self.unmaximise(slot, damage, events);
                match self.window_at(slot).shown {
                    true => self.restore(slot, damage, events),
                    false => self.window_mut(slot).minimised = false,
                }
            }
        }
        self.update_pointer(damage);
        Ok(())
    }

    /// Records the pointer shape `client`'s window `id` asks for over its content.
    pub fn set_pointer(
        &mut self,
        client: u16,
        id: u32,
        shape: u32,
        damage: &mut Damage,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        self.window_mut(slot).pointer_shape =
            PointerShape::from_value(shape).ok_or(WindowError::Invalid)?;
        self.update_pointer(damage);
        Ok(())
    }

    /// `client` drew `rects` of window `id`'s content (all of it when there are none): shows
    /// the window if this is its first commit (placed, on top, focused), and adds what changed
    /// on screen to `damage`.
    pub fn commit(
        &mut self,
        client: u16,
        id: u32,
        rects: &[Rect],
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        let window = *self.window_at(slot);
        let was_ready = window.ready;
        self.window_mut(slot).ready = true;
        if !window.shown {
            self.show(slot, damage, events);
            if self.focus != Some(slot) {
                let shown = *self.window_at(slot);
                self.reader_window_opened(shown.title(), damage);
            }
            return Ok(());
        }
        if !self.is_visible(slot) {
            return Ok(());
        }
        if self.overview.is_some() {
            self.overview_commit(damage);
            return Ok(());
        }
        if !was_ready || rects.is_empty() {
            damage.add(window.content());
            return Ok(());
        }
        for rect in rects {
            damage.add(window.content_to_screen(*rect));
        }
        Ok(())
    }

    /// Destroys `client`'s window `id` and its dialogs.
    pub fn destroy(
        &mut self,
        client: u16,
        id: u32,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Result<(), WindowError> {
        let slot = self.owned(client, id)?;
        if slot == TERMINAL_SLOT {
            return Err(WindowError::Invalid);
        }
        self.destroy_slot(slot, damage, events);
        self.update_pointer(damage);
        Ok(())
    }

    /// Destroys every window of `client`'s, as when it closes `/dev/window`.
    pub fn destroy_client(&mut self, client: u16, damage: &mut Damage, events: &mut dyn EventSink) {
        if client == KERNEL_CLIENT {
            return;
        }
        for slot in 0..MAX_WINDOWS {
            if self.windows[slot].is_some_and(|window| window.client == client) {
                self.destroy_slot(slot, damage, events);
            }
        }
        self.update_pointer(damage);
    }

    fn destroy_slot(&mut self, slot: usize, damage: &mut Damage, events: &mut dyn EventSink) {
        self.forget_tray_icons(slot, damage);
        self.forget_shell_menu(slot, damage);
        self.forget_in_carry(slot, damage, events);
        self.forget_hot_keys(slot);
        for dialog in 0..MAX_WINDOWS {
            if self.windows[dialog].is_some_and(|window| window.parent == Some(slot as u8)) {
                self.destroy_slot(dialog, damage, events);
            }
        }
        self.forget_main_menu(slot, damage);
        self.forget_end_app(slot, damage);
        if self.is_visible(slot) {
            damage.add(self.window_at(slot).with_shadow());
        }
        self.damage_window_list(damage);
        self.forget_in_panels(slot);
        let focused = self.focus == Some(slot);
        if self.drag.is_some_and(|drag| drag.window == slot) {
            self.drag = None;
        }
        if self.grab == Some(slot) {
            self.grab = None;
        }
        if self.hover == Some(slot) {
            self.hover = None;
        }
        self.end_resize_of(slot);
        if self.last_title_press.is_some_and(|press| press.0 == slot) {
            self.last_title_press = None;
        }
        if self.control_hover.is_some_and(|hover| hover.0 == slot) {
            self.control_hover = None;
        }
        if self
            .control_pressed
            .is_some_and(|pressed| pressed.0 == slot)
        {
            self.control_pressed = None;
        }
        self.forget_in_popups(slot, damage, events);
        if focused {
            self.focus = None;
        }
        remove(&mut self.stack, &mut self.stack_length, slot);
        remove(&mut self.created, &mut self.created_length, slot);
        if self.window_at(slot).parent.is_some() {
            self.dialogs -= 1;
        }
        self.windows[slot] = None;
        self.generations[slot] = match self.generations[slot] + 1 {
            GENERATIONS => FIRST_GENERATION,
            next => next,
        };
        if focused {
            self.focus_top(damage, events);
        }
    }

    fn show(&mut self, slot: usize, damage: &mut Damage, events: &mut dyn EventSink) {
        self.place(slot);
        self.window_mut(slot).shown = true;
        if self.fills_form()
            && matches!(self.window_at(slot).role, Role::Normal | Role::Dialog)
            && !self.window_at(slot).minimised
        {
            self.fit_to_phone(slot, damage, events);
        }
        let window = self.window_at(slot);
        if window.role == Role::Normal && window.client != KERNEL_CLIENT {
            self.end_app_starting(damage);
        }
        self.stack[self.stack_length] = slot as u8;
        self.stack_length += 1;
        self.keep_levels();
        if self.window_at(slot).role == Role::Normal {
            self.damage_window_list(damage);
            self.app_window_shown(slot);
        }
        if self.window_at(slot).minimised {
            return;
        }
        if !self.is_visible(slot) {
            return;
        }
        self.raise(slot, damage);
        damage.add(self.window_at(slot).with_shadow());
        let focus = self.top_dialog(slot).unwrap_or(slot);
        self.set_focus(Some(focus), damage, events);
        self.update_pointer(damage);
    }

    fn place(&mut self, slot: usize) {
        let window = *self.window_at(slot);
        if window.maximised {
            return;
        }
        let outside = window.outside();
        let work = self.work_area();
        if let Some((x, y)) = window.requested_position {
            let (x, y) = self.hanging_clamped(
                outside.width,
                i64::from(work.x) + i64::from(x),
                i64::from(work.y) + i64::from(y),
            );
            let window = self.window_mut(slot);
            window.x = x;
            window.y = y;
            return;
        }
        let (x, y) = if let Some(parent) = window.parent {
            let parent = self.window_at(usize::from(parent)).bounds();
            (
                i64::from(parent.x) + (i64::from(parent.width) - i64::from(outside.width)) / 2,
                i64::from(parent.y) + (i64::from(parent.height) - i64::from(outside.height)) / 2,
            )
        } else {
            match self.top_normal(slot) {
                None => (
                    i64::from(work.x + work.width.saturating_sub(outside.width) / 2),
                    i64::from(work.y + work.height.saturating_sub(outside.height) / 2),
                ),
                Some(top) => {
                    let top = self.window_at(top).bounds();
                    let fits = |x: i64, y: i64| {
                        x + i64::from(outside.width) <= i64::from(work.right())
                            && y + i64::from(outside.height) <= i64::from(work.bottom())
                    };
                    let step = i64::from(CASCADE_STEP);
                    let cascaded = (i64::from(top.x) + step, i64::from(top.y) + step);
                    let restarted = (i64::from(work.x) + step, i64::from(work.y) + step);
                    if fits(cascaded.0, cascaded.1) && cascaded.0 >= i64::from(work.x) {
                        cascaded
                    } else if fits(restarted.0, restarted.1) {
                        restarted
                    } else {
                        (i64::from(work.x), i64::from(work.y))
                    }
                }
            }
        };
        let (x, y) = self.clamped(slot, x, y);
        let window = self.window_mut(slot);
        window.x = x;
        window.y = y;
    }

    fn top_normal(&self, except: usize) -> Option<usize> {
        self.stack[..self.stack_length]
            .iter()
            .rev()
            .map(|&slot| usize::from(slot))
            .find(|&slot| {
                slot != except && self.is_visible(slot) && self.window_at(slot).role == Role::Normal
            })
    }

    fn clamped(&self, slot: usize, x: i64, y: i64) -> (i32, u32) {
        let outside = self.window_at(slot).outside();
        let work = self.work_area();
        let x = x.clamp(
            i64::from(work.x),
            i64::from(work.x + work.width.saturating_sub(outside.width)),
        );
        let y = y.clamp(
            i64::from(work.y),
            i64::from(work.y + work.height.saturating_sub(outside.height)),
        );
        (x as i32, y as u32)
    }

    fn hanging_clamped(&self, width: u32, x: i64, y: i64) -> (i32, u32) {
        let work = self.work_area();
        let (least, most) = windows::hanging_x_range(width, work, self.profile.control_side());
        let lowest = work.bottom().saturating_sub(TITLE_HEIGHT + 1).max(work.y);
        let x = x.max(least).min(most);
        let y = y.max(i64::from(work.y)).min(i64::from(lowest));
        (x as i32, y as u32)
    }

    fn move_window(&mut self, slot: usize, x: i64, y: i64, damage: &mut Damage) {
        let width = self.window_at(slot).bounds().width;
        let at = self.hanging_clamped(width, x, y);
        self.place_window(slot, at, damage);
    }

    fn place_window(&mut self, slot: usize, (x, y): (i32, u32), damage: &mut Damage) {
        let window = self.window_at(slot);
        if (x, y) == (window.x, window.y) {
            return;
        }
        let visible = self.is_visible(slot);
        if visible {
            damage.add(window.with_shadow());
        }
        let window = self.window_mut(slot);
        window.x = x;
        window.y = y;
        window.square_corners = false;
        if visible {
            damage.add(self.window_at(slot).with_shadow());
        }
    }

    fn raise(&mut self, slot: usize, damage: &mut Damage) {
        let owner = self.owner_window(slot);
        if owner != slot {
            self.raise(owner, damage);
        }
        let top = self.stack[..self.stack_length]
            .last()
            .map(|&top| usize::from(top));
        to_top(&mut self.stack, self.stack_length, slot);
        let mut index = 0;
        let mut moved = 0;
        while index + moved < self.stack_length {
            let candidate = usize::from(self.stack[index]);
            if candidate != slot && self.descends_from(candidate, slot) {
                to_top(&mut self.stack, self.stack_length, candidate);
                moved += 1;
            } else {
                index += 1;
            }
        }
        self.keep_levels();
        if (owner != slot || top != Some(slot)) && self.is_visible(slot) {
            damage.add(self.window_at(slot).with_shadow());
            for &dialog in &self.stack[self.stack_length - moved..self.stack_length] {
                let dialog = usize::from(dialog);
                if self.is_visible(dialog) {
                    damage.add(self.window_at(dialog).with_shadow());
                }
            }
        }
    }

    fn level_of(&self, slot: usize) -> u8 {
        self.window_at(self.owner_window(slot)).level
    }

    /// Moves the windows of each level above every window of a lower level, keeping their
    /// order within a level (a dialog takes its owner's level).
    pub(super) fn keep_levels(&mut self) {
        for level in 1..=MOST_LEVEL {
            let mut index = 0;
            let mut moved = 0;
            while index + moved < self.stack_length {
                let candidate = usize::from(self.stack[index]);
                if self.level_of(candidate) >= level {
                    to_top(&mut self.stack, self.stack_length, candidate);
                    moved += 1;
                } else {
                    index += 1;
                }
            }
        }
    }

    fn top_dialog(&self, slot: usize) -> Option<usize> {
        if self.dialogs == 0 {
            return None;
        }
        let mut top = self.top_child_dialog(slot)?;
        for _ in 0..MAX_WINDOWS {
            match self.top_child_dialog(top) {
                Some(next) => top = next,
                None => break,
            }
        }
        Some(top)
    }

    fn top_child_dialog(&self, slot: usize) -> Option<usize> {
        self.stack[..self.stack_length]
            .iter()
            .rev()
            .map(|&dialog| usize::from(dialog))
            .find(|&dialog| {
                self.window_at(dialog).parent == Some(slot as u8) && self.is_visible(dialog)
            })
    }

    fn owner_window(&self, slot: usize) -> usize {
        let mut owner = slot;
        for _ in 0..MAX_WINDOWS {
            match self.window_at(owner).parent {
                Some(parent) => owner = usize::from(parent),
                None => break,
            }
        }
        owner
    }

    fn descends_from(&self, slot: usize, ancestor: usize) -> bool {
        let mut at = slot;
        for _ in 0..MAX_WINDOWS {
            match self.window_at(at).parent {
                Some(parent) if usize::from(parent) == ancestor => return true,
                Some(parent) => at = usize::from(parent),
                None => return false,
            }
        }
        false
    }

    fn set_focus(&mut self, focus: Option<usize>, damage: &mut Damage, events: &mut dyn EventSink) {
        if self.focus == focus {
            return;
        }
        let menu_bar = self.menu_bar();
        if focus.is_some() {
            self.set_desktop_focused(false, damage);
        }
        self.damage_focus_in_window_list(damage);
        let quiet = self.popup_open();
        if let Some(old) = self.focus {
            if self.is_visible(old) {
                damage.add(self.window_at(old).outside());
            }
            if !quiet {
                self.send(
                    old,
                    EventRecord::new(event::FOCUS_OUT, 0, 0, 0, 0, 0),
                    events,
                );
            }
        }
        self.focus = focus;
        self.reader_focus_moved(damage);
        if let Some(new) = focus {
            self.focus_serial = self.focus_serial.wrapping_add(1);
            let top = self.owner_window(new);
            let serial = self.focus_serial;
            self.window_mut(top).focus_serial = serial;
            damage.add(self.window_at(new).outside());
            if !quiet {
                self.send(
                    new,
                    EventRecord::new(event::FOCUS_IN, 0, 0, 0, 0, 0),
                    events,
                );
            }
            if self.wants_element_reports() {
                self.send(
                    new,
                    EventRecord::new(event::READER_CHANGED, 0, 1, 0, 0, 0),
                    events,
                );
            }
        }
        self.menu_bar_moved(menu_bar, damage);
    }

    fn focus_top(&mut self, damage: &mut Damage, events: &mut dyn EventSink) {
        let top = self.stack[..self.stack_length]
            .iter()
            .rev()
            .map(|&slot| usize::from(slot))
            .find(|&slot| self.is_visible(slot));
        self.set_focus(top, damage, events);
        if top.is_none() {
            self.set_desktop_focused(true, damage);
        }
    }

    fn send(&self, slot: usize, mut record: EventRecord, events: &mut dyn EventSink) {
        let window = self.window_at(slot);
        if window.client != KERNEL_CLIENT {
            record.window = window.id;
            events.send(window.client, record);
        }
    }

    fn minimise(&mut self, slot: usize, damage: &mut Damage, events: &mut dyn EventSink) {
        if self.window_at(slot).minimised {
            return;
        }
        let group =
            |desktop: &Self, other: usize| other == slot || desktop.descends_from(other, slot);
        for &other in &self.stack[..self.stack_length] {
            let other = usize::from(other);
            if self.is_visible(other) && group(self, other) {
                damage.add(self.window_at(other).with_shadow());
            }
        }
        if self.drag.is_some_and(|drag| group(self, drag.window)) {
            self.drag = None;
        }
        if let Some(hover) = self.hover.filter(|&hover| group(self, hover)) {
            self.send(
                hover,
                EventRecord::new(event::POINTER_LEAVE, 0, 0, 0, 0, 0),
                events,
            );
            self.hover = None;
        }
        if self.grab.is_some_and(|grab| group(self, grab)) {
            self.grab = None;
        }
        if self.resize.is_some_and(|resize| group(self, resize.window)) {
            self.resize = None;
        }
        if self
            .window_menu
            .is_some_and(|menu| group(self, menu.window))
        {
            self.close_popups(damage, events);
        }
        self.window_mut(slot).minimised = true;
        self.damage_window_list(damage);
        self.send_state(slot, events);
        if self.focus.is_some_and(|focus| group(self, focus)) {
            self.focus_top(damage, events);
        }
    }

    fn restore(&mut self, slot: usize, damage: &mut Damage, events: &mut dyn EventSink) {
        if !self.window_at(slot).minimised {
            return;
        }
        self.window_mut(slot).minimised = false;
        if self.fills_form() && self.window_at(slot).role == Role::Normal {
            self.fit_to_phone(slot, damage, events);
        }
        self.damage_window_list(damage);
        self.raise(slot, damage);
        damage.add(self.window_at(slot).with_shadow());
        self.send_state(slot, events);
        let focus = self.top_dialog(slot).unwrap_or(slot);
        self.set_focus(Some(focus), damage, events);
    }

    fn top_window_at(&self, x: u32, y: u32) -> Option<usize> {
        if self.over_panel(x, y) {
            return None;
        }
        self.stack[..self.stack_length]
            .iter()
            .rev()
            .map(|&slot| usize::from(slot))
            .find(|&slot| self.is_visible(slot) && contains(self.window_at(slot).outside(), x, y))
    }

    fn content_window_at(&self, x: u32, y: u32) -> Option<usize> {
        self.content_under(self.hit(x, y))
    }

    fn content_point(&self, slot: usize) -> (i32, i32) {
        let (left, top) = self.window_at(slot).content_origin();
        let (x, y) = self.pointer;
        ((i64::from(x) - left) as i32, (i64::from(y) - top) as i32)
    }

    /// The pointer moved to (`x`, `y`): drags or resizes the window while a drag or resize is
    /// on, moves the menus' hover, tells the window under the pointer (or the one holding it)
    /// where it is, and draws the pointer there in the shape the place asks for.
    pub fn pointer_moved(
        &mut self,
        x: u32,
        y: u32,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) {
        self.note_person_motion(x, y);
        self.pointer = (x, y);
        self.pointer_visible = true;
        self.zoom_follow_pointer(x, y, damage);
        if let Some(mut picker) = self.picker {
            damage.add(self.picker_area(&picker));
            picker.moved((x, y));
            self.picker = Some(picker);
            damage.add(self.picker_area(&picker));
            self.update_pointer(damage);
            return;
        }
        if self.overview.is_some() {
            self.overview_motion(x, y, damage);
            self.update_pointer(damage);
            return;
        }
        self.carry_motion(x, y, damage, events);
        if self.on_screen_keyboard_holds() {
            self.on_screen_keyboard_move(x, y, damage);
        }
        self.tablet_drag(x, damage);
        self.phone_grid_moved(y, damage);
        if let Some(resize) = self.resize {
            self.resize_to(resize, x, y, damage, events);
        }
        if let Some(drag) = self.drag {
            self.drag_to(drag, x, y, damage, events);
        }
        if self.menu_open {
            let hover = self.menu_item_at(x, y);
            if hover != self.menu_hover {
                self.menu_hover = hover;
                damage.add(self.menu());
            }
        }
        self.main_menu_hover(x, y, damage);
        self.window_menu_hover(x, y, damage);
        self.launcher_hover(x, y, damage);
        self.keyboard_layout_menu_hover(x, y, damage);
        self.tray_overflow_hover(x, y, damage);
        self.shell_menu_hover(x, y, damage);
        self.icon_menu_hover(x, y, damage);
        self.update_panel_hover(x, y, damage);
        self.tray_pointer_moved(events);
        let hit = self.hit(x, y);
        let under = match (self.grab, self.drag.is_some() || self.resize.is_some()) {
            (Some(grab), _) => Some(grab),
            (None, true) => None,
            (None, false) => self.content_under(hit),
        };
        if under != self.hover {
            if let Some(old) = self.hover {
                self.send(
                    old,
                    EventRecord::new(event::POINTER_LEAVE, 0, 0, 0, 0, 0),
                    events,
                );
            }
            if let Some(new) = under {
                let (cx, cy) = self.content_point(new);
                self.send(
                    new,
                    EventRecord::new(event::POINTER_ENTER, 0, cx, cy, 0, 0),
                    events,
                );
            }
            self.hover = under;
        }
        if let Some(slot) = under {
            let (cx, cy) = self.content_point(slot);
            let buttons = u32::from(self.buttons);
            self.send(
                slot,
                EventRecord::new(event::POINTER_MOVE, 0, cx, cy, buttons, 0),
                events,
            );
        }
        self.update_control_hover_over(hit, damage);
        self.update_pointer_over(hit, damage);
    }

    fn drag_to(
        &mut self,
        mut drag: Drag,
        x: u32,
        y: u32,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) {
        let window = *self.window_at(drag.window);
        if window.maximised {
            let moved = x
                .abs_diff(drag.pressed_at.0)
                .max(y.abs_diff(drag.pressed_at.1));
            if moved <= RESTORE_DRAG_DISTANCE {
                return;
            }
            let width = window.outside().width.max(1);
            let restored = window
                .before_maximised
                .map_or(width, |before| before.content_width + CHROME.0);
            drag.from_pointer_x = drag.from_pointer_x * i64::from(restored) / i64::from(width);
            self.unmaximise(drag.window, damage, events);
            self.drag = Some(drag);
        }
        self.move_window(
            drag.window,
            i64::from(x) - drag.from_pointer_x,
            i64::from(y) - drag.from_pointer_y,
            damage,
        );
    }

    fn menu_item_at(&self, x: u32, y: u32) -> Option<usize> {
        let menu = self.menu();
        if !contains(menu, x, y) {
            return None;
        }
        let item = (y.saturating_sub(menu.y + 1) / MENU_ITEM_HEIGHT) as usize;
        (item < MENU_ITEMS.len()).then_some(item)
    }

    /// The left button went down (`pressed`) or up at the pointer.
    pub fn left_button(
        &mut self,
        pressed: bool,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Action {
        self.button(button::LEFT, pressed, damage, events)
    }

    /// Pointer button `code` (`BTN_LEFT`, `BTN_RIGHT` or `BTN_MIDDLE`) went down (`pressed`) or
    /// up at the pointer: the popups, the bar's items, the power menu, a window's resize zones,
    /// controls and title bar (a double-click maximises or restores, a right-click opens the
    /// window menu), or its content, which raises and focuses it and holds the pointer for it
    /// until the buttons are up.
    pub fn button(
        &mut self,
        code: u16,
        pressed: bool,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Action {
        self.note_person_input();
        if let Some(action) = self.picker_button(code, pressed, damage) {
            return action;
        }
        if pressed {
            self.end_panel_focus(damage);
        }
        let action = self.button_change(code, pressed, damage, events);
        self.update_control_hover(damage);
        self.update_pointer(damage);
        self.refresh_panel_hover(damage);
        action
    }

    fn button_change(
        &mut self,
        code: u16,
        pressed: bool,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Action {
        let Some(bit) = BUTTON_CODES.iter().position(|&known| known == code) else {
            return Action::None;
        };
        let bit = 1u8 << bit;
        if !pressed && code == button::LEFT && self.carrying() {
            self.buttons &= !bit;
            self.carry_release(damage, events);
            return Action::None;
        }
        if !pressed && code == button::LEFT && self.release_ends_gesture() {
            self.buttons &= !bit;
            self.grab = None;
            self.drag = None;
            self.resize = None;
            return Action::None;
        }
        if !pressed {
            self.buttons &= !bit;
            if matches!(code, button::LEFT | button::RIGHT) && self.on_screen_keyboard_holds() {
                let (x, y) = self.pointer;
                return self.on_screen_keyboard_release(x, y, damage, events);
            }
            if code == button::LEFT && self.overview.is_some() {
                let (x, y) = self.pointer;
                self.overview_release(x, y, damage, events);
                return Action::None;
            }
            if code == button::LEFT {
                let mut opened = self.phone_grid_release(damage, events);
                if opened.is_none() {
                    opened = self.tablet_dock_release(damage, events);
                }
                self.phone_release(damage, events);
                self.tablet_release(damage, events);
                self.drag = None;
                self.resize = None;
                self.panel_release(damage);
                self.release_control(damage, events);
                if let Some(action) = opened {
                    return action;
                }
            }
            if let Some(grab) = self.grab {
                let (cx, cy) = self.content_point(grab);
                self.send(
                    grab,
                    EventRecord::new(event::BUTTON, 0, cx, cy, u32::from(code), 0),
                    events,
                );
                if self.buttons == 0 {
                    self.grab = None;
                    let (x, y) = self.pointer;
                    self.pointer_moved(x, y, damage, events);
                }
            }
            return Action::None;
        }
        self.buttons |= bit;
        if let Some(grab) = self.grab {
            let (cx, cy) = self.content_point(grab);
            self.send(
                grab,
                EventRecord::new(event::BUTTON, 0, cx, cy, u32::from(code), 1),
                events,
            );
            return Action::None;
        }
        let (x, y) = self.pointer;
        self.super_alone = false;
        let balloon = self.balloon_pressed(events);
        self.close_notice(damage);
        if balloon {
            return Action::None;
        }
        if matches!(code, button::LEFT | button::RIGHT) && self.on_screen_keyboard_takes(x, y) {
            self.on_screen_keyboard_press(x, y, code == button::RIGHT, damage);
            return Action::None;
        }
        self.close_keyboard_strip(damage);
        if let Some(action) = self.overview_press(code, x, y, damage, events) {
            return action;
        }
        if self.touch_form()
            && code == button::LEFT
            && let Some(action) = self.phone_press(x, y, damage, events)
        {
            return action;
        }
        if self.form == Form::Tv
            && code == button::LEFT
            && let Some(action) = self.tv_press(x, y, damage, events)
        {
            return action;
        }
        if let Some(action) = self.end_app_press(x, y, damage, events) {
            return action;
        }
        if self.main_menu_press(code, x, y, damage, events) {
            return Action::None;
        }
        if self.switcher_press(x, y, damage, events) || self.window_menu_press(x, y, damage, events)
        {
            return Action::None;
        }
        if let Some(action) = self.icon_menu_press(x, y, damage, events) {
            return action;
        }
        if let Some(action) = self.keyboard_layout_menu_press(code, x, y, damage, events) {
            return action;
        }
        if let Some(action) = self.battery_menu_press(code, x, y, damage, events) {
            return action;
        }
        if let Some(action) = self.sound_popup_press(code, x, y, damage, events) {
            return action;
        }
        if let Some(action) = self.tray_overflow_press(code, x, y, damage, events) {
            return action;
        }
        if let Some(action) = self.shell_menu_press(x, y, damage, events) {
            return action;
        }
        let opener = self.panel_item_at(x, y);
        let launcher_was_open = self.launcher.is_some();
        if let Some(action) = self.launcher_press(code, x, y, damage, events) {
            return action;
        }
        let opens_launcher = matches!(
            opener,
            Some(shell::PanelItem::Start | shell::PanelItem::System)
        );
        if launcher_was_open && opens_launcher {
            return Action::None;
        }
        let last_title_press = self.last_title_press.take();
        if code != button::LEFT {
            return self.other_button_down(code, damage, events);
        }
        if self.menu_open {
            let item = self.menu_item_at(x, y);
            self.close_menu(damage);
            if let Some(item) = item {
                return MENU_ITEMS[item].1;
            }
            if contains(self.power_button(), x, y) {
                return Action::None;
            }
        }
        if let Some(item) = opener {
            return self.panel_press(item, damage, events);
        }
        if self.over_panel(x, y) {
            return Action::None;
        }
        if let Some((slot, edges)) = self.resize_target(x, y) {
            self.raise(slot, damage);
            self.set_focus(Some(slot), damage, events);
            self.start_resize(slot, edges);
            return Action::None;
        }
        let Some(slot) = self.top_window_at(x, y) else {
            return self.wallpaper_press(code, x, y, damage, events);
        };
        self.raise(slot, damage);
        if let Some(dialog) = self.top_dialog(slot) {
            self.set_focus(Some(dialog), damage, events);
            return Action::None;
        }
        self.set_focus(Some(slot), damage, events);
        let window = *self.window_at(slot);
        match window.part_at(x, y, self.profile.control_side()) {
            Some(Part::Minimise) => self.press_control(slot, Part::Minimise, damage),
            Some(Part::Maximise) if window.can_maximise() => {
                self.press_control(slot, Part::Maximise, damage)
            }
            Some(Part::Close) if window.closable => self.press_control(slot, Part::Close, damage),
            Some(Part::Close) => self.request_close(slot, events),
            Some(Part::TitleBar) => {
                let press = (x, y, self.now_ms);
                let double = last_title_press.is_some_and(|(previous, px, py, at)| {
                    previous == slot && is_double_click((px, py, at), press)
                });
                if double && window.can_maximise() {
                    self.toggle_maximise(slot, damage, events);
                } else {
                    self.last_title_press = Some((slot, x, y, self.now_ms));
                    self.drag = Some(Drag {
                        window: slot,
                        from_pointer_x: i64::from(x) - i64::from(window.x),
                        from_pointer_y: i64::from(y) - i64::from(window.y),
                        pressed_at: (x, y),
                    });
                }
            }
            Some(Part::Content) if self.offers_end_app(slot) => {
                self.open_end_app(slot, damage, events)
            }
            Some(Part::Content) => self.press_in_content(slot, code, events),
            Some(Part::Maximise | Part::Border) | None => {}
        }
        Action::None
    }

    fn press_control(&mut self, slot: usize, part: Part, damage: &mut Damage) {
        self.control_pressed = Some((slot, part));
        damage.add(self.window_at(slot).title_bar());
    }

    fn release_control(&mut self, damage: &mut Damage, events: &mut dyn EventSink) {
        let Some((slot, part)) = self.control_pressed.take() else {
            return;
        };
        let (x, y) = self.pointer;
        if self.control_under(self.hit(x, y)) != Some((slot, part)) {
            if self.is_visible(slot) {
                damage.add(self.window_at(slot).title_bar());
            }
            return;
        }
        damage.add(self.window_at(slot).title_bar());
        match part {
            Part::Close => self.request_close(slot, events),
            Part::Minimise => self.minimise(slot, damage, events),
            _ => self.toggle_maximise(slot, damage, events),
        }
    }

    fn other_button_down(
        &mut self,
        code: u16,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Action {
        let (x, y) = self.pointer;
        if let Some(shell::PanelItem::Tray(at)) = self.panel_item_at(x, y) {
            let button = match code {
                button::RIGHT => tray::TrayButton::Right,
                _ => tray::TrayButton::Middle,
            };
            self.tray_press(at, button, events);
            return Action::None;
        }
        if self.menu_open || self.over_panel(x, y) {
            return Action::None;
        }
        let Some(slot) = self.top_window_at(x, y) else {
            return self.wallpaper_press(code, x, y, damage, events);
        };
        self.raise(slot, damage);
        if let Some(dialog) = self.top_dialog(slot) {
            self.set_focus(Some(dialog), damage, events);
            return Action::None;
        }
        self.set_focus(Some(slot), damage, events);
        match self
            .window_at(slot)
            .part_at(x, y, self.profile.control_side())
        {
            Some(Part::Content) if self.offers_end_app(slot) => {
                self.open_end_app(slot, damage, events)
            }
            Some(Part::Content) => {
                self.terminal_tapped(slot, damage, events);
                self.press_in_content(slot, code, events)
            }
            Some(Part::TitleBar) if code == button::RIGHT => {
                self.open_window_menu(slot, Some((x, y)), damage, events)
            }
            _ => {}
        }
        Action::None
    }

    fn press_in_content(&mut self, slot: usize, code: u16, events: &mut dyn EventSink) {
        self.grab = Some(slot);
        if self.hover != Some(slot) {
            let (cx, cy) = self.content_point(slot);
            self.send(
                slot,
                EventRecord::new(event::POINTER_ENTER, 0, cx, cy, 0, 0),
                events,
            );
            self.hover = Some(slot);
        }
        let (cx, cy) = self.content_point(slot);
        self.send(
            slot,
            EventRecord::new(event::BUTTON, 0, cx, cy, u32::from(code), 1),
            events,
        );
    }

    /// The wheel turned by `notches`, up when positive, over the window under the pointer.
    pub fn wheel(&mut self, notches: i32, events: &mut dyn EventSink) {
        self.note_person_input();
        let (x, y) = self.pointer;
        let target = self.grab.or_else(|| self.content_window_at(x, y));
        if let Some(slot) = target {
            let (cx, cy) = self.content_point(slot);
            self.send(
                slot,
                EventRecord::new(event::WHEEL, 0, cx, cy, 0, notches as u32),
                events,
            );
        }
    }

    /// The sideways wheel turned by `notches`, right when positive (D227): a `Wheel` record
    /// with the notches in `c` and `d` 0, as [`Self::send_input`]'s sideways turn sends it, to
    /// the window under the pointer or the one holding the grab.
    pub fn sideways_wheel(&mut self, notches: i32, events: &mut dyn EventSink) {
        self.note_person_input();
        let (x, y) = self.pointer;
        let target = self.grab.or_else(|| self.content_window_at(x, y));
        if let Some(slot) = target {
            let (cx, cy) = self.content_point(slot);
            self.send(
                slot,
                EventRecord::new(event::WHEEL, 0, cx, cy, notches as u32, 0),
                events,
            );
        }
    }

    /// Key `code` went down (`pressed`) or up with `modifiers` in effect: the open popup's
    /// keys, the server's shortcuts, the power menu's Up, Down, Enter and Esc, or a `Key` event
    /// for the focused window's client.
    pub fn key(
        &mut self,
        code: u16,
        pressed: bool,
        modifiers: Modifiers,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Action {
        let character = codepoint(code, modifiers);
        self.key_typing(code, pressed, modifiers, character, damage, events)
    }

    /// A key event whose `character` the keyboard layout chose (D185): as [`Self::key`], the
    /// focused window's record and the launcher's search taking `character` instead of the US
    /// keymap's. Code 0 is a character typed with no key of its own, such as a dead key's accent.
    /// A `character` with [`protocol::DEAD_KEY_CHARACTER`] reaches the window as the waiting
    /// accent (or 0) with [`modifier::DEAD`] (D221), and nothing else takes it as typed.
    pub fn key_typing(
        &mut self,
        code: u16,
        pressed: bool,
        modifiers: Modifiers,
        character: u32,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Action {
        self.typed = character;
        self.note_person_input();
        if let Some(action) = self.picker_key(code, pressed, damage) {
            return action;
        }
        let own_key = pressed && self.take_own_screen_key(code);
        if pressed
            && !own_key
            && let Some(action) = self.on_screen_keyboard_tv_key(code, damage, events)
        {
            return action;
        }
        if pressed && !own_key && code == key::BACK && self.on_screen_keyboard_back(damage, events)
        {
            return Action::None;
        }
        if pressed && let Some(action) = self.tv_key(code, damage, events) {
            return action;
        }
        if self.form == Form::Tablet
            && pressed
            && let Some(action) = self.tablet_key(code, modifiers, damage, events)
        {
            return action;
        }
        if self.touch_form()
            && pressed
            && let Some(action) = self.phone_key(code, modifiers, damage, events)
        {
            return action;
        }
        if self.shift_tapped_to_toggle_sticky_keys(code, pressed, modifiers) {
            return Action::ToggleStickyKeys;
        }
        if let Some(action) = self.mouse_keys_toggle(code, pressed, modifiers) {
            return action;
        }
        if let Some(action) = self.reader_key(code, pressed, modifiers) {
            return action;
        }
        let action = self.key_change(code, pressed, modifiers, damage, events);
        self.update_control_hover(damage);
        self.update_pointer(damage);
        self.refresh_panel_hover(damage);
        action
    }

    fn shift_tapped_to_toggle_sticky_keys(
        &mut self,
        code: u16,
        pressed: bool,
        modifiers: Modifiers,
    ) -> bool {
        if !pressed {
            return false;
        }
        let shift = matches!(code, key::LEFT_SHIFT | key::RIGHT_SHIFT);
        let others = modifiers.bits() & !Modifiers::SHIFT.bits() & !Modifiers::CAPS_LOCK.bits();
        if !shift || others != 0 {
            self.shift_taps = (0, self.now_ms);
            return false;
        }
        let (taps, last) = self.shift_taps;
        let taps = match taps > 0 && self.now_ms.wrapping_sub(last) <= STICKY_TOGGLE_WITHIN_MS {
            true => taps + 1,
            false => 1,
        };
        if taps == STICKY_TOGGLE_TAPS {
            self.shift_taps = (0, self.now_ms);
            return true;
        }
        self.shift_taps = (taps, self.now_ms);
        false
    }

    fn key_change(
        &mut self,
        code: u16,
        pressed: bool,
        modifiers: Modifiers,
        damage: &mut Damage,
        events: &mut dyn EventSink,
    ) -> Action {
        if pressed && code == key::ESC && self.carrying() {
            self.cancel_carry(damage, events);
            return Action::None;
        }
        if pressed && self.hot_key_pressed(code, modifiers, events) {
            return Action::None;
        }
        if pressed
            && let Some(action) =
                self.volume_key(code, modifiers.contains(Modifiers::SHIFT), damage)
        {
            return action;
        }
        if let Some(action) = self.end_app_key(code, pressed, damage, events) {
            return action;
        }
        let super_key = matches!(code, key::LEFT_SUPER | key::RIGHT_SUPER);
        let alone_released = super_key && !pressed && self.super_alone;
        self.super_alone = super_key
            && pressed
            && modifiers.bits() & !Modifiers::SUPER.bits() & !Modifiers::CAPS_LOCK.bits() == 0;
        if pressed {
            self.close_notice(damage);
        }
        if self.switcher.is_some() {
            self.switcher_key(code, pressed, modifiers, damage, events);
            return Action::None;
        }
        if alone_released && self.window_menu.is_none() && self.icons.menu.is_none() {
            self.close_menu_if_open(damage);
            self.close_keyboard_layout_menu(damage);
            self.close_tray_overflow(damage);
            self.dismiss_shell_menu(damage, events);
            match self.profile {
                Profile::Linux => self.toggle_overview(damage, events),
                _ => {
                    self.close_overview(None, damage, events);
                    self.toggle_launcher(damage, events);
                }
            }
            return Action::None;
        }
        if self.overview.is_some() {
            return self.overview_key(code, pressed, modifiers, damage, events);
        }
        if self.icons.menu.is_some() {
            return self.icon_menu_key(code, pressed, damage, events);
        }
        if self.launcher.is_some() {
            if pressed && shortcut(code, modifiers, self.profile, false) == Some(Shortcut::Launcher)
            {
                self.close_launcher(damage, events);
                return Action::None;
            }
            return self.launcher_key(code, pressed, modifiers, damage, events);
        }
        if self.window_menu.is_some() {
            self.window_menu_key(code, pressed, damage, events);
            return Action::None;
        }
        if self.open_main_menu.is_some() {
            self.main_menu_key(code, pressed, damage, events);
            return Action::None;
        }
        if self.keyboard_layout_menu_open() {
            return self.keyboard_layout_menu_key(code, pressed, damage, events);
        }
        if self.battery_menu_open() {
            return self.battery_menu_key(code, pressed, damage, events);
        }
        if self.sound_popup_open() {
            let shifted = modifiers.contains(Modifiers::SHIFT);
            return self.sound_popup_key(code, pressed, shifted, damage, events);
        }
        if self.shell_menu_open() {
            return self.shell_menu_key(code, pressed, damage, events);
        }
        if self.tray_overflow_open() {
            let shifted = modifiers.contains(Modifiers::SHIFT);
            return self.tray_overflow_key(code, pressed, shifted, damage, events);
        }
        if pressed && self.panel_focus.is_some() && !self.menu_open {
            return self.panel_focus_key(code, modifiers, damage, events);
        }
        if !self.menu_open {
            if pressed
                && let Some(shortcut) = shortcut(
                    code,
                    modifiers,
                    self.profile,
                    self.focused_takes_ctrl_keys(),
                )
                && match shortcut {
                    Shortcut::Zoom(command) => self.takes_zoom_command(command),
                    _ => true,
                }
            {
                return self.run_shortcut(shortcut, damage, events);
            }
            if pressed && self.desktop_focused() {
                return self.desktop_key(code, modifiers, damage, events);
            }
            if let Some(slot) = self.focus.filter(|&slot| self.is_visible(slot)) {
                let (dead, character) = match self.typed & protocol::DEAD_KEY_CHARACTER {
                    0 => (0, self.typed),
                    _ => (modifier::DEAD, self.typed & !protocol::DEAD_KEY_CHARACTER),
                };
                let record = EventRecord::new(
                    event::KEY,
                    0,
                    i32::from(code),
                    i32::from(pressed),
                    key_modifiers(modifiers) | dead,
                    character,
                );
                self.send(slot, record, events);
            }
            return Action::None;
        }
        if !pressed {
            return Action::None;
        }
        let last = MENU_ITEMS.len() - 1;
        match code {
            key::ESC => self.close_menu(damage),
            key::UP => {
                self.menu_hover = Some(self.menu_hover.map_or(last, |item| item.saturating_sub(1)));
                damage.add(self.menu());
            }
            key::DOWN => {
                self.menu_hover = Some(self.menu_hover.map_or(0, |item| (item + 1).min(last)));
                damage.add(self.menu());
            }
            key::ENTER | key::KEYPAD_ENTER => {
                if let Some(item) = self.menu_hover {
                    self.close_menu(damage);
                    return MENU_ITEMS[item].1;
                }
            }
            _ => {}
        }
        Action::None
    }

    fn open_menu(&mut self, damage: &mut Damage) {
        self.menu_open = true;
        self.menu_hover = self.menu_item_at(self.pointer.0, self.pointer.1);
        damage.add(self.menu_with_shadow());
        damage.add(self.power_button());
    }

    fn close_menu_if_open(&mut self, damage: &mut Damage) {
        if self.menu_open {
            self.close_menu(damage);
        }
    }

    fn close_menu(&mut self, damage: &mut Damage) {
        self.menu_open = false;
        self.menu_hover = None;
        damage.add(self.menu_with_shadow());
        damage.add(self.power_button());
    }

    /// Hides the terminal's window and shows its chip in the bar.
    pub fn minimise_terminal(&mut self, damage: &mut Damage, events: &mut dyn EventSink) {
        self.minimise(TERMINAL_SLOT, damage, events);
    }

    /// Paints the part of the desktop inside `clip` into `pixels`, rows `stride` pixels apart,
    /// from scratch: the wallpaper, the windows bottom to top with their shadows and their
    /// content from `contents`, the bar, the menus and the switcher, then the pointer. A
    /// rectangle inside the content of the top window there is only copied from that window's
    /// buffer, under the pointer. Paints nothing outside the screen or `pixels`.
    pub fn draw(&self, pixels: &mut [u32], stride: usize, clip: Rect, contents: &dyn Contents) {
        self.paint(pixels, stride, clip, contents, !self.pointer_on_display);
    }

    /// As [`Self::draw`], never with the person's pointer: the picture a display that draws the
    /// pointer itself shows, and what QEMU's `screendump` of it holds.
    pub fn draw_scene(
        &self,
        pixels: &mut [u32],
        stride: usize,
        clip: Rect,
        contents: &dyn Contents,
    ) {
        self.paint(pixels, stride, clip, contents, false);
    }

    /// Whether the display draws the pointer itself (a GPU's cursor, D186): the desktop then
    /// neither draws it nor damages anything when it moves; the kernel shows [`Self::pointer`]
    /// on the display instead. The agent's pointer (D156) is drawn either way.
    pub fn set_pointer_on_display(&mut self, on_display: bool, damage: &mut Damage) {
        if on_display == self.pointer_on_display {
            return;
        }
        self.pointer_on_display = on_display;
        if let Some((x, y, shape)) = self.pointer_drawn {
            damage.add(pointer::area(shape, x, y).clipped(self.width, self.height));
        }
    }

    /// Whether the display draws the pointer itself ([`Self::set_pointer_on_display`]).
    pub fn pointer_on_display(&self) -> bool {
        self.pointer_on_display
    }

    fn paint(
        &self,
        pixels: &mut [u32],
        stride: usize,
        clip: Rect,
        contents: &dyn Contents,
        with_pointer: bool,
    ) {
        let clip = clip.clipped(self.width, self.height);
        let Some(mut canvas) = Canvas::new(pixels, stride, clip) else {
            return;
        };
        if let Some(slot) = self.content_holding(clip) {
            let window = self.window_at(slot);
            let shift = window.overhang();
            self.draw_content(
                &mut canvas.shifted(shift),
                &window.moved_right(shift),
                contents,
            );
            self.draw_agent_pointer(&mut canvas);
            if with_pointer {
                self.draw_pointer(&mut canvas);
            }
            return;
        }
        self.draw_wallpaper(&mut canvas);
        let overview = self.overview.is_some();
        match (self.form, self.touch_form()) {
            _ if overview => {}
            (form::Form::Tv, _) => self.draw_tv_home(&mut canvas, contents),
            (_, true) => self.draw_phone_home(&mut canvas),
            (_, false) => self.draw_desktop_icons(&mut canvas),
        }
        for &slot in self.stack[..self.stack_length].iter().filter(|_| !overview) {
            let slot = usize::from(slot);
            let window = self.window_at(slot);
            if self.is_visible(slot) && window.with_shadow().overlaps(&clip) {
                let shift = window.overhang();
                let drawn = window.moved_right(shift);
                let mut canvas = canvas.shifted(shift);
                if drawn.has_shadow() {
                    canvas.shadow(drawn.outside());
                }
                self.draw_window(&mut canvas, slot, &drawn, contents);
            }
        }
        self.draw_panels(&mut canvas);
        self.draw_overview(&mut canvas, contents);
        self.draw_on_screen_keyboard(&mut canvas);
        self.draw_phone_overlays(&mut canvas, contents);
        self.draw_main_menu(&mut canvas);
        if self.menu_open {
            canvas.shadow(self.menu());
            self.draw_menu(&mut canvas);
        }
        self.draw_keyboard_layout_menu(&mut canvas);
        self.draw_battery_menu(&mut canvas);
        self.draw_sound_popup(&mut canvas);
        self.draw_countdown(&mut canvas);
        self.draw_volume_bar(&mut canvas);
        self.draw_tray_overflow(&mut canvas);
        self.draw_shell_menu(&mut canvas);
        self.draw_popups(&mut canvas);
        self.draw_carry(&mut canvas);
        self.draw_tooltip(&mut canvas);
        if self.zoom_view().is_none() {
            self.draw_caption_panel(&mut canvas);
        }
        self.draw_agent_pointer(&mut canvas);
        if with_pointer {
            self.draw_pointer(&mut canvas);
        }
    }

    fn draw_pointer(&self, canvas: &mut Canvas<'_>) {
        let Some((x, y, shape)) = self.pointer_drawn else {
            return;
        };
        let area = pointer::area(shape, x, y);
        let clip = canvas.clip();
        if !area.overlaps(&clip) {
            return;
        }
        for row in area.y.max(clip.y)..area.bottom().min(clip.bottom()) {
            for column in area.x.max(clip.x)..area.right().min(clip.right()) {
                if let Some(pixel) = pointer::pixel_at(shape, (x, y), column, row) {
                    canvas.pixel(column, row, pixel);
                }
            }
        }
    }

    fn content_holding(&self, clip: Rect) -> Option<usize> {
        let tooltip = self
            .panels
            .tooltip_area
            .is_some_and(|rect| rect.overlaps(&clip));
        let panels = self.layout.panels().any(|panel| panel.overlaps(&clip));
        if self.phone_overlay_open() || self.form == form::Form::Tv || self.overview_covers(clip) {
            return None;
        }
        if (self.menu_open && self.menu_with_shadow().overlaps(&clip))
            || self.on_screen_keyboard_overlaps(clip)
            || self.keyboard_layout_menu_overlaps(clip)
            || self.battery_menu_overlaps(clip)
            || self.sound_popup_overlaps(clip)
            || self.volume_bar_overlaps(clip)
            || self.countdown_overlaps(clip)
            || self.tray_overflow_overlaps(clip)
            || self.shell_menu_overlaps(clip)
            || self.carry_overlaps(clip)
            || self.popups_overlap(clip)
            || self.caption_panel().is_some_and(|panel| panel.overlaps(&clip))
            || tooltip
            || panels
        {
            return None;
        }
        let slot = self.stack[..self.stack_length]
            .iter()
            .rev()
            .map(|&slot| usize::from(slot))
            .find(|&slot| {
                self.is_visible(slot) && self.window_at(slot).with_shadow().overlaps(&clip)
            })?;
        let content = self.window_at(slot).content();
        let inside = Rect::new(
            content.x,
            content.y,
            content.width,
            content.height.saturating_sub(CONTENT_CORNER_ROWS),
        );
        (clip.x >= inside.x
            && clip.y >= inside.y
            && clip.right() <= inside.right()
            && clip.bottom() <= inside.bottom())
        .then_some(slot)
    }

    fn draw_wallpaper(&self, canvas: &mut Canvas<'_>) {
        let clip = canvas.clip();
        let (yolk_x, yolk_y, yolk_radius) = self.yolk;
        for row in clip.y..clip.bottom() {
            canvas.row(row, clip.x, clip.right(), self.gradient[row as usize]);
            let (left, right) = self.egg[row as usize];
            canvas.row(row, left, right, colour::current().wallpaper_egg);
            let distance = row.abs_diff(yolk_y);
            if distance < yolk_radius {
                let half = isqrt(yolk_radius * yolk_radius - distance * distance);
                let (left, right) = span(yolk_x, half, self.width);
                canvas.row(row, left, right, colour::current().accent);
            }
        }
    }

    fn draw_window(
        &self,
        canvas: &mut Canvas<'_>,
        slot: usize,
        window: &Window,
        contents: &dyn Contents,
    ) {
        if self.fills_form() && matches!(window.role, Role::Normal | Role::Dialog) {
            self.draw_phone_window_frame(canvas, window);
            self.draw_content(canvas, window, contents);
            if window.role == Role::Dialog {
                let content = window.content();
                canvas.fill(
                    Rect::new(content.x, content.y, content.width, 1),
                    colour::current().menu_border,
                );
            }
            return;
        }
        let outside = window.outside();
        let focused = self.focus == Some(slot);
        let (border, title, title_text) = if focused {
            (colour::current().border_active, colour::current().title_active, colour::current().text)
        } else {
            (
                colour::current().border_inactive,
                colour::current().title_inactive,
                colour::current().text_dim,
            )
        };
        let (corners, inside_corners): (&[u32], &[u32]) = match window.has_square_corners() {
            true => (&[], &[]),
            false => (&paint::INSET_R6, &paint::INSET_INSIDE_R6),
        };
        canvas.rounded(outside, corners, true, true, border);
        canvas.rounded(
            Rect::new(
                outside.x + 1,
                outside.y + 1,
                outside.width - 2,
                TITLE_HEIGHT,
            ),
            inside_corners,
            true,
            false,
            title,
        );
        self.draw_content(canvas, window, contents);
        let side = self.profile.control_side();
        for &part in window.drawn_controls() {
            let Some(circle) = window.control_circle(part, side) else {
                continue;
            };
            let (active, colour) = match part {
                Part::Close => (window.closable, colour::current().button_close),
                Part::Minimise => (true, colour::current().button_minimise),
                _ => (window.can_maximise(), colour::current().button_maximise),
            };
            let fill = match focused && active {
                true => colour,
                false => colour::current().button_inactive,
            };
            let pressed = self.control_pressed == Some((slot, part))
                && self.control_hover == Some((slot, part));
            let fill = match active && pressed {
                true => paint::quarter(fill),
                false => fill,
            };
            canvas.rounded(circle, &paint::INSET_R6, true, true, fill);
            if active && self.control_hover == Some((slot, part)) {
                let glyph = match part {
                    Part::Close => &CLOSE_GLYPH,
                    Part::Minimise => &MINIMISE_GLYPH,
                    _ if window.maximised => &RESTORE_GLYPH,
                    _ => &MAXIMISE_GLYPH,
                };
                for (row, bits) in (0..).zip(glyph) {
                    for column in 0..CONTROL_GLYPH_SIZE {
                        if bits & (1 << (CONTROL_GLYPH_SIZE - 1 - column)) != 0 {
                            canvas.pixel(
                                circle.x + CONTROL_GLYPH_OFFSET + column,
                                circle.y + CONTROL_GLYPH_OFFSET + row,
                                colour::GLYPH,
                            );
                        }
                    }
                }
            }
        }
        let (suffix, suffix_ink) = match (window.not_responding, self.agent_drives(slot)) {
            (true, _) => (NOT_RESPONDING, title_text),
            (false, true) => (AGENT_SUFFIX, colour::current().accent),
            (false, false) => ("", title_text),
        };
        let room = windows::title_room(outside.width).saturating_sub(suffix.len());
        let (text, cut) = windows::cut_title(window.title(), room);
        let ellipsis = if cut { windows::ellipsis() } else { "" };
        let glyphs = text.chars().count() + ellipsis.len() + suffix.len();
        let width = glyphs as u32 * GLYPH_WIDTH as u32;
        let mut x = outside.x + outside.width.saturating_sub(width) / 2;
        let y = outside.y + 1 + (TITLE_HEIGHT - GLYPH_HEIGHT as u32) / 2;
        for (part, ink) in [
            (text, title_text),
            (ellipsis, title_text),
            (suffix, suffix_ink),
        ] {
            canvas.text(x, y, part, ink);
            x += part.chars().count() as u32 * GLYPH_WIDTH as u32;
        }
    }

    fn draw_content(&self, canvas: &mut Canvas<'_>, window: &Window, contents: &dyn Contents) {
        let content = window.content();
        let clip = canvas.clip();
        let buffer = Rect::new(
            content.x + window.buffer.x,
            content.y + window.buffer.y,
            window.buffer.width,
            window.buffer.height,
        );
        let fill = match window.ready {
            true => window.fill,
            false => colour::current().window_background,
        };
        let top = content.y.max(clip.y);
        let bottom = content.bottom().min(clip.bottom());
        let corners: &[u32] = match window.has_square_corners() {
            true => &[],
            false => &paint::INSET_INSIDE_R6,
        };
        for row in top..bottom {
            let from_bottom = content.bottom() - 1 - row;
            let inset = corners.get(from_bottom as usize).copied().unwrap_or(0);
            let left = (content.x + inset).max(clip.x);
            let right = content.right().saturating_sub(inset).min(clip.right());
            if left >= right {
                continue;
            }
            let in_buffer = window.ready && row >= buffer.y && row < buffer.bottom();
            if !in_buffer {
                canvas.row(row, left, right, fill);
                continue;
            }
            let copy_left = left.max(buffer.x).min(right);
            let copy_right = right.min(buffer.right()).max(copy_left);
            canvas.row(row, left, copy_left, fill);
            canvas.row(row, copy_right, right, fill);
            if let Some(out) = canvas.row_pixels(row, copy_left, copy_right) {
                let at = (copy_left - buffer.x, row - buffer.y);
                let blend = Blend {
                    opacity: window.opacity,
                    key: window.colour_key,
                    pixel_alpha: window.pixel_alpha,
                };
                match blend.is_opaque() {
                    true => contents.copy_row(window.id, at.0, at.1, out),
                    false => blend_row(contents, window.id, at, out, blend),
                }
            }
        }
    }

    fn draw_menu(&self, canvas: &mut Canvas<'_>) {
        let menu = self.menu();
        canvas.rounded(menu, &paint::INSET_R6, true, true, colour::current().menu_border);
        canvas.rounded(
            Rect::new(menu.x + 1, menu.y + 1, menu.width - 2, menu.height - 2),
            &paint::INSET_INSIDE_R6,
            true,
            true,
            colour::current().menu,
        );
        for (index, (label, _)) in MENU_ITEMS.iter().enumerate() {
            let top = menu.y + 1 + index as u32 * MENU_ITEM_HEIGHT;
            if self.menu_hover == Some(index) {
                canvas.fill(
                    Rect::new(menu.x + 1, top + 2, menu.width - 2, MENU_ITEM_HEIGHT - 4),
                    colour::current().menu_hover,
                );
            }
            canvas.text(
                menu.x + MENU_TEXT_X,
                top + (MENU_ITEM_HEIGHT - GLYPH_HEIGHT as u32) / 2,
                label,
                colour::current().text,
            );
        }
    }
}

/// The modifier bits of a `Key` record ([`protocol::modifier`]) for `modifiers`.
pub fn key_modifiers(modifiers: Modifiers) -> u32 {
    [
        (Modifiers::SHIFT, modifier::SHIFT),
        (Modifiers::CTRL, modifier::CTRL),
        (Modifiers::ALT, modifier::ALT),
        (Modifiers::SUPER, modifier::SUPER),
        (Modifiers::CAPS_LOCK, modifier::CAPS_LOCK),
        (Modifiers::ALT_GRAPH, modifier::ALT_GRAPH),
    ]
    .into_iter()
    .filter(|(held, _)| modifiers.contains(*held))
    .fold(0, |bits, (_, bit)| bits | bit)
}

/// The character key `code` types under the US keymap with `modifiers`: Shift and Caps Lock
/// for letters, Shift for the rest, Ctrl making a letter its control character; Enter, Tab,
/// Backspace and Esc their control characters; 0 for a key that types none.
pub fn codepoint(code: u16, modifiers: Modifiers) -> u32 {
    match code {
        key::ENTER | key::KEYPAD_ENTER => return 0x0d,
        key::TAB => return 0x09,
        key::BACKSPACE => return 0x08,
        key::ESC => return 0x1b,
        _ => {}
    }
    let Some([plain, shifted]) = printable(code) else {
        return 0;
    };
    let shift = modifiers.contains(Modifiers::SHIFT);
    let character = match plain.is_ascii_lowercase() {
        true if shift != modifiers.contains(Modifiers::CAPS_LOCK) => shifted,
        true => plain,
        false if shift => shifted,
        false => plain,
    };
    if modifiers.contains(Modifiers::CTRL) && character.is_ascii_alphabetic() {
        return u32::from(character & 0x1f);
    }
    u32::from(character)
}

fn draw_chip_text(canvas: &mut Canvas<'_>, chip: Rect, title: &str) {
    let (text, cut) = windows::cut_title(title, CHIP_GLYPHS);
    let x = chip.x + CHIP_PADDING;
    let y = chip.y + (chip.height - GLYPH_HEIGHT as u32) / 2;
    canvas.text(x, y, text, colour::current().text);
    if cut {
        let after = x + text.chars().count() as u32 * GLYPH_WIDTH as u32;
        canvas.text(after, y, windows::ellipsis(), colour::current().text);
    }
}

fn chip_rect(x: u32, title: &str) -> Rect {
    let (text, cut) = windows::cut_title(title, CHIP_GLYPHS);
    let glyphs = text.chars().count() + if cut { windows::ellipsis().len() } else { 0 };
    Rect::new(
        x,
        CHIP_Y,
        glyphs as u32 * GLYPH_WIDTH as u32 + 2 * CHIP_PADDING,
        CHIP_HEIGHT,
    )
}

fn to_top(stack: &mut [u8], length: usize, slot: usize) {
    if let Some(at) = stack[..length]
        .iter()
        .position(|&in_stack| usize::from(in_stack) == slot)
    {
        stack[at..length].rotate_left(1);
    }
}

fn remove(list: &mut [u8], length: &mut usize, slot: usize) {
    if let Some(at) = list[..*length]
        .iter()
        .position(|&in_list| usize::from(in_list) == slot)
    {
        list[at..*length].rotate_left(1);
        *length -= 1;
    }
}

pub(crate) fn contains(rect: Rect, x: u32, y: u32) -> bool {
    x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
}

fn round_percent(percent: u32, of: u32) -> u32 {
    ((u64::from(percent) * u64::from(of) + 50) / 100) as u32
}

fn span(centre: u32, half: u32, width: u32) -> (u32, u32) {
    (
        centre.saturating_sub(half).min(width),
        centre.saturating_add(half).min(width),
    )
}

fn gradient_pixel(row: u32, height: u32) -> u32 {
    let last = height.saturating_sub(1).max(1) as i64;
    let channel = |shift: u32| {
        let top = i64::from((colour::current().wallpaper_top >> shift) & 0xff);
        let bottom = i64::from((colour::current().wallpaper_bottom >> shift) & 0xff);
        ((top + (bottom - top) * i64::from(row) / last) as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

struct Writer<'a> {
    bytes: &'a mut [u8],
    length: usize,
}

impl<'a> Writer<'a> {
    fn new(bytes: &'a mut [u8]) -> Self {
        Self { bytes, length: 0 }
    }

    fn push_str(&mut self, text: &str) {
        for &byte in text.as_bytes() {
            if self.length < self.bytes.len() {
                self.bytes[self.length] = byte;
                self.length += 1;
            }
        }
    }

    fn push_number(&mut self, value: u64, minimum_digits: usize) {
        let mut digits = [0u8; 20];
        let mut count = 0;
        let mut rest = value;
        while count < minimum_digits || rest > 0 {
            digits[count] = b'0' + (rest % 10) as u8;
            rest /= 10;
            count += 1;
        }
        for &digit in digits[..count].iter().rev() {
            if self.length < self.bytes.len() {
                self.bytes[self.length] = digit;
                self.length += 1;
            }
        }
    }
}

const BLEND_CHUNK: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Blend {
    opacity: u8,
    key: Option<u32>,
    pixel_alpha: bool,
}

impl Blend {
    fn is_opaque(&self) -> bool {
        self.opacity == u8::MAX && self.key.is_none() && !self.pixel_alpha
    }

    fn pixel(&self, over: u32, under: u32) -> u32 {
        match self.key {
            Some(key) if over & 0x00ff_ffff == key => under,
            _ if self.pixel_alpha => mix_premultiplied(over, under, self.opacity),
            _ => mix(over, under, self.opacity),
        }
    }
}

fn blend_row(
    contents: &dyn Contents,
    window: WindowId,
    at: (u32, u32),
    out: &mut [u32],
    blend: Blend,
) {
    let mut under = [0u32; BLEND_CHUNK];
    let mut start = 0;
    while start < out.len() {
        let end = (start + BLEND_CHUNK).min(out.len());
        let part = &mut out[start..end];
        under[..part.len()].copy_from_slice(part);
        contents.copy_row(window, at.0 + start as u32, at.1, part);
        for (pixel, &below) in part.iter_mut().zip(&under) {
            *pixel = blend.pixel(*pixel, below);
        }
        start = end;
    }
}

fn mix(over: u32, under: u32, alpha: u8) -> u32 {
    let alpha = u32::from(alpha);
    [16, 8, 0].into_iter().fold(0, |mixed, shift| {
        let top = over >> shift & 0xff;
        let bottom = under >> shift & 0xff;
        mixed | ((top * alpha + bottom * (255 - alpha) + 127) / 255) << shift
    })
}

fn mix_premultiplied(over: u32, under: u32, opacity: u8) -> u32 {
    let opacity = u32::from(opacity);
    let scale = |value: u32| (value * opacity + 127) / 255;
    let alpha = scale(over >> 24);
    [16, 8, 0].into_iter().fold(0, |mixed, shift| {
        let top = scale(over >> shift & 0xff);
        let bottom = under >> shift & 0xff;
        mixed | (top + (bottom * (255 - alpha) + 127) / 255).min(255) << shift
    })
}
