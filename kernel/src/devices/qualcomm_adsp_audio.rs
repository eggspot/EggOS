//! The MSM8996's ADSP as the sound output (#238). Once the ADSP runs, its thread opens the
//! audio services' SMD channel and, while the HDMI screen the sound card leads to is lit in
//! HDMI mode, runs the port and the stream that feed it. Programs' samples go straight into
//! the shared buffer and are queued from the writer's own context; the thread takes back the
//! periods the ADSP played, and starts the port again when the screen comes back or the ADSP
//! was restarted. While no such screen is lit the output takes samples at the rate they would
//! play, so programs go on without sound.

use super::dma::DmaRegion;
use super::qualcomm_adsp::{ADSP_EVENTS, Ended, Signals, nap, set_status, wait_for_signal};
use super::{Deadline, Probe};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::time::Duration;
use eggos_drivers::device_tree::Tree;
use eggos_drivers::dma::DmaMemory;
use eggos_drivers::gpio::qualcomm as tlmm;
use eggos_drivers::gpu::qualcomm_hdmi::{self, QualcommHdmi};
use eggos_drivers::io::Mmio;
use eggos_drivers::qualcomm::glink::Mailbox;
use eggos_drivers::qualcomm::smd::{SmdChannel, SmdEdge, find_channel};
use eggos_drivers::qualcomm::smem::Smem;
use eggos_drivers::sound::qualcomm_q6::{self, Outcome, Playback, Port, Step};
use eggos_drivers::sound::{FRAME_BYTES, PcmFormat};
use eggos_hal::{PhysicalRange, Platform, fdt};

const SCREEN: &str = "HDMI 1";
const PINCTRL_COMPATIBLE: &[u8] = b"qcom,msm8996-pinctrl";
const I2S_PIN_MILLIAMPS: u32 = 8;
const FOUR_GIGABYTES: u64 = 1 << 32;
const POWER_TIMEOUT_MS: u64 = 10;
const CHANNEL_TIMEOUT_MS: u64 = 10_000;
const OPEN_TIMEOUT_MS: u64 = 5_000;
const ANSWER_TIMEOUT_MS: u64 = 1_000;
const RETRY_INTERVAL: Duration = Duration::from_millis(50);
const LATE_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const MOST_READY_TRIES: u32 = 60;
const PERIODS_KEPT_WAITING: usize = 2;
const SILENT_STRETCH_MS: u64 = 16;
const SILENT_STRETCH_BYTES: usize =
    qualcomm_q6::FORMAT.rate as usize / 1000 * SILENT_STRETCH_MS as usize * FRAME_BYTES;

/// What probe set up for the sound: the port it leaves through, the ADSP's SMD edge, the
/// shared buffer with the address the ADSP reaches it by, and the chip's HDMI transmitter when
/// that is where the sound goes.
pub struct AudioPlace {
    port: Port,
    edge: SmdEdge,
    address: u64,
    buffer: Option<DmaRegion>,
    transmitter: Option<QualcommHdmi<Mmio>>,
}

struct Stream {
    channel: SmdChannel<Mmio, Mailbox<Mmio>>,
    playback: Playback,
    buffer: DmaRegion,
}

enum Stopped {
    Crashed,
    Failed(&'static str),
}

static STREAM: SpinLock<Option<Stream>> = SpinLock::new(None);
static SCREEN_CHANGES: AtomicU32 = AtomicU32::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Notes that the screen named `name` was lit or went dark: the port follows the HDMI screen.
pub fn screen_changed<P: Platform>(name: &str) {
    if name == SCREEN {
        SCREEN_CHANGES.fetch_add(1, Ordering::Release);
        ADSP_EVENTS.raise::<P>();
    }
}

fn mapped(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>, compatible: &[u8]) -> Option<Mmio> {
    let (start, bytes) = tree.registers(tree.compatible(compatible)?)?;
    let virt = probe
        .map_window(PhysicalRange::from_start_length(start, bytes))
        .ok()?;
    // SAFETY: `map_window` mapped the block as device memory for good.
    Some(unsafe { Mmio::new(virt, bytes as usize) })
}

/// Sets up what the sound needs besides the ADSP itself: the LPASS's IOMMU powered, an I2S
/// port's pins handed to it, and the buffer.
pub fn place(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    edge: SmdEdge,
) -> Result<AudioPlace, &'static str> {
    let port = qualcomm_q6::hdmi_port(tree).ok_or("the sound card leads to no HDMI output")?;
    let clocks = mapped(probe, tree, qualcomm_q6::GCC_COMPATIBLE)
        .ok_or("no clock controller for the audio subsystem")?;
    let mut deadline = probe.deadline(POWER_TIMEOUT_MS);
    if !qualcomm_q6::power_lpass_iommu(&clocks, &mut || deadline.keep_waiting()) {
        return Err("the audio subsystem did not power on");
    }
    if let Some(pins) = port.i2s_pins() {
        let controller =
            mapped(probe, tree, PINCTRL_COMPATIBLE).ok_or("no pin controller for the I2S port")?;
        for pin in pins {
            let place = tlmm::pin_place(PINCTRL_COMPATIBLE, pin).ok_or("no such I2S pin")?;
            tlmm::select_function(
                &controller,
                place.offset,
                qualcomm_q6::I2S_PIN_FUNCTION,
                I2S_PIN_MILLIAMPS,
            );
        }
    }
    let transmitter = match port {
        Port::Hdmi => Some(QualcommHdmi::new(
            mapped(probe, tree, qualcomm_hdmi::COMPATIBLE).ok_or("no HDMI transmitter")?,
        )),
        Port::I2s { .. } => None,
    };
    let bytes = qualcomm_q6::BUFFER_BYTES as u64;
    let buffer = DmaRegion::allocate(qualcomm_q6::BUFFER_BYTES)
        .ok()
        .filter(|region| region.physical() + bytes <= FOUR_GIGABYTES)
        .ok_or("no memory the ADSP reaches for the sound buffer")?;
    Ok(AudioPlace {
        port,
        edge,
        address: qualcomm_q6::dsp_address(tree, buffer.physical()),
        buffer: Some(buffer),
        transmitter,
    })
}

impl AudioPlace {
    fn sink_listens(&self) -> bool {
        let lit = crate::display::screens()
            .iter()
            .any(|screen| screen.name == SCREEN);
        lit && self
            .transmitter
            .as_ref()
            .is_none_or(QualcommHdmi::carries_audio)
    }
}

impl Stream {
    fn send_due(&mut self, enough: usize) -> bool {
        while let Some(write) = self.playback.next_write(enough) {
            if self.channel.send(&write).is_err() {
                return false;
            }
            self.playback.written();
        }
        true
    }

    fn queue(&mut self, samples: &[u8]) -> usize {
        let samples = &samples[..samples.len() / FRAME_BYTES * FRAME_BYTES];
        let mut taken = 0;
        while taken < samples.len() {
            let (at, room) = self.playback.space();
            let count = room.min(samples.len() - taken);
            if count == 0 {
                break;
            }
            // SAFETY: `at + count` stays inside the buffer, in a period the ADSP is done with.
            let place =
                unsafe { core::slice::from_raw_parts_mut(self.buffer.as_mut_ptr().add(at), count) };
            place.copy_from_slice(&samples[taken..taken + count]);
            // SAFETY: `place` lies in the buffer, memory the ADSP reads.
            unsafe { eggos_hal::cache::write_back_for_device(place.as_ptr(), count) };
            self.playback.fill(count);
            taken += count;
            if !self.send_due(1) {
                break;
            }
        }
        taken
    }

    fn take_played(&mut self) {
        while let Some(packet) = self.channel.receive() {
            self.playback.on_packet(&packet);
        }
        self.send_due(PERIODS_KEPT_WAITING);
    }

    fn await_answer<P: Platform>(&mut self, signals: &Signals) -> Result<Option<Outcome>, Stopped> {
        let mut deadline = Deadline::after::<P>(ANSWER_TIMEOUT_MS);
        let mut seen = ADSP_EVENTS.raised();
        loop {
            while let Some(packet) = self.channel.receive() {
                let outcome = self.playback.on_packet(&packet);
                if !matches!(outcome, Outcome::Nothing | Outcome::PeriodPlayed) {
                    return Ok(Some(outcome));
                }
            }
            if signals.crashed() {
                return Err(Stopped::Crashed);
            }
            if !nap::<P>(&mut deadline, &mut seen) {
                return Ok(None);
            }
        }
    }

    fn run_steps<P: Platform>(&mut self, signals: &Signals) -> Result<(), Stopped> {
        let mut tries = 0;
        while let (Some(step), Some(command)) = (self.playback.step(), self.playback.command()) {
            let outcome = match self.channel.send(&command) {
                Ok(()) => self.await_answer::<P>(signals)?,
                Err(_) => None,
            };
            match outcome {
                Some(Outcome::StepDone) => tries = 0,
                Some(Outcome::Refused(step)) => return Err(Stopped::Failed(step.failure())),
                _ if step == Step::AskCoreState && tries < MOST_READY_TRIES => {
                    tries += 1;
                    crate::thread::sleep::<P>(RETRY_INTERVAL);
                }
                _ if self.playback.skip_unanswered() => {}
                _ => return Err(Stopped::Failed(step.failure())),
            }
        }
        Ok(())
    }

    fn sit_out<P: Platform>(&mut self, signals: &Signals, stopped: Stopped, changes: u32) {
        let Stopped::Failed(reason) = stopped else {
            return;
        };
        set_status(reason);
        let mut seen = ADSP_EVENTS.raised();
        while !signals.crashed() && SCREEN_CHANGES.load(Ordering::Acquire) == changes {
            self.take_played();
            wait_for_signal::<P>(&mut seen);
        }
        self.playback.stop();
        let _ = self.run_steps::<P>(signals);
    }
}

struct AdspOutput {
    silent_until: Deadline,
}

impl crate::sound::SoundOutput for AdspOutput {
    fn id(&self) -> &'static str {
        "adsp0-out"
    }

    fn name(&self) -> &'static str {
        "HDMI"
    }

    fn format(&self) -> PcmFormat {
        qualcomm_q6::FORMAT
    }

    fn write(&mut self, samples: &[u8]) -> usize {
        if let Some(stream) = STREAM.lock().as_mut() {
            return stream.queue(samples);
        }
        if self.silent_until.keep_waiting() {
            return 0;
        }
        self.silent_until = self.silent_until.again_after(SILENT_STRETCH_MS);
        samples.len().min(SILENT_STRETCH_BYTES) / FRAME_BYTES * FRAME_BYTES
    }
}

fn install<P: Platform>() -> bool {
    if INSTALLED.load(Ordering::Acquire) {
        return true;
    }
    let output = AdspOutput {
        silent_until: Deadline::after::<P>(0),
    };
    let installed = crate::sound::install(Box::new(output)).is_ok();
    INSTALLED.store(installed, Ordering::Release);
    installed
}

fn play_until_the_screen_changes<P: Platform>(
    stream: Stream,
    signals: &Signals,
    changes: u32,
) -> Stream {
    let mut seen = ADSP_EVENTS.raised();
    *STREAM.lock() = Some(stream);
    loop {
        if signals.crashed() || SCREEN_CHANGES.load(Ordering::Acquire) != changes {
            break;
        }
        if let Some(stream) = STREAM.lock().as_mut() {
            stream.take_played();
        }
        wait_for_signal::<P>(&mut seen);
    }
    loop {
        if let Some(stream) = STREAM.lock().take() {
            return stream;
        }
        core::hint::spin_loop();
    }
}

fn play<P: Platform>(
    mut stream: Stream,
    signals: &Signals,
    audio: &AudioPlace,
) -> (Stream, Stopped) {
    let mut seen = ADSP_EVENTS.raised();
    loop {
        if signals.crashed() {
            return (stream, Stopped::Crashed);
        }
        let changes = SCREEN_CHANGES.load(Ordering::Acquire);
        if !audio.sink_listens() {
            set_status("the ADSP waits for an HDMI screen that takes sound");
            stream.take_played();
            wait_for_signal::<P>(&mut seen);
            continue;
        }
        if crate::sound::is_present() && !INSTALLED.load(Ordering::Acquire) {
            return (stream, Stopped::Failed("another sound output is in use"));
        }
        stream.playback.start();
        if let Err(stopped) = stream.run_steps::<P>(signals) {
            stream.sit_out::<P>(signals, stopped, changes);
            continue;
        }
        if !install::<P>() {
            return (stream, Stopped::Failed("another sound output is in use"));
        }
        set_status("the ADSP plays the sound");
        stream = play_until_the_screen_changes::<P>(stream, signals, changes);
        stream.playback.stop();
        if let Err(stopped) = stream.run_steps::<P>(signals) {
            stream.sit_out::<P>(signals, stopped, changes);
        }
    }
}

type Parts = (Smem<Mmio>, Mailbox<Mmio>);

fn open_channel<P: Platform>(
    mut parts: Parts,
    signals: &Signals,
    edge: SmdEdge,
) -> Result<SmdChannel<Mmio, Mailbox<Mmio>>, Parts> {
    let mut deadline = Deadline::after::<P>(CHANNEL_TIMEOUT_MS);
    loop {
        if signals.crashed() {
            return Err(parts);
        }
        if find_channel(&parts.0, edge, qualcomm_q6::CHANNEL).is_some() {
            let mut opening = Deadline::after::<P>(OPEN_TIMEOUT_MS);
            let mut seen = ADSP_EVENTS.raised();
            let mut keep_waiting = || !signals.crashed() && nap::<P>(&mut opening, &mut seen);
            let (smem, doorbell) = parts;
            let name = qualcomm_q6::CHANNEL;
            parts = match SmdChannel::open(smem, doorbell, edge, name, &mut keep_waiting) {
                Ok(channel) => return Ok(channel),
                Err((_, smem, doorbell)) => (smem, doorbell),
            };
            set_status("the ADSP did not open its audio channel");
        }
        let interval = match deadline.keep_waiting() {
            true => RETRY_INTERVAL,
            false => {
                set_status("the ADSP offers no audio services");
                LATE_RETRY_INTERVAL
            }
        };
        crate::thread::sleep::<P>(interval);
    }
}

/// Plays sound through the started ADSP until it crashes or can't go on.
pub(super) fn serve<P: Platform>(
    smem: Smem<Mmio>,
    doorbell: Mailbox<Mmio>,
    signals: &Signals,
    audio: &mut AudioPlace,
) -> Ended {
    set_status("waiting for the ADSP's audio services");
    let channel = match open_channel::<P>((smem, doorbell), signals, audio.edge) {
        Ok(channel) => channel,
        Err((smem, doorbell)) => return Ended::Crashed(smem, doorbell),
    };
    let Some(buffer) = audio.buffer.take() else {
        return Ended::Failed;
    };
    let stream = Stream {
        channel,
        playback: Playback::new(audio.port, audio.address),
        buffer,
    };
    let (stream, stopped) = play::<P>(stream, signals, audio);
    match stopped {
        Stopped::Crashed => {
            audio.buffer = Some(stream.buffer);
            let (smem, doorbell) = stream.channel.into_parts_after_crash();
            Ended::Crashed(smem, doorbell)
        }
        Stopped::Failed(reason) => {
            set_status(reason);
            Ended::Failed
        }
    }
}
