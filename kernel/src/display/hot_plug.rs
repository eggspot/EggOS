//! Screens plugged and unplugged after boot (#231): a display driver registers each connector
//! it can light beyond the screen it lit at probe, and a thread asks every connector twice a
//! second whether a sink is there. A sink that came is lit and added beside the main screen,
//! one that left is taken away and its connector turned off; the desktop then takes its new
//! size, moves its shell onto the main screen and says what changed. A sink that could not be
//! lit three times is left alone until it is plugged in again. When the last screen leaves, the
//! desktop waits in memory for the next one. The same thread looks after the
//! links of lit screens that ask for it (#237), five times a second while one is an HDMI 2.1
//! link, whose screen may want it trained again and gives up when nobody looks for 250 ms.

use super::{Scanout, ScreenKind};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use eggos_hal::Platform;

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const LINK_INTERVAL: Duration = Duration::from_millis(200);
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
    /// Looks after the lit sink's link: whether it must be looked at again within a quarter of
    /// a second.
    fn keep_link(&mut self) -> bool {
        false
    }
}

/// The link of a screen lit at boot, looked after from the hot-plug thread.
pub trait LinkKeeper: Send {
    /// Looks after the link: whether it must be looked at again within a quarter of a second.
    fn keep(&mut self) -> bool;
}

struct Entry {
    connector: Box<dyn Connector>,
    screen: Option<u16>,
    failed_tries: u8,
}

static CONNECTORS: SpinLock<Vec<Entry>> = SpinLock::new(Vec::new());
static LINKS: SpinLock<Vec<Box<dyn LinkKeeper>>> = SpinLock::new(Vec::new());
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

/// Has `link` looked after from the next poll on.
pub fn look_after(link: Box<dyn LinkKeeper>) {
    LINKS.lock().push(link);
}

fn keep_links() -> bool {
    let mut links = core::mem::take(&mut *LINKS.lock());
    let mut soon = false;
    for link in &mut links {
        soon |= link.keep();
    }
    let mut kept = LINKS.lock();
    links.append(&mut kept);
    *kept = links;
    soon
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

struct Polled {
    said: Option<Vec<u8>>,
    soon: bool,
}

fn poll<P: Platform>() -> Polled {
    let mut entries = core::mem::take(&mut *CONNECTORS.lock());
    let mut said = None;
    let mut soon = false;
    let mut made_room = false;
    for entry in &mut entries {
        let present = entry.connector.sink_present();
        match (present, entry.screen) {
            (true, None) if entry.failed_tries < MOST_TRIES => {
                let Some(scanout) = entry.connector.light() else {
                    entry.failed_tries += 1;
                    continue;
                };
                let name = entry.connector.name();
                match super::add_screen::<P>(&name, entry.connector.kind(), scanout) {
                    Ok(id) => {
                        entry.failed_tries = 0;
                        entry.screen = Some(id);
                        crate::devices::screen_changed::<P>(&name);
                        said = Some(connected_notice(&name, id));
                    }
                    Err(refused) => {
                        entry.failed_tries += 1;
                        entry.connector.dark(refused);
                    }
                }
            }
            (false, None) => entry.failed_tries = 0,
            (false, Some(id)) => {
                let removed = super::remove_screen::<P>(id);
                let is_kept = removed.is_none() && super::has_screen(id);
                if !is_kept {
                    entry.screen = None;
                    entry.failed_tries = 0;
                }
                if let Some(scanout) = removed {
                    made_room = true;
                    let name = entry.connector.name();
                    crate::devices::screen_changed::<P>(&name);
                    entry.connector.dark(scanout);
                    said = Some(alloc::format!("{name} disconnected").into_bytes());
                }
            }
            (true, Some(_)) => {}
            (true, None) => continue,
        }
        if entry.screen.is_some() {
            soon |= entry.connector.keep_link();
        }
    }
    if made_room {
        for entry in entries.iter_mut().filter(|entry| entry.screen.is_none()) {
            entry.failed_tries = 0;
        }
    }
    let mut connectors = CONNECTORS.lock();
    entries.append(&mut connectors);
    *connectors = entries;
    Polled { said, soon }
}

fn watch<P: Platform>() {
    loop {
        let polled = poll::<P>();
        if let Some(said) = polled.said {
            crate::terminal::screens_changed::<P>(Some(&said));
        }
        let soon = keep_links() || polled.soon;
        crate::thread::sleep::<P>(if soon { LINK_INTERVAL } else { POLL_INTERVAL });
    }
}

/// Starts the thread that watches the connectors and links, once, when a driver registered any.
pub fn start<P: Platform>() {
    let nothing = CONNECTORS.lock().is_empty() && LINKS.lock().is_empty();
    if nothing || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if crate::thread::spawn::<P, _>(watch::<P>).is_err() {
        STARTED.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Training(u32);

    impl LinkKeeper for Training {
        fn keep(&mut self) -> bool {
            self.0 = self.0.saturating_sub(1);
            self.0 > 0
        }
    }

    #[test]
    fn a_link_that_asks_is_looked_at_again_soon() {
        look_after(Box::new(Training(2)));
        look_after(Box::new(Training(1)));
        assert!(keep_links());
        assert!(!keep_links());
        assert_eq!(LINKS.lock().len(), 2);
    }
}
