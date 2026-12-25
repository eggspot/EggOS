//! Intel's GPUs at work for programs (#240): at probe the driver gets the registers, a part of
//! the engines' address table that the screens don't use and, on cards, a part of the GPU's own
//! memory. A thread starts the GPU ([`eggos_drivers::gpu::render::intel`]) once the threads run
//! and offers it as `/dev/gpu/<number>`. No firmware is needed for that.

use super::interrupts::DeviceEvents;
use super::{DeviceId, DeviceNode, Probe, ProbeError};
use crate::gpu::KernelPages;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_drivers::gpu::intel::gtt_span;
use eggos_drivers::gpu::render::Pause;
use eggos_drivers::gpu::render::intel::memory::OWN_BYTES;
use eggos_drivers::gpu::render::intel::{Card, Intel, StartError, free_global_range};
use eggos_drivers::io::Mmio;
use eggos_drivers::pci::Function;
use eggos_hal::{PhysicalRange, Platform};

const MOST_CARDS: usize = 4;
const LOCAL_REGION: usize = 2;
const MEMORY_RETRY: core::time::Duration = core::time::Duration::from_secs(1);
const MOST_RETRIES: u32 = 60;

static EVENTS: [DeviceEvents; MOST_CARDS] = [const { DeviceEvents::new() }; MOST_CARDS];
static SUMMARY: SpinLock<String> = SpinLock::new(String::new());

/// A GPU that waits for the threads.
struct Waiting {
    card: Card,
    registers: Arc<Mmio>,
    /// Where the driver's part of the GPU's own memory is mapped, if it has some.
    own_memory: Option<usize>,
    events: &'static DeviceEvents,
}

static WAITING: SpinLock<Vec<Waiting>> = SpinLock::new(Vec::new());

/// What the screens' driver leaves to this one, where it has the GPU's screens.
pub(super) struct FromScreens {
    pub registers: Arc<Mmio>,
    /// The first of the engines' addresses that are free.
    pub global_start: u64,
    /// The events that the GPU's interrupt raises, if it is connected.
    pub events: Option<&'static DeviceEvents>,
}

/// Maps the registers of a GPU whose screens no driver has, and finds free addresses.
fn take_alone(
    probe: &mut dyn Probe,
    region: PhysicalRange,
    graphics_control: u16,
) -> Result<FromScreens, ProbeError> {
    let length = usize::try_from(region.len())
        .map_err(|_| ProbeError::Refused("the register block is too large"))?;
    let base = probe.map_window(region)?;
    // SAFETY: `map_window` mapped the whole register BAR as device memory for good.
    let registers = Arc::new(unsafe { Mmio::new(base, length) });
    let global_start = free_global_range(&*registers, gtt_span(graphics_control))
        .ok_or(ProbeError::Refused("the engines' addresses are all taken"))?;
    Ok(FromScreens {
        registers,
        global_start,
        events: None,
    })
}

/// Where in the GPU's own memory what the machine's firmware shows on the screen ends.
fn screen_end(probe: &dyn Probe, memory: PhysicalRange) -> u64 {
    const FIRST_FREE: u64 = 1 << 20;
    let end = probe.boot_framebuffer().map_or(0, |screen| {
        let bytes = u64::from(screen.stride_pixels) * 4 * u64::from(screen.height);
        screen.address + bytes
    });
    match end > memory.start && end <= memory.end {
        true => (end - memory.start).max(FIRST_FREE),
        false => FIRST_FREE,
    }
}

/// Keeps a GPU until it can be started.
pub(super) fn take(
    probe: &mut dyn Probe,
    id: DeviceId,
    node: &DeviceNode,
    function: Function,
    graphics_control: u16,
    from_screens: Option<FromScreens>,
) -> Result<(), ProbeError> {
    let address = function.address;
    let mut card = Card {
        device: function.device_id,
        revision: function.revision,
        bus_place: u64::from(address.bus) << 16
            | u64::from(address.device) << 8
            | u64::from(address.function),
        global_start: 0,
        mapped_at: 0,
        mapped_bytes: 0,
        free_from: 0,
        machine_bytes: match crate::memory::share_of_memory(1) {
            u64::MAX => 0,
            bytes => bytes,
        },
    };
    if !card.is_known() {
        return Err(ProbeError::Refused("the GPU isn't known"));
    }
    let own = match from_screens {
        Some(own) => own,
        None => take_alone(probe, node.regions[0], graphics_control)?,
    };
    card.global_start = own.global_start;
    let mut own_memory = None;
    if card.has_local_memory() {
        let memory = node.regions[LOCAL_REGION];
        card.mapped_at = memory.start;
        card.mapped_bytes = memory.len();
        card.free_from = screen_end(probe, memory);
        let start = card.own_part().ok_or(ProbeError::Refused(
            "the GPU shows too little of its memory",
        ))?;
        let part = PhysicalRange::from_start_length(memory.start + start, OWN_BYTES);
        own_memory = Some(probe.map_write_combining(part)?);
    }
    let mut waiting = WAITING.lock();
    let events = match own.events {
        Some(events) => events,
        None => {
            let events = EVENTS
                .get(waiting.len())
                .ok_or(ProbeError::Refused("too many GPUs"))?;
            let _ = super::message_interrupts::connect(probe, id, events);
            events
        }
    };
    waiting.push(Waiting {
        card,
        registers: own.registers,
        own_memory,
        events,
    });
    Ok(())
}

struct ThreadPause<P>(core::marker::PhantomData<fn() -> P>);

impl<P: Platform> Pause for ThreadPause<P> {
    fn microseconds(&mut self, count: u32) {
        let ticks = eggos_hal::time::mul_div_ceil(count.into(), P::clock_frequency(), 1_000_000);
        let end = P::clock_ticks().saturating_add(ticks);
        while P::clock_ticks() < end {
            core::hint::spin_loop();
        }
    }
}

fn start_one<P: Platform>(waiting: &Waiting) -> Result<Intel<Arc<Mmio>>, StartError> {
    let mut retries = 0;
    loop {
        let started = Intel::start(
            &waiting.card,
            Arc::clone(&waiting.registers),
            waiting.own_memory.map(|address| address as *mut u8),
            Box::new(ThreadPause::<P>(core::marker::PhantomData)),
            &mut KernelPages,
        );
        match started {
            Err(StartError::MemoryNotReady) if retries < MOST_RETRIES => {
                retries += 1;
                crate::thread::sleep::<P>(MEMORY_RETRY);
            }
            started => return started,
        }
    }
}

/// Starts a thread for each GPU, which offers it to programs; whether there is one.
pub fn start<P: Platform>() -> bool {
    let cards = core::mem::take(&mut *WAITING.lock());
    let has_cards = !cards.is_empty();
    for waiting in cards {
        let _ = crate::thread::spawn::<P, _>(move || {
            let device = waiting.card.device;
            let line = match start_one::<P>(&waiting) {
                Ok(gpu) => {
                    crate::gpu::add::<P>(Box::new(gpu), waiting.events);
                    alloc::format!("intel gpu {device:04x} works for programs\n")
                }
                Err(error) => {
                    alloc::format!("intel gpu {device:04x} did not start: {error:?}\n")
                }
            };
            SUMMARY.lock().push_str(&line);
        });
    }
    has_cards
}

/// What became of the GPUs, one line each; empty without one.
pub fn summary() -> String {
    SUMMARY.lock().clone()
}
