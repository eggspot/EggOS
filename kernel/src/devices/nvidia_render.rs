//! NVIDIA's GPUs at work for programs (#240): at probe a part of the GPU's memory after the
//! screens' is mapped; once the screens' driver has started GSP-RM, the GPU's work for programs
//! starts through it ([`eggos_drivers::gpu::render::nvidia`]) and is offered as
//! `/dev/gpu/<number>`.

use super::interrupts::DeviceEvents;
use super::{DeviceId, Probe, ProbeError};
use crate::gpu::{KernelPages, ThreadPause};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use eggos_drivers::gpu::nvidia_gsp::Chip;
use eggos_drivers::gpu::render::nvidia::rm::Rm;
use eggos_drivers::gpu::render::nvidia::video::OWN_BYTES;
use eggos_drivers::gpu::render::nvidia::{Card, Nvidia};
use eggos_drivers::io::Mmio;
use eggos_drivers::pci::Function;
use eggos_hal::{PhysicalRange, Platform};

const REGISTER_REGION: usize = 0;
const APERTURE_REGION: usize = 1;

static EVENTS: DeviceEvents = DeviceEvents::new();

/// A GPU whose GSP-RM doesn't run yet.
struct Waiting {
    card: Card,
    registers: Mmio,
    /// Where the driver's own part of the GPU's memory is mapped.
    window: usize,
}

static WAITING: SpinLock<Option<Waiting>> = SpinLock::new(None);

/// Keeps a GPU until its GSP-RM runs. `screens_end` is where in its memory the screens' ends.
pub(super) fn take(
    probe: &mut dyn Probe,
    id: DeviceId,
    function: Function,
    regions: &[PhysicalRange],
    chip: Chip,
    screens_end: u64,
) -> Result<(), ProbeError> {
    let [registers, aperture] = [REGISTER_REGION, APERTURE_REGION].map(|place| regions[place]);
    let address = function.address;
    let card = Card {
        chip,
        device: function.device_id,
        revision: function.revision,
        bus_place: u64::from(address.bus) << 16
            | u64::from(address.device) << 8
            | u64::from(address.function),
        mapped_at: aperture.start,
        mapped_bytes: aperture.len(),
        free_from: screens_end,
        machine_bytes: match crate::memory::share_of_memory(1) {
            u64::MAX => 0,
            bytes => bytes,
        },
    };
    if !card.is_known() {
        return Err(ProbeError::Refused("the GPU isn't known"));
    }
    let own = card.own_part().ok_or(ProbeError::Refused(
        "the GPU shows too little of its memory",
    ))?;
    let length = usize::try_from(registers.len())
        .map_err(|_| ProbeError::Refused("the register block is too large"))?;
    let base = probe.map_window(registers)?;
    // SAFETY: `map_window` mapped the whole register BAR as device memory for good.
    let registers = unsafe { Mmio::new(base, length) };
    let part = PhysicalRange::from_start_length(aperture.start + own, OWN_BYTES);
    let window = probe.map_write_combining(part)?;
    let _ = super::message_interrupts::connect(probe, id, &EVENTS);
    *WAITING.lock() = Some(Waiting {
        card,
        registers,
        window,
    });
    Ok(())
}

/// Offers the GPU to programs, now that its GSP-RM runs; what became of it, in a line.
pub(super) fn start<P: Platform>(rm: Box<dyn Rm>) -> String {
    let Some(waiting) = WAITING.lock().take() else {
        return String::new();
    };
    let started = Nvidia::start(
        &waiting.card,
        waiting.registers,
        waiting.window as *mut u8,
        rm,
        Box::new(ThreadPause::<P>::new()),
        &mut KernelPages,
    );
    match started {
        Ok(gpu) => {
            crate::gpu::add::<P>(Box::new(gpu), &EVENTS);
            String::from("nvidia gpu works for programs\n")
        }
        Err(error) => alloc::format!("nvidia gpu does not work for programs: {error:?}\n"),
    }
}
