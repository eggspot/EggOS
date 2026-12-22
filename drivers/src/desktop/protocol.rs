//! The `/dev/window` contract (D127, docs/windows.md): the limits, the `ioctl` request numbers
//! and the layouts of their arguments, and the event records `read` returns. Every field is a
//! 32-bit or 64-bit integer in the machine's byte order, at the offset docs/windows.md gives.

use crate::display::Rect;

/// Windows the server holds at once, the terminal's included.
pub const MAX_WINDOWS: usize = 64;
/// Windows one client (one open `/dev/window`) holds at once.
pub const MAX_WINDOWS_PER_CLIENT: usize = 16;
/// Clients (open descriptions of `/dev/window`) the server serves at once.
pub const MAX_CLIENTS: usize = 64;
/// Records one client's event queue holds.
pub const QUEUE_CAPACITY: usize = 256;
/// The longest title, in bytes of UTF-8.
pub const TITLE_CAPACITY: usize = 64;
/// The most rectangles one commit names.
pub const MAX_COMMIT_RECTS: usize = 8;
/// `ShowGpuBuffer`'s descriptor that shows the window's own pixels again (D461).
pub const NO_GPU_BUFFER: u32 = u32::MAX;
/// The longest pool of labels `SetMenu` carries, in bytes.
pub const MENU_POOL_CAPACITY: usize = 248;
/// The most menus one window's main menu holds.
pub const MAX_MENUS: usize = 6;
/// The most entries, items and separators, one menu holds.
pub const MAX_MENU_ENTRIES: usize = 16;
/// The longest item label `ChooseMenu` carries, in bytes: room for the longest a pool holds
/// (the pool less an empty menu's `M\n` and the item's `I`, tab and `\n`), the argument 260.
pub const MENU_LABEL_CAPACITY: usize = 244;
/// The largest element tree an app answers `GET_TREE` with, in bytes (D161).
pub const MAX_TREE_BYTES: usize = 64 * 1024;
/// The longest text `ACT_ON_ELEMENT` carries, in bytes (D161).
pub const ELEMENT_TEXT_CAPACITY: usize = 232;
/// How long `GET_TREE` and `ACT_ON_ELEMENT` wait for the app's answer, in ms (D161).
pub const QUERY_ANSWER_MS: u32 = 500;
/// The size of one event record.
pub const EVENT_SIZE: usize = 32;
/// The `ioctl` type byte of every request (`_IOC_TYPE`).
pub const IOCTL_TYPE: u8 = b'w';

const WRITE: u32 = 1;
const READ: u32 = 2;

const fn encode(direction: u32, number: u32, size: usize) -> u32 {
    direction << 30 | (size as u32) << 16 | (IOCTL_TYPE as u32) << 8 | number
}

/// The most bytes `SHOW_NOTICE` shows (D590).
pub const NOTICE_TEXT_CAPACITY: usize = 64;
/// Where `SHOW_NOTICE`'s text starts.
pub const NOTICE_TEXT: usize = 8;

/// `SET_DEVICE_INPUT_PREFERENCES`' device for every mouse (D589).
pub const EVERY_DEVICE: u32 = u32::MAX;

/// The most screens `GET_SCREENS` lists.
pub const MAX_SCREENS: usize = 8;

/// The most bytes of `display.placement`'s value `SET_SCREEN_PLACEMENT` takes (#236).
pub const PLACEMENT_BYTES: usize = 320;

/// `GET_SCREEN_NAMES`' reply (#231): the count, then for each screen its id, its flags
/// ([`screen_flags`]), its device's width and height and its name, NUL-padded.
pub mod screen_names_reply {
    pub const COUNT: usize = 0;
    pub const FIRST: usize = 4;
    pub const ENTRY: usize = 32;
    pub const ID: usize = 0;
    pub const FLAGS: usize = 4;
    pub const WIDTH: usize = 8;
    pub const HEIGHT: usize = 12;
    pub const NAME: usize = 16;
    pub const NAME_BYTES: usize = 16;
}

/// The flags of a screen in `GET_SCREEN_NAMES`' reply.
pub mod screen_flags {
    pub const MAIN: u32 = 1 << 0;
    pub const BUILT_IN: u32 = 1 << 1;
}

/// `GET_SCREENS`'s reply: the count, then the entries.
pub mod screens_reply {
    pub const COUNT: usize = 0;
    pub const FIRST: usize = 4;
    pub const ENTRY: usize = 24;
}

/// The argument sizes of the requests, in bytes.
pub mod size {
    pub const CREATE: usize = 32;
    pub const SET_TITLE: usize = 72;
    pub const SET_SIZE: usize = 24;
    pub const SET_MINIMUM_SIZE: usize = 12;
    pub const SET_POSITION: usize = 12;
    pub const SET_STATE: usize = 8;
    pub const SET_POINTER: usize = 8;
    pub const COMMIT: usize = 136;
    pub const DESTROY: usize = 4;
    pub const GET_WORK_AREA: usize = 20;
    pub const GET_SCREENS: usize = 4 + super::MAX_SCREENS * super::screens_reply::ENTRY;
    pub const GET_SCREEN_NAMES: usize = 4 + super::MAX_SCREENS * super::screen_names_reply::ENTRY;
    pub const LIST_WINDOW: usize = 96;
    pub const MANAGE_WINDOW: usize = 16;
    pub const GET_PROFILE: usize = 4;
    pub const SET_PROFILE: usize = 4;
    pub const APPS_CHANGED: usize = 0;
    pub const OPEN_APP: usize = 68;
    pub const GET_LAUNCH: usize =
        super::get_launch_reply::COMMAND + crate::desktop::catalogue::COMMAND_CAPACITY;
    pub const TYPE_IN_TERMINAL: usize = 260;
    pub const START_MOVE_OR_RESIZE: usize = 12;
    pub const CAPTURE_WINDOW: usize = 40;
    pub const SEND_INPUT: usize = 24;
    pub const SET_MENU: usize = 256;
    pub const GET_MENU: usize = 256;
    pub const CHOOSE_MENU: usize = super::choose_menu_request::LABEL + super::MENU_LABEL_CAPACITY;
    pub const GET_TREE: usize = 32;
    pub const ACT_ON_ELEMENT: usize = super::act_request::TEXT + super::ELEMENT_TEXT_CAPACITY;
    pub const READ_QUERY: usize = super::read_query_reply::TEXT + super::ELEMENT_TEXT_CAPACITY;
    pub const ANSWER_QUERY: usize = 24;
    pub const GET_PLACEMENT: usize = 20;
    pub const GET_KEYBOARD_LAYOUT: usize = 8;
    pub const SET_KEYBOARD_LAYOUT: usize = 4;
    pub const SET_INPUT_PREFERENCES: usize = 20;
    pub const SET_DEVICE_INPUT_PREFERENCES: usize = 20;
    pub const CAPTURE_SCREEN: usize = 48;
    pub const SHOW_NOTICE: usize = 8 + super::NOTICE_TEXT_CAPACITY;
    pub const PICK_REGION: usize = 4;
    pub const SET_LID_ACTION: usize = 4;
    pub const SET_ACCESSIBILITY: usize = 28;
    pub const REPORT_ELEMENT: usize = 48;
    pub const READ_READER_LOG: usize = 24;
    pub const SAY: usize = 24;
    pub const SET_LEVEL: usize = 8;
    pub const SET_SOUND: usize = 32;
    pub const SET_CLIPBOARD: usize = 16;
    pub const GET_CLIPBOARD: usize = 32;
    pub const LIST_DESKTOPS: usize = 16;
    pub const DESKTOP_ACTION: usize = 16;
    pub const SET_KEY_ACCESSIBILITY: usize = 32;
    pub const CHANGE_FLAGS: usize = 12;
    pub const GET_PALETTE: usize = 4;
    pub const SET_PALETTE: usize = 4;
    pub const SET_KEYBOARD_LAYOUTS: usize = 12;
    pub const GET_REDUCE_MOTION: usize = 4;
    pub const SET_REDUCE_MOTION: usize = 4;
    pub const GET_FORM: usize = 12;
    pub const SET_FORM: usize = 4;
    pub const SHELL_NAVIGATE: usize = 4;
    pub const BACK_UNUSED: usize = 4;
    pub const SET_TEXT_FOCUS: usize = 16;
    pub const ON_SCREEN_KEYBOARD: usize = 20;
    pub const SET_ROTATION: usize = 4;
    pub const SET_SCREENS: usize = 8;
    pub const SET_SCREEN_PLACEMENT: usize = 4 + super::PLACEMENT_BYTES;
    pub const SET_TRAY_ICON: usize = super::set_tray_icon_request::PIXELS + 8;
    pub const SET_LAYERED: usize = 16;
    pub const SHOW_SHELL_MENU: usize = 16;
    pub const RAISE_WINDOW: usize = 4;
    pub const START_DRAG: usize = super::start_drag_request::TEXT + super::CARRY_TEXT_BYTES;
    pub const GET_DRAG: usize = 32;
    pub const REGISTER_HOT_KEY: usize = 16;
    pub const SHOW_GPU_BUFFER: usize = 24;
    /// The largest argument.
    pub const LARGEST: usize = TYPE_IN_TERMINAL;
}

/// The request numbers, Linux's `_IOC` encoding: direction, argument size, [`IOCTL_TYPE`] and
/// the request's own number.
pub mod request {
    use super::{READ, WRITE, encode, size};

    pub const CREATE: u32 = encode(READ | WRITE, 1, size::CREATE);
    pub const SET_TITLE: u32 = encode(WRITE, 2, size::SET_TITLE);
    pub const SET_SIZE: u32 = encode(READ | WRITE, 3, size::SET_SIZE);
    pub const SET_MINIMUM_SIZE: u32 = encode(WRITE, 4, size::SET_MINIMUM_SIZE);
    pub const SET_POSITION: u32 = encode(WRITE, 5, size::SET_POSITION);
    pub const SET_STATE: u32 = encode(WRITE, 6, size::SET_STATE);
    pub const SET_POINTER: u32 = encode(WRITE, 7, size::SET_POINTER);
    pub const COMMIT: u32 = encode(WRITE, 8, size::COMMIT);
    pub const DESTROY: u32 = encode(WRITE, 9, size::DESTROY);
    pub const GET_WORK_AREA: u32 = encode(READ, 10, size::GET_WORK_AREA);
    pub const LIST_WINDOW: u32 = encode(READ | WRITE, 11, size::LIST_WINDOW);
    pub const MANAGE_WINDOW: u32 = encode(WRITE, 12, size::MANAGE_WINDOW);
    pub const GET_PROFILE: u32 = encode(READ, 13, size::GET_PROFILE);
    pub const SET_PROFILE: u32 = encode(WRITE, 14, size::SET_PROFILE);
    pub const APPS_CHANGED: u32 = encode(0, 15, size::APPS_CHANGED);
    pub const OPEN_APP: u32 = encode(WRITE, 16, size::OPEN_APP);
    pub const TYPE_IN_TERMINAL: u32 = encode(WRITE, 17, size::TYPE_IN_TERMINAL);
    pub const START_MOVE_OR_RESIZE: u32 = encode(WRITE, 18, size::START_MOVE_OR_RESIZE);
    pub const CAPTURE_WINDOW: u32 = encode(READ | WRITE, 19, size::CAPTURE_WINDOW);
    pub const SEND_INPUT: u32 = encode(READ | WRITE, 20, size::SEND_INPUT);
    pub const SET_MENU: u32 = encode(WRITE, 21, size::SET_MENU);
    pub const GET_MENU: u32 = encode(READ | WRITE, 22, size::GET_MENU);
    pub const CHOOSE_MENU: u32 = encode(WRITE, 23, size::CHOOSE_MENU);
    pub const GET_TREE: u32 = encode(READ | WRITE, 24, size::GET_TREE);
    pub const ACT_ON_ELEMENT: u32 = encode(READ | WRITE, 25, size::ACT_ON_ELEMENT);
    pub const READ_QUERY: u32 = encode(READ | WRITE, 26, size::READ_QUERY);
    pub const ANSWER_QUERY: u32 = encode(WRITE, 27, size::ANSWER_QUERY);
    pub const GET_PLACEMENT: u32 = encode(READ | WRITE, 28, size::GET_PLACEMENT);
    pub const GET_KEYBOARD_LAYOUT: u32 = encode(READ, 29, size::GET_KEYBOARD_LAYOUT);
    pub const SET_KEYBOARD_LAYOUT: u32 = encode(WRITE, 30, size::SET_KEYBOARD_LAYOUT);
    pub const SET_INPUT_PREFERENCES: u32 = encode(WRITE, 31, size::SET_INPUT_PREFERENCES);
    pub const SET_CLIPBOARD: u32 = encode(WRITE, 32, size::SET_CLIPBOARD);
    pub const GET_CLIPBOARD: u32 = encode(READ | WRITE, 33, size::GET_CLIPBOARD);
    pub const LIST_DESKTOPS: u32 = encode(READ, 34, size::LIST_DESKTOPS);
    pub const DESKTOP_ACTION: u32 = encode(READ | WRITE, 35, size::DESKTOP_ACTION);
    pub const SET_KEY_ACCESSIBILITY: u32 = encode(WRITE, 36, size::SET_KEY_ACCESSIBILITY);
    pub const CHANGE_FLAGS: u32 = encode(WRITE, 37, size::CHANGE_FLAGS);
    pub const GET_PALETTE: u32 = encode(READ, 39, size::GET_PALETTE);
    pub const SET_PALETTE: u32 = encode(WRITE, 40, size::SET_PALETTE);
    pub const SET_KEYBOARD_LAYOUTS: u32 = encode(WRITE, 38, size::SET_KEYBOARD_LAYOUTS);
    pub const GET_REDUCE_MOTION: u32 = encode(READ, 41, size::GET_REDUCE_MOTION);
    pub const SET_REDUCE_MOTION: u32 = encode(WRITE, 42, size::SET_REDUCE_MOTION);
    pub const GET_LAUNCH: u32 = encode(READ | WRITE, 43, size::GET_LAUNCH);
    pub const GET_FORM: u32 = encode(READ, 44, size::GET_FORM);
    pub const SET_FORM: u32 = encode(WRITE, 45, size::SET_FORM);
    pub const SHELL_NAVIGATE: u32 = encode(WRITE, 46, size::SHELL_NAVIGATE);
    pub const BACK_UNUSED: u32 = encode(WRITE, 47, size::BACK_UNUSED);
    pub const SET_TEXT_FOCUS: u32 = encode(WRITE, 48, size::SET_TEXT_FOCUS);
    pub const ON_SCREEN_KEYBOARD: u32 = encode(READ | WRITE, 49, size::ON_SCREEN_KEYBOARD);
    pub const SET_ROTATION: u32 = encode(WRITE, 50, size::SET_ROTATION);
    pub const SET_TRAY_ICON: u32 = encode(WRITE, 51, size::SET_TRAY_ICON);
    pub const SET_LAYERED: u32 = encode(WRITE, 52, size::SET_LAYERED);
    pub const SHOW_SHELL_MENU: u32 = encode(WRITE, 53, size::SHOW_SHELL_MENU);
    pub const RAISE_WINDOW: u32 = encode(WRITE, 54, size::RAISE_WINDOW);
    pub const START_DRAG: u32 = encode(WRITE, 55, size::START_DRAG);
    pub const GET_DRAG: u32 = encode(READ | WRITE, 56, size::GET_DRAG);
    pub const REGISTER_HOT_KEY: u32 = encode(WRITE, 57, size::REGISTER_HOT_KEY);
    pub const SHOW_GPU_BUFFER: u32 = encode(WRITE, 58, size::SHOW_GPU_BUFFER);
    pub const GET_SCREENS: u32 = encode(READ, 59, size::GET_SCREENS);
    pub const SET_DEVICE_INPUT_PREFERENCES: u32 =
        encode(WRITE, 60, size::SET_DEVICE_INPUT_PREFERENCES);
    pub const CAPTURE_SCREEN: u32 = encode(READ | WRITE, 61, size::CAPTURE_SCREEN);
    pub const SHOW_NOTICE: u32 = encode(WRITE, 62, size::SHOW_NOTICE);
    pub const PICK_REGION: u32 = encode(WRITE, 63, size::PICK_REGION);
    pub const SET_LID_ACTION: u32 = encode(WRITE, 64, size::SET_LID_ACTION);
    pub const SET_ACCESSIBILITY: u32 = encode(WRITE, 65, size::SET_ACCESSIBILITY);
    pub const REPORT_ELEMENT: u32 = encode(WRITE, 66, size::REPORT_ELEMENT);
    pub const READ_READER_LOG: u32 = encode(READ | WRITE, 67, size::READ_READER_LOG);
    pub const SAY: u32 = encode(WRITE, 68, size::SAY);
    pub const SET_LEVEL: u32 = encode(WRITE, 69, size::SET_LEVEL);
    pub const SET_SOUND: u32 = encode(WRITE, 70, size::SET_SOUND);
    pub const SET_SCREENS: u32 = encode(WRITE, 71, size::SET_SCREENS);
    pub const GET_SCREEN_NAMES: u32 = encode(READ, 72, size::GET_SCREEN_NAMES);
    pub const SET_SCREEN_PLACEMENT: u32 = encode(WRITE, 73, size::SET_SCREEN_PLACEMENT);
}

/// `ON_SCREEN_KEYBOARD`'s word, what `wm keyboard` asks (D314), and its reply: whether the
/// keyboard shows, then the panel's x, y, width and height.
pub mod on_screen_keyboard {
    pub const STATUS: u32 = 0;
    pub const SHOW: u32 = 1;
    pub const HIDE: u32 = 2;
    /// This word plus the mode (auto, always, never as 0 to 2) sets `keyboard.on_screen`.
    pub const SET_MODE: u32 = 3;
    pub const SHOWN: usize = 0;
    pub const PANEL: usize = 4;
}

/// `GET_FORM`'s reply (D303): the form in use, the setting and the input kinds, one word each.
pub mod get_form_reply {
    pub const FORM: usize = 0;
    pub const SETTING: usize = 4;
    pub const INPUTS: usize = 8;
    /// The form numbers, in this order.
    pub const FORMS: [crate::desktop::Form; 5] = [
        crate::desktop::Form::Desktop,
        crate::desktop::Form::Tablet,
        crate::desktop::Form::Phone,
        crate::desktop::Form::Tv,
        crate::desktop::Form::Console,
    ];
    /// The input kinds' bits: touch, keyboard, pointer, remote.
    pub const TOUCH: u32 = 1;
    pub const KEYBOARD: u32 = 2;
    pub const POINTER: u32 = 4;
    pub const REMOTE: u32 = 8;
}

/// `SHELL_NAVIGATE`'s word: what the shell does, as `wm home` and `wm back` ask (D303).
pub mod shell_navigate {
    pub const HOME: u32 = 0;
    pub const BACK: u32 = 1;
}

/// What `StartMoveOrResize` starts.
pub mod move_or_resize {
    /// The window follows the pointer, as when its title bar is dragged.
    pub const MOVE: u32 = 0;
    /// The window's edges follow the pointer, as when they are dragged.
    pub const RESIZE: u32 = 1;
}

/// What `SendInput` sends to the window it names.
pub mod input_kind {
    /// The pointer moves to (`x`, `y`) in the window's content.
    pub const POINTER_MOVE: u32 = 0;
    /// Button `code` is pressed and released at (`x`, `y`).
    pub const CLICK: u32 = 1;
    /// The wheel turns by `value` notches (up when positive) and sideways by `code` notches
    /// (right when positive, as a signed word) at (`x`, `y`); not both 0 (D162).
    pub const WHEEL: u32 = 2;
    /// Key `code` is pressed and released with the [`super::modifier`] bits in `value` held.
    pub const KEY: u32 = 3;
    /// The printable ASCII character `code` is typed, as the US keymap types it.
    pub const CHARACTER: u32 = 4;
    /// Button `code` is clicked twice at (`x`, `y`) in one step, a double-click (D162).
    pub const DOUBLE_CLICK: u32 = 5;
    /// Button `code` is pressed at (`x`, `y`), the pointer moves to the point `value` holds
    /// ([`super::drag_end`]) in [`super::DRAG_STEPS`] moves, and the button is released there
    /// (D162).
    pub const DRAG: u32 = 6;
}

/// The most wheel notches one `SendInput` turns, either way and on either axis; more are
/// clamped to it.
pub const MAX_WHEEL_NOTCHES: i32 = 16;

/// The pointer moves a `Drag` makes from where it presses to where it releases.
pub const DRAG_STEPS: u32 = 8;

/// A `Drag`'s end point as its `value` carries it: `x` in the low 16 bits, `y` in the high.
pub const fn drag_end(x: u16, y: u16) -> u32 {
    x as u32 | ((y as u32) << 16)
}

/// Where `SendInput` writes back which window the input went to and how (D162).
pub mod send_input_reply {
    /// The window that got the input, or the open dialog that refused it.
    pub const RECEIVER: usize = 0;
    /// One of [`super::input_outcome`].
    pub const OUTCOME: usize = 4;
}

/// What became of `SendInput`'s input.
pub mod input_outcome {
    /// The window named got it.
    pub const SENT: u32 = 0;
    /// The window named has a dialog open: keys and characters went to the dialog, as a
    /// person's would.
    pub const SENT_TO_DIALOG: u32 = 1;
    /// The window named has a dialog open: pointer input is not sent, since its point means
    /// nothing in the dialog; aim at the dialog instead.
    pub const DIALOG_OPEN: u32 = 2;
}

/// The longest app name `OpenApp` carries, in bytes.
pub const APP_NAME_CAPACITY: usize = size::OPEN_APP - 4;

/// `GET_LAUNCH`'s reply (D243): how the desktop would launch the app named in the request, as
/// [`crate::desktop::catalogue::Launch`] says, its command after its length.
pub mod get_launch_reply {
    pub const KIND: usize = 0;
    pub const LENGTH: usize = 4;
    pub const COMMAND: usize = 8;
    /// A program started as a process: its path, then each argument, NUL-separated.
    pub const START: u32 = 1;
    /// A line the desktop types in the terminal.
    pub const TYPE: u32 = 2;
}
/// The longest line `TypeInTerminal` carries, in bytes.
pub const TERMINAL_LINE_CAPACITY: usize = size::TYPE_IN_TERMINAL - 4;

/// The flags `Create` takes.
pub mod flags {
    /// The window keeps its size: no resize zones, no maximise (item 31).
    pub const FIXED_SIZE: u32 = 1;
    /// The window takes every Ctrl key the shell's shortcuts would otherwise take.
    pub const TAKES_CTRL_KEYS: u32 = 2;
    /// The window takes input from the person only: `SendInput` and `ChooseMenu` aimed at it
    /// are refused with `NotAllowed` (the grant prompt, D193).
    pub const PERSON_INPUT_ONLY: u32 = 4;
    /// The window's pixels are for the person's eyes only: `CaptureWindow` of it is refused
    /// with `PersonViewOnly` (a pairing code on screen, D193).
    pub const PERSON_VIEW_ONLY: u32 = 8;
    /// The window takes the `Back` key and says when it did not use it (`BackUnused`), so
    /// the shell goes back past it (D305).
    pub const HANDLES_BACK: u32 = 16;
    /// The window moves its own focus with the arrows, so a TV drives it by keys; without
    /// it, a TV drives it with a pointer the arrows move (D309).
    pub const FOCUS_NAVIGABLE: u32 = 32;
    /// Every flag there is.
    pub const KNOWN: u32 = FIXED_SIZE
        | TAKES_CTRL_KEYS
        | PERSON_INPUT_ONLY
        | PERSON_VIEW_ONLY
        | HANDLES_BACK
        | FOCUS_NAVIGABLE;
    /// The flags `ChangeFlags` may turn on or off on a live window.
    pub const CHANGEABLE: u32 = PERSON_VIEW_ONLY | HANDLES_BACK;
}

/// The kinds of event records.
pub mod event {
    pub const POINTER_ENTER: u16 = 1;
    pub const POINTER_MOVE: u16 = 2;
    pub const POINTER_LEAVE: u16 = 3;
    pub const BUTTON: u16 = 4;
    /// `d` notches up when positive; when `d` is 0, `c` notches sideways, right when positive
    /// (D162).
    pub const WHEEL: u16 = 5;
    pub const KEY: u16 = 6;
    pub const FOCUS_IN: u16 = 7;
    pub const FOCUS_OUT: u16 = 8;
    pub const CLOSE_REQUEST: u16 = 9;
    pub const RESIZE: u16 = 10;
    pub const STATE_CHANGED: u16 = 11;
    pub const SCALE: u16 = 12;
    pub const OVERFLOW: u16 = 13;
    pub const MENU_CHOSEN: u16 = 14;
    pub const QUERY: u16 = 15;
    /// The desktop's palette changed to index `a` (D219), or whether motion is reduced to `b`
    /// (1 reduced, D224): repaint the whole window.
    pub const PALETTE_CHANGED: u16 = 16;
    /// A pointer event on notification-area icon `b` of the window (D357): `a` the Windows
    /// message it stands for (`WM_LBUTTONUP`, ...), `c` and `d` the screen point.
    pub const TRAY: u16 = 17;
    /// The shell menu the window showed closed (D371): `a` the chosen entry's index plus 1, 0
    /// when nothing was chosen; `c` and `d` the screen point.
    pub const SHELL_MENU: u16 = 18;
    /// A drag between windows is over this window (D393): `a` and `b` the content point, `c`
    /// the payload's kind, `d` its serial.
    pub const DRAG_OVER: u16 = 19;
    /// The drag between windows left this window.
    pub const DRAG_LEAVE: u16 = 20;
    /// The drag between windows was let go over this window: read its payload with
    /// `GET_DRAG`; the fields as [`DRAG_OVER`].
    pub const DROP: u16 = 21;
    /// This window's drag between windows ended: `a` 1 when it was dropped on a window, 0
    /// when it was cancelled; `c` and `d` as [`DRAG_OVER`].
    pub const DRAG_ENDED: u16 = 22;
    /// A hot key of the window was pressed (D398): `a` its id, `c` the key, `d` the
    /// modifiers held.
    pub const HOT_KEY: u16 = 23;
    /// Whether the window server wants the focused element reported (D603): `a` 1 while the
    /// screen reader or zoom is on, 0 else. The app then sends `REPORT_ELEMENT` on every focus
    /// move and every change of the focused element's value or state.
    pub const READER_CHANGED: u16 = 24;
    /// A finger beyond the first touched the window (D604): `a`, `b` where, in content pixels;
    /// `c` the finger (1 the second, 2 the third); `d` 0 down, 1 moved, 2 lifted. The first
    /// finger is the pointer and its left button.
    pub const TOUCH: u16 = 25;
    /// Two fingers spread or closed over the window (D604): `a`, `b` their middle in content
    /// pixels; `c` their spread against where it started, in thousandths (1500: half as far
    /// again apart).
    pub const PINCH: u16 = 26;
    /// The press the window holds became a gesture (D604): it clicks nothing, and no release
    /// follows.
    pub const PRESS_CANCELLED: u16 = 27;
    /// Screens were plugged, unplugged or arranged anew (#231): ask `GET_SCREENS` again.
    pub const SCREENS_CHANGED: u16 = 28;
}

/// `READ_READER_LOG`'s answer, written over its argument (D603).
pub mod reader_log_reply {
    pub const WRITTEN: usize = 0;
    pub const RECORDS: usize = 4;
    pub const LOGGED: usize = 8;
    pub const ON: usize = 12;
    pub const FOCUSED: usize = 16;
    pub const CAPTIONS_AND_RATE: usize = 20;
}

/// `REGISTER_HOT_KEY`'s flag in its modifiers word: give the hot key up.
pub const HOT_KEY_REMOVE: u32 = 0x100;

/// `START_DRAG`'s argument (D393): the window, the payload's kind, its length and address,
/// and the ghost's words (UTF-8, `text_length` bytes).
pub mod start_drag_request {
    pub const WINDOW: usize = 0;
    pub const KIND: usize = 4;
    pub const LENGTH: usize = 8;
    pub const TEXT_LENGTH: usize = 12;
    pub const PAYLOAD: usize = 16;
    pub const TEXT: usize = 24;
}

/// What a drag between windows carries (D393).
pub mod carry_kind {
    /// Absolute paths, one per line.
    pub const PATHS: u32 = 1;
    /// UTF-8 text.
    pub const TEXT: u32 = 2;
}

/// The longest ghost text `START_DRAG` carries, in bytes.
pub const CARRY_TEXT_BYTES: usize = 64;

/// Where `GET_DRAG` writes the payload's whole length, its kind and its serial.
pub mod get_drag_reply {
    pub const LENGTH: usize = 20;
    pub const KIND: usize = 24;
    pub const SERIAL: usize = 28;
}

/// `SET_TRAY_ICON`'s argument (D357): the window, the icon's key within its client, the
/// flags, the tip's length and address, the pixels' address.
pub mod set_tray_icon_request {
    pub const WINDOW: usize = 0;
    pub const ICON: usize = 4;
    pub const FLAGS: usize = 8;
    pub const TIP_LENGTH: usize = 12;
    pub const TIP: usize = 16;
    pub const PIXELS: usize = 24;
}

/// `SET_LAYERED`'s flags (D358).
pub mod layered_flags {
    pub const ALPHA: u32 = 1;
    pub const COLOUR_KEY: u32 = 2;
    /// Each pixel's top byte is its own alpha, the colour already multiplied by it (D369).
    pub const PIXEL_ALPHA: u32 = 4;
}

/// A shell menu entry's flags byte (D371): each entry is this byte, its label's length in
/// bytes and the label (UTF-8).
pub mod shell_menu_flags {
    pub const GRAYED: u8 = 1;
    pub const CHECKED: u8 = 2;
    pub const RADIO: u8 = 4;
    pub const SEPARATOR: u8 = 8;
    /// The entry opens a submenu made of the entries after it, up to the `END` that closes it
    /// (D720); at most three submenus deep.
    pub const SUBMENU: u8 = 16;
    /// No entry: the end of the innermost open submenu (D720). It counts in the numbering the
    /// `SHELL_MENU` answer uses.
    pub const END: u8 = 32;
}

/// The most entries a shell menu holds.
pub const SHELL_MENU_ENTRIES: usize = 32;
/// The longest shell menu label, in bytes of UTF-8.
pub const SHELL_MENU_LABEL_CAPACITY: usize = 64;
/// The most bytes a shell menu's entries take.
pub const SHELL_MENU_CAPACITY: usize = SHELL_MENU_ENTRIES * (SHELL_MENU_LABEL_CAPACITY + 2);

/// `SET_TRAY_ICON`'s flags.
pub mod tray_flags {
    pub const HIDDEN: u32 = 1;
    pub const REMOVE: u32 = 2;
    /// The tip carries a balloon for the shell's notice instead (D364).
    pub const BALLOON: u32 = 4;
    /// The program shows its own popup for the icon, so the bar shows no tooltip for it and
    /// sends `NIN_POPUPOPEN` and `NIN_POPUPCLOSE` instead (D719).
    pub const RICH_POPUP: u32 = 8;
    /// The bar's keyboard focus goes to the icon (`NIM_SETFOCUS`, D719); nothing else changes.
    pub const FOCUS: u32 = 16;
}

/// A `TRAY` event's message that is no Windows message but the icon's place in the bar
/// (D719): its left edge in the low 16 bits of the third field and its width in the high 16,
/// its top and height likewise in the fourth; all zero while the icon is not shown.
pub const TRAY_PLACE: i32 = 0x0001_0000;

/// The longest tip a notification-area icon carries, in bytes of UTF-8.
pub const TRAY_TIP_CAPACITY: usize = 384;
/// A notification-area icon's side, in pixels at scale 1.
pub const TRAY_ICON_SIDE: usize = 16;

/// The modifier bits of a `Key` record's `c`.
pub mod modifier {
    pub const SHIFT: u32 = 1;
    pub const CTRL: u32 = 2;
    pub const ALT: u32 = 4;
    pub const SUPER: u32 = 8;
    pub const CAPS_LOCK: u32 = 16;
    /// The third-level key: AltGr (Right Alt) on a layout with a third level, or Option in the
    /// macOS profile (D185).
    pub const ALT_GRAPH: u32 = 32;
    /// A dead key's accent (D221): on a key record carrying the spacing accent now waiting
    /// for the next key, or character 0 when Backspace took the accent back.
    pub const DEAD: u32 = 256;
}

/// The bit the kernel sets in a key event's character for a dead key (D221): the rest is the
/// waiting spacing accent, or 0 when Backspace took it back; the desktop hands it on as a key
/// record with [`modifier::DEAD`].
pub const DEAD_KEY_CHARACTER: u32 = 0x0080_0000;

/// What a window is for (docs/ux/desktop-v0.3-gui.md, section 3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Normal,
    Dialog,
    Panel,
    Popup,
    Background,
}

impl Role {
    /// The role numbered `value`, 0 to 4 in the order above.
    pub const fn from_value(value: u32) -> Option<Self> {
        Some(match value {
            0 => Self::Normal,
            1 => Self::Dialog,
            2 => Self::Panel,
            3 => Self::Popup,
            4 => Self::Background,
            _ => return None,
        })
    }
}

/// A window's state, as `SetState` asks for it and `StateChanged` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowState {
    Normal,
    Minimised,
    Maximised,
}

impl WindowState {
    /// The state numbered `value`: 0 normal, 1 minimised, 2 maximised.
    pub const fn from_value(value: u32) -> Option<Self> {
        Some(match value {
            0 => Self::Normal,
            1 => Self::Minimised,
            2 => Self::Maximised,
            _ => return None,
        })
    }

    /// Its number.
    pub const fn value(self) -> u32 {
        self as u32
    }
}

/// The pointer shapes a window may ask for over its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerShape {
    #[default]
    Arrow,
    IBeam,
    ResizeNorthSouth,
    ResizeEastWest,
    ResizeNorthWestSouthEast,
    ResizeNorthEastSouthWest,
    /// No pointer at all over the window's content (D172): what a Wayland program's null
    /// cursor surface asks for.
    Hidden,
    /// A pointing hand, over links and things that act on a click (D186).
    Hand,
    /// An hourglass: the window does not take input now (D186). The server shows it itself over
    /// a window that does not answer.
    Busy,
    /// The arrow with a small hourglass: working, but it still takes clicks (D222). The server
    /// shows it itself while an app it started has no window yet.
    Working,
    /// A crosshair, the screenshot region picker's (D590): the server's own, which clients
    /// cannot ask for.
    Crosshair,
}

impl PointerShape {
    /// The shape numbered `value`, 0 to 9 in the order above.
    pub const fn from_value(value: u32) -> Option<Self> {
        Some(match value {
            0 => Self::Arrow,
            1 => Self::IBeam,
            2 => Self::ResizeNorthSouth,
            3 => Self::ResizeEastWest,
            4 => Self::ResizeNorthWestSouthEast,
            5 => Self::ResizeNorthEastSouthWest,
            6 => Self::Hidden,
            7 => Self::Hand,
            8 => Self::Busy,
            9 => Self::Working,
            _ => return None,
        })
    }
}

/// Why a request was refused, and the error number it fails with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowError {
    /// No such window of the caller's, or an argument out of range (`EINVAL`).
    Invalid,
    /// A role the caller may not create, or input injected into a window that takes only the
    /// person's input (`EPERM`).
    NotAllowed,
    /// The caller or the server holds as many windows as it may (`ENOSPC`).
    TableFull,
    /// Something this version does not do yet (`EOPNOTSUPP`).
    Unsupported,
    /// A capture of a window whose pixels are for the person's eyes only (`EACCES`, D193).
    PersonViewOnly,
    /// No window at that place in the list, or no window of that id (`ENOENT`).
    NoSuchWindow,
    /// A person is using the keyboard or pointer, so injected input waits (`EBUSY`).
    Busy,
    /// The window's client has no room in its queue for the input's events yet (`EAGAIN`).
    QueueFull,
    /// The window's app has left an event unread for [`super::UNREAD_EVENTS_BUSY_MS`]: it is not
    /// responding, so nothing is asked of it (`ENOTCONN`, D222).
    NotResponding,
    /// A move or a size in a form whose windows fill the work area (`EROFS`, `fixed_by_form`,
    /// D303).
    FixedByForm,
}

/// A request and its arguments, as the caller wrote them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Create {
        role: u32,
        parent: u32,
        width: u32,
        height: u32,
        flags: u32,
    },
    SetTitle {
        window: u32,
        length: u32,
        title: [u8; TITLE_CAPACITY],
    },
    SetSize {
        window: u32,
        width: u32,
        height: u32,
    },
    SetMinimumSize {
        window: u32,
        width: u32,
        height: u32,
    },
    SetPosition {
        window: u32,
        x: i32,
        y: i32,
    },
    SetState {
        window: u32,
        state: u32,
    },
    SetPointer {
        window: u32,
        shape: u32,
    },
    Commit {
        window: u32,
        count: u32,
        rects: [Rect; MAX_COMMIT_RECTS],
    },
    Destroy {
        window: u32,
    },
    GetWorkArea,
    /// The screens the desktop is shown on (D584): a count and up to [`MAX_SCREENS`] entries
    /// of id, x, y, width, height and scale.
    GetScreens,
    /// The screens' names, kinds, device sizes and which is the main one (#231), in
    /// `GET_SCREENS`' order.
    GetScreenNames,
    /// One input device's own mouse preferences (D589), or with [`EVERY_DEVICE`] whether mice
    /// are accelerated; each choice 0 to follow the global one, 1 on, 2 off, and the speed 0
    /// to follow or 1 to 10.
    SetDeviceInputPreferences {
        device: u32,
        pointer_speed: u32,
        acceleration: u32,
        left_handed: u32,
        natural_scrolling: u32,
    },
    /// Rows of the screen as composed now, without the pointer and the picker (D590): of the
    /// region `x, y, width, height`, or of window `window`'s outside (0 for the region), from
    /// `first_row`, at most `row_count` rows, into `buffer` (`length` bytes); the reply is
    /// [`capture_reply`]'s.
    CaptureScreen {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        window: u32,
        first_row: u32,
        row_count: u32,
        buffer: u64,
        length: u64,
    },
    /// Shows `text` (the first `length` bytes) in the shell's notice for `duration_ms`.
    ShowNotice {
        length: u32,
        duration_ms: u32,
    },
    /// Opens the screenshot region picker.
    PickRegion,
    /// What closing the lid does from now on (D599): 0 sleep, 1 nothing, 2 power off.
    SetLidAction {
        action: u32,
    },
    /// The app's focused element for the screen reader and zoom (D603): window `window`;
    /// `kind` 0 the focus moved, 1 its value or state changed, 2 `character` was typed into
    /// it; its place `index` of `count` among the siblings that share its role (0 when none);
    /// `container` its nearest container's id; the caret's rect in content pixels (all 0
    /// without one); the element in an element tree's layout, `length` bytes at `buffer`.
    ReportElement {
        window: u32,
        kind: u32,
        character: u32,
        index: u32,
        count: u32,
        container: u32,
        caret: (i32, i32, u32, u32),
        length: u32,
        buffer: u64,
    },
    /// The screen reader's utterances after serial `since`, as records into `length` bytes at
    /// `buffer` (D603); answers the bytes written, the records and the last serial.
    ReadReaderLog {
        since: u32,
        buffer: u64,
        length: u64,
    },
    /// An utterance of `length` bytes of UTF-8 at `buffer`, queued after what is said when
    /// `queue` is 1 (D603).
    Say {
        buffer: u64,
        length: u32,
        queue: u32,
    },
    /// The screen reader's settings (D603: on, captions, words a minute, 1 to echo characters)
    /// and how the screen is magnified and the pointer sized (D602: zoom on, its level, the
    /// pointer's size in halves).
    SetAccessibility {
        screen_reader: u32,
        captions: u32,
        reader_rate: u32,
        reader_echo: u32,
        zoom: u32,
        zoom_level: u32,
        pointer_size_halves: u32,
    },
    ListWindow {
        index: u32,
    },
    ManageWindow {
        window: u32,
        action: u32,
        a: i32,
        b: i32,
    },
    GetProfile,
    SetProfile {
        profile: u32,
    },
    GetPalette,
    SetPalette {
        palette: u32,
    },
    GetReduceMotion,
    SetReduceMotion {
        reduce: u32,
    },
    GetForm,
    SetForm {
        setting: u32,
    },
    ShellNavigate {
        to: u32,
    },
    BackUnused {
        window: u32,
    },
    /// The window's text focus is a field of `kind` whose Enter does `enter`, taken for `cause`
    /// (D314): the on-screen keyboard's cue.
    SetTextFocus {
        window: u32,
        kind: u32,
        enter: u32,
        cause: u32,
    },
    /// `wm keyboard`: the on-screen keyboard's status, or show or hide it (D314).
    OnScreenKeyboard {
        action: u32,
    },
    /// `display.rotation` set: its value's number, applied at once (D330).
    SetRotation {
        setting: u32,
    },
    /// One of the several-screens settings set, applied at once (#231): `key` 0 for
    /// `display.arrangement`, 1 for `display.main`, 2 for `display.others`, and its value's
    /// number.
    SetScreens {
        key: u32,
        value: u32,
    },
    /// `display.placement` set, applied at once (#236): its value's length, the text after it.
    SetScreenPlacement {
        length: u32,
    },
    /// How `window`'s content blends over what is under it (D358): with
    /// [`layered_flags::ALPHA`] at `alpha` (0 to 255), with [`layered_flags::COLOUR_KEY`]
    /// showing through where it is exactly `key` (`0x00RRGGBB`), with
    /// [`layered_flags::PIXEL_ALPHA`] each pixel by its own premultiplied alpha (D369).
    SetLayered {
        window: u32,
        alpha: u32,
        key: u32,
        flags: u32,
    },
    /// A notification-area icon of `window`'s client (D357): added or changed, or removed
    /// with [`tray_flags::REMOVE`]; its tip (UTF-8, `tip_length` bytes at `tip`) and its
    /// 16x16 ARGB pixels at `pixels` (0: the generic tile).
    SetTrayIcon {
        window: u32,
        icon: u32,
        flags: u32,
        tip_length: u32,
        tip: u64,
        pixels: u64,
    },
    /// `window`'s context menu shown by the shell (D371): `length` bytes of entries at
    /// `entries` ([`shell_menu_flags`]).
    ShowShellMenu {
        window: u32,
        length: u32,
        entries: u64,
    },
    /// The caller's own `window` raised and focused, only while the caller owns the focused
    /// window or none is focused (D376).
    RaiseWindow {
        window: u32,
    },
    /// The caller's own `window` kept at stacking `level`: windows of a higher level stay above
    /// those of a lower one (0 normal, 1 floating; D753).
    SetLevel {
        window: u32,
        level: u32,
    },
    /// The sound output's state, from the sound server (D775): `present` false hides the
    /// volume indicator; otherwise its volume, mute, how many outputs there are and the name
    /// of the one in use.
    SetSound {
        present: bool,
        volume: u8,
        mute: bool,
        outputs: u8,
        name: [u8; super::sound::SOUND_NAME_BYTES],
    },
    AppsChanged,
    OpenApp {
        length: u32,
        name: [u8; APP_NAME_CAPACITY],
    },
    /// How the desktop would launch the app named, without launching it (D243).
    GetLaunch {
        length: u32,
        name: [u8; APP_NAME_CAPACITY],
    },
    TypeInTerminal {
        length: u32,
        line: [u8; TERMINAL_LINE_CAPACITY],
    },
    StartMoveOrResize {
        window: u32,
        kind: u32,
        edges: u32,
    },
    CaptureWindow {
        window: u32,
        first_row: u32,
        row_count: u32,
        buffer: u64,
        length: u64,
    },
    SendInput {
        window: u32,
        kind: u32,
        x: i32,
        y: i32,
        code: u32,
        value: u32,
    },
    SetMenu {
        window: u32,
        length: u32,
        pool: [u8; MENU_POOL_CAPACITY],
    },
    GetMenu {
        window: u32,
    },
    ChooseMenu {
        window: u32,
        menu: u32,
        entry: u32,
        label_length: u32,
        label: [u8; MENU_LABEL_CAPACITY],
    },
    GetTree {
        window: u32,
        buffer: u64,
        length: u64,
    },
    ActOnElement {
        window: u32,
        element: u32,
        action: u32,
        text_length: u32,
        text: [u8; ELEMENT_TEXT_CAPACITY],
    },
    ReadQuery {
        serial: u32,
    },
    AnswerQuery {
        serial: u32,
        outcome: u32,
        buffer: u64,
        length: u64,
    },
    GetPlacement {
        window: u32,
    },
    GetKeyboardLayout,
    SetKeyboardLayout {
        layout: u32,
    },
    /// Makes the first `count` (one to four) of `layouts`, a layout number per byte, the
    /// layouts the switch key cycles through, and `switch_key` (a number of the settings
    /// file's `SwitchKey::ALL`) the key (D221); the layout in force stays if listed, else
    /// becomes the first.
    SetKeyboardLayouts {
        count: u32,
        layouts: [u8; 4],
        switch_key: u32,
    },
    SetInputPreferences {
        left_handed: u32,
        natural_scrolling: u32,
        pointer_speed: u32,
        repeat_delay_ms: u32,
        repeat_rate: u32,
    },
    /// Writes the desktops' count, the shown one and their windows ([`list_desktops_reply`],
    /// D204).
    ListDesktops,
    /// Turns sticky keys and slow keys on or off, slow keys with this delay (D205).
    SetKeyAccessibility {
        sticky_keys: u32,
        slow_keys: u32,
        slow_keys_ms: u32,
        /// D602's keys: bounce keys and their delay, toggle keys, mouse keys and their top
        /// speed in pixels a second.
        bounce_keys: u32,
        bounce_keys_ms: u32,
        toggle_keys: u32,
        mouse_keys: u32,
        mouse_keys_speed: u32,
    },
    /// Does a [`desktop_action`] with desktop `desktop` (from 1) and window `window` (D204).
    DesktopAction {
        action: u32,
        desktop: u32,
        window: u32,
    },
    /// Makes the `length` bytes of UTF-8 text at `buffer` the clipboard's (D197).
    SetClipboard {
        buffer: u64,
        length: u64,
    },
    /// Copies the clipboard's text from byte `offset` on into the `length` bytes at `buffer`,
    /// as much as fits, and writes its whole length and its serial back
    /// ([`get_clipboard_reply`]).
    GetClipboard {
        buffer: u64,
        length: u64,
        offset: u64,
    },
    /// The caller's `window`, holding the pointer with the left button down, hands its drag to
    /// the server (D393): `length` bytes of payload of `kind` at `payload`, the ghost's words.
    StartDrag {
        window: u32,
        kind: u32,
        length: u32,
        payload: u64,
        text_length: u32,
        text: [u8; CARRY_TEXT_BYTES],
    },
    /// The caller's `window` takes key `code` with `modifiers` as hot key `hot_key`, or gives
    /// it up with [`HOT_KEY_REMOVE`] in `modifiers` (D398).
    RegisterHotKey {
        window: u32,
        hot_key: u32,
        code: u32,
        modifiers: u32,
    },
    /// Shows the GPU buffer whose `dma-buf` descriptor is `fd` as the caller's `window`'s
    /// pixels from now on (D442, D461): `width` by `height` `0x00RRGGBB` pixels from byte
    /// `offset`, rows `stride` bytes apart, read by the compositor where the GPU left them once
    /// the last command stream that used the buffer finished, and committed whole.
    /// [`NO_GPU_BUFFER`] shows the window's own pixels again; a new buffer from `SetSize` does
    /// too.
    ShowGpuBuffer {
        window: u32,
        fd: u32,
        width: u32,
        height: u32,
        stride: u32,
        offset: u32,
    },
    /// Reads the current drag's payload into `buffer` (`length` bytes from `offset`).
    GetDrag {
        buffer: u64,
        length: u32,
        offset: u32,
    },
    /// Sets the caller's window `window`'s flags named in `mask` (only [`flags::CHANGEABLE`]
    /// ones) to their bits in `values` (D193).
    ChangeFlags {
        window: u32,
        mask: u32,
        values: u32,
    },
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    let mut word = [0; 4];
    word.copy_from_slice(&bytes[offset..offset + 4]);
    u32::from_ne_bytes(word)
}

fn double_word(bytes: &[u8], offset: usize) -> u64 {
    let mut word = [0; 8];
    word.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_ne_bytes(word)
}

/// Writes `value` at `offset` of `bytes`.
pub fn put_word(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}

/// Writes `value` at `offset` of `bytes`.
pub fn put_double_word(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_ne_bytes());
}

impl Request {
    /// The size of request `number`'s argument; `None` for a number that is no request.
    pub const fn argument_size(number: u32) -> Option<usize> {
        Some(match number {
            request::CREATE => size::CREATE,
            request::SET_TITLE => size::SET_TITLE,
            request::SET_SIZE => size::SET_SIZE,
            request::SET_MINIMUM_SIZE => size::SET_MINIMUM_SIZE,
            request::SET_POSITION => size::SET_POSITION,
            request::SET_STATE => size::SET_STATE,
            request::SET_POINTER => size::SET_POINTER,
            request::COMMIT => size::COMMIT,
            request::DESTROY => size::DESTROY,
            request::GET_WORK_AREA => size::GET_WORK_AREA,
            request::GET_SCREENS => size::GET_SCREENS,
            request::GET_SCREEN_NAMES => size::GET_SCREEN_NAMES,
            request::SET_DEVICE_INPUT_PREFERENCES => size::SET_DEVICE_INPUT_PREFERENCES,
            request::CAPTURE_SCREEN => size::CAPTURE_SCREEN,
            request::SHOW_NOTICE => size::SHOW_NOTICE,
            request::PICK_REGION => size::PICK_REGION,
            request::SET_LID_ACTION => size::SET_LID_ACTION,
            request::SET_ACCESSIBILITY => size::SET_ACCESSIBILITY,
            request::REPORT_ELEMENT => size::REPORT_ELEMENT,
            request::READ_READER_LOG => size::READ_READER_LOG,
            request::SAY => size::SAY,
            request::SET_LEVEL => size::SET_LEVEL,
            request::SET_SOUND => size::SET_SOUND,
            request::LIST_WINDOW => size::LIST_WINDOW,
            request::MANAGE_WINDOW => size::MANAGE_WINDOW,
            request::GET_PROFILE => size::GET_PROFILE,
            request::SET_PROFILE => size::SET_PROFILE,
            request::GET_FORM => size::GET_FORM,
            request::SET_FORM => size::SET_FORM,
            request::SHELL_NAVIGATE => size::SHELL_NAVIGATE,
            request::BACK_UNUSED => size::BACK_UNUSED,
            request::SET_TEXT_FOCUS => size::SET_TEXT_FOCUS,
            request::ON_SCREEN_KEYBOARD => size::ON_SCREEN_KEYBOARD,
            request::SET_ROTATION => size::SET_ROTATION,
            request::SET_SCREENS => size::SET_SCREENS,
            request::SET_SCREEN_PLACEMENT => size::SET_SCREEN_PLACEMENT,
            request::SET_TRAY_ICON => size::SET_TRAY_ICON,
            request::SET_LAYERED => size::SET_LAYERED,
            request::SHOW_SHELL_MENU => size::SHOW_SHELL_MENU,
            request::RAISE_WINDOW => size::RAISE_WINDOW,
            request::START_DRAG => size::START_DRAG,
            request::GET_DRAG => size::GET_DRAG,
            request::REGISTER_HOT_KEY => size::REGISTER_HOT_KEY,
            request::SHOW_GPU_BUFFER => size::SHOW_GPU_BUFFER,
            request::APPS_CHANGED => size::APPS_CHANGED,
            request::OPEN_APP => size::OPEN_APP,
            request::GET_LAUNCH => size::GET_LAUNCH,
            request::TYPE_IN_TERMINAL => size::TYPE_IN_TERMINAL,
            request::START_MOVE_OR_RESIZE => size::START_MOVE_OR_RESIZE,
            request::CAPTURE_WINDOW => size::CAPTURE_WINDOW,
            request::SEND_INPUT => size::SEND_INPUT,
            request::SET_MENU => size::SET_MENU,
            request::GET_MENU => size::GET_MENU,
            request::CHOOSE_MENU => size::CHOOSE_MENU,
            request::GET_TREE => size::GET_TREE,
            request::ACT_ON_ELEMENT => size::ACT_ON_ELEMENT,
            request::READ_QUERY => size::READ_QUERY,
            request::ANSWER_QUERY => size::ANSWER_QUERY,
            request::GET_PLACEMENT => size::GET_PLACEMENT,
            request::GET_KEYBOARD_LAYOUT => size::GET_KEYBOARD_LAYOUT,
            request::SET_KEYBOARD_LAYOUT => size::SET_KEYBOARD_LAYOUT,
            request::SET_INPUT_PREFERENCES => size::SET_INPUT_PREFERENCES,
            request::SET_CLIPBOARD => size::SET_CLIPBOARD,
            request::GET_CLIPBOARD => size::GET_CLIPBOARD,
            request::LIST_DESKTOPS => size::LIST_DESKTOPS,
            request::DESKTOP_ACTION => size::DESKTOP_ACTION,
            request::SET_KEY_ACCESSIBILITY => size::SET_KEY_ACCESSIBILITY,
            request::CHANGE_FLAGS => size::CHANGE_FLAGS,
            request::GET_PALETTE => size::GET_PALETTE,
            request::SET_PALETTE => size::SET_PALETTE,
            request::SET_KEYBOARD_LAYOUTS => size::SET_KEYBOARD_LAYOUTS,
            request::GET_REDUCE_MOTION => size::GET_REDUCE_MOTION,
            request::SET_REDUCE_MOTION => size::SET_REDUCE_MOTION,
            _ => return None,
        })
    }

    /// Request `number` with the argument `bytes` the caller passed, which must be
    /// [`Self::argument_size`] long; `None` for a number that is no request or an argument of
    /// another size.
    pub fn parse(number: u32, bytes: &[u8]) -> Option<Self> {
        if Self::argument_size(number) != Some(bytes.len()) {
            return None;
        }
        let at = |offset| word(bytes, offset);
        Some(match number {
            request::CREATE => Self::Create {
                role: at(0),
                parent: at(4),
                width: at(8),
                height: at(12),
                flags: at(16),
            },
            request::SET_TITLE => {
                let mut title = [0; TITLE_CAPACITY];
                title.copy_from_slice(&bytes[8..8 + TITLE_CAPACITY]);
                Self::SetTitle {
                    window: at(0),
                    length: at(4),
                    title,
                }
            }
            request::SET_SIZE => Self::SetSize {
                window: at(0),
                width: at(4),
                height: at(8),
            },
            request::SET_MINIMUM_SIZE => Self::SetMinimumSize {
                window: at(0),
                width: at(4),
                height: at(8),
            },
            request::SET_POSITION => Self::SetPosition {
                window: at(0),
                x: at(4) as i32,
                y: at(8) as i32,
            },
            request::SET_STATE => Self::SetState {
                window: at(0),
                state: at(4),
            },
            request::SET_POINTER => Self::SetPointer {
                window: at(0),
                shape: at(4),
            },
            request::COMMIT => {
                let mut rects = [Rect::default(); MAX_COMMIT_RECTS];
                for (index, rect) in rects.iter_mut().enumerate() {
                    let base = 8 + index * 16;
                    *rect = Rect::new(at(base), at(base + 4), at(base + 8), at(base + 12));
                }
                Self::Commit {
                    window: at(0),
                    count: at(4),
                    rects,
                }
            }
            request::DESTROY => Self::Destroy { window: at(0) },
            request::LIST_WINDOW => Self::ListWindow { index: at(0) },
            request::MANAGE_WINDOW => Self::ManageWindow {
                window: at(0),
                action: at(4),
                a: at(8) as i32,
                b: at(12) as i32,
            },
            request::GET_PROFILE => Self::GetProfile,
            request::SET_PROFILE => Self::SetProfile { profile: at(0) },
            request::GET_PALETTE => Self::GetPalette,
            request::SET_PALETTE => Self::SetPalette { palette: at(0) },
            request::GET_REDUCE_MOTION => Self::GetReduceMotion,
            request::GET_FORM => Self::GetForm,
            request::SET_FORM => Self::SetForm { setting: at(0) },
            request::SHELL_NAVIGATE => Self::ShellNavigate { to: at(0) },
            request::BACK_UNUSED => Self::BackUnused { window: at(0) },
            request::SET_TEXT_FOCUS => Self::SetTextFocus {
                window: at(0),
                kind: at(4),
                enter: at(8),
                cause: at(12),
            },
            request::ON_SCREEN_KEYBOARD => Self::OnScreenKeyboard { action: at(0) },
            request::SET_ROTATION => Self::SetRotation { setting: at(0) },
            request::SET_SCREENS => Self::SetScreens {
                key: at(0),
                value: at(4),
            },
            request::SET_LAYERED => Self::SetLayered {
                window: at(0),
                alpha: at(4),
                key: at(8),
                flags: at(12),
            },
            request::RAISE_WINDOW => Self::RaiseWindow { window: at(0) },
            request::SET_LEVEL => Self::SetLevel {
                window: at(0),
                level: at(4),
            },
            request::SET_SOUND => {
                let mut name = [0u8; super::sound::SOUND_NAME_BYTES];
                name.copy_from_slice(&bytes[4..4 + super::sound::SOUND_NAME_BYTES]);
                Self::SetSound {
                    present: bytes[0] != 0,
                    volume: bytes[1].min(100),
                    mute: bytes[2] != 0,
                    outputs: bytes[3],
                    name,
                }
            }
            request::START_DRAG => {
                let mut text = [0u8; CARRY_TEXT_BYTES];
                text.copy_from_slice(
                    &bytes[start_drag_request::TEXT..start_drag_request::TEXT + CARRY_TEXT_BYTES],
                );
                Self::StartDrag {
                    window: at(start_drag_request::WINDOW),
                    kind: at(start_drag_request::KIND),
                    length: at(start_drag_request::LENGTH),
                    payload: double_word(bytes, start_drag_request::PAYLOAD),
                    text_length: at(start_drag_request::TEXT_LENGTH),
                    text,
                }
            }
            request::REGISTER_HOT_KEY => Self::RegisterHotKey {
                window: at(0),
                hot_key: at(4),
                code: at(8),
                modifiers: at(12),
            },
            request::SHOW_GPU_BUFFER => Self::ShowGpuBuffer {
                window: at(0),
                fd: at(4),
                width: at(8),
                height: at(12),
                stride: at(16),
                offset: at(20),
            },
            request::GET_DRAG => Self::GetDrag {
                buffer: double_word(bytes, 0),
                length: at(8),
                offset: at(12),
            },
            request::SHOW_SHELL_MENU => Self::ShowShellMenu {
                window: at(0),
                length: at(4),
                entries: double_word(bytes, 8),
            },
            request::SET_TRAY_ICON => Self::SetTrayIcon {
                window: at(set_tray_icon_request::WINDOW),
                icon: at(set_tray_icon_request::ICON),
                flags: at(set_tray_icon_request::FLAGS),
                tip_length: at(set_tray_icon_request::TIP_LENGTH),
                tip: double_word(bytes, set_tray_icon_request::TIP),
                pixels: double_word(bytes, set_tray_icon_request::PIXELS),
            },
            request::SET_REDUCE_MOTION => Self::SetReduceMotion { reduce: at(0) },
            request::APPS_CHANGED => Self::AppsChanged,
            request::OPEN_APP => {
                let mut name = [0; APP_NAME_CAPACITY];
                name.copy_from_slice(&bytes[4..4 + APP_NAME_CAPACITY]);
                Self::OpenApp {
                    length: at(0),
                    name,
                }
            }
            request::GET_LAUNCH => {
                let mut name = [0; APP_NAME_CAPACITY];
                name.copy_from_slice(&bytes[4..4 + APP_NAME_CAPACITY]);
                Self::GetLaunch {
                    length: at(0),
                    name,
                }
            }
            request::TYPE_IN_TERMINAL => {
                let mut line = [0; TERMINAL_LINE_CAPACITY];
                line.copy_from_slice(&bytes[4..4 + TERMINAL_LINE_CAPACITY]);
                Self::TypeInTerminal {
                    length: at(0),
                    line,
                }
            }
            request::START_MOVE_OR_RESIZE => Self::StartMoveOrResize {
                window: at(0),
                kind: at(4),
                edges: at(8),
            },
            request::CAPTURE_WINDOW => Self::CaptureWindow {
                window: at(0),
                first_row: at(4),
                row_count: at(8),
                buffer: double_word(bytes, 24),
                length: double_word(bytes, 32),
            },
            request::SEND_INPUT => Self::SendInput {
                window: at(0),
                kind: at(4),
                x: at(8) as i32,
                y: at(12) as i32,
                code: at(16),
                value: at(20),
            },
            request::SET_MENU => {
                let mut pool = [0; MENU_POOL_CAPACITY];
                pool.copy_from_slice(&bytes[8..8 + MENU_POOL_CAPACITY]);
                Self::SetMenu {
                    window: at(0),
                    length: at(4),
                    pool,
                }
            }
            request::GET_MENU => Self::GetMenu { window: at(0) },
            request::CHOOSE_MENU => {
                let mut label = [0; MENU_LABEL_CAPACITY];
                label.copy_from_slice(&bytes[choose_menu_request::LABEL..]);
                Self::ChooseMenu {
                    window: at(0),
                    menu: at(4),
                    entry: at(8),
                    label_length: at(choose_menu_request::LABEL_LENGTH),
                    label,
                }
            }
            request::GET_TREE => Self::GetTree {
                window: at(0),
                buffer: double_word(bytes, get_tree_request::BUFFER),
                length: double_word(bytes, get_tree_request::BUFFER_LENGTH),
            },
            request::ACT_ON_ELEMENT => {
                let mut text = [0; ELEMENT_TEXT_CAPACITY];
                text.copy_from_slice(&bytes[act_request::TEXT..]);
                Self::ActOnElement {
                    window: at(0),
                    element: at(act_request::ELEMENT),
                    action: at(act_request::ACTION),
                    text_length: at(act_request::TEXT_LENGTH),
                    text,
                }
            }
            request::READ_QUERY => Self::ReadQuery { serial: at(0) },
            request::ANSWER_QUERY => Self::AnswerQuery {
                serial: at(0),
                outcome: at(4),
                buffer: double_word(bytes, 8),
                length: double_word(bytes, 16),
            },
            request::GET_PLACEMENT => Self::GetPlacement { window: at(0) },
            request::GET_KEYBOARD_LAYOUT => Self::GetKeyboardLayout,
            request::SET_KEYBOARD_LAYOUT => Self::SetKeyboardLayout { layout: at(0) },
            request::SET_KEYBOARD_LAYOUTS => Self::SetKeyboardLayouts {
                count: at(set_keyboard_layouts_request::COUNT),
                layouts: at(set_keyboard_layouts_request::LAYOUTS).to_ne_bytes(),
                switch_key: at(set_keyboard_layouts_request::SWITCH_KEY),
            },
            request::SET_INPUT_PREFERENCES => Self::SetInputPreferences {
                left_handed: at(0),
                natural_scrolling: at(4),
                pointer_speed: at(8),
                repeat_delay_ms: at(12),
                repeat_rate: at(16),
            },
            request::SET_CLIPBOARD => Self::SetClipboard {
                buffer: double_word(bytes, 0),
                length: double_word(bytes, 8),
            },
            request::LIST_DESKTOPS => Self::ListDesktops,
            request::SET_KEY_ACCESSIBILITY => Self::SetKeyAccessibility {
                sticky_keys: at(0),
                slow_keys: at(4),
                slow_keys_ms: at(8),
                bounce_keys: at(12),
                bounce_keys_ms: at(16),
                toggle_keys: at(20),
                mouse_keys: at(24),
                mouse_keys_speed: at(28),
            },
            request::CHANGE_FLAGS => Self::ChangeFlags {
                window: at(0),
                mask: at(4),
                values: at(8),
            },
            request::DESKTOP_ACTION => Self::DesktopAction {
                action: at(0),
                desktop: at(4),
                window: at(8),
            },
            request::GET_CLIPBOARD => Self::GetClipboard {
                buffer: double_word(bytes, 0),
                length: double_word(bytes, 8),
                offset: double_word(bytes, 16),
            },
            request::GET_SCREENS => Self::GetScreens,
            request::SET_SCREEN_PLACEMENT => Self::SetScreenPlacement { length: at(0) },
            request::GET_SCREEN_NAMES => Self::GetScreenNames,
            request::CAPTURE_SCREEN => Self::CaptureScreen {
                x: at(0),
                y: at(4),
                width: at(8),
                height: at(12),
                window: at(16),
                first_row: at(20),
                row_count: at(24),
                buffer: double_word(bytes, 32),
                length: double_word(bytes, 40),
            },
            request::SHOW_NOTICE => Self::ShowNotice {
                length: at(0),
                duration_ms: at(4),
            },
            request::PICK_REGION => Self::PickRegion,
            request::SET_LID_ACTION => Self::SetLidAction { action: at(0) },
            request::REPORT_ELEMENT => Self::ReportElement {
                window: at(0),
                kind: at(4),
                character: at(8),
                index: at(12) & 0xffff,
                count: at(12) >> 16,
                container: at(16),
                caret: (at(20) as i32, at(24) as i32, at(28), at(32)),
                length: at(36),
                buffer: double_word(bytes, 40),
            },
            request::READ_READER_LOG => Self::ReadReaderLog {
                since: at(0),
                buffer: double_word(bytes, 8),
                length: double_word(bytes, 16),
            },
            request::SAY => Self::Say {
                buffer: double_word(bytes, 0),
                length: at(8),
                queue: at(12),
            },
            request::SET_ACCESSIBILITY => Self::SetAccessibility {
                screen_reader: at(0),
                captions: at(4),
                reader_rate: at(8),
                reader_echo: at(12),
                zoom: at(16),
                zoom_level: at(20),
                pointer_size_halves: at(24),
            },
            request::SET_DEVICE_INPUT_PREFERENCES => Self::SetDeviceInputPreferences {
                device: at(0),
                pointer_speed: at(4),
                acceleration: at(8),
                left_handed: at(12),
                natural_scrolling: at(16),
            },
            _ => Self::GetWorkArea,
        })
    }
}

/// What `GetKeyboardLayout` writes back (D185): the keyboard layout's number (its index in the
/// settings file's `KEYBOARD_LAYOUTS`) and the keyboard's [`keyboard_flags`].
pub mod keyboard_layout_reply {
    pub const LAYOUT: usize = 0;
    pub const FLAGS: usize = 4;
}

/// Where `SetKeyboardLayouts` reads its arguments (D221).
pub mod set_keyboard_layouts_request {
    pub const COUNT: usize = 0;
    pub const LAYOUTS: usize = 4;
    pub const SWITCH_KEY: usize = 8;
}

/// The bits of `GetKeyboardLayout`'s flags.
pub mod keyboard_flags {
    /// Caps Lock is on.
    pub const CAPS_LOCK: u32 = 1;
    /// The machine has a keyboard.
    pub const KEYBOARD: u32 = 2;
    /// Num Lock is on (D221).
    pub const NUM_LOCK: u32 = 4;
    /// Scroll Lock is on (D221).
    pub const SCROLL_LOCK: u32 = 8;
}

/// Where `Create` writes the window's id, its content width and height and its buffer's offset
/// back into its argument.
pub mod create_reply {
    pub const WIDTH: usize = 8;
    pub const HEIGHT: usize = 12;
    pub const WINDOW: usize = 20;
    pub const OFFSET: usize = 24;
}

/// Where `SetSize` writes the content width and height and the new buffer's offset back.
pub mod set_size_reply {
    pub const WIDTH: usize = 4;
    pub const HEIGHT: usize = 8;
    pub const OFFSET: usize = 16;
}

/// Where `GetPlacement` writes the window's outside rectangle on the screen (D174).
pub mod placement_reply {
    pub const X: usize = 4;
    pub const Y: usize = 8;
    pub const WIDTH: usize = 12;
    pub const HEIGHT: usize = 16;
}

/// What `ListDesktops` writes back (D204): the desktops' count at byte 0, the shown one's
/// number (from 1) at byte 1, and each desktop's normal windows from byte 2.
pub mod list_desktops_reply {
    pub const COUNT: usize = 0;
    pub const CURRENT: usize = 1;
    pub const WINDOWS: usize = 2;
}

/// `DesktopAction`'s actions (D204), and where it writes what it reports back.
pub mod desktop_action {
    pub const SWITCH: u32 = 0;
    pub const NEW: u32 = 1;
    pub const CLOSE: u32 = 2;
    pub const MOVE: u32 = 3;
    /// The new desktop's number for `NEW`, the windows moved for `CLOSE`.
    pub const REPORT: usize = 12;
}

/// Where `GetClipboard` writes the text's whole length and the clipboard's serial back into
/// its argument.
pub mod get_clipboard_reply {
    pub const LENGTH: usize = 24;
    pub const SERIAL: usize = 28;
}

/// Where `CaptureWindow` writes the window's content width and height and how many rows it
/// copied back into its argument.
pub mod capture_reply {
    pub const WIDTH: usize = 12;
    pub const HEIGHT: usize = 16;
    pub const ROWS: usize = 20;
}

/// Where `GetMenu` writes the length of the window's menu pool and the pool back into its
/// argument.
pub mod get_menu_reply {
    pub const LENGTH: usize = 4;
    pub const POOL: usize = 8;
}

/// Where `ChooseMenu`'s argument holds, after the window, the menu and the entry, the length of
/// the label the caller expects the entry to have and the label itself.
pub mod choose_menu_request {
    pub const LABEL_LENGTH: usize = 12;
    pub const LABEL: usize = 16;
}

/// Where `GetTree`'s argument holds the caller's buffer and its length (64-bit each).
pub mod get_tree_request {
    pub const BUFFER: usize = 16;
    pub const BUFFER_LENGTH: usize = 24;
}

/// Where `GetTree` writes how the app answered ([`tree_answer`]) and the tree's length back.
pub mod get_tree_reply {
    pub const ANSWER: usize = 4;
    pub const LENGTH: usize = 8;
}

/// Where `ActOnElement`'s argument holds the element, the action ([`element_action`]), the
/// text's length and the text, and where the app's [`act_outcome`] is written back.
pub mod act_request {
    pub const ELEMENT: usize = 4;
    pub const ACTION: usize = 8;
    pub const TEXT_LENGTH: usize = 12;
    pub const OUTCOME: usize = 16;
    pub const TEXT: usize = 24;
}

/// Where `ReadQuery` writes the query whose serial it was given: its [`query_kind`], window,
/// element, action, text length and text.
pub mod read_query_reply {
    pub const KIND: usize = 4;
    pub const WINDOW: usize = 8;
    pub const ELEMENT: usize = 12;
    pub const ACTION: usize = 16;
    pub const TEXT_LENGTH: usize = 20;
    pub const TEXT: usize = 24;
}

/// What a query asks the app: its kind in a `Query` record's `b` (D161).
pub mod query_kind {
    /// The window's element tree.
    pub const TREE: u32 = 0;
    /// An action on one of its elements.
    pub const ACT: u32 = 1;
}

/// How an app answered a tree query, and what `GetTree` reports.
pub mod tree_answer {
    /// The app gave its tree.
    pub const TREE: u32 = 0;
    /// It gave none, or none in time: pixels only.
    pub const PIXELS_ONLY: u32 = 1;
}

/// The actions `ActOnElement` asks for.
pub mod element_action {
    pub const INVOKE: u32 = 1;
    pub const FOCUS: u32 = 2;
    pub const SET_TEXT: u32 = 3;
    pub const SELECT: u32 = 4;
}

/// How an app answered an action.
pub mod act_outcome {
    pub const DONE: u32 = 0;
    pub const NO_SUCH_ELEMENT: u32 = 1;
    pub const NOT_SUPPORTED: u32 = 2;
    pub const DISABLED: u32 = 3;
}

/// Where `ListWindow` writes the window at the index it was given: its id, state, outside
/// rectangle on the screen (`X` an `i32`: a window may hang off the left edge, D222), client
/// (`u16::MAX` for the kernel's), and title.
pub mod list_reply {
    pub const WINDOW: usize = 0;
    pub const STATE: usize = 4;
    /// Set in the `STATE` word, above the state's number, while the window is not responding
    /// (D222).
    pub const NOT_RESPONDING: u32 = 1 << 8;
    /// The bits of the `STATE` word that hold the state's number.
    pub const STATE_NUMBER: u32 = 0xff;
    /// Where the `STATE` word holds the window's desktop, from 1, in 8 bits (D591).
    pub const DESKTOP_SHIFT: u32 = 16;
    pub const X: usize = 8;
    pub const Y: usize = 12;
    pub const WIDTH: usize = 16;
    pub const HEIGHT: usize = 20;
    pub const CLIENT: usize = 24;
    pub const TITLE_LENGTH: usize = 28;
    pub const TITLE: usize = 32;
}

/// What `ManageWindow` does to the window it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    /// Raise and focus it, restoring it if it is minimised.
    Focus,
    Minimise,
    Maximise,
    /// Restore it from minimised or maximised.
    Restore,
    /// Send it a close request, as its close control does.
    Close,
    /// Move its outside top-left to (`a`, `b`) on the screen, kept in the work area.
    Move,
    /// Give it a content of `a` by `b`, clamped as the user's resizing is.
    Size,
}

impl WindowAction {
    /// The action numbered `value`, 0 to 6 in the order above.
    pub const fn from_value(value: u32) -> Option<Self> {
        Some(match value {
            0 => Self::Focus,
            1 => Self::Minimise,
            2 => Self::Maximise,
            3 => Self::Restore,
            4 => Self::Close,
            5 => Self::Move,
            6 => Self::Size,
            _ => return None,
        })
    }
}

/// One event record: `kind`, `window`, `time_ms` (the monotonic clock), then `a`, `b`, `c`,
/// `d`, whose meaning depends on the kind, and 12 bytes of zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EventRecord {
    pub kind: u16,
    pub window: u16,
    pub time_ms: u32,
    pub a: i32,
    pub b: i32,
    pub c: u32,
    pub d: u32,
}

impl EventRecord {
    /// A record of `kind` for `window` with `a`, `b`, `c` and `d`, its time not yet set.
    pub const fn new(kind: u16, window: u16, a: i32, b: i32, c: u32, d: u32) -> Self {
        Self {
            kind,
            window,
            time_ms: 0,
            a,
            b,
            c,
            d,
        }
    }

    /// The record as `read` returns it.
    pub fn to_bytes(self) -> [u8; EVENT_SIZE] {
        let mut bytes = [0; EVENT_SIZE];
        bytes[0..2].copy_from_slice(&self.kind.to_ne_bytes());
        bytes[2..4].copy_from_slice(&self.window.to_ne_bytes());
        put_word(&mut bytes, 4, self.time_ms);
        put_word(&mut bytes, 8, self.a as u32);
        put_word(&mut bytes, 12, self.b as u32);
        put_word(&mut bytes, 16, self.c);
        put_word(&mut bytes, 20, self.d);
        bytes
    }
}

/// Where a client's events go: the kernel's queues, or nowhere.
pub trait EventSink {
    /// Hands `record` to client `client`'s queue.
    fn send(&mut self, client: u16, record: EventRecord);

    /// How many records client `client`'s queue takes before it must drop one.
    fn room(&self, _client: u16) -> usize {
        usize::MAX
    }
}

/// An [`EventSink`] that drops every event.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiscardEvents;

impl EventSink for DiscardEvents {
    fn send(&mut self, _client: u16, _record: EventRecord) {}
}
