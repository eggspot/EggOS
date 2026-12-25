//! AMD's GPUs at work for programs (#240): at probe the card's blocks, its engine's shape and a
//! part of its video memory after the screens' are found; once the file systems are mounted a
//! thread waits for the `amd-gpu-firmware` component's files, starts the GPU
//! ([`eggos_drivers::gpu::render::amd`]) and offers it as `/dev/gpu/<number>`. Without the
//! component nothing of this runs, and the screens stay as they are.

use super::interrupts::DeviceEvents;
use super::{DeviceId, Probe, ProbeError};
use crate::gpu::KernelPages;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use eggos_drivers::gpu::amd_discovery::{self, IpBlock, OFFSET_FROM_TOP};
use eggos_drivers::gpu::render::amd::registers::{self, Blocks, Pause};
use eggos_drivers::gpu::render::amd::window::OWN_BYTES;
use eggos_drivers::gpu::render::amd::{Amd, Card, Files};
use eggos_drivers::io::Mmio;
use eggos_drivers::pci::Function;
use eggos_hal::{PhysicalRange, Platform};

const APERTURE_REGION: usize = 0;
const DOORBELL_REGION: usize = 2;
const REGISTER_REGION: usize = 5;
const MOST_DOORBELL_BYTES: u64 = 4096;
const FIRMWARE_FOLDER: &str = "/usr/lib/firmware/amdgpu";
const LARGEST_FIRMWARE: u64 = 4 << 20;
const FIRMWARE_RETRY: core::time::Duration = core::time::Duration::from_secs(10);

static EVENTS: [DeviceEvents; MOST_CARDS] = [const { DeviceEvents::new() }; MOST_CARDS];
const MOST_CARDS: usize = 4;

/// A card that waits for its firmware.
struct Waiting {
    card: Card,
    registers: Mmio,
    register_bytes: usize,
    doorbells: Mmio,
    /// Where the driver's own part of video memory is mapped.
    window: usize,
    bios: Vec<u8>,
    events: &'static DeviceEvents,
}

static WAITING: SpinLock<Vec<Waiting>> = SpinLock::new(Vec::new());

/// The discovery binary, read through the registers: the aperture may end before it.
pub(super) fn read_discovery(probe: &mut dyn Probe, registers: PhysicalRange) -> Option<Vec<u8>> {
    let io = map_registers(probe, registers).ok()?;
    let bytes = registers::video_bytes(&io);
    let start = bytes.checked_sub(OFFSET_FROM_TOP)?;
    let mut binary = Vec::new();
    binary.try_reserve_exact(OFFSET_FROM_TOP as usize).ok()?;
    for place in (0..OFFSET_FROM_TOP).step_by(4) {
        let word = registers::read_video(&io, start + place);
        if place == 0 && word != amd_discovery::BINARY_SIGNATURE {
            return None;
        }
        binary.extend_from_slice(&word.to_le_bytes());
    }
    Some(binary)
}

fn map_registers(probe: &mut dyn Probe, region: PhysicalRange) -> Result<Mmio, ProbeError> {
    let length = usize::try_from(region.len())
        .map_err(|_| ProbeError::Refused("the register block is too large"))?;
    let base = probe.map_window(region)?;
    // SAFETY: `map_window` mapped the whole register BAR as device memory for good.
    Ok(unsafe { Mmio::new(base, length) })
}

/// Finds what the driver needs to know of a card and keeps it until its firmware is there.
/// `screens_end` is where in the aperture the screens' memory ends.
pub(super) fn take(
    probe: &mut dyn Probe,
    id: DeviceId,
    function: Function,
    regions: &[PhysicalRange],
    discovery: Option<&[u8]>,
    bios: Vec<u8>,
    screens_end: u64,
) -> Result<String, ProbeError> {
    let [aperture, doorbells, registers] =
        [APERTURE_REGION, DOORBELL_REGION, REGISTER_REGION].map(|place| regions[place]);
    if aperture.is_empty() || doorbells.len() < MOST_DOORBELL_BYTES || registers.is_empty() {
        return Err(ProbeError::Refused("the GPU has no doorbells"));
    }
    let revision = function.revision;
    let device = function.device_id;
    let (blocks, shape) = match discovery {
        Some(binary) => {
            let mut list: Vec<IpBlock> = Vec::new();
            amd_discovery::blocks(binary, &mut |block| list.push(block));
            (Blocks::found(&list), amd_discovery::engine_shape(binary))
        }
        None => (
            Blocks::known(device),
            amd_discovery::known_shape(device, revision),
        ),
    };
    let unknown = ProbeError::Refused("the GPU's blocks aren't known");
    let (Some(blocks), Some(shape)) = (blocks, shape) else {
        return Err(unknown);
    };
    let io = map_registers(probe, registers)?;
    let address = function.address;
    let card = Card {
        blocks,
        shape,
        device,
        revision,
        bus_place: u64::from(address.bus) << 16
            | u64::from(address.device) << 8
            | u64::from(address.function),
        video_bytes: registers::video_bytes(&io),
        mapped_at: aperture.start,
        mapped_bytes: aperture.len(),
        free_from: screens_end,
        machine_bytes: match crate::memory::share_of_memory(1) {
            u64::MAX => 0,
            bytes => bytes,
        },
    };
    if card.generation().is_none() {
        return Err(unknown);
    }
    let own = card
        .own_part()
        .ok_or(ProbeError::Refused("no video memory is left for programs"))?;
    let mut waiting = WAITING.lock();
    let events = EVENTS
        .get(waiting.len())
        .ok_or(ProbeError::Refused("too many GPUs"))?;
    let part = PhysicalRange::from_start_length(aperture.start + own, OWN_BYTES);
    let window = probe.map_write_combining(part)?;
    let bells = PhysicalRange::from_start_length(doorbells.start, MOST_DOORBELL_BYTES);
    let bells = map_registers(probe, bells)?;
    let _ = super::message_interrupts::connect(probe, id, events);
    let mut line = String::from("amd gpu waits for");
    for file in card.wanted().iter().filter(|file| file.is_needed) {
        line.push(' ');
        line.push_str(&file.name);
    }
    line.push('\n');
    waiting.push(Waiting {
        card,
        registers: io,
        register_bytes: registers.len() as usize,
        doorbells: bells,
        window,
        bios,
        events,
    });
    Ok(line)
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

/// All files of a card, or none while one that it needs is missing.
fn read_files(card: &Card) -> Option<Files> {
    let mut files = Files::new();
    for file in card.wanted() {
        let path = alloc::format!("{FIRMWARE_FOLDER}/{}", file.name);
        match super::read_firmware(&path, LARGEST_FIRMWARE) {
            Some(bytes) => files.push((file.role, bytes)),
            None if file.is_needed => return None,
            None => {}
        }
    }
    Some(files)
}

/// Starts a thread for each card, which offers it to programs once its firmware is there;
/// whether there is one.
pub fn start<P: Platform>() -> bool {
    let cards = core::mem::take(&mut *WAITING.lock());
    let has_cards = !cards.is_empty();
    for waiting in cards {
        let _ = crate::thread::spawn::<P, _>(move || {
            let files = loop {
                if let Some(files) = read_files(&waiting.card) {
                    break files;
                }
                crate::thread::sleep::<P>(FIRMWARE_RETRY);
            };
            let started = Amd::start(
                &waiting.card,
                waiting.registers,
                waiting.register_bytes,
                waiting.doorbells,
                waiting.window as *mut u8,
                &waiting.bios,
                &files,
                Box::new(ThreadPause::<P>(core::marker::PhantomData)),
                &mut KernelPages,
            );
            let line = match started {
                Ok(gpu) => {
                    let power = gpu.power();
                    crate::gpu::add::<P>(Box::new(gpu), waiting.events);
                    alloc::format!("amd gpu works for programs, power {power:?}\n")
                }
                Err(error) => alloc::format!("amd gpu did not start: {error:?}\n"),
            };
            super::vendor_gpus::note(&line);
        });
    }
    has_cards
}
