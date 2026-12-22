//! Screens plugged and unplugged after boot (#231): a display driver registers each connector
//! it can light beyond the screen it lit at probe, and a thread asks every connector twice a
//! second whether a sink is there. A sink that came is lit and added beside the main screen,
//! one that left is taken away and its connector turned off; the desktop then takes its new
//! size, moves its shell onto the main screen and says what changed. A sink that could not be
//! lit three times is left alone until it is plugged in again.

use super::{Scanout, ScreenKind};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use eggos_hal::Platform;

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const MOST_TRIES: u8 = 3;

/// A connector a display driver can light after boot.
pub trait Connector: Send {
    /// What the screen on it is called: `HDMI 1`, `DisplayPort 2`, `USB-C 1`.
    fn name(&self) -> String;
    /// Whether it is the built-in panel's connector.
    fn kind(&self) -> ScreenKind {
        ScreenKind::External
    }
    /// Whether a sink is connected now.
    fn sink_present(&mut self) -> bool;
    /// Lights the connected sink at its preferred mode: the scanout showing it, or `None` when
    /// it could not be lit.
    fn light(&mut self) -> Option<Box<dyn Scanout>>;
    /// Turns the connector off after its sink left, given back the scanout that showed it.
    fn dark(&mut self, _scanout: Box<dyn Scanout>) {}
}

struct Entry {
    connector: Box<dyn Connector>,
    screen: Option<u16>,
    failed_tries: u8,
}

static CONNECTORS: SpinLock<Vec<Entry>> = SpinLock::new(Vec::new());
static STARTED: AtomicBool = AtomicBool::new(false);

/// Registers `connector`, its sink looked for from the next poll on. `lit` is the screen
/// number when its sink is already shown.
pub fn register(connector: Box<dyn Connector>, lit: Option<u16>) {
    CONNECTORS.lock().push(Entry {
        connector,
        screen: lit,
        failed_tries: 0,
    });
}

/// The notice the shell shows when screen `id`, named `name`, was connected: where it went
/// (displays-multiple-v0.6.md section 4).
fn connected_notice(name: &str, id: u16) -> Vec<u8> {
    let screens = super::screens();
    let main = screens.iter().find(|screen| screen.main);
    let text = match main {
        Some(main) if main.id == id => alloc::format!("{name} connected as the main screen"),
        Some(main) if super::arrangement() == super::Arrangement::Mirror => {
            alloc::format!("{name} connected, mirroring {}", main.name)
        }
        Some(main) => {
            let place = screens
                .iter()
                .find(|screen| screen.id == id)
                .map_or(main.place, |screen| screen.place);
            let side = if place.x >= main.place.right() {
                "right of"
            } else if place.right() <= main.place.x {
                "left of"
            } else if place.bottom() <= main.place.y {
                "above"
            } else {
                "below"
            };
            alloc::format!("{name} connected, {side} {}", main.name)
        }
        None => alloc::format!("{name} connected"),
    };
    text.into_bytes()
}

fn poll<P: Platform>() -> Option<Vec<u8>> {
    let mut entries = core::mem::take(&mut *CONNECTORS.lock());
    let mut said = None;
    for entry in &mut entries {
        let present = entry.connector.sink_present();
        match (present, entry.screen) {
            (true, None) if entry.failed_tries < MOST_TRIES => {
                let Some(scanout) = entry.connector.light() else {
                    entry.failed_tries += 1;
                    continue;
                };
                entry.failed_tries = 0;
                let name = entry.connector.name();
                entry.screen = super::add_screen::<P>(&name, entry.connector.kind(), scanout);
                if let Some(id) = entry.screen {
                    said = Some(connected_notice(&name, id));
                }
            }
            (false, None) => entry.failed_tries = 0,
            (false, Some(id)) => {
                entry.screen = None;
                entry.failed_tries = 0;
                if let Some(scanout) = super::remove_screen::<P>(id) {
                    entry.connector.dark(scanout);
                    said = Some(
                        alloc::format!("{} disconnected", entry.connector.name()).into_bytes(),
                    );
                }
            }
            _ => {}
        }
    }
    let mut connectors = CONNECTORS.lock();
    entries.append(&mut connectors);
    *connectors = entries;
    said
}

fn watch<P: Platform>() {
    loop {
        if let Some(said) = poll::<P>() {
            crate::terminal::screens_changed::<P>(Some(&said));
        }
        crate::thread::sleep::<P>(POLL_INTERVAL);
    }
}

/// Starts the thread that watches the connectors, once, when a driver registered any.
pub fn start<P: Platform>() {
    if CONNECTORS.lock().is_empty() || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if crate::thread::spawn::<P, _>(watch::<P>).is_err() {
        STARTED.store(false, Ordering::Release);
    }
}
