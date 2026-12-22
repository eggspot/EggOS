//! Input (D113): the keyboards and pointers drivers install ([`install`], or
//! [`install_interrupting`] for one whose interrupts raise [`DEVICE_EVENTS`], D184). A keyboard's
//! keys become characters through the chosen keyboard layout, its dead keys and third level
//! ([`eggos_drivers::input::layout`], [`set_layout`], D185), then bytes, and enter the
//! console's line discipline as the UART's do ([`console::receive_from_keyboard`]); every key,
//! pointer motion, button and wheel notch also goes into the input event queue
//! ([`next_event`]) once a reader subscribed ([`subscribe`]), and the scrollback keys and the
//! wheel move the graphical terminal's view ([`crate::terminal`]). The lock lights follow the
//! keyboard's Caps Lock, Num Lock and Scroll Lock on keyboards that have them; with Num Lock
//! off the keypad's keys are the navigation keys. The switch key cycles through the chosen
//! layouts ([`set_layouts`], D221) and tells the desktop ([`InputEvent::LayoutChanged`]).
//!
//! Nothing runs without an input device. With them, the release kernel's input thread
//! ([`start`]) takes their events: when every device interrupts, it sleeps until one does or the
//! held key's next repeat ([`REPEAT_DELAY_MS`], then every [`REPEAT_INTERVAL_MS`]), so an idle
//! machine never wakes it; otherwise it polls every [`ACTIVE_POLL_MS`] while a key or button is
//! held and for [`ACTIVE_WINDOW_MS`] after the last event, every [`IDLE_POLL_MS`] otherwise, and
//! at each repeat, an idle device costing one load of its used ring's index per poll.

use crate::console;
use crate::devices::interrupts::DeviceEvents;
use crate::sync::LeafSpinLock;
use crate::terminal::{self, ViewMove};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use eggos_drivers::desktop::Profile;
use eggos_drivers::desktop::protocol::DEAD_KEY_CHARACTER;
use eggos_drivers::input::key;
use eggos_drivers::input::keymap::{
    CursorKeys, KeyBytes, KeyChange, KeyRepeat, Keyboard, ThirdLevelKeys,
};
use eggos_drivers::input::layout::{self, Press, Typist};
use eggos_drivers::input::{
    Capabilities, LockLights, RawEvent, SYN_REPORT, absolute, button, event_type, relative,
    scale_to_screen,
};
use eggos_drivers::terminal::WHEEL_LINES;
use eggos_hal::Platform;
use eggos_hal::atomic::AtomicU64;
use eggos_hal::time::mul_div_ceil;
use eggos_settings_file::{KeyboardLayoutSet, MAX_KEYBOARD_LAYOUTS, SwitchKey};

pub use eggos_drivers::input::keymap::Modifiers;

/// Input devices the kernel takes, at most (D563: room for a laptop's keyboard, touchpad and
/// touch screen with several USB and virtio devices beside them).
pub const MAX_DEVICES: usize = 16;
/// Events the queue holds; more are dropped and counted ([`dropped_events`]).
pub const EVENT_QUEUE_CAPACITY: usize = 256;
/// How long a key is held before it repeats.
pub const REPEAT_DELAY_MS: u64 = 400;
/// How often a held key repeats.
pub const REPEAT_INTERVAL_MS: u64 = 40;
/// The poll interval while a key or button is held, or an event came lately: USB HID's 125 Hz.
pub const ACTIVE_POLL_MS: u64 = 8;
/// The poll interval otherwise.
pub const IDLE_POLL_MS: u64 = 32;
/// How long after the last event polling stays at [`ACTIVE_POLL_MS`].
pub const ACTIVE_WINDOW_MS: u64 = 1000;

/// How many rounds one [`poll`] runs at most, so a device that never runs dry cannot keep the
/// poller from sleeping: 128 events from each device.
pub const MAX_POLL_ROUNDS: usize = 8;

const POLL_BUDGET_BYTES: usize = 128;

/// What a driver lends the kernel: an input device it polls.
pub trait InputDevice: Send {
    /// What the device reports.
    fn capabilities(&self) -> Capabilities;
    /// Hands `event` the device's new events, oldest first, at most `budget`; returns how many
    /// it took from the device.
    fn poll(&mut self, budget: usize, event: &mut dyn FnMut(RawEvent)) -> usize;
    /// Shows `lights` on the lock lights a keyboard has (D185, D221): `false` when the device
    /// could not take every change now, so it is asked again at the next poll.
    fn set_lock_lights(&mut self, _lights: LockLights) -> bool {
        true
    }
    /// Whether the device went away (unplugged, D563): the input thread then drops it and
    /// frees its slot for the next device. Never by default.
    fn is_gone(&self) -> bool {
        false
    }
}

/// A pointer button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

const BUTTONS: [(Button, u16); 3] = [
    (Button::Left, button::LEFT),
    (Button::Right, button::RIGHT),
    (Button::Middle, button::MIDDLE),
];

/// What happened on an input device, as the desktop reads it ([`next_event`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    /// Key `code` (a Linux input key code) was pressed or released; `modifiers` are those in
    /// effect after it; `character` is what it typed under the keyboard layout (D185), 0 for
    /// none. Code 0 is a character typed with no key of its own: a dead key's accent before a
    /// character it does not combine with.
    Key {
        code: u16,
        pressed: bool,
        modifiers: Modifiers,
        character: u32,
    },
    /// The pointer moved to (`x`, `y`) on the display, in pixels from its top-left corner.
    PointerMove { x: u32, y: u32 },
    /// A pointer button was pressed or released.
    Button { button: Button, pressed: bool },
    /// The wheel turned by `delta` notches, up when positive.
    Wheel { delta: i32 },
    /// The sideways wheel turned by `delta` notches, right when positive (D227).
    SidewaysWheel { delta: i32 },
    /// The switch key made layout number `.0` (an index of [`layout::LAYOUTS`]) the one in
    /// force (D221).
    LayoutChanged(u8),
    /// A touch screen's second finger went down at (`x`, `y`), or lifted there (D329): what
    /// the on-screen keyboard types with while the first holds a key.
    SecondTouch { x: u32, y: u32, down: bool },
    /// A touch screen's finger `finger` (1 the second, 2 the third; the first is the pointer)
    /// went down, moved or lifted at (`x`, `y`) (D604): what gestures and apps' touch records
    /// are made of.
    Touch {
        finger: u8,
        x: u32,
        y: u32,
        phase: TouchPhase,
    },
}

/// Where a finger is in its touch (D604).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
}

impl TouchPhase {
    /// Its number in a packed event and in a `TOUCH` record: 0 down, 1 move, 2 up.
    pub const fn value(self) -> u32 {
        match self {
            Self::Down => 0,
            Self::Move => 1,
            Self::Up => 2,
        }
    }

    const fn from_value(value: u64) -> Option<Self> {
        match value {
            0 => Some(Self::Down),
            1 => Some(Self::Move),
            2 => Some(Self::Up),
            _ => None,
        }
    }
}

const KEY: u64 = 1;
const POINTER_MOVE: u64 = 2;
const BUTTON: u64 = 3;
const WHEEL: u64 = 4;
const LAYOUT_CHANGED: u64 = 5;
const SIDEWAYS_WHEEL: u64 = 6;
const SECOND_TOUCH: u64 = 7;
const SECOND_TOUCH_DOWN: u64 = 1 << 56;
const TOUCH: u64 = 8;
const TOUCH_FINGER_SHIFT: u32 = 56;
const TOUCH_PHASE_SHIFT: u32 = 58;
const COORDINATE_MASK: u32 = 0x00ff_ffff;
const CHARACTER_MASK: u32 = 0x00ff_ffff;

const fn field(word: u64, shift: u32, mask: u64) -> u64 {
    (word >> shift) & mask
}

impl InputEvent {
    /// The event in one word, for the lock-free queue.
    pub const fn pack(self) -> u64 {
        match self {
            InputEvent::Key {
                code,
                pressed,
                modifiers,
                character,
            } => {
                KEY | (code as u64) << 8
                    | (pressed as u64) << 24
                    | (modifiers.bits() as u64) << 32
                    | ((character & CHARACTER_MASK) as u64) << 40
            }
            InputEvent::PointerMove { x, y } => {
                let x = if x > COORDINATE_MASK {
                    COORDINATE_MASK
                } else {
                    x
                };
                let y = if y > COORDINATE_MASK {
                    COORDINATE_MASK
                } else {
                    y
                };
                POINTER_MOVE | (x as u64) << 8 | (y as u64) << 32
            }
            InputEvent::Button { button, pressed } => {
                BUTTON | (button as u64) << 8 | (pressed as u64) << 16
            }
            InputEvent::Wheel { delta } => WHEEL | (delta as u32 as u64) << 32,
            InputEvent::SidewaysWheel { delta } => SIDEWAYS_WHEEL | (delta as u32 as u64) << 32,
            InputEvent::LayoutChanged(number) => LAYOUT_CHANGED | (number as u64) << 8,
            InputEvent::SecondTouch { x, y, down } => {
                let x = if x > COORDINATE_MASK {
                    COORDINATE_MASK
                } else {
                    x
                };
                let y = if y > COORDINATE_MASK {
                    COORDINATE_MASK
                } else {
                    y
                };
                let down = if down { SECOND_TOUCH_DOWN } else { 0 };
                SECOND_TOUCH | (x as u64) << 8 | (y as u64) << 32 | down
            }
            InputEvent::Touch {
                finger,
                x,
                y,
                phase,
            } => {
                let x = if x > COORDINATE_MASK {
                    COORDINATE_MASK
                } else {
                    x
                };
                let y = if y > COORDINATE_MASK {
                    COORDINATE_MASK
                } else {
                    y
                };
                TOUCH
                    | (x as u64) << 8
                    | (y as u64) << 32
                    | ((finger & 3) as u64) << TOUCH_FINGER_SHIFT
                    | (phase.value() as u64) << TOUCH_PHASE_SHIFT
            }
        }
    }

    /// The event [`Self::pack`] made `word` from; `None` for a word it never makes.
    pub const fn unpack(word: u64) -> Option<Self> {
        Some(match word & 0xff {
            KEY => InputEvent::Key {
                code: field(word, 8, 0xffff) as u16,
                pressed: field(word, 24, 1) != 0,
                modifiers: Modifiers::from_bits(field(word, 32, 0xff) as u8),
                character: field(word, 40, CHARACTER_MASK as u64) as u32,
            },
            POINTER_MOVE => InputEvent::PointerMove {
                x: field(word, 8, COORDINATE_MASK as u64) as u32,
                y: field(word, 32, COORDINATE_MASK as u64) as u32,
            },
            BUTTON => InputEvent::Button {
                button: match field(word, 8, 0xff) {
                    0 => Button::Left,
                    1 => Button::Right,
                    2 => Button::Middle,
                    _ => return None,
                },
                pressed: field(word, 16, 1) != 0,
            },
            WHEEL => InputEvent::Wheel {
                delta: field(word, 32, 0xffff_ffff) as u32 as i32,
            },
            LAYOUT_CHANGED => InputEvent::LayoutChanged(field(word, 8, 0xff) as u8),
            SIDEWAYS_WHEEL => InputEvent::SidewaysWheel {
                delta: field(word, 32, 0xffff_ffff) as u32 as i32,
            },
            SECOND_TOUCH => InputEvent::SecondTouch {
                x: field(word, 8, COORDINATE_MASK as u64) as u32,
                y: field(word, 32, COORDINATE_MASK as u64) as u32,
                down: word & SECOND_TOUCH_DOWN != 0,
            },
            TOUCH => InputEvent::Touch {
                finger: field(word, TOUCH_FINGER_SHIFT, 3) as u8,
                x: field(word, 8, COORDINATE_MASK as u64) as u32,
                y: field(word, 32, COORDINATE_MASK as u64) as u32,
                phase: match TouchPhase::from_value(field(word, TOUCH_PHASE_SHIFT, 3)) {
                    Some(phase) => phase,
                    None => return None,
                },
            },
            _ => return None,
        })
    }
}

/// A bounded queue of input events: one producer at a time (the input poller), any number of
/// consumers, lock-free, allocating nothing. A full queue drops its oldest event to take a new
/// one and counts it. `N` must be a power of two.
#[derive(Debug)]
pub struct EventQueue<const N: usize> {
    slots: [AtomicU64; N],
    head: AtomicU64,
    tail: AtomicU64,
    dropped: AtomicU64,
}

impl<const N: usize> Default for EventQueue<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> EventQueue<N> {
    const POWER_OF_TWO: () = assert!(N.is_power_of_two());

    /// An empty queue.
    pub const fn new() -> Self {
        let () = Self::POWER_OF_TWO;
        Self {
            slots: [const { AtomicU64::new(0) }; N],
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    /// Adds `event` at the back; `false` when the queue was full, so its oldest event was dropped
    /// and counted to make room. Only one producer may push at a time.
    pub fn push(&self, event: InputEvent) -> bool {
        note_kind_of(&event);
        let tail = self.tail.load(Ordering::Relaxed);
        let mut head = self.head.load(Ordering::Acquire);
        let mut kept_all = true;
        while tail.wrapping_sub(head) >= N as u64 {
            match self.head.compare_exchange_weak(
                head,
                head.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    kept_all = false;
                    break;
                }
                Err(current) => head = current,
            }
        }
        self.slots[tail as usize & (N - 1)].store(event.pack(), Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        kept_all
    }

    /// Takes the event at the front, if any.
    pub fn pop(&self) -> Option<InputEvent> {
        let mut head = self.head.load(Ordering::Acquire);
        loop {
            if head == self.tail.load(Ordering::Acquire) {
                return None;
            }
            let word = self.slots[head as usize & (N - 1)].load(Ordering::Relaxed);
            match self.head.compare_exchange_weak(
                head,
                head.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return InputEvent::unpack(word),
                Err(current) => head = current,
            }
        }
    }

    /// How many events wait.
    pub fn len(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        self.tail.load(Ordering::Acquire).wrapping_sub(head) as usize
    }

    /// Whether no event waits.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many old events were dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// The kernel's input event queue.
pub type KernelEventQueue = EventQueue<EVENT_QUEUE_CAPACITY>;

static EVENTS: AtomicPtr<KernelEventQueue> = AtomicPtr::new(core::ptr::null_mut());

fn events() -> Option<&'static KernelEventQueue> {
    let queue = EVENTS.load(Ordering::Acquire);
    // SAFETY: `EVENTS` is null or a leaked `Box` that `install` stored once, with release
    // ordering after making it, and that nothing frees.
    unsafe { queue.as_ref() }
}

static SUBSCRIBED: AtomicBool = AtomicBool::new(false);

static PERSON_HOLDS_INPUT: AtomicBool = AtomicBool::new(false);

/// Whether a key or a pointer button is held on any input device, as the last poll saw it: a
/// person is using the machine, so injected input waits (D141). Reads one atomic, so callers
/// holding the screen's or the display's lock never wait for the devices' lock.
pub fn person_holds_input() -> bool {
    PERSON_HOLDS_INPUT.load(Ordering::Relaxed)
}

/// Whether input events wait in the queue for the desktop to take them.
pub fn has_pending_events() -> bool {
    subscribed_events().is_some_and(|queue| !queue.is_empty())
}

/// Has the input layer keep its events for [`next_event`] from now on. Until a reader
/// subscribes none are kept, so no keystroke waits in memory for a reader that does not exist.
pub fn subscribe() {
    SUBSCRIBED.store(true, Ordering::Release);
}

fn subscribed_events() -> Option<&'static KernelEventQueue> {
    events().filter(|_| SUBSCRIBED.load(Ordering::Acquire))
}

/// The oldest input event not read yet, if any.
pub fn next_event() -> Option<InputEvent> {
    events()?.pop()
}

/// How many input events were dropped because nobody read them in time.
pub fn dropped_events() -> u64 {
    events().map_or(0, EventQueue::dropped)
}

/// What one finger beyond the first reported in a report: its positions, and whether it went
/// down or lifted.
#[derive(Debug, Default, Clone, Copy)]
struct ExtraFinger {
    x: Option<i32>,
    y: Option<i32>,
    down: Option<bool>,
}

/// What a device reported since the end of its last report, applied at the end of the next.
#[derive(Debug, Default)]
pub struct PendingReport {
    /// The multi-touch slot the device's last `ABS_MT_SLOT` named, kept across reports (D296).
    touch_slot: i32,
    dx: i32,
    dy: i32,
    wheel: i32,
    sideways: i32,
    x: Option<i32>,
    y: Option<i32>,
    presses: u8,
    releases: u8,
    /// The second and third fingers' positions and whether each went down or lifted (D329,
    /// D604).
    extra: [ExtraFinger; EXTRA_FINGERS],
    pending: bool,
    /// The accelerometer's last x and y, until its z completes a reading (D435).
    acceleration: (i32, i32),
    /// The device's number among the pointing devices, from 0, which its own preferences are
    /// kept by (D589, D601: `mouse.device.<number + 1>.*`); [`NOT_A_POINTER`] for the others.
    device: u8,
    /// What a move left over below a pixel, in 1/256 of a pixel, carried to the next (D589).
    carry: (i32, i32),
}

struct Source {
    device: Box<dyn InputDevice>,
    capabilities: Capabilities,
    report: PendingReport,
    interrupting: bool,
}

/// What the input layer keeps across polls, apart from its devices: the keyboard, its layout
/// and waiting dead key, the key repeat, the pointer, and when the last event came.
#[derive(Debug)]
pub struct InputState {
    keyboard: Keyboard,
    typist: Typist,
    repeat: KeyRepeat,
    repeat_press: (Press, Modifiers),
    taken_back: u16,
    sticky: Sticky,
    slow: Option<(u16, u64)>,
    cursor_keys: CursorKeys,
    pointer: (u32, u32),
    /// Where the touch screen's second and third fingers are, while they are down (D329,
    /// D604).
    extra_touches: [Option<(u32, u32)>; EXTRA_FINGERS],
    buttons_held: u8,
    last_event: u64,
    layouts: KeyboardLayoutSet,
    switch_key: SwitchKey,
    profile: Profile,
    switch_armed: bool,
    num_lock_off: bool,
    scroll_lock: bool,
    bounce: bounce::BounceKeys,
    mouse_keys: mouse_keys::MouseKeys,
}

impl Default for InputState {
    fn default() -> Self {
        Self::new()
    }
}

/// A clock's ticks for the times the input layer keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Now.
    pub now: u64,
    /// [`REPEAT_DELAY_MS`] in ticks.
    pub repeat_delay: u64,
    /// [`REPEAT_INTERVAL_MS`] in ticks.
    pub repeat_interval: u64,
    /// How long a key must be held before it counts, in ticks, while slow keys are on; 0 off
    /// (D205).
    pub slow_keys: u64,
    /// How soon a key pressed again after its release is a bounce, in ticks, while bounce keys
    /// are on; 0 off (D602).
    pub bounce_keys: u64,
    /// A mouse keys tick ([`mouse_keys::MOUSE_KEYS_TICK_MS`]) in ticks (D602).
    pub mouse_keys_tick: u64,
}

impl Timing {
    /// The timing on platform `P`'s clock, now, with the repeat the preferences ask for
    /// ([`set_preferences`]).
    pub fn now<P: Platform>() -> Self {
        let frequency = P::clock_frequency();
        let delay = u64::from(REPEAT_DELAY.load(Ordering::Relaxed));
        let rate = u64::from(REPEAT_RATE.load(Ordering::Relaxed)).max(1);
        Self {
            now: P::clock_ticks(),
            repeat_delay: mul_div_ceil(delay, frequency, 1000),
            repeat_interval: mul_div_ceil(1000, frequency, 1000 * rate),
            slow_keys: mul_div_ceil(
                u64::from(SLOW_KEYS_MS.load(Ordering::Relaxed)),
                frequency,
                1000,
            ),
            bounce_keys: mul_div_ceil(
                u64::from(BOUNCE_KEYS_MS.load(Ordering::Relaxed)),
                frequency,
                1000,
            ),
            mouse_keys_tick: mul_div_ceil(mouse_keys::MOUSE_KEYS_TICK_MS, frequency, 1000),
        }
    }
}

static STICKY_KEYS: AtomicBool = AtomicBool::new(false);
static SLOW_KEYS_MS: AtomicU32 = AtomicU32::new(0);
static BOUNCE_KEYS_MS: AtomicU32 = AtomicU32::new(0);
static MOUSE_KEYS_SPEED: AtomicU32 = AtomicU32::new(0);
static MOUSE_KEYS_SHOWN: AtomicU32 = AtomicU32::new(0);

/// Bounce keys and mouse keys (D602): a key pressed again within `bounce_keys_ms` of its
/// release is ignored (`None` off, else 100 to 1000), and the numeric keypad moves the pointer
/// at up to `mouse_keys_speed` pixels a second (`None` off, else 100 to 1000). `false`, and
/// nothing changed, for a value out of range.
pub fn set_more_key_accessibility(
    bounce_keys_ms: Option<u32>,
    mouse_keys_speed: Option<u32>,
) -> bool {
    let in_range = |value: Option<u32>| value.is_none_or(|value| (100..=1000).contains(&value));
    if !in_range(bounce_keys_ms) || !in_range(mouse_keys_speed) {
        return false;
    }
    BOUNCE_KEYS_MS.store(bounce_keys_ms.unwrap_or(0), Ordering::Relaxed);
    MOUSE_KEYS_SPEED.store(mouse_keys_speed.unwrap_or(0), Ordering::Relaxed);
    true
}

/// Whether mouse keys are on (D602).
pub fn mouse_keys() -> bool {
    MOUSE_KEYS_SPEED.load(Ordering::Relaxed) != 0
}

/// The mouse keys' button as the bar's chip shows it: the button (0 left, 1 right, 2 middle)
/// in the low byte and whether it is held in the next; 0 while mouse keys are off (D602).
pub fn mouse_keys_button() -> u32 {
    match mouse_keys() {
        true => MOUSE_KEYS_SHOWN.load(Ordering::Relaxed),
        false => 0,
    }
}

/// The accessibility of the keys (D205): sticky keys latch a tapped modifier for the next key
/// (a second tap locks it); slow keys count a key only once it is held `slow_keys_ms` (`None`
/// off, else 100 to 1000). `false`, and nothing changed, for a delay out of range.
pub fn set_key_accessibility(sticky_keys: bool, slow_keys_ms: Option<u32>) -> bool {
    if slow_keys_ms.is_some_and(|delay| !(100..=1000).contains(&delay)) {
        return false;
    }
    STICKY_KEYS.store(sticky_keys, Ordering::Relaxed);
    SLOW_KEYS_MS.store(slow_keys_ms.unwrap_or(0), Ordering::Relaxed);
    true
}

/// Whether sticky keys are on (D205).
pub fn sticky_keys() -> bool {
    STICKY_KEYS.load(Ordering::Relaxed)
}

static STICKY_SHOWN: AtomicU32 = AtomicU32::new(0);

/// The modifiers sticky keys hold now, latched for the next key or click and locked; none
/// while sticky keys are off (D224).
pub fn sticky_modifiers() -> (Modifiers, Modifiers) {
    if !sticky_keys() {
        return (Modifiers::NONE, Modifiers::NONE);
    }
    let shown = STICKY_SHOWN.load(Ordering::Relaxed);
    (
        Modifiers::from_bits(shown as u8),
        Modifiers::from_bits((shown >> 8) as u8),
    )
}

const STICKY_KEY_CODES: [(u8, u16); 5] = [
    (Modifiers::SHIFT.bits(), key::LEFT_SHIFT),
    (Modifiers::CTRL.bits(), key::LEFT_CTRL),
    (Modifiers::ALT.bits(), key::LEFT_ALT),
    (Modifiers::ALT_GRAPH.bits(), key::RIGHT_ALT),
    (Modifiers::SUPER.bits(), key::LEFT_SUPER),
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Sticky {
    latched: u8,
    locked: u8,
    tapping: Option<(u16, u8)>,
    using: Option<u16>,
    clicking: u8,
}

impl Sticky {
    const fn new() -> Self {
        Self {
            latched: 0,
            locked: 0,
            tapping: None,
            using: None,
            clicking: 0,
        }
    }

    fn button_pressed(&mut self, held: Modifiers) -> u8 {
        self.tapping = None;
        if self.clicking != 0 {
            return 0;
        }
        self.clicking = (self.latched | self.locked) & !held.bits();
        self.latched = 0;
        self.clicking
    }

    fn buttons_released(&mut self) -> u8 {
        core::mem::take(&mut self.clicking)
    }

    const fn turned_off(self) -> Self {
        Self {
            clicking: self.clicking,
            ..Self::new()
        }
    }

    const fn shown(self) -> u32 {
        let latched = self.latched | (self.clicking & !self.locked);
        (latched as u32) | ((self.locked as u32) << 8)
    }

    fn apply(&mut self, code: u16, change: KeyChange, held: Modifiers, added: u8) -> Modifiers {
        let extra = self.latched | self.locked;
        let with_extra = Modifiers::from_bits(held.bits() | extra);
        match change {
            KeyChange::Released => {
                if let Some((_, bits)) = self.tapping.take_if(|(tapped, _)| *tapped == code) {
                    if self.locked & bits != 0 {
                        self.locked &= !bits;
                    } else if self.latched & bits != 0 {
                        self.latched &= !bits;
                        self.locked |= bits;
                    } else {
                        self.latched |= bits;
                    }
                    return held;
                }
                if self.using == Some(code) {
                    self.using = None;
                    self.latched = 0;
                    return with_extra;
                }
                held
            }
            _ if added != 0 => {
                self.tapping = Some((code, added));
                held
            }
            _ => {
                self.tapping = None;
                if self.latched != 0 {
                    self.using = Some(code);
                }
                with_extra
            }
        }
    }
}

#[cold]
#[inline(never)]
fn send_latched_modifiers(latched: u8, pressed: bool, held: Modifiers, sink: &mut dyn InputSink) {
    let mut in_effect = match pressed {
        true => held.bits(),
        false => held.bits() | latched,
    };
    for (bit, code) in STICKY_KEY_CODES {
        if latched & bit == 0 {
            continue;
        }
        in_effect = match pressed {
            true => in_effect | bit,
            false => in_effect & !bit,
        };
        sink.event(InputEvent::Key {
            code,
            pressed,
            modifiers: Modifiers::from_bits(in_effect),
            character: 0,
        });
    }
}

/// How a person likes the mouse and the keys (D195): which hand the buttons are for, which
/// way the wheel scrolls, how far a mouse's move takes the pointer, and how keys repeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preferences {
    /// The left and right buttons swapped.
    pub left_handed: bool,
    /// The wheel scrolls the content the way the fingers move, as on a touchpad.
    pub natural_scrolling: bool,
    /// 1 to 10; 5 moves the pointer as far as the mouse reports.
    pub pointer_speed: u32,
    /// Milliseconds before a held key repeats, 150 to 2000.
    pub repeat_delay_ms: u32,
    /// Repeats a second, 2 to 60.
    pub repeat_rate: u32,
}

/// The preferences EggOS starts with.
pub const DEFAULT_PREFERENCES: Preferences = Preferences {
    left_handed: false,
    natural_scrolling: false,
    pointer_speed: 5,
    repeat_delay_ms: REPEAT_DELAY_MS as u32,
    repeat_rate: 25,
};

static LEFT_HANDED: AtomicBool = AtomicBool::new(false);
static NATURAL_SCROLLING: AtomicBool = AtomicBool::new(false);
static POINTER_SPEED: Preference<5> = Preference::new();
static REPEAT_DELAY: Preference<{ REPEAT_DELAY_MS as u32 }> = Preference::new();
static REPEAT_RATE: Preference<25> = Preference::new();

struct Preference<const DEFAULT: u32> {
    changed: AtomicU32,
}

impl<const DEFAULT: u32> Preference<DEFAULT> {
    const fn new() -> Self {
        Self {
            changed: AtomicU32::new(0),
        }
    }

    fn load(&self, ordering: Ordering) -> u32 {
        self.changed.load(ordering) ^ DEFAULT
    }

    fn store(&self, value: u32, ordering: Ordering) {
        self.changed.store(value ^ DEFAULT, ordering);
    }
}

/// Uses `preferences` from the next event on; `false`, and nothing changed, when one is out
/// of its range.
pub fn set_preferences(preferences: Preferences) -> bool {
    let in_range = (1..=10).contains(&preferences.pointer_speed)
        && (150..=2000).contains(&preferences.repeat_delay_ms)
        && (2..=60).contains(&preferences.repeat_rate);
    if !in_range {
        return false;
    }
    LEFT_HANDED.store(preferences.left_handed, Ordering::Relaxed);
    NATURAL_SCROLLING.store(preferences.natural_scrolling, Ordering::Relaxed);
    POINTER_SPEED.store(preferences.pointer_speed, Ordering::Relaxed);
    REPEAT_DELAY.store(preferences.repeat_delay_ms, Ordering::Relaxed);
    REPEAT_RATE.store(preferences.repeat_rate, Ordering::Relaxed);
    true
}

/// The preferences in use.
pub fn preferences() -> Preferences {
    Preferences {
        left_handed: LEFT_HANDED.load(Ordering::Relaxed),
        natural_scrolling: NATURAL_SCROLLING.load(Ordering::Relaxed),
        pointer_speed: POINTER_SPEED.load(Ordering::Relaxed),
        repeat_delay_ms: REPEAT_DELAY.load(Ordering::Relaxed),
        repeat_rate: REPEAT_RATE.load(Ordering::Relaxed),
    }
}

/// `button` as the person's hand uses it: left and right swapped when left-handed.
pub fn handed(button: Button, left_handed: bool) -> Button {
    match (button, left_handed) {
        (Button::Left, true) => Button::Right,
        (Button::Right, true) => Button::Left,
        (button, _) => button,
    }
}

/// A relative move of `delta` at pointer speed `speed` (1 to 10, 5 as reported).
pub fn sped(delta: i32, speed: u32) -> i32 {
    (i64::from(delta) * i64::from(speed.clamp(1, 10)) / 5) as i32
}

/// Below this many counts in one report a mouse's move is not accelerated (D589).
pub const ACCELERATION_THRESHOLD: i32 = 4;
/// The most a move is multiplied by on top of the speed, in 1/256.
pub const MOST_ACCELERATION: i32 = 3 * 256;

/// A relative move of `delta` counts on one axis, out of `velocity` counts in the whole report,
/// at pointer speed `speed`, accelerated when `accelerate` (D589), with `carry`, the part of a
/// pixel left over from the last move in 1/256, taken in and given back: slow moves add up
/// rather than being lost at speeds under 5, and fast ones go further, as on other systems.
pub fn moved_by(delta: i32, velocity: i32, speed: u32, accelerate: bool, carry: &mut i32) -> i32 {
    let speed = i64::from(speed.clamp(1, 10));
    let gain = match accelerate && velocity > ACCELERATION_THRESHOLD {
        true => (256 + (velocity - ACCELERATION_THRESHOLD) * 32).min(256 + MOST_ACCELERATION),
        false => 256,
    };
    let scaled = i64::from(delta) * speed * i64::from(gain) * 256 / (5 * 256) + i64::from(*carry);
    let whole = scaled.div_euclid(256);
    *carry = scaled.rem_euclid(256) as i32;
    if delta == 0 {
        *carry = 0;
    }
    whole as i32
}

/// One device's own mouse preferences (D589), each `None` to follow the global one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DevicePreferences {
    pub pointer_speed: Option<u32>,
    pub acceleration: Option<bool>,
    pub left_handed: Option<bool>,
    pub natural_scrolling: Option<bool>,
}

/// Devices whose preferences are kept, the most.
pub const MOST_DEVICE_PREFERENCES: usize = 16;

const NOT_A_POINTER: u8 = u8::MAX;

static DEVICE_PREFERENCES: crate::sync::LeafSpinLock<[DevicePreferences; MOST_DEVICE_PREFERENCES]> =
    crate::sync::LeafSpinLock::new_leaf(
        [DevicePreferences {
            pointer_speed: None,
            acceleration: None,
            left_handed: None,
            natural_scrolling: None,
        }; MOST_DEVICE_PREFERENCES],
    );

static POINTER_ACCELERATION: AtomicBool = AtomicBool::new(true);

/// Turns pointer acceleration on or off for every mouse without a preference of its own.
pub fn set_pointer_acceleration(on: bool) {
    POINTER_ACCELERATION.store(on, Ordering::Relaxed);
}

/// Whether mice are accelerated.
pub fn pointer_acceleration() -> bool {
    POINTER_ACCELERATION.load(Ordering::Relaxed)
}

/// Sets pointing device `device`'s own preferences (its number among the pointing devices,
/// from 0, D601); `false` for a number past [`MOST_DEVICE_PREFERENCES`] or a speed out of 1 to
/// 10.
pub fn set_device_preferences(device: usize, preferences: DevicePreferences) -> bool {
    if preferences
        .pointer_speed
        .is_some_and(|speed| !(1..=10).contains(&speed))
    {
        return false;
    }
    match DEVICE_PREFERENCES.lock().get_mut(device) {
        Some(slot) => {
            *slot = preferences;
            true
        }
        None => false,
    }
}

/// Device `device`'s own preferences.
pub fn device_preferences(device: usize) -> DevicePreferences {
    DEVICE_PREFERENCES
        .lock()
        .get(device)
        .copied()
        .unwrap_or_default()
}

/// Where translated input goes: bytes for the console, events for the queue, moves of the
/// terminal's scrollback view.
pub trait InputSink {
    /// Bytes a key sent.
    fn bytes(&mut self, bytes: &[u8]);
    /// How many more bytes [`Self::bytes`] takes whole.
    fn room(&self) -> usize;
    /// An event for the queue.
    fn event(&mut self, event: InputEvent);
    /// A move of the terminal's scrollback view: Shift with Page Up, Page Down, Home or End,
    /// or the wheel.
    fn view(&mut self, change: ViewMove);
}

#[cold]
#[inline(never)]
fn move_view_with_key(code: u16, modifiers: Modifiers, sink: &mut dyn InputSink) {
    if !modifiers.contains(Modifiers::SHIFT) {
        return;
    }
    let change = match code {
        key::PAGE_UP => ViewMove::PageBack,
        key::PAGE_DOWN => ViewMove::PageForward,
        key::HOME => ViewMove::Oldest,
        key::END => ViewMove::Live,
        _ => return,
    };
    sink.view(change);
}

impl InputState {
    /// No key or button held, the pointer at the top-left corner.
    pub const fn new() -> Self {
        Self {
            keyboard: Keyboard::new(),
            typist: Typist::new(),
            repeat: KeyRepeat::new(),
            repeat_press: (Press::Other, Modifiers::from_bits(0)),
            taken_back: 0,
            sticky: Sticky::new(),
            slow: None,
            cursor_keys: CursorKeys::Normal,
            pointer: (0, 0),
            extra_touches: [None; EXTRA_FINGERS],
            buttons_held: 0,
            last_event: 0,
            layouts: KeyboardLayoutSet::DEFAULT,
            switch_key: SwitchKey::Profile,
            profile: Profile::Macos,
            switch_armed: false,
            num_lock_off: false,
            scroll_lock: false,
            bounce: bounce::BounceKeys::new(),
            mouse_keys: mouse_keys::MouseKeys::new(),
        }
    }

    /// Types with keyboard layout `number` ([`layout::LAYOUTS`]) from now on, in desktop
    /// `profile`: a waiting accent is dropped, and the Alt keys reach the layout's third level
    /// as the profile has them (Right Alt as AltGr, or either Alt as Option in the macOS
    /// profile).
    pub fn set_layout(&mut self, number: usize, profile: Profile) {
        self.profile = profile;
        if number != self.typist.layout_number() {
            self.typist.set_layout(number);
        }
        let keys = match (self.typist.layout().has_third_level(), profile) {
            (false, _) => ThirdLevelKeys::None,
            (true, Profile::Macos) => ThirdLevelKeys::EitherAlt,
            (true, _) => ThirdLevelKeys::RightAlt,
        };
        self.keyboard.set_third_level_keys(keys);
    }

    /// The keyboard layout's number.
    pub fn layout(&self) -> usize {
        self.typist.layout_number()
    }

    /// Has the switch key cycle through `layouts` from now on, `switch_key` being the key
    /// (D221).
    pub fn set_layouts(&mut self, layouts: KeyboardLayoutSet, switch_key: SwitchKey) {
        self.layouts = layouts;
        self.switch_key = switch_key;
    }

    /// Makes the layout after the one in force in the set, or before it when `backwards`, the
    /// one in force, a waiting accent dropped: its number, or `None` with a single layout.
    pub fn cycle_layout(&mut self, backwards: bool) -> Option<usize> {
        if self.layouts.len() < 2 {
            return None;
        }
        let next = self.layouts.next_after(self.layout(), backwards);
        self.typist.set_layout(next);
        self.set_layout(next, self.profile);
        Some(next)
    }

    /// Whether Caps Lock is on.
    pub fn caps_lock(&self) -> bool {
        self.keyboard.caps_lock()
    }

    /// Turns Caps Lock on or off without its key (D603).
    pub fn set_caps_lock(&mut self, on: bool) {
        self.keyboard.set_caps_lock(on);
    }

    /// Whether Num Lock is on: from power-on, until its key is pressed.
    pub fn num_lock(&self) -> bool {
        !self.num_lock_off
    }

    /// Whether Scroll Lock is on.
    pub fn scroll_lock(&self) -> bool {
        self.scroll_lock
    }

    /// The lights the locks call for.
    pub fn lock_lights(&self) -> LockLights {
        LockLights {
            caps: self.caps_lock(),
            num: self.num_lock(),
            scroll: self.scroll_lock,
        }
    }

    /// Whether a key or a pointer button is held.
    pub fn anything_held(&self) -> bool {
        self.buttons_held != 0 || self.keyboard.any_held()
    }

    /// The tick of the last event.
    pub fn last_event(&self) -> u64 {
        self.last_event
    }

    /// When the held key repeats next, if one does, or a key held under slow keys counts.
    pub fn next_repeat(&self) -> Option<u64> {
        [
            self.repeat.next(),
            self.slow.map(|(_, at)| at),
            self.mouse_keys.next(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn accept_slow_key(&mut self, timing: Timing, sink: &mut dyn InputSink) {
        let Some((code, at)) = self.slow else {
            return;
        };
        if timing.now < at {
            return;
        }
        self.slow = None;
        let mut report = PendingReport::default();
        let accepted = Timing {
            slow_keys: 0,
            ..timing
        };
        self.key(
            RawEvent {
                kind: event_type::KEY,
                code,
                value: 1,
            },
            &mut report,
            accepted,
            sink,
        );
    }

    /// Stops repeating the key held down: its device went away before it was let go (D563).
    pub fn stop_repeating(&mut self) {
        self.repeat = KeyRepeat::new();
    }

    /// Lets go of every key and button held, as the report of a device that went away before
    /// they were let go would have (#239).
    pub fn release_held(
        &mut self,
        capabilities: &Capabilities,
        report: &mut PendingReport,
        screen: Option<(u32, u32)>,
        timing: Timing,
        sink: &mut dyn InputSink,
    ) {
        let at_once = Timing {
            slow_keys: 0,
            bounce_keys: 0,
            ..timing
        };
        self.slow = None;
        let buttons_held = self.buttons_held;
        let buttons = BUTTONS
            .iter()
            .enumerate()
            .filter(|&(index, _)| buttons_held >> index & 1 != 0)
            .map(|(_, &(_, code))| code);
        let held: Vec<u16> = self.keyboard.held_keys().chain(buttons).collect();
        for code in held {
            let release = RawEvent::new(event_type::KEY, code, 0);
            self.translate(release, capabilities, report, screen, at_once, sink);
        }
        let end = RawEvent::new(event_type::SYN, SYN_REPORT, 0);
        self.translate(end, capabilities, report, screen, at_once, sink);
        self.stop_repeating();
    }

    /// Has the arrow keys send `mode`'s forms, as the terminal's program asked.
    pub fn set_cursor_keys(&mut self, mode: CursorKeys) {
        self.cursor_keys = mode;
    }

    #[inline(never)]
    fn key(
        &mut self,
        event: RawEvent,
        report: &mut PendingReport,
        timing: Timing,
        sink: &mut dyn InputSink,
    ) {
        if let Some(index) = BUTTONS.iter().position(|(_, code)| *code == event.code) {
            let bit = 1 << index;
            let held = self.buttons_held | report.presses;
            report.pending = true;
            match event.value {
                1 if report.releases & bit != 0 => report.releases &= !bit,
                1 if held & bit == 0 => report.presses |= bit,
                0 if held & bit != 0 => report.releases |= bit,
                _ => {}
            }
            return;
        }
        if event.code >= button::FIRST {
            return;
        }
        if timing.bounce_keys > 0
            && self
                .bounce
                .drops(event.code, event.value, timing.now, timing.bounce_keys)
        {
            return;
        }
        if mouse_keys() && mouse_keys::is_mouse_key(event.code) {
            self.mouse_key(event, timing, sink);
            return;
        }
        if timing.slow_keys > 0 && self.held_back_slowly(event, timing) {
            return;
        }
        let mut event = event;
        if self.num_lock_off {
            match keypad_navigation(event.code, &self.keyboard) {
                Some(code) => event.code = code,
                None => return,
            }
        }
        let sticky_keys = STICKY_KEYS.load(Ordering::Relaxed);
        let before = match sticky_keys {
            true => self.keyboard.modifiers(),
            false => Modifiers::NONE,
        };
        let Some(change) = self.keyboard.key(event.code, event.value) else {
            return;
        };
        let held = self.keyboard.modifiers();
        let modifiers = match sticky_keys {
            true => self.sticky_modifiers(event.code, change, before, held),
            false => {
                self.sticky = self.sticky.turned_off();
                held
            }
        };
        let code = event.code;
        if matches!(code, key::NUM_LOCK | key::SCROLL_LOCK) && change == KeyChange::Pressed {
            self.toggle_lock(code);
        }
        if self.layouts.len() > 1 && self.switch_key_pressed(code, change, modifiers, sink) {
            return;
        }
        if change == KeyChange::Released {
            self.repeat.released(code);
            if self.taken_back == code {
                self.taken_back = 0;
                return;
            }
            let character = self.typist.character_of(code, modifiers);
            return sink.event(InputEvent::Key {
                code,
                pressed: false,
                modifiers,
                character,
            });
        }
        if terminal::takes_from_terminal(code, modifiers) {
            self.repeat
                .pressed(code, false, timing.now, timing.repeat_delay);
            let character = self.typist.character_of(code, modifiers);
            return sink.event(InputEvent::Key {
                code,
                pressed: true,
                modifiers,
                character,
            });
        }
        if let Some(character) = self.typist.plain_character(code, modifiers) {
            return self.typed_character(code, modifiers, character, timing, sink);
        }
        let press = self.typist.press(code, modifiers);
        if press == Press::Cancelled {
            self.taken_back = code;
            self.repeat
                .pressed(code, false, timing.now, timing.repeat_delay);
            return sink.event(InputEvent::Key {
                code: 0,
                pressed: true,
                modifiers,
                character: DEAD_KEY_CHARACTER,
            });
        }
        self.typed(code, modifiers, press, timing, sink);
    }

    /// One key of the on-screen keyboard (D314), as [`type_from_screen`] types it: a key's
    /// press through the typist and its release, a character with no key, or an accent left
    /// waiting with the dead key's event.
    pub fn screen_key(&mut self, key: eggos_drivers::desktop::ScreenKey, sink: &mut dyn InputSink) {
        use eggos_drivers::desktop::ScreenKey;
        match key {
            ScreenKey::Key { code, modifiers } => {
                let press = match self.typist.plain_character(code, modifiers) {
                    Some(character) => Press::typed(character),
                    None => self.typist.press(code, modifiers),
                };
                if press != Press::Cancelled {
                    let bytes = press.terminal_bytes(code, modifiers, self.cursor_keys);
                    sink.bytes(bytes.as_bytes());
                    if let Press::Typed { typed, .. } = press
                        && let Some(accent) = typed.before_last()
                    {
                        for pressed in [true, false] {
                            sink.event(InputEvent::Key {
                                code: 0,
                                pressed,
                                modifiers,
                                character: u32::from(accent),
                            });
                        }
                    }
                }
                let character = match press {
                    Press::Cancelled => DEAD_KEY_CHARACTER,
                    _ => press.character(code, modifiers),
                };
                for pressed in [true, false] {
                    sink.event(InputEvent::Key {
                        code: if press == Press::Cancelled { 0 } else { code },
                        pressed,
                        modifiers,
                        character,
                    });
                }
            }
            ScreenKey::Character(character) => {
                let mut encoded = [0u8; 4];
                sink.bytes(character.encode_utf8(&mut encoded).as_bytes());
                for pressed in [true, false] {
                    sink.event(InputEvent::Key {
                        code: 0,
                        pressed,
                        modifiers: Modifiers::NONE,
                        character: u32::from(character),
                    });
                }
            }
            ScreenKey::Accent(accent) => {
                if self.typist.set_pending_accent(accent) {
                    let waiting = self.typist.pending_accent().map_or(0, u32::from);
                    sink.event(InputEvent::Key {
                        code: 0,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                        character: waiting | DEAD_KEY_CHARACTER,
                    });
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn toggle_lock(&mut self, code: u16) {
        match code {
            key::NUM_LOCK => self.num_lock_off = !self.num_lock_off,
            _ => self.scroll_lock = !self.scroll_lock,
        }
    }

    #[cold]
    #[inline(never)]
    fn switch_key_pressed(
        &mut self,
        code: u16,
        change: KeyChange,
        modifiers: Modifiers,
        sink: &mut dyn InputSink,
    ) -> bool {
        let held = modifiers.bits() & !Modifiers::CAPS_LOCK.bits() & !Modifiers::ALT_GRAPH.bits();
        let resolved = self.switch_key.resolved(self.profile.number() as usize);
        let space_chord = match resolved {
            SwitchKey::SuperSpace => Some(Modifiers::SUPER),
            SwitchKey::CtrlSpace => Some(Modifiers::CTRL),
            _ => None,
        };
        if let Some(chord) = space_chord {
            let without_shift = held & !Modifiers::SHIFT.bits();
            if code != key::SPACE || change != KeyChange::Pressed || without_shift != chord.bits() {
                return false;
            }
            let backwards = held & Modifiers::SHIFT.bits() != 0;
            self.switch_layout(backwards, sink);
            self.taken_back = code;
            return true;
        }
        let (chord, second_keys) = match resolved {
            SwitchKey::AltShift => (Modifiers::ALT, [key::LEFT_ALT, key::RIGHT_ALT]),
            SwitchKey::CtrlShift => (Modifiers::CTRL, [key::LEFT_CTRL, key::RIGHT_CTRL]),
            _ => return false,
        };
        let chord_key =
            matches!(code, key::LEFT_SHIFT | key::RIGHT_SHIFT) || second_keys.contains(&code);
        match change {
            KeyChange::Pressed => {
                self.switch_armed = chord_key && held == chord.with(Modifiers::SHIFT).bits();
            }
            KeyChange::Released if self.switch_armed && chord_key => {
                self.switch_armed = false;
                self.switch_layout(false, sink);
            }
            KeyChange::Released => {}
        }
        false
    }

    fn switch_layout(&mut self, backwards: bool, sink: &mut dyn InputSink) {
        if let Some(next) = self.cycle_layout(backwards) {
            sink.event(InputEvent::LayoutChanged(next as u8));
        }
    }

    fn mouse_keys_held(&self) -> (bool, bool, u32) {
        let modifiers = self.keyboard.modifiers();
        (
            modifiers.contains(Modifiers::SHIFT),
            modifiers.contains(Modifiers::CTRL),
            MOUSE_KEYS_SPEED.load(Ordering::Relaxed),
        )
    }

    #[cold]
    #[inline(never)]
    fn mouse_key(&mut self, event: RawEvent, timing: Timing, sink: &mut dyn InputSink) {
        use mouse_keys::MouseKeysAction;
        let held = self.mouse_keys_held();
        let action = self.mouse_keys.key(
            event.code,
            event.value,
            timing.now,
            timing.mouse_keys_tick,
            held,
        );
        let (button, holding) = self.mouse_keys.button();
        match action {
            MouseKeysAction::Nothing => {}
            MouseKeysAction::Move(dx, dy) => self.move_pointer_by(dx, dy, sink),
            MouseKeysAction::Click => self.click(button, 1, sink),
            MouseKeysAction::DoubleClick => self.click(button, 2, sink),
            MouseKeysAction::Press => self.set_button(button, true, sink),
            MouseKeysAction::Release => self.set_button(button, false, sink),
        }
        MOUSE_KEYS_SHOWN.store(
            u32::from(button) | u32::from(holding) << 8,
            Ordering::Relaxed,
        );
    }

    fn move_pointer_by(&mut self, dx: i32, dy: i32, sink: &mut dyn InputSink) {
        let Some((width, height)) = screen().filter(|&(width, height)| width > 0 && height > 0)
        else {
            return;
        };
        let moved = |at: u32, delta: i32, size: u32| at.saturating_add_signed(delta).min(size - 1);
        let (x, y) = (
            moved(self.pointer.0, dx, width),
            moved(self.pointer.1, dy, height),
        );
        if (x, y) != self.pointer {
            self.pointer = (x, y);
            sink.event(InputEvent::PointerMove { x, y });
        }
    }

    fn set_button(&mut self, index: u8, pressed: bool, sink: &mut dyn InputSink) {
        let Some(&(button, _)) = BUTTONS.get(usize::from(index)) else {
            return;
        };
        let bit = 1 << index;
        match pressed {
            true => self.buttons_held |= bit,
            false => self.buttons_held &= !bit,
        }
        sink.event(InputEvent::Button { button, pressed });
    }

    fn click(&mut self, index: u8, times: u8, sink: &mut dyn InputSink) {
        for _ in 0..times {
            self.set_button(index, true, sink);
            self.set_button(index, false, sink);
        }
    }

    #[cold]
    #[inline(never)]
    fn held_back_slowly(&mut self, event: RawEvent, timing: Timing) -> bool {
        match (event.value, self.slow) {
            (1, _) => {
                self.slow = Some((event.code, timing.now + timing.slow_keys));
                true
            }
            (2, Some((code, _))) if code == event.code => true,
            (0, Some((code, _))) if code == event.code => {
                self.slow = None;
                true
            }
            _ => false,
        }
    }

    /// The modifiers sticky keys hold, latched in the low byte and locked in the next; with
    /// sticky keys off, none, and every latch and lock let go but a click's (D224).
    pub fn sticky_shown(&mut self) -> u32 {
        if !STICKY_KEYS.load(Ordering::Relaxed) {
            self.sticky = self.sticky.turned_off();
            return 0;
        }
        self.sticky.shown()
    }

    #[cold]
    #[inline(never)]
    fn sticky_modifiers(
        &mut self,
        code: u16,
        change: KeyChange,
        before: Modifiers,
        held: Modifiers,
    ) -> Modifiers {
        let added = held.bits() & !before.bits() & !Modifiers::CAPS_LOCK.bits();
        self.sticky.apply(code, change, held, added)
    }

    fn typed_character(
        &mut self,
        code: u16,
        modifiers: Modifiers,
        character: char,
        timing: Timing,
        sink: &mut dyn InputSink,
    ) {
        let mut encoded = [0u8; 4];
        sink.bytes(character.encode_utf8(&mut encoded).as_bytes());
        self.repeat_press = (Press::typed(character), modifiers);
        self.repeat
            .pressed(code, true, timing.now, timing.repeat_delay);
        sink.event(InputEvent::Key {
            code,
            pressed: true,
            modifiers,
            character: u32::from(character),
        });
    }

    #[inline(never)]
    fn typed(
        &mut self,
        code: u16,
        modifiers: Modifiers,
        press: Press,
        timing: Timing,
        sink: &mut dyn InputSink,
    ) {
        let bytes = press.terminal_bytes(code, modifiers, self.cursor_keys);
        if bytes.is_empty() {
            move_view_with_key(code, modifiers, sink);
        }
        sink.bytes(bytes.as_bytes());
        self.repeat_press = (press, modifiers);
        self.repeat
            .pressed(code, !bytes.is_empty(), timing.now, timing.repeat_delay);
        if let Press::Typed { typed, .. } = press
            && let Some(accent) = typed.before_last()
        {
            for pressed in [true, false] {
                sink.event(InputEvent::Key {
                    code: 0,
                    pressed,
                    modifiers,
                    character: u32::from(accent),
                });
            }
        }
        let character = match press {
            Press::Dead => self.typist.pending_accent().map_or(0, u32::from) | DEAD_KEY_CHARACTER,
            _ => press.character(code, modifiers),
        };
        sink.event(InputEvent::Key {
            code,
            pressed: true,
            modifiers,
            character,
        });
    }

    #[inline(never)]
    fn end_report(
        &mut self,
        capabilities: &Capabilities,
        report: &mut PendingReport,
        screen: Option<(u32, u32)>,
        sink: &mut dyn InputSink,
    ) {
        let touch_slot = report.touch_slot;
        let device = report.device;
        let mut carry = report.carry;
        let report_now = core::mem::take(report);
        report.touch_slot = touch_slot;
        report.device = device;
        let kept = report;
        let report = report_now;
        let own = device_preferences(usize::from(device));
        if let Some((width, height)) = screen.filter(|&(width, height)| width > 0 && height > 0) {
            let rotation = crate::display::rotation();
            let (mut x, mut y) = (
                self.pointer.0.min(width - 1),
                self.pointer.1.min(height - 1),
            );
            if let Some((x_range, y_range)) = capabilities.absolute {
                let (device_width, device_height) = turned_size(rotation, width, height);
                let (mut device_x, mut device_y) = rotation.turn(x, y, width, height);
                if let Some(value) = report.x {
                    device_x = scale_to_screen(value, x_range, device_width);
                }
                if let Some(value) = report.y {
                    device_y = scale_to_screen(value, y_range, device_height);
                }
                (x, y) = rotation.unturn(device_x, device_y, width, height);
            }
            let moved =
                |at: u32, delta: i32, size: u32| at.saturating_add_signed(delta).min(size - 1);
            let speed = own
                .pointer_speed
                .unwrap_or_else(|| POINTER_SPEED.load(Ordering::Relaxed));
            let accelerate = own.acceleration.unwrap_or_else(pointer_acceleration);
            let (dx, dy) = rotation.unturn_delta(report.dx, report.dy);
            let velocity = dx.unsigned_abs().max(dy.unsigned_abs()) as i32;
            let step_x = moved_by(dx, velocity, speed, accelerate, &mut carry.0);
            let step_y = moved_by(dy, velocity, speed, accelerate, &mut carry.1);
            kept.carry = carry;
            x = moved(x, step_x, width);
            y = moved(y, step_y, height);
            if (x, y) != self.pointer {
                self.pointer = (x, y);
                sink.event(InputEvent::PointerMove { x, y });
            }
        }
        if report.presses != 0 && STICKY_KEYS.load(Ordering::Relaxed) {
            let held = self.keyboard.modifiers();
            let latched = self.sticky.button_pressed(held);
            send_latched_modifiers(latched, true, held, sink);
        }
        let left_handed = own
            .left_handed
            .unwrap_or_else(|| LEFT_HANDED.load(Ordering::Relaxed));
        for (index, (button, _)) in BUTTONS.iter().enumerate() {
            let bit = 1 << index;
            let button = handed(*button, left_handed);
            if report.presses & bit != 0 {
                self.buttons_held |= bit;
                sink.event(InputEvent::Button {
                    button,
                    pressed: true,
                });
            }
            if report.releases & bit != 0 {
                self.buttons_held &= !bit;
                sink.event(InputEvent::Button {
                    button,
                    pressed: false,
                });
            }
        }
        if self.buttons_held == 0 && self.sticky.clicking != 0 {
            let latched = self.sticky.buttons_released();
            send_latched_modifiers(latched, false, self.keyboard.modifiers(), sink);
        }
        let natural = own
            .natural_scrolling
            .unwrap_or_else(|| NATURAL_SCROLLING.load(Ordering::Relaxed));
        let (wheel, sideways) = match natural {
            true => (
                report.wheel.saturating_neg(),
                report.sideways.saturating_neg(),
            ),
            false => (report.wheel, report.sideways),
        };
        if wheel != 0 {
            let lines = wheel.unsigned_abs() as usize * WHEEL_LINES;
            sink.view(if wheel > 0 {
                ViewMove::Back(lines)
            } else {
                ViewMove::Forward(lines)
            });
            sink.event(InputEvent::Wheel { delta: wheel });
        }
        if sideways != 0 {
            sink.event(InputEvent::SidewaysWheel { delta: sideways });
        }
        for index in 0..EXTRA_FINGERS {
            self.extra_touch_report(index, capabilities, &report.extra[index], screen, sink);
        }
    }

    fn extra_touch_report(
        &mut self,
        index: usize,
        capabilities: &Capabilities,
        finger: &ExtraFinger,
        screen: Option<(u32, u32)>,
        sink: &mut dyn InputSink,
    ) {
        let (Some((width, height)), Some((x_range, y_range))) = (
            screen.filter(|&(width, height)| width > 0 && height > 0),
            capabilities.absolute,
        ) else {
            return;
        };
        let rotation = crate::display::rotation();
        let (device_width, device_height) = turned_size(rotation, width, height);
        let held = self.extra_touches[index];
        let at = held.unwrap_or(self.pointer);
        let (at_x, at_y) = rotation.turn(at.0.min(width - 1), at.1.min(height - 1), width, height);
        let device_x = finger
            .x
            .map_or(at_x, |value| scale_to_screen(value, x_range, device_width));
        let device_y = finger
            .y
            .map_or(at_y, |value| scale_to_screen(value, y_range, device_height));
        let (x, y) = rotation.unturn(device_x, device_y, width, height);
        let number = index as u8 + 1;
        let phase = match (finger.down, held) {
            (Some(true), None) => TouchPhase::Down,
            (Some(false), Some(_)) => TouchPhase::Up,
            (_, Some(was)) if was != (x, y) => TouchPhase::Move,
            _ => return,
        };
        self.extra_touches[index] = match phase {
            TouchPhase::Up => None,
            TouchPhase::Down | TouchPhase::Move => Some((x, y)),
        };
        if number == 1 && phase != TouchPhase::Move {
            sink.event(InputEvent::SecondTouch {
                x,
                y,
                down: phase == TouchPhase::Down,
            });
        }
        sink.event(InputEvent::Touch {
            finger: number,
            x,
            y,
            phase,
        });
    }

    /// Translates `event` from a device with `capabilities` whose report so far is `report`,
    /// on a `screen` of that size if there is one, into bytes and queued events for `sink`.
    pub fn translate(
        &mut self,
        event: RawEvent,
        capabilities: &Capabilities,
        report: &mut PendingReport,
        screen: Option<(u32, u32)>,
        timing: Timing,
        sink: &mut dyn InputSink,
    ) {
        self.last_event = timing.now;
        match (event.kind, event.code) {
            (event_type::KEY, button::TOUCH) => {
                TOUCH_SCREEN.store(true, Ordering::Relaxed);
                let finger = RawEvent::new(event_type::KEY, button::LEFT, event.value);
                self.key(finger, report, timing, sink);
            }
            (event_type::KEY, _) => self.key(event, report, timing, sink),
            (event_type::REL, relative::X) => {
                report.dx = report.dx.saturating_add(event.value);
                report.pending = true;
            }
            (event_type::REL, relative::Y) => {
                report.dy = report.dy.saturating_add(event.value);
                report.pending = true;
            }
            (event_type::REL, relative::WHEEL) => {
                report.wheel = report.wheel.saturating_add(event.value);
                report.pending = true;
            }
            (event_type::REL, relative::SIDEWAYS_WHEEL) => {
                report.sideways = report.sideways.saturating_add(event.value);
                report.pending = true;
            }
            (event_type::ABS, absolute::X) => {
                report.x = Some(event.value);
                report.pending = true;
            }
            (event_type::ABS, absolute::Y) => {
                report.y = Some(event.value);
                report.pending = true;
            }
            (event_type::ABS, absolute::MT_SLOT) => report.touch_slot = event.value,
            (event_type::ABS, absolute::MT_POSITION_X) if report.touch_slot == PRIMARY_TOUCH => {
                TOUCH_SCREEN.store(true, Ordering::Relaxed);
                report.x = Some(event.value);
                report.pending = true;
            }
            (event_type::ABS, absolute::MT_POSITION_Y) if report.touch_slot == PRIMARY_TOUCH => {
                report.y = Some(event.value);
                report.pending = true;
            }
            (
                event_type::ABS,
                code @ (absolute::MT_POSITION_X
                | absolute::MT_POSITION_Y
                | absolute::MT_TRACKING_ID),
            ) => {
                if let Some(index) = extra_finger(report.touch_slot) {
                    let finger = &mut report.extra[index];
                    match code {
                        absolute::MT_POSITION_X => finger.x = Some(event.value),
                        absolute::MT_POSITION_Y => finger.y = Some(event.value),
                        _ => finger.down = Some(event.value >= 0),
                    }
                    report.pending = true;
                }
            }

            (event_type::ABS, absolute::ACCELERATION_X) => report.acceleration.0 = event.value,
            (event_type::ABS, absolute::ACCELERATION_Y) => report.acceleration.1 = event.value,
            (event_type::ABS, absolute::ACCELERATION_Z) => {
                let (x, y) = report.acceleration;
                crate::orientation::note(x, y, event.value);
            }
            (event_type::SYN, SYN_REPORT) if report.pending => {
                self.end_report(capabilities, report, screen, sink)
            }
            _ => {}
        }
    }

    /// Sends the held key's bytes again if its repeat is due and `sink` has room for them
    /// whole; without room the repeat stays due for the next poll.
    pub fn repeat_key(&mut self, timing: Timing, sink: &mut dyn InputSink) {
        self.accept_slow_key(timing, sink);
        if self.mouse_keys.next().is_some() {
            let held = self.mouse_keys_held();
            if let Some((dx, dy)) = self
                .mouse_keys
                .due(timing.now, timing.mouse_keys_tick, held)
            {
                self.move_pointer_by(dx, dy, sink);
            }
        }
        if sink.room() < KeyBytes::CAPACITY {
            return;
        }
        if let Some(code) = self.repeat.due(timing.now, timing.repeat_interval) {
            let (press, modifiers) = self.repeat_press;
            let bytes = press.terminal_bytes(code, modifiers, self.cursor_keys);
            sink.bytes(bytes.as_bytes());
        }
    }
}

const KEYPAD_NAVIGATION: [(u16, u16); 11] = [
    (71, key::HOME),
    (72, key::UP),
    (73, key::PAGE_UP),
    (75, key::LEFT),
    (76, 0),
    (77, key::RIGHT),
    (79, key::END),
    (80, key::DOWN),
    (81, key::PAGE_DOWN),
    (82, key::INSERT),
    (key::KEYPAD_DOT, key::DELETE),
];

#[cold]
#[inline(never)]
fn keypad_navigation(code: u16, keyboard: &Keyboard) -> Option<u16> {
    if keyboard.is_held(code) {
        return Some(code);
    }
    match KEYPAD_NAVIGATION.iter().find(|(keypad, _)| *keypad == code) {
        Some(&(_, 0)) => None,
        Some(&(_, navigation)) => Some(navigation),
        None => Some(code),
    }
}

struct Input {
    sources: [Option<Source>; MAX_DEVICES],
    state: InputState,
    lights_shown: LockLights,
    events_left: bool,
}

impl Input {
    fn show_lock_lights(&mut self) -> bool {
        let lights = self.state.lock_lights();
        CAPS_LOCK.store(lights.caps, Ordering::Relaxed);
        NUM_LOCK_OFF.store(!lights.num, Ordering::Relaxed);
        SCROLL_LOCK.store(lights.scroll, Ordering::Relaxed);
        if lights == self.lights_shown {
            return true;
        }
        let mut every_light_took_it = true;
        for source in self.sources.iter_mut().flatten() {
            every_light_took_it &= source.device.set_lock_lights(lights);
        }
        if every_light_took_it {
            self.lights_shown = lights;
        }
        every_light_took_it
    }
}

static LAYOUTS: AtomicU64 = AtomicU64::new((layout::US_LAYOUT as u64) << IN_FORCE_SHIFT);

static CAPS_LOCK: AtomicBool = AtomicBool::new(false);

fn turned_size(rotation: crate::display::Rotation, width: u32, height: u32) -> (u32, u32) {
    match rotation.swaps() {
        true => (height, width),
        false => (width, height),
    }
}

const PRIMARY_TOUCH: i32 = 0;
const EXTRA_FINGERS: usize = 2;

fn extra_finger(slot: i32) -> Option<usize> {
    usize::try_from(slot)
        .ok()
        .and_then(|slot| slot.checked_sub(1))
        .filter(|&index| index < EXTRA_FINGERS)
}

static TOUCH_SCREEN: AtomicBool = AtomicBool::new(false);

/// Whether a touch screen reported a touch since boot (D296).
pub fn has_touch_screen() -> bool {
    TOUCH_SCREEN.load(Ordering::Relaxed)
}

static KEYBOARD_SEEN: AtomicBool = AtomicBool::new(false);
static POINTER_SEEN: AtomicBool = AtomicBool::new(false);
static REMOTE_PRETENDED: AtomicBool = AtomicBool::new(false);

fn note_kind_of(event: &InputEvent) {
    match event {
        InputEvent::Key { .. } => KEYBOARD_SEEN.store(true, Ordering::Relaxed),
        InputEvent::PointerMove { .. } | InputEvent::Wheel { .. } => {
            POINTER_SEEN.store(true, Ordering::Relaxed)
        }
        _ => {}
    }
}

/// The kernel command line's word that pretends a TV remote is attached (D307, D607), so a
/// machine without one shows the TV form: `eggos.remote`.
pub const PRETEND_REMOTE_WORD: &[u8] = b"eggos.remote";

/// Pretends a remote is attached when the kernel command line holds [`PRETEND_REMOTE_WORD`].
pub fn pretend_remote_if_asked<P: Platform>() {
    let mut asked = false;
    P::command_line(&mut |line| {
        asked = line
            .split(u8::is_ascii_whitespace)
            .any(|word| word == PRETEND_REMOTE_WORD);
    });
    if asked {
        pretend_remote(true);
    }
}

/// A boot option's pretend TV remote, for testing the TV form (D303).
pub fn pretend_remote(present: bool) {
    REMOTE_PRETENDED.store(present, Ordering::Relaxed);
}

/// The kinds of input device seen since boot, for the shell's form and `input.present`
/// (docs/ux/adaptive-shell-v0.5.md section 1.1, D303).
pub fn present_kinds() -> eggos_drivers::desktop::InputKinds {
    eggos_drivers::desktop::InputKinds {
        touch: has_touch_screen(),
        keyboard: KEYBOARD_SEEN.load(Ordering::Relaxed),
        pointer: POINTER_SEEN.load(Ordering::Relaxed) && !has_touch_screen(),
        remote: REMOTE_PRETENDED.load(Ordering::Relaxed),
    }
}

static NUM_LOCK_OFF: AtomicBool = AtomicBool::new(false);

static SCROLL_LOCK: AtomicBool = AtomicBool::new(false);

const SET_COUNT_SHIFT: u32 = 32;
const SWITCH_KEY_SHIFT: u32 = 40;
const IN_FORCE_SHIFT: u32 = 48;

fn packed_layouts(layouts: &KeyboardLayoutSet, switch_key: SwitchKey, in_force: usize) -> u64 {
    packed_layout_set(layouts, switch_key) | (in_force as u64 & 0xff) << IN_FORCE_SHIFT
}

fn in_force_of(word: u64) -> usize {
    field(word, IN_FORCE_SHIFT, 0xff) as usize
}

fn with_in_force(word: u64, in_force: usize) -> u64 {
    (word & !(0xff << IN_FORCE_SHIFT)) | (in_force as u64 & 0xff) << IN_FORCE_SHIFT
}

fn packed_layout_set(layouts: &KeyboardLayoutSet, switch_key: SwitchKey) -> u64 {
    let numbers = layouts
        .numbers()
        .enumerate()
        .fold(0, |word, (position, number)| {
            word | (number as u64 & 0xff) << (8 * position)
        });
    numbers
        | ((layouts.len() as u64).saturating_sub(1) & 0xff) << SET_COUNT_SHIFT
        | (switch_key.number() as u64 & 0xff) << SWITCH_KEY_SHIFT
}

fn unpacked_layout_set(word: u64) -> (KeyboardLayoutSet, SwitchKey) {
    let count = (field(word, SET_COUNT_SHIFT, 0xff) as usize + 1).min(MAX_KEYBOARD_LAYOUTS);
    let numbers: [usize; MAX_KEYBOARD_LAYOUTS] =
        core::array::from_fn(|position| field(word, 8 * position as u32, 0xff) as usize);
    let layouts = KeyboardLayoutSet::of(&numbers[..count]).unwrap_or(KeyboardLayoutSet::DEFAULT);
    let switch_key = SwitchKey::from_number(field(word, SWITCH_KEY_SHIFT, 0xff) as usize);
    (layouts, switch_key)
}

/// Types with keyboard layout `number` (its index in [`layout::LAYOUTS`], D185) on every
/// keyboard from the next poll on, a waiting accent dropped; a layout not in the set the switch
/// key cycles through joins it, appended while it has room, else in the place of the layout in
/// force (D221). `false`, and nothing changed, for a number that is no layout.
pub fn set_layout(number: usize) -> bool {
    let Ok(number) = u8::try_from(number) else {
        return false;
    };
    if usize::from(number) >= layout::LAYOUTS.len() {
        return false;
    }
    let number = usize::from(number);
    LAYOUTS.update(Ordering::Relaxed, Ordering::Relaxed, |word| {
        let (layouts, switch_key) = unpacked_layout_set(word);
        let chosen = layouts.with_chosen(number, in_force_of(word));
        packed_layouts(&chosen, switch_key, number)
    });
    true
}

/// Makes `layouts` the set the switch key cycles through and `switch_key` its key (D221), from
/// the next poll on; the layout in force stays when listed, else the set's first is in force.
pub fn set_layouts(layouts: KeyboardLayoutSet, switch_key: SwitchKey) {
    LAYOUTS.update(Ordering::Relaxed, Ordering::Relaxed, |word| {
        let in_force = layouts.keeping(in_force_of(word));
        packed_layouts(&layouts, switch_key, in_force)
    });
}

/// The set the switch key cycles through and its key.
pub fn layouts() -> (KeyboardLayoutSet, SwitchKey) {
    unpacked_layout_set(LAYOUTS.load(Ordering::Relaxed))
}

/// The keyboard layout's number (its index in [`layout::LAYOUTS`]).
pub fn layout_number() -> usize {
    in_force_of(LAYOUTS.load(Ordering::Relaxed))
}

/// Whether Caps Lock is on, as the last poll left it.
pub fn caps_lock() -> bool {
    CAPS_LOCK.load(Ordering::Relaxed)
}

/// Gives back the Caps Lock toggle a press made when Caps Lock was held as the screen reader's
/// modifier with another key (D603): the reader's chords never change the lock.
pub fn undo_caps_lock_toggle() {
    let mut input = INPUT.lock();
    let Some(input) = input.as_mut() else {
        return;
    };
    let on = input.state.caps_lock();
    input.state.set_caps_lock(!on);
    input.show_lock_lights();
}

/// Whether Num Lock is on, as the last poll left it: on from power-on (D221).
pub fn num_lock() -> bool {
    !NUM_LOCK_OFF.load(Ordering::Relaxed)
}

/// Whether Scroll Lock is on, as the last poll left it.
pub fn scroll_lock() -> bool {
    SCROLL_LOCK.load(Ordering::Relaxed)
}

static INPUT: LeafSpinLock<Option<Box<Input>>> = LeafSpinLock::new_leaf(None);

/// What the input devices' interrupts raise: the input thread waits on it ([`start`]).
pub static DEVICE_EVENTS: DeviceEvents = DeviceEvents::new();

/// Makes `device`, which the input thread polls, one of the kernel's input devices. Refused, and
/// handed back, when [`MAX_DEVICES`] are installed already.
pub fn install(device: Box<dyn InputDevice>) -> Result<(), Box<dyn InputDevice>> {
    install_source(device, false)
}

/// Makes `device`, whose interrupts raise [`DEVICE_EVENTS`], one of the kernel's input devices.
/// Refused, and handed back, when [`MAX_DEVICES`] are installed already.
pub fn install_interrupting(device: Box<dyn InputDevice>) -> Result<(), Box<dyn InputDevice>> {
    install_source(device, true)
}

fn install_source(
    device: Box<dyn InputDevice>,
    interrupting: bool,
) -> Result<(), Box<dyn InputDevice>> {
    let capabilities = device.capabilities();
    let fresh = INPUT.lock().is_none().then(|| {
        Box::new(Input {
            sources: [const { None }; MAX_DEVICES],
            state: InputState::new(),
            lights_shown: LockLights::default(),
            events_left: false,
        })
    });
    let queue = events()
        .is_none()
        .then(|| Box::into_raw(Box::new(KernelEventQueue::new())));
    let mut input = INPUT.lock();
    if input.is_none() {
        *input = fresh;
    }
    if let Some(queue) = queue {
        if EVENTS.load(Ordering::Relaxed).is_null() {
            EVENTS.store(queue, Ordering::Release);
        } else {
            // SAFETY: made just above by `Box::into_raw` and never shared.
            drop(unsafe { Box::from_raw(queue) });
        }
    }
    let pointer_number = match capabilities.is_pointer() {
        true => input.as_ref().map_or(0, |input| {
            input
                .sources
                .iter()
                .flatten()
                .filter(|source| source.capabilities.is_pointer())
                .map(|source| source.report.device.saturating_add(1))
                .max()
                .unwrap_or(0)
        }),
        false => NOT_A_POINTER,
    };
    let Some(slot) = input
        .as_mut()
        .and_then(|input| input.sources.iter_mut().find(|slot| slot.is_none()))
    else {
        return Err(device);
    };
    *slot = Some(Source {
        device,
        capabilities,
        report: PendingReport {
            device: pointer_number,
            ..PendingReport::default()
        },
        interrupting,
    });
    Ok(())
}

/// The pointing devices' kinds, one word a line in their numbers' order (`/proc/driver/pointers`,
/// D601): `mouse` for relative axes (a mouse or a touchpad), `tablet` for absolute ones.
pub fn pointing_devices_text() -> alloc::string::String {
    let input = INPUT.lock();
    let mut devices: alloc::vec::Vec<(u8, &'static str)> = input
        .iter()
        .flat_map(|input| input.sources.iter().flatten())
        .filter(|source| source.capabilities.is_pointer())
        .map(|source| {
            let kind = match source.capabilities.relative {
                true => "mouse",
                false => "tablet",
            };
            (source.report.device, kind)
        })
        .collect();
    drop(input);
    devices.sort_unstable_by_key(|&(number, _)| number);
    let mut text = alloc::string::String::new();
    for (_, kind) in devices {
        text.push_str(kind);
        text.push('\n');
    }
    text
}

/// Whether [`install`] would take another device.
pub fn has_room() -> bool {
    INPUT
        .lock()
        .as_ref()
        .is_none_or(|input| input.sources.iter().any(Option::is_none))
}

/// The input devices the kernel has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// Devices with keyboard keys.
    pub keyboards: usize,
    /// Devices that move a pointer.
    pub pointers: usize,
}

/// What input devices the kernel has.
pub fn summary() -> Summary {
    let input = INPUT.lock();
    let sources = input
        .iter()
        .flat_map(|input| input.sources.iter().flatten());
    sources.fold(Summary::default(), |summary, source| Summary {
        keyboards: summary.keyboards + usize::from(source.capabilities.keyboard),
        pointers: summary.pointers + usize::from(source.capabilities.is_pointer()),
    })
}

static SCREEN: AtomicU64 = AtomicU64::new(0);

fn screen() -> Option<(u32, u32)> {
    let known = SCREEN.load(Ordering::Relaxed);
    if known != 0 {
        return Some(((known >> 32) as u32, known as u32));
    }
    let mode = crate::display::mode()?;
    SCREEN.store(
        u64::from(mode.width) << 32 | u64::from(mode.height),
        Ordering::Relaxed,
    );
    Some((mode.width, mode.height))
}

const POLL_VIEW_MOVES: usize = 4;

struct PollSink {
    bytes: [u8; POLL_BUDGET_BYTES],
    length: usize,
    queue: Option<&'static KernelEventQueue>,
    views: [Option<ViewMove>; POLL_VIEW_MOVES],
    queued: bool,
}

impl InputSink for PollSink {
    fn bytes(&mut self, bytes: &[u8]) {
        if bytes.len() <= self.room() {
            self.bytes[self.length..self.length + bytes.len()].copy_from_slice(bytes);
            self.length += bytes.len();
        }
    }

    fn room(&self) -> usize {
        POLL_BUDGET_BYTES - self.length
    }

    fn event(&mut self, event: InputEvent) {
        if let Some(queue) = self.queue {
            queue.push(event);
            self.queued = true;
        }
    }

    fn view(&mut self, change: ViewMove) {
        if let Some(slot) = self.views.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(change);
        }
    }
}

/// Types the on-screen keyboard's keys (D314) as the keyboard's own: each key through the
/// typist with the layout in force (a letter types the layout's character, a dead accent
/// waits), each character as a key of its own, each accent left waiting; the events go to the
/// queue the desktop reads, the bytes to the console when it has the keys.
pub fn type_from_screen<P: Platform>(keys: &[eggos_drivers::desktop::ScreenKey]) {
    let mut sink = PollSink {
        bytes: [0; POLL_BUDGET_BYTES],
        length: 0,
        queue: subscribed_events(),
        views: [None; POLL_VIEW_MOVES],
        queued: false,
    };
    {
        let mut input = INPUT.lock();
        let Some(input) = input.as_mut() else {
            return;
        };
        let wanted = in_force_of(LAYOUTS.load(Ordering::Relaxed));
        input.state.set_layout(wanted, terminal::desktop_profile());
        for &key in keys {
            input.state.screen_key(key, &mut sink);
        }
    }
    if terminal::keys_go_to_console() && sink.length > 0 {
        let mut waiting = SCREEN_BYTES.lock();
        let (bytes, length) = &mut *waiting;
        let taken = sink.length.min(bytes.len() - *length);
        bytes[*length..*length + taken].copy_from_slice(&sink.bytes[..taken]);
        *length += taken;
    }
}

static SCREEN_BYTES: LeafSpinLock<([u8; POLL_BUDGET_BYTES], usize)> =
    LeafSpinLock::new_leaf(([0; POLL_BUDGET_BYTES], 0));

fn hand_over_screen_bytes<P: Platform>() {
    let (bytes, length) = {
        let mut waiting = SCREEN_BYTES.lock();
        let taken = *waiting;
        waiting.1 = 0;
        taken
    };
    if length > 0 && terminal::keys_go_to_console() {
        terminal::move_view::<P>(ViewMove::Live);
        console::receive_from_keyboard::<P>(&bytes[..length]);
    }
}

/// Polls every input device: in rounds of at most 16 events each, the console fed between
/// rounds, until the devices have nothing more or [`MAX_POLL_ROUNDS`] rounds ran; then sends the
/// held key's repeat if it is due, and returns the clock tick to poll again at, which an input
/// thread woken by interrupts also keeps when events were left. `None` without input devices.
pub fn poll<P: Platform>() -> Option<u64> {
    hand_over_screen_bytes::<P>();
    poll_devices::<P>(&INPUT, subscribed_events(), screen(), Timing::now::<P>())
}

fn hand_over<P: Platform>(sink: &PollSink) {
    if terminal::keys_go_to_console() {
        for change in sink.views.into_iter().flatten() {
            terminal::move_view::<P>(change);
        }
        if sink.length > 0 {
            terminal::move_view::<P>(ViewMove::Live);
            console::receive_from_keyboard::<P>(&sink.bytes[..sink.length]);
        }
    }
    terminal::tick::<P>(sink.queued);
}

fn poll_devices<P: Platform>(
    devices: &LeafSpinLock<Option<Box<Input>>>,
    queue: Option<&'static KernelEventQueue>,
    screen: Option<(u32, u32)>,
    timing: Timing,
) -> Option<u64> {
    let mut round = 1;
    loop {
        let mut sink = PollSink {
            bytes: [0; POLL_BUDGET_BYTES],
            length: 0,
            queue,
            views: [None; POLL_VIEW_MOVES],
            queued: false,
        };
        let (last, next) = {
            let mut input = devices.lock();
            let input = input.as_mut()?;
            input
                .state
                .set_cursor_keys(if terminal::application_cursor_keys() {
                    CursorKeys::Application
                } else {
                    CursorKeys::Normal
                });
            let wanted_word = LAYOUTS.load(Ordering::Relaxed);
            let wanted = in_force_of(wanted_word);
            input.state.set_layout(wanted, terminal::desktop_profile());
            let (layouts, switch_key) = unpacked_layout_set(wanted_word);
            input.state.set_layouts(layouts, switch_key);
            let mut more = false;
            for slot in input.sources.iter_mut() {
                let Some(mut gone) = slot.take_if(|source| source.device.is_gone()) else {
                    continue;
                };
                input.state.release_held(
                    &gone.capabilities,
                    &mut gone.report,
                    screen,
                    timing,
                    &mut sink,
                );
            }
            for source in input.sources.iter_mut().flatten() {
                let budget = (POLL_BUDGET_BYTES - sink.length) / KeyBytes::CAPACITY;
                let Source {
                    device,
                    capabilities,
                    report,
                    ..
                } = source;
                let state = &mut input.state;
                let taken = device.poll(budget, &mut |event| {
                    state.translate(event, capabilities, report, screen, timing, &mut sink)
                });
                more |= taken == budget;
            }
            let switched = input.state.layout();
            if switched != wanted {
                let _ = LAYOUTS.compare_exchange(
                    wanted_word,
                    with_in_force(wanted_word, switched),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
            }
            let lights_taken = input.show_lock_lights();
            let last = !more || round == MAX_POLL_ROUNDS;
            if last {
                input.state.repeat_key(timing, &mut sink);
                input.events_left = more || !lights_taken;
            }
            PERSON_HOLDS_INPUT.store(input.state.anything_held(), Ordering::Relaxed);
            STICKY_SHOWN.store(input.state.sticky_shown(), Ordering::Relaxed);
            let next = next_poll(&input.state, timing.now, P::clock_frequency());
            (last, next)
        };
        hand_over::<P>(&sink);
        if last {
            return Some(next);
        }
        round += 1;
    }
}

/// When to poll next after a poll at `now`, on a clock of `frequency` ticks a second: soon while
/// `state` is active, later when idle, and no later than the held key's next repeat.
pub fn next_poll(state: &InputState, now: u64, frequency: u64) -> u64 {
    let ticks = |milliseconds| mul_div_ceil(milliseconds, frequency, 1000);
    let active =
        state.anything_held() || now.saturating_sub(state.last_event()) < ticks(ACTIVE_WINDOW_MS);
    let interval = if active {
        ticks(ACTIVE_POLL_MS)
    } else {
        ticks(IDLE_POLL_MS)
    };
    let next = now.saturating_add(interval);
    state.next_repeat().map_or(next, |repeat| next.min(repeat))
}

/// How the input thread hears from the devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watching {
    /// Every device interrupts: the thread sleeps until one does or a held key repeats.
    Interrupts,
    /// A device must be polled: the thread looks at them all at intervals.
    Polling,
}

/// How the input thread would hear from the devices installed now; `None` without any.
pub fn watching() -> Option<Watching> {
    let input = INPUT.lock();
    let mut sources = input.as_ref()?.sources.iter().flatten().peekable();
    sources.peek()?;
    Some(if sources.all(|source| source.interrupting) {
        Watching::Interrupts
    } else {
        Watching::Polling
    })
}

fn next_repeat() -> Option<u64> {
    INPUT.lock().as_ref()?.state.next_repeat()
}

fn events_left() -> bool {
    INPUT.lock().as_ref().is_some_and(|input| input.events_left)
}

/// Starts the input thread if there are input devices, and says how it hears from them;
/// `Ok(None)` without any, so nothing runs.
pub fn start<P: Platform>() -> Result<Option<Watching>, crate::thread::SpawnError> {
    let Some(watching) = watching() else {
        return Ok(None);
    };
    crate::thread::spawn::<P, _>(move || {
        let mut seen = DEVICE_EVENTS.raised();
        while let Some(next) = poll::<P>() {
            match watching {
                Watching::Polling => crate::thread::sleep_until::<P>(next),
                Watching::Interrupts => {
                    let poll_again = match events_left() {
                        true => next,
                        false => u64::MAX,
                    };
                    let deadline = next_repeat().unwrap_or(u64::MAX).min(poll_again);
                    seen = DEVICE_EVENTS.wait::<P>(seen, deadline);
                }
            }
        }
    })
    .map(|_| Some(watching))
}

mod bounce;
mod mouse_keys;
#[cfg(test)]
mod tests;

/// The PC's PS/2 keyboard and mouse behind the 8042 (D239), polled through the HAL.
#[derive(Debug)]
pub struct LegacyInput<P: Platform> {
    capabilities: Capabilities,
    platform: core::marker::PhantomData<fn() -> P>,
}

impl<P: Platform> InputDevice for LegacyInput<P> {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn poll(&mut self, budget: usize, event: &mut dyn FnMut(RawEvent)) -> usize {
        P::poll_legacy_input(budget, event)
    }

    fn set_lock_lights(&mut self, lights: LockLights) -> bool {
        P::set_legacy_lights(lights)
    }
}

/// Starts the PS/2 devices where the machine has them and installs them as one input device:
/// what they report, or `None` when nothing answered or there was no room.
pub fn start_legacy<P: Platform>() -> Option<Capabilities> {
    let found = P::start_legacy_input();
    if !found.keyboard && !found.mouse {
        return None;
    }
    let capabilities = Capabilities {
        keyboard: found.keyboard,
        buttons: found.mouse,
        relative: found.mouse,
        wheel: found.wheel,
        absolute: None,
    };
    install(Box::new(LegacyInput::<P> {
        capabilities,
        platform: core::marker::PhantomData,
    }))
    .ok()?;
    Some(capabilities)
}
