//! What Settings reports about the system and the choices it shows, gathered by the program
//! from the kernel (or made up by a test), so the window and `settings` show the same values.

/// `/proc/driver/power` in the example facts (D599).
pub const EXAMPLE_POWER: &str =
    "lid open\nac offline\nbattery 0 87% discharging\nthermal 0 47.0 limit 95.0\ndock detached";

use eggos_net::status::InterfaceStatus;
use eggos_settings_file::clock_sync::Record;
use eggos_settings_file::placement::Placement;
use eggos_settings_file::{
    DisplayAccessibility, InputPreferences, KeyAccessibility, KeyboardLayoutSet, SwitchKey,
};
use eggos_toolkit::screen_names::{MOST_SCREENS, ScreenName};
use eggos_toolkit::text::Text;
use eggos_toolkit::theme::Theme;

/// The system's facts and the current choices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Facts {
    /// EggOS's version.
    pub version: &'static str,
    /// The machine's architecture, as `uname -m` says it.
    pub architecture: Text<16>,
    /// CPUs online.
    pub cpus: u32,
    /// Memory in whole MB.
    pub memory_mb: u64,
    /// Seconds since boot.
    pub uptime_s: u64,
    /// The screen's size in pixels.
    pub resolution: (u32, u32),
    /// The size saved for the next boot, `display.resolution`: `None` for the display's own
    /// (D287).
    pub resolution_choice: Option<(u32, u32)>,
    /// Whether the display can change size (`/proc/driver/display`, D287).
    pub resolution_changeable: bool,
    /// The display's scale as saved for the next boot (the scale in force when none is saved).
    pub scale: u32,
    /// The scale the display shows at now (D195).
    pub scale_in_force: u32,
    /// The desktop's layout profile: its index in the settings file's `PROFILES`.
    pub profile: usize,
    /// The desktop's theme, `appearance.theme` (D219).
    pub theme: Theme,
    /// Whether `/home` is on a disk, so a choice survives a power-off.
    pub on_disk: bool,
    /// The wall clock: seconds since 1970-01-01 00:00:00 UTC (D150).
    pub now_s: u64,
    /// Whether the machine has a hardware clock (`/proc/driver/rtc`), which keeps a set time.
    pub hardware_clock: bool,
    /// The keyboard layout: its index in the settings file's `KEYBOARD_LAYOUTS` (D185).
    pub keyboard_layout: usize,
    /// The layouts the switch key cycles through (D221).
    pub keyboard_layouts: KeyboardLayoutSet,
    /// The key that switches layouts (D221).
    pub switch_key: SwitchKey,
    /// Whether the machine has a keyboard.
    pub keyboard: bool,
    /// Whether Caps Lock is on.
    pub caps_lock: bool,
    /// The time zone: its index in `eggos_calendar::zone::ZONES` (D194).
    pub time_zone: usize,
    /// Whether the clock is set from the network, `time.automatic` (D225).
    pub time_automatic: bool,
    /// What the last network clock sync did, from `/run/eggos/clock-sync` (D225).
    pub clock_sync: Option<Record>,
    /// The mouse and key preferences (D195).
    pub input: InputPreferences,
    /// Sticky keys and slow keys (D205).
    pub keys: KeyAccessibility,
    /// The screen reader's settings (D603).
    pub screen_reader: eggos_settings_file::ScreenReaderSettings,
    /// High contrast and reduced motion (D224).
    pub display: DisplayAccessibility,
    /// The network adapter as `/proc/net/interfaces` reports it; `None` on a machine without
    /// one (D225).
    pub network_adapter: Option<InterfaceStatus>,
    /// The power state as `/proc/driver/power` reports it (D599).
    pub power: eggos_device_list::power::PowerFacts,
    /// The pointing devices present, from `/proc/driver/pointers` (D601).
    pub pointing_devices: eggos_device_list::pointers::PointingDevices,
    /// Each pointing device's own preferences, device `n` at `n - 1` (D601).
    pub device_input:
        [eggos_settings_file::DeviceInputPreferences; eggos_settings_file::MOST_POINTING_DEVICES],
    /// Whether the machine can sleep: `/sys/power/state` lists `mem` (D597, D599).
    pub sleep_available: bool,
    /// What closing the lid does, `power.lid_action` (D599).
    pub lid_action: eggos_settings_file::LidAction,
    /// `update.policy`, `None` without the `management` component (D658).
    pub update_policy: Option<eggos_components::state::UpdatePolicy>,
    /// `shell.form`: its index in [`FORM_SETTINGS`] (D303).
    pub form_setting: usize,
    /// The form on screen: its index in [`FORMS_IN_USE`] (D303).
    pub form_in_use: usize,
    /// The input kinds present: touch 1, keyboard 2, pointer 4, remote 8 (D303).
    pub input_kinds: u32,
    /// `keyboard.on_screen`: its index in `KEYBOARD_ON_SCREEN_MODES` (D314).
    pub on_screen_keyboard: usize,
    /// `display.rotation`: its index in `DISPLAY_ROTATIONS` (D330).
    pub rotation: usize,
    /// The screens, the main one first (#231): the first `screen_count` are there.
    pub screens: [ScreenName; MOST_SCREENS],
    pub screen_count: usize,
    /// `display.arrangement`, `display.main` and `display.others`: their indexes in
    /// `DISPLAY_ARRANGEMENTS`, `DISPLAY_MAINS` and `DISPLAY_OTHERS_SIDES` (#231).
    pub screen_settings: [usize; 3],
    /// `display.placement`: each screen's own place, scale and rotation (#236).
    pub placement: Placement,
}

impl Facts {
    /// The screens there are, the main one first (#231).
    pub fn screens(&self) -> &[ScreenName] {
        &self.screens[..self.screen_count.min(MOST_SCREENS)]
    }
}

fn example_screens() -> [ScreenName; MOST_SCREENS] {
    let mut screens = [ScreenName::default(); MOST_SCREENS];
    screens[0] = ScreenName {
        name: "Built-in".into(),
        width: 1280,
        height: 800,
        main: true,
        built_in: true,
    };
    screens[1] = ScreenName {
        name: "HDMI 1".into(),
        width: 1920,
        height: 1080,
        main: false,
        built_in: false,
    };
    screens
}

/// The values `shell.form` takes, in `SET_FORM`'s numbering (D303).
pub const FORM_SETTINGS: [&str; 5] = ["auto", "desktop", "tablet", "phone", "tv"];
/// The forms `shell.form_in_use` says, in `GET_FORM`'s numbering (D303).
pub const FORMS_IN_USE: [&str; 5] = ["desktop", "tablet", "phone", "tv", "console"];
/// The input kinds `input.present` names, in their bits' order (D303).
pub const INPUT_KINDS: [&str; 4] = ["touch", "keyboard", "pointer", "remote"];

/// The `/proc/net/interfaces` line of [`Facts::example`]'s adapter: connected as
/// `10.0.2.15/24` through the router `10.0.2.2` with the DNS server `10.0.2.3`, 86342 of 86400
/// seconds of lease left, 3,600,000 bytes received in 2,905 packets and 1,300,000 sent in 812.
pub const EXAMPLE_ADAPTER: &str = "eth0 up 52:54:00:12:34:56 1500 configured 10.0.2.15/24 \
                                   10.0.2.2 10.0.2.3 10.0.2.2 86342 86400 2905 3600000 0 0 812 \
                                   1300000 0\n";

impl Facts {
    /// The facts of a 1280x800 aarch64 machine with 4 CPUs and 1 GiB, up 1:02:05, in the
    /// macOS profile with a disk, a hardware clock reading Thursday 29 October 2026, 14:05:09
    /// UTC, a keyboard in the US layout with Caps Lock off and the network adapter of
    /// [`EXAMPLE_ADAPTER`]: what tests show.
    pub fn example() -> Self {
        Self {
            version: "0.2.0",
            architecture: Text::from("aarch64"),
            cpus: 4,
            memory_mb: 1024,
            uptime_s: 3725,
            resolution: (1280, 800),
            resolution_choice: None,
            resolution_changeable: true,
            scale: 1,
            scale_in_force: 1,
            profile: 1,
            theme: Theme::Dark,
            on_disk: true,
            now_s: 1_793_282_709,
            hardware_clock: true,
            keyboard_layout: 0,
            keyboard_layouts: KeyboardLayoutSet::DEFAULT,
            switch_key: SwitchKey::Profile,
            time_zone: utc_zone(),
            time_automatic: true,
            clock_sync: None,
            keyboard: true,
            caps_lock: false,
            input: InputPreferences::DEFAULT,
            keys: KeyAccessibility::DEFAULT,
            screen_reader: eggos_settings_file::ScreenReaderSettings::DEFAULT,
            display: DisplayAccessibility::DEFAULT,
            network_adapter: eggos_net::status::parse_interface(EXAMPLE_ADAPTER.as_bytes()),
            power: eggos_device_list::power::PowerFacts::parse(EXAMPLE_POWER.as_bytes()),
            sleep_available: false,
            pointing_devices: eggos_device_list::pointers::PointingDevices::default(),
            device_input: Default::default(),
            lid_action: eggos_settings_file::LidAction::Sleep,
            update_policy: None,
            form_setting: 0,
            on_screen_keyboard: 0,
            rotation: 0,
            screens: example_screens(),
            screen_count: 2,
            screen_settings: [0; 3],
            placement: Placement::AUTOMATIC,
            form_in_use: 0,
            input_kinds: 6,
        }
    }
}

/// The index of `UTC` in `eggos_calendar::zone::ZONES`.
pub fn utc_zone() -> usize {
    zone_index("UTC").unwrap_or(0)
}

/// The index of the zone `name` in `eggos_calendar::zone::ZONES`.
pub fn zone_index(name: &str) -> Option<usize> {
    eggos_calendar::zone::ZONES
        .binary_search_by(|(zone, _)| (*zone).cmp(name))
        .ok()
}
