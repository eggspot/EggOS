//! The outputs of AMD's DCN 3.x beside the first screen's (#236): one for every DisplayPort,
//! USB-C, HDMI and DVI connector the video BIOS lists and the first screen leaves free. Each
//! senses its hot-plug pin, reads its sink once the display microcontroller runs (over AUX, or
//! over I2C for HDMI, DVI and a DisplayPort connector's passive adapter), and is lit on a pipe of
//! its own (`super::amd_pipe`) from two frames in video memory, at the sink's preferred mode when
//! the link carries it and the display's clocks do or can be raised to (`super::amd_clock`).

use super::amd_atom::{Connector, DisplayPath, MOST_PATHS};
use super::amd_clock::SharedClock;
use super::amd_dcn::{
    DisplayEngine, LitOutput, PITCH_ALIGNMENT_PIXELS, Refusal, SURFACE_ALIGNMENT,
};
use super::amd_dmcub::{Command, Dmcub, DmcubError, Mailbox};
use super::amd_dmub_command::{
    CONNECTOR_DISPLAY_PORT, PixelClock, Transmitter, TransmitterAction, set_pixel_clock,
    stream_setup, transmitter_control,
};
use super::amd_dp::{self, AuxChannel, Wait};
use super::amd_i2c::DdcLine;
use super::amd_pipe::{Place, Segments, Signal, Source, Wiring, pipes_of, reference_hz};
use super::hdmi_sink::{
    HD_60, HdmiSink, SCDC_ADDRESS, needs_scrambling, scdc_tmds_config, sink_behind, sink_takes,
    start_sink_scrambling, vic_timing,
};
use super::late_output::{
    FULL_HD_60, FrameMemory, LateEngine, LateOutput, LitLink, OwnFrame, RetryPause,
};
use super::shared::Shared;
use crate::display_port::{LANE_STATUS, link_holds};
use crate::edid::{BLOCK_BYTES, Edid, Timing};
use crate::io::RegisterIo;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

const BYTES_PER_PIXEL: u32 = 4;
const FRAMES: u64 = 2;
const MOST_SCREENS: u64 = 3;
const LARGE_FRAME: u64 = 3840 * 2160 * BYTES_PER_PIXEL as u64;
const SMALL_FRAME: u64 = 1920 * 1088 * BYTES_PER_PIXEL as u64;
const KEPT_AT_TOP: u64 = 64 << 20;
const LIGHT_MS: u64 = 1500;
const DARKEN_POLLS: u32 = 5_000_000;
const SPINS_PER_MICROSECOND: u32 = 1000;
const REFRESH_HZ: u32 = 60;
const LINK_RATES: [u8; 4] = [0x1e, 0x14, 0x0a, 0x06];
const RECEIVER_RATE: usize = 1;
const RECEIVER_LANES: usize = 2;
const RECEIVER_BYTES: usize = 16;
const LANES_MASK: u8 = 0x1f;
const LINK_SHAPE: u32 = 0x100;
const SINK_POWER: u32 = 0x600;
const SINK_AWAKE: u8 = 1;
const SINK_ASLEEP: u8 = 2;
const DDC_1_DATA: u32 = 0x28d1;
const DDC_STRIDE: u32 = 4;
const MOST_CHANNELS: u32 = 6;
const DDC_POLLS: u32 = 1_000_000;
const EDID_TARGET: u8 = 0x50;
const ADAPTER_TARGET: u8 = 0x40;
const ADAPTER_BYTES: usize = 32;
const ADAPTER_NAME: &[u8; 16] = b"DP-HDMI ADAPTOR\x04";
const ADAPTER_KIND: usize = 0x10;
const ADAPTER_KIND_MASK: u8 = 0xf0;
const ADAPTER_KIND_2: u8 = 0xa0;
const ADAPTER_CLOCK: usize = 0x1d;
const ADAPTER_CLOCK_STEP_KHZ: u32 = 2_500;
const ADAPTER_MOST_KHZ: u32 = 300_000;
const HDMI_MOST_KHZ: u32 = 600_000;
const SINGLE_LINK_KHZ: u32 = 165_000;
const DUAL_LINK_KHZ: u32 = 330_000;
const SINGLE_LINK_LANES: u8 = 4;
const DUAL_LINK_LANES: u8 = 8;
const DUAL_LINK_DVI: [u8; 2] = [2, 4];

/// The display microcontroller and, once it runs, its mailbox.
#[derive(Debug)]
pub struct FirmwareLink<R: RegisterIo, M> {
    pub dmcub: Dmcub<R>,
    pub mailbox: Option<M>,
}

/// The microcontroller as the first screen and the outputs beside it share it.
pub type SharedFirmware<R, M> = Shared<FirmwareLink<R, M>>;

/// Video memory kept for further screens: room for two frames each, mapped for the CPU.
#[derive(Debug)]
pub struct FramePool {
    address: u64,
    window: usize,
    frame_bytes: u64,
    screens: u64,
    taken: AtomicU32,
}

fn pool_shape(room: u64) -> (u64, u64) {
    let room = room.saturating_sub(KEPT_AT_TOP);
    [LARGE_FRAME, SMALL_FRAME]
        .map(|bytes| bytes.next_multiple_of(SURFACE_ALIGNMENT))
        .into_iter()
        .map(|frame| (frame, (room / (FRAMES * frame)).min(MOST_SCREENS)))
        .find(|&(_, screens)| screens > 0)
        .unwrap_or((0, 0))
}

impl FramePool {
    /// How many bytes to keep of the `room` left in the aperture after the first screen's own.
    pub fn bytes_of(room: u64) -> u64 {
        let (frame, screens) = pool_shape(room);
        frame * screens * FRAMES
    }

    /// The pool in the same `room`, at GPU address `address` and mapped at `window`.
    pub fn new(room: u64, address: u64, window: usize) -> Self {
        let (frame_bytes, screens) = pool_shape(room);
        Self {
            address,
            window,
            frame_bytes,
            screens,
            taken: AtomicU32::new(0),
        }
    }

    fn claim(&self) -> Option<u64> {
        (0..self.screens).find(|slot| {
            let bit = 1 << slot;
            self.taken.fetch_or(bit, Ordering::AcqRel) & bit == 0
        })
    }

    fn give_back(&self, slot: u64) {
        self.taken.fetch_and(!(1 << slot), Ordering::AcqRel);
    }

    fn frames(&self, slot: u64) -> [OwnFrame; 2] {
        [0, 1].map(|frame| {
            let offset = (slot * FRAMES + frame) * self.frame_bytes;
            OwnFrame {
                address: self.address + offset,
                window: self.window + offset as usize,
            }
        })
    }
}

struct Clocked<'a> {
    keep_waiting: &'a mut dyn FnMut() -> bool,
    pause: &'a mut dyn FnMut(u32),
}

impl Wait for Clocked<'_> {
    fn keep_waiting(&mut self) -> bool {
        (self.keep_waiting)()
    }

    fn pause(&mut self, microseconds: u32) {
        (self.pause)(microseconds);
    }
}

struct Polls(u32);

impl Wait for Polls {
    fn keep_waiting(&mut self) -> bool {
        self.0 = self.0.saturating_sub(1);
        self.0 > 0
    }

    fn pause(&mut self, microseconds: u32) {
        for _ in 0..microseconds.saturating_mul(SPINS_PER_MICROSECOND) {
            core::hint::spin_loop();
        }
    }
}

fn with_aux<R: RegisterIo, M: Mailbox, T>(
    firmware: &SharedFirmware<R, M>,
    instance: u8,
    wait: &mut dyn Wait,
    use_it: impl FnOnce(&mut AuxChannel<'_, R>) -> T,
) -> Option<T> {
    firmware.with(|FirmwareLink { dmcub, mailbox }| {
        let mut aux = AuxChannel {
            dmcub,
            mailbox: mailbox.as_mut()?,
            instance,
            wait,
        };
        Some(use_it(&mut aux))
    })
}

/// The DisplayPort link of the screen the firmware lit: trained again, in the shape it had, when
/// the screen lost it.
#[derive(Debug)]
pub struct FirstScreenLink<R: RegisterIo, M> {
    engine: DisplayEngine<R>,
    firmware: Arc<SharedFirmware<R, M>>,
    output: LitOutput,
    trained: Option<(u8, usize)>,
    retry: RetryPause,
}

impl<R: RegisterIo + Clone, M: Mailbox> FirstScreenLink<R, M> {
    /// The link `engine` lit through the microcontroller behind `firmware`; `None` for a
    /// built-in panel, another kind of output or an engine whose microcontroller stays off.
    pub fn of(engine: &DisplayEngine<R>, firmware: &Arc<SharedFirmware<R, M>>) -> Option<Self> {
        let output = engine.output().filter(|output| !output.embedded)?;
        engine.generation.runs_firmware().then(|| Self {
            engine: engine.clone(),
            firmware: Arc::clone(firmware),
            output,
            trained: None,
            retry: RetryPause::default(),
        })
    }
}

fn trained_shape(status: &[u8; 3], [rate, lanes]: [u8; 2]) -> Option<(u8, usize)> {
    let lanes = usize::from(lanes & LANES_MASK);
    let is_known = LINK_RATES.contains(&rate) && matches!(lanes, 1 | 2 | 4);
    (is_known && link_holds(status, lanes, false)).then_some((rate, lanes))
}

impl<R, M> LitLink for FirstScreenLink<R, M>
where
    R: RegisterIo + Clone + Send + Sync,
    M: Mailbox + Send,
{
    fn keep(&mut self, keep_waiting: &mut dyn FnMut() -> bool, pause: &mut dyn FnMut(u32)) -> bool {
        let mut clock = Clocked {
            keep_waiting,
            pause,
        };
        let channel = self.output.back_end as u8;
        let read = with_aux(&self.firmware, channel, &mut clock, |aux| {
            let (mut status, mut shape) = ([0u8; 3], [0u8; 2]);
            aux.read_dpcd(LANE_STATUS, &mut status).ok()?;
            aux.read_dpcd(LINK_SHAPE, &mut shape).ok()?;
            Some((status, shape))
        })
        .flatten();
        let Some((status, shape)) = read else {
            return false;
        };
        if let Some(trained) = trained_shape(&status, shape) {
            self.trained = Some(trained);
            self.retry = RetryPause::default();
            return false;
        }
        let Some((rate, lanes)) = self.trained.filter(|_| self.retry.is_over()) else {
            return false;
        };
        let transmitter = Transmitter {
            phy: self.output.back_end as u8,
            hot_plug: self.output.hot_plug + 1,
            front_end: self.output.stream as u8,
            connector: CONNECTOR_DISPLAY_PORT,
            lanes: lanes as u8,
        };
        let engine = &mut self.engine;
        let _ = with_aux(&self.firmware, channel, &mut clock, |aux| {
            let _ = aux.write_dpcd(SINK_POWER, &[SINK_AWAKE]);
            amd_dp::retrain(engine, aux, transmitter, rate, lanes)
        });
        false
    }

    fn keep_ms(&self) -> u64 {
        LIGHT_MS
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sink {
    fastest: u8,
    lanes: usize,
}

impl Sink {
    fn of(capabilities: &[u8; RECEIVER_BYTES]) -> Self {
        let fastest = LINK_RATES
            .into_iter()
            .find(|&rate| rate <= capabilities[RECEIVER_RATE])
            .unwrap_or(LINK_RATES[LINK_RATES.len() - 1]);
        let lanes = match capabilities[RECEIVER_LANES] & LANES_MASK {
            4.. => 4,
            2 | 3 => 2,
            _ => 1,
        };
        Self { fastest, lanes }
    }

    fn rates_for(self, timing: Timing) -> impl Iterator<Item = u8> {
        LINK_RATES.into_iter().filter(move |&rate| {
            let carried = u64::from(amd_dp::rate_khz(rate)) * self.lanes as u64 / 3;
            rate <= self.fastest && carried >= u64::from(timing.clock_khz)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Port {
    DisplayPort { takes_adapters: bool },
    Hdmi,
    Dvi { dual_link: bool },
}

impl Port {
    fn of(path: &DisplayPath) -> Option<Self> {
        match path.connector {
            Connector::DisplayPort => Some(Self::DisplayPort {
                takes_adapters: true,
            }),
            Connector::UsbC => Some(Self::DisplayPort {
                takes_adapters: false,
            }),
            Connector::Hdmi => Some(Self::Hdmi),
            Connector::Dvi => Some(Self::Dvi {
                dual_link: DUAL_LINK_DVI.contains(&path.connector_id),
            }),
            _ => None,
        }
    }
}

fn adapter_most_khz(described: Option<&[u8; ADAPTER_BYTES]>) -> u32 {
    described
        .filter(|bytes| {
            bytes.starts_with(ADAPTER_NAME)
                && bytes[ADAPTER_KIND] & ADAPTER_KIND_MASK == ADAPTER_KIND_2
        })
        .map_or(SINGLE_LINK_KHZ, |bytes| {
            let stated = u32::from(bytes[ADAPTER_CLOCK]) * ADAPTER_CLOCK_STEP_KHZ;
            stated.clamp(SINGLE_LINK_KHZ, ADAPTER_MOST_KHZ)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TmdsSink {
    sink: HdmiSink,
    signal: Signal,
    most_khz: u32,
}

impl TmdsSink {
    fn on(port: Port, sink: HdmiSink, adapter_khz: u32) -> Self {
        let (signal, most_khz) = match port {
            Port::Dvi { dual_link: true } => (Signal::Dvi, DUAL_LINK_KHZ),
            Port::Hdmi if sink.hdmi => (Signal::Hdmi, HDMI_MOST_KHZ),
            Port::DisplayPort { .. } if sink.hdmi => (Signal::Hdmi, adapter_khz),
            _ => (Signal::Dvi, SINGLE_LINK_KHZ),
        };
        Self {
            sink,
            signal,
            most_khz,
        }
    }

    fn carries(&self, timing: &Timing) -> bool {
        timing.clock_khz <= self.most_khz
            && (self.signal == Signal::Dvi || sink_takes(&self.sink, timing.clock_khz))
    }

    fn lanes(&self, timing: &Timing) -> u8 {
        match self.signal == Signal::Dvi && timing.clock_khz > SINGLE_LINK_KHZ {
            true => DUAL_LINK_LANES,
            false => SINGLE_LINK_LANES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Link {
    DisplayPort(Sink),
    Tmds(TmdsSink),
}

impl Link {
    fn signal(&self) -> Signal {
        match self {
            Self::DisplayPort(_) => Signal::DisplayPort,
            Self::Tmds(sink) => sink.signal,
        }
    }

    fn carries(&self, timing: &Timing) -> bool {
        match self {
            Self::DisplayPort(sink) => sink.rates_for(*timing).next().is_some(),
            Self::Tmds(sink) => sink.carries(timing),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Plan {
    source: Source,
    link: Link,
}

type FoundSink = (Link, [Option<Timing>; 2]);

/// One connector that can be lit beside the first screen.
#[derive(Debug)]
pub struct PortOutput<R: RegisterIo, M> {
    engine: DisplayEngine<R>,
    firmware: Arc<SharedFirmware<R, M>>,
    frames: Arc<FramePool>,
    slot: Option<u64>,
    clock: Option<SharedClock<R>>,
    index: usize,
    port: Port,
    wiring: Wiring,
    channel: u8,
    connector: u8,
    encoder: u8,
    pipes: (usize, usize),
    reference_hz: u32,
    firmware_pixel_hz: u32,
    plan: Option<Plan>,
    place: Option<Place>,
    rate: u8,
    lit_khz: u32,
    descrambled: bool,
    retry: RetryPause,
}

/// The pipe a lit output shows its frames through.
#[derive(Debug)]
pub struct PipeFlips<R: RegisterIo>(DisplayEngine<R>);

impl<R: RegisterIo + Send> LateEngine for PipeFlips<R> {
    fn flip(&mut self, address: u64) {
        self.0.flip(address);
    }

    fn flipped(&mut self) -> bool {
        self.0.flip_done()
    }
}

impl<R: RegisterIo + Clone, M: Mailbox> PortOutput<R, M> {
    fn ceiling_hz(&self, source: Source) -> u32 {
        self.firmware_pixel_hz.max(source.pixel_hz)
    }

    fn frame_holds(&self, timing: &Timing) -> bool {
        let pitch = timing.width.next_multiple_of(PITCH_ALIGNMENT_PIXELS);
        let bytes = u64::from(pitch * BYTES_PER_PIXEL) * u64::from(timing.height);
        bytes <= self.frames.frame_bytes
    }

    fn clocks_carry(&self, source: Source, timing: &Timing, pause: &mut dyn FnMut(u32)) -> bool {
        let ceiling_hz = self.ceiling_hz(source);
        match &self.clock {
            None => u64::from(timing.clock_khz) * 1000 <= u64::from(ceiling_hz),
            Some(clock) => clock.with(|clock| {
                clock.already_carries(ceiling_hz.div_ceil(1000));
                clock.carry(self.index, timing.clock_khz, pause)
            }),
        }
    }

    fn release_clocks(&self, pause: &mut dyn FnMut(u32)) {
        if let Some(clock) = &self.clock {
            clock.with(|clock| clock.release(self.index, pause));
        }
    }

    fn with_ddc<T>(
        &self,
        pause: &mut dyn FnMut(u32),
        use_it: impl FnOnce(&mut DdcLine<'_, R>) -> T,
    ) -> Option<T> {
        self.firmware.with(|_| {
            let mut polls = Polls(DDC_POLLS);
            let mut wait = Clocked {
                keep_waiting: &mut || polls.keep_waiting(),
                pause: &mut *pause,
            };
            let mut line = DdcLine::open(&self.engine, self.channel, &mut wait)?;
            Some(use_it(&mut line))
        })
    }

    fn read_tmds_sink(&self, pause: &mut dyn FnMut(u32)) -> Option<FoundSink> {
        self.with_ddc(pause, |line| {
            let mut block = [0u8; BLOCK_BYTES];
            if !line.read(EDID_TARGET, 0, &mut block) {
                return None;
            }
            let edid = Edid::parse(&block)?;
            let sink = sink_behind(&block, |extension| {
                line.read(EDID_TARGET, BLOCK_BYTES as u8, extension)
            });
            let mut described = [0u8; ADAPTER_BYTES];
            let answers = matches!(self.port, Port::DisplayPort { .. })
                && line.read(ADAPTER_TARGET, 0, &mut described);
            let adapter_khz = adapter_most_khz(answers.then_some(&described));
            let link = Link::Tmds(TmdsSink::on(self.port, sink, adapter_khz));
            Some((link, [vic_timing(sink.preferred_vic), edid.preferred]))
        })
        .flatten()
    }

    fn read_sink(&self, clock: &mut Clocked<'_>) -> Option<FoundSink> {
        if let Port::DisplayPort { takes_adapters } = self.port {
            let found = self.read_aux_sink(clock);
            if found.is_some() || !takes_adapters {
                return found;
            }
        }
        self.read_tmds_sink(&mut *clock.pause)
    }

    fn read_aux_sink(&self, clock: &mut Clocked<'_>) -> Option<FoundSink> {
        with_aux(&self.firmware, self.channel, clock, |aux| {
            let mut capabilities = [0u8; RECEIVER_BYTES];
            aux.read_dpcd(0, &mut capabilities).ok()?;
            let mut block = [0u8; BLOCK_BYTES];
            let edid = aux.read_edid(&mut block).ok();
            let preferred = edid
                .and_then(|()| Edid::parse(&block))
                .and_then(|edid| edid.preferred);
            let link = Link::DisplayPort(Sink::of(&capabilities));
            Some((link, [preferred, None]))
        })
        .flatten()
    }

    fn transmitter(&self, stream: usize, lanes: usize) -> Transmitter {
        Transmitter {
            phy: self.wiring.back_end as u8,
            hot_plug: self.wiring.hot_plug + 1,
            front_end: stream as u8,
            connector: self.connector,
            lanes: lanes as u8,
        }
    }

    fn send(&self, command: &Command, wait: &mut dyn Wait) -> Result<(), &'static str> {
        self.firmware.with(|FirmwareLink { dmcub, mailbox }| {
            let mailbox = mailbox
                .as_mut()
                .ok_or("the display microcontroller does not run")?;
            dmcub
                .send(mailbox, command, &mut || wait.keep_waiting())
                .map_err(DmcubError::description)
        })
    }

    fn wait_for_clocks(&self, place: Place, wait: &mut dyn Wait) -> Result<(), &'static str> {
        match self.engine.clocks_run(place, &mut || wait.keep_waiting()) {
            true => Ok(()),
            false => Err("the pipe's clocks did not start"),
        }
    }

    fn train(
        &mut self,
        sink: Sink,
        place: Place,
        timing: &Timing,
        clock: &mut Clocked<'_>,
    ) -> Result<u32, &'static str> {
        self.wait_for_clocks(place, clock)?;
        let transmitter = self.transmitter(place.stream, sink.lanes);
        let engine = &mut self.engine;
        let rate = with_aux(&self.firmware, self.channel, clock, |aux| {
            let _ = aux.write_dpcd(SINK_POWER, &[SINK_AWAKE]);
            sink.rates_for(*timing).find(|&rate| {
                amd_dp::train_dark(engine, aux, transmitter, rate, sink.lanes).is_ok()
            })
        })
        .flatten()
        .ok_or("the link could not be trained")?;
        self.rate = rate;
        Ok(amd_dp::rate_khz(rate))
    }

    fn start_tmds(
        &mut self,
        sink: TmdsSink,
        place: Place,
        timing: &Timing,
        clock: &mut Clocked<'_>,
    ) -> Result<(), &'static str> {
        let (mode, lanes) = (sink.signal.mode(), sink.lanes(timing));
        let pixel_clock = PixelClock {
            phy: self.wiring.back_end as u8,
            encoder: self.encoder,
            mode,
            generator: place.index as u8,
            khz: timing.clock_khz,
        };
        self.send(&set_pixel_clock(&pixel_clock), clock)?;
        self.wait_for_clocks(place, clock)?;
        self.engine.pass_phy_clock(self.wiring.back_end);
        let setup = stream_setup(place.stream as u8, mode, lanes, timing.clock_khz);
        self.send(&setup, clock)?;
        self.engine.send_tmds(place.stream, sink.signal, timing);
        if let Some(output) = self.engine.output.as_mut() {
            output.lanes = usize::from(lanes);
        }
        Ok(())
    }

    fn tell_sink_scrambling(&self, sink: HdmiSink, khz: u32, pause: &mut dyn FnMut(u32)) -> bool {
        if !sink.scdc {
            return !needs_scrambling(khz);
        }
        let told = self.with_ddc(pause, |line| {
            let mut write = |register, value| line.write(SCDC_ADDRESS, &[register, value]);
            match needs_scrambling(khz) {
                true => start_sink_scrambling(&mut write),
                false => {
                    let (register, value) = scdc_tmds_config(false);
                    let _ = write(register, value);
                    true
                }
            }
        });
        told.unwrap_or(!needs_scrambling(khz))
    }

    fn drive_tmds(
        &self,
        sink: TmdsSink,
        place: Place,
        timing: &Timing,
        clock: &mut Clocked<'_>,
    ) -> Result<(), &'static str> {
        let is_hdmi = sink.signal == Signal::Hdmi;
        if is_hdmi && !self.tell_sink_scrambling(sink.sink, timing.clock_khz, &mut *clock.pause) {
            return Err("the screen did not turn its descrambler on");
        }
        let transmitter = self.transmitter(place.stream, self.engine.lanes());
        let enable = TransmitterAction::Enable {
            mode: sink.signal.mode(),
            link_khz: timing.clock_khz,
        };
        self.send(&transmitter_control(&transmitter, enable), clock)?;
        if is_hdmi {
            self.engine.describe_picture(place.stream, timing);
        }
        Ok(())
    }

    fn light_opened(
        &mut self,
        (plan, place): (Plan, Place),
        timing: &Timing,
        (address, stride): (u64, u32),
        clock: &mut Clocked<'_>,
    ) -> Result<(), &'static str> {
        if !self.clocks_carry(plan.source, timing, &mut *clock.pause) {
            return Err("the display's clock could not be raised for the mode");
        }
        let link_khz = match plan.link {
            Link::DisplayPort(sink) => self.train(sink, place, timing, clock)?,
            Link::Tmds(sink) => {
                self.start_tmds(sink, place, timing, clock)?;
                0
            }
        };
        let ceiling_hz = self.ceiling_hz(plan.source);
        self.engine.fit_beside(
            place,
            (timing.width, timing.vertical_blank),
            link_khz,
            ceiling_hz.max(timing.clock_khz.saturating_mul(1000)),
        );
        let pitch = stride / BYTES_PER_PIXEL;
        self.engine
            .set_mode(timing, address, pitch, &mut || clock.keep_waiting())
            .map_err(Refusal::description)?;
        if let Link::Tmds(sink) = plan.link {
            self.drive_tmds(sink, place, timing, clock)?;
        }
        self.engine.unblank_beside(place);
        Ok(())
    }

    fn keep_trained(&mut self, place: Place, clock: &mut Clocked<'_>) {
        let lanes = self.engine.lanes();
        let holds = with_aux(&self.firmware, self.channel, clock, |aux| {
            let mut status = [0u8; 3];
            aux.read_dpcd(LANE_STATUS, &mut status).ok()?;
            Some(link_holds(&status, lanes, false))
        })
        .flatten();
        match holds {
            Some(true) => self.retry = RetryPause::default(),
            Some(false) if self.retry.is_over() => {
                let transmitter = self.transmitter(place.stream, lanes);
                let (engine, rate) = (&mut self.engine, self.rate);
                let _ = with_aux(&self.firmware, self.channel, clock, |aux| {
                    let _ = aux.write_dpcd(SINK_POWER, &[SINK_AWAKE]);
                    amd_dp::retrain(engine, aux, transmitter, rate, lanes)
                });
            }
            _ => {}
        }
    }

    fn keep_descrambled(&mut self, sink: HdmiSink, pause: &mut dyn FnMut(u32)) {
        let (register, wanted) = scdc_tmds_config(true);
        let held = self
            .with_ddc(pause, |line| {
                let mut held = [0u8];
                line.read(SCDC_ADDRESS, register, &mut held)
                    .then_some(held[0])
            })
            .flatten();
        match held.map(|held| held & wanted == wanted) {
            Some(true) => {
                self.descrambled = true;
                self.retry = RetryPause::default();
            }
            Some(false) if self.descrambled && self.retry.is_over() => {
                self.tell_sink_scrambling(sink, self.lit_khz, pause);
            }
            _ => {}
        }
    }

    fn stop_link(&self, place: Place) {
        let mut polls = Polls(DARKEN_POLLS);
        let signal = self.engine.signal;
        let transmitter = self.transmitter(place.stream, self.engine.lanes());
        let disable = TransmitterAction::Disable {
            mode: signal.mode(),
        };
        if signal != Signal::DisplayPort {
            let _ = self.send(&transmitter_control(&transmitter, disable), &mut polls);
            return;
        }
        let _ = self.engine.run_stream(false, &mut || polls.keep_waiting());
        let _ = with_aux(&self.firmware, self.channel, &mut polls, |aux| {
            let _ = aux.write_dpcd(SINK_POWER, &[SINK_ASLEEP]);
            let _ = aux.control(&transmitter, disable);
        });
    }
}

impl<R, M> LateOutput for PortOutput<R, M>
where
    R: RegisterIo + Clone + Send + Sync + 'static,
    M: Mailbox + Send + 'static,
{
    fn sink_present(&mut self) -> bool {
        self.engine.senses_sink(self.wiring.hot_plug)
            && self.firmware.with(|link| link.mailbox.is_some())
    }

    fn preferred_timing(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<Timing> {
        let (link, [first, second]) = self.read_sink(&mut Clocked {
            keep_waiting,
            pause: &mut *pause,
        })?;
        let source = self.engine.source(self.pipes.0, pause)?;
        self.plan = Some(Plan { source, link });
        let chosen = [
            first,
            second,
            Some(FULL_HD_60),
            Timing::reduced_blanking(1920, 1080, REFRESH_HZ),
            Some(HD_60),
            Timing::reduced_blanking(1280, 720, REFRESH_HZ),
        ]
        .into_iter()
        .flatten()
        .find(|timing| {
            self.frame_holds(timing)
                && link.carries(timing)
                && self.clocks_carry(source, timing, &mut *pause)
        });
        self.release_clocks(pause);
        chosen
    }

    fn light(
        &mut self,
        timing: &Timing,
        frame: (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Box<dyn LateEngine>, &'static str> {
        let plan = self.plan.ok_or("no sink was read")?;
        let place = self.engine.open_beside(
            plan.source,
            self.wiring,
            plan.link.signal(),
            self.pipes,
            self.reference_hz,
            keep_waiting,
        )?;
        self.place = Some(place);
        self.lit_khz = timing.clock_khz;
        let mut clock = Clocked {
            keep_waiting,
            pause,
        };
        if let Err(reason) = self.light_opened((plan, place), timing, frame, &mut clock) {
            self.darken(&mut *clock.pause);
            return Err(reason);
        }
        Ok(Box::new(PipeFlips(self.engine.clone())))
    }

    fn darken(&mut self, pause: &mut dyn FnMut(u32)) {
        if let Some(place) = self.place.take() {
            self.stop_link(place);
            let mut polls = Polls(DARKEN_POLLS);
            self.engine
                .close_beside(place, self.wiring, &mut || polls.keep_waiting());
            self.release_clocks(pause);
        }
        if let Some(slot) = self.slot.take() {
            self.frames.give_back(slot);
        }
        self.descrambled = false;
        self.retry = RetryPause::default();
    }

    fn keep_link(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        let (Some(place), Some(plan)) = (self.place, self.plan) else {
            return false;
        };
        match plan.link {
            Link::DisplayPort(_) => self.keep_trained(
                place,
                &mut Clocked {
                    keep_waiting,
                    pause,
                },
            ),
            Link::Tmds(sink) if sink.signal == Signal::Hdmi && needs_scrambling(self.lit_khz) => {
                self.keep_descrambled(sink.sink, pause);
            }
            Link::Tmds(_) => {}
        }
        false
    }

    fn light_ms(&self) -> u64 {
        LIGHT_MS
    }

    fn below_4_gib(&self) -> bool {
        false
    }

    fn stride_alignment(&self) -> u32 {
        PITCH_ALIGNMENT_PIXELS * BYTES_PER_PIXEL
    }

    fn frame_memory(&mut self, bytes: u64) -> FrameMemory {
        if bytes > self.frames.frame_bytes {
            return FrameMemory::Full;
        }
        self.slot = self.slot.or_else(|| self.frames.claim());
        self.slot.map_or(FrameMemory::Full, |slot| {
            FrameMemory::Own(self.frames.frames(slot))
        })
    }
}

/// The card's display block and what its connectors share.
#[derive(Debug)]
pub struct Board<'a, R: RegisterIo, M> {
    pub version: (u8, u8, u8),
    pub segments: Segments,
    pub paths: &'a [Option<DisplayPath>; MOST_PATHS],
    /// The back end the first screen is on, when that is known.
    pub first_back_end: Option<usize>,
    /// The first screen's pixel clock as the firmware set it, 0 when that is not known.
    pub firmware_pixel_hz: u32,
    pub firmware: Arc<SharedFirmware<R, M>>,
    /// The display's clocks, where they can be raised.
    pub clock: Option<SharedClock<R>>,
    pub frames: Arc<FramePool>,
}

fn kind_name(connector: Connector) -> &'static str {
    match connector {
        Connector::UsbC => "USB-C",
        Connector::EmbeddedDisplayPort | Connector::Lvds => "Built-in",
        Connector::Other(_) => "External",
        named => named.name(),
    }
}

fn streams_of(version: (u8, u8, u8)) -> usize {
    match version {
        (3, 0, _) => pipes_of(version),
        _ => 5,
    }
}

fn channel_of(path: &DisplayPath, pipes_segment: u32) -> Option<u8> {
    let by_register = path
        .data_register
        .and_then(|register| register.checked_sub(pipes_segment + DDC_1_DATA))
        .filter(|distance| distance % DDC_STRIDE == 0 && distance / DDC_STRIDE < MOST_CHANNELS)
        .map(|distance| (distance / DDC_STRIDE) as u8);
    by_register.or(path.data_line)
}

type Outputs<R, M> = Vec<(String, PortOutput<R, M>)>;

impl<R: RegisterIo + Clone, M: Mailbox> Board<'_, R, M> {
    fn numbered(&self) -> Vec<(String, DisplayPath)> {
        let mut names: Vec<(String, DisplayPath)> = Vec::new();
        for path in self.paths.iter().flatten() {
            let kind = kind_name(path.connector);
            let taken = names
                .iter()
                .filter(|(name, _)| name.starts_with(kind))
                .count();
            let name = match path.connector {
                Connector::EmbeddedDisplayPort | Connector::Lvds => String::from(kind),
                _ => format!("{kind} {}", taken + 1),
            };
            names.push((name, *path));
        }
        names
    }

    fn is_first(&self, engine: Option<&DisplayEngine<R>>, path: &DisplayPath) -> bool {
        match (path.phy(), self.first_back_end) {
            (Some(phy), Some(first)) => phy == first,
            (Some(phy), None) => engine.is_some_and(|engine| engine.back_end_runs(phy)),
            (None, _) => false,
        }
    }

    /// The first screen's name and whether it is the built-in panel, and the outputs it leaves
    /// free, each with its screen's name.
    pub fn outputs(&self, regs: &R) -> ((String, bool), Outputs<R, M>) {
        let engine = DisplayEngine::unlit(regs.clone(), self.version, self.segments);
        let mut first = (String::from("External 1"), false);
        let mut outputs = Vec::new();
        for (name, path) in self.numbered() {
            if self.is_first(engine.as_ref(), &path) {
                let built_in = kind_name(path.connector) == "Built-in";
                first = (name, built_in);
                continue;
            }
            if self.segments.blender == 0 || self.frames.screens == 0 {
                continue;
            }
            let (Some(port), Some(engine), Some(back_end), Some(hot_plug), Some(channel)) = (
                Port::of(&path),
                engine.clone(),
                path.phy(),
                path.hot_plug,
                channel_of(&path, self.segments.pipes),
            ) else {
                continue;
            };
            engine.watch_sink(hot_plug);
            let output = PortOutput {
                engine,
                firmware: Arc::clone(&self.firmware),
                frames: Arc::clone(&self.frames),
                slot: None,
                clock: self.clock.clone(),
                index: outputs.len(),
                port,
                wiring: Wiring { back_end, hot_plug },
                channel,
                connector: path.connector_id,
                encoder: (path.encoder & 0xff) as u8,
                pipes: (pipes_of(self.version), streams_of(self.version)),
                reference_hz: reference_hz(self.version),
                firmware_pixel_hz: self.firmware_pixel_hz,
                plan: None,
                place: None,
                rate: 0,
                lit_khz: 0,
                descrambled: false,
                retry: RetryPause::default(),
            };
            outputs.push((name, output));
        }
        (first, outputs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    struct NoMailbox;

    impl Mailbox for NoMailbox {
        fn write(&mut self, _: usize, _: &[u8]) {}
        fn read(&self, _: usize, out: &mut [u8]) {
            out.fill(0);
        }
    }

    fn path(connector: Connector, encoder: u16, hot_plug: u8) -> DisplayPath {
        DisplayPath {
            connector,
            connector_id: 0x13,
            encoder,
            device_tag: 0,
            hot_plug: Some(hot_plug),
            data_register: Some(0x34c0 + DDC_1_DATA + DDC_STRIDE * u32::from(hot_plug)),
            data_line: None,
        }
    }

    #[test]
    fn a_pool_keeps_whole_screens_and_the_memory_s_top() {
        assert_eq!(FramePool::bytes_of(KEPT_AT_TOP), 0);
        let small = SMALL_FRAME.next_multiple_of(SURFACE_ALIGNMENT);
        assert_eq!(FramePool::bytes_of(KEPT_AT_TOP + 2 * small), 2 * small);
        let large = LARGE_FRAME.next_multiple_of(SURFACE_ALIGNMENT);
        assert_eq!(FramePool::bytes_of(1 << 30), 6 * large);
    }

    #[test]
    fn a_pool_gives_each_screen_its_own_two_frames() {
        let pool = FramePool::new(1 << 30, 0x8000_0000, 0x1000);
        let (first, second) = (pool.claim().unwrap(), pool.claim().unwrap());
        assert_ne!(first, second);
        let [a, b] = pool.frames(first);
        assert_eq!(b.address - a.address, pool.frame_bytes);
        assert_eq!(
            pool.frames(second)[0].address - a.address,
            2 * pool.frame_bytes
        );
        pool.give_back(first);
        assert_eq!(pool.claim(), Some(first));
    }

    #[test]
    fn a_link_is_tried_from_the_sink_s_fastest_rate_down_to_what_carries_the_mode() {
        let mut capabilities = [0u8; RECEIVER_BYTES];
        capabilities[RECEIVER_RATE] = 0x14;
        capabilities[RECEIVER_LANES] = 0x84;
        let sink = Sink::of(&capabilities);
        assert_eq!((sink.fastest, sink.lanes), (0x14, 4));
        assert_eq!(
            sink.rates_for(FULL_HD_60).collect::<Vec<_>>(),
            [0x14, 0x0a, 0x06]
        );
        let one_lane = Sink { lanes: 1, ..sink };
        assert_eq!(one_lane.rates_for(FULL_HD_60).collect::<Vec<_>>(), [0x14]);
    }

    #[test]
    fn the_first_screen_s_link_is_known_only_while_it_holds_in_a_shape_we_train() {
        let held = [0x77, 0x77, 0x01];
        assert_eq!(trained_shape(&held, [0x14, 0x84]), Some((0x14, 4)));
        assert_eq!(
            trained_shape(&[0x77, 0, 0x01], [0x14, 0x82]),
            Some((0x14, 2))
        );
        assert_eq!(trained_shape(&[0x77, 0, 0x01], [0x14, 0x84]), None);
        assert_eq!(trained_shape(&held, [0, 0]), None);
        assert_eq!(trained_shape(&held, [0x09, 0x84]), None);
    }

    #[test]
    fn free_connectors_become_outputs_and_the_lit_one_names_the_screen() {
        let mut paths = [None; MOST_PATHS];
        paths[0] = Some(path(Connector::EmbeddedDisplayPort, 0x211e, 0));
        paths[1] = Some(path(Connector::UsbC, 0x221e, 1));
        paths[2] = Some(path(Connector::Hdmi, 0x2120, 2));
        paths[3] = Some(path(Connector::DisplayPort, 0x2220, 3));
        let regs = Arc::new(FakeRegs::default());
        let board = Board {
            version: (3, 1, 2),
            segments: Segments {
                clocks: 0xc0,
                pipes: 0x34c0,
                blender: 0x9000,
            },
            paths: &paths,
            first_back_end: Some(0),
            firmware_pixel_hz: 0,
            firmware: Arc::new(Shared::new(FirmwareLink {
                dmcub: Dmcub::new(Arc::clone(&regs), 0x34c0),
                mailbox: None::<NoMailbox>,
            })),
            clock: None,
            frames: Arc::new(FramePool::new(1 << 30, 0, 0)),
        };
        let (first, outputs) = board.outputs(&regs);
        assert_eq!(first, (String::from("Built-in"), true));
        let named: Vec<_> = outputs
            .iter()
            .map(|(name, output)| (name.as_str(), output.wiring.back_end, output.channel))
            .collect();
        assert_eq!(
            named,
            [("USB-C 1", 1, 1), ("HDMI 1", 2, 2), ("DisplayPort 1", 3, 3)]
        );
        let slots: Vec<_> = outputs.iter().map(|(_, output)| output.index).collect();
        assert_eq!(slots, [0, 1, 2]);
    }

    fn hdmi_sink(max_tmds_khz: u32, scdc: bool) -> HdmiSink {
        HdmiSink {
            max_tmds_khz: Some(max_tmds_khz),
            scdc,
            hdmi: true,
            ..HdmiSink::default()
        }
    }

    #[test]
    fn a_4k60_mode_needs_a_fast_source_and_a_sink_that_descrambles() {
        let uhd_60 = vic_timing(97).unwrap();
        let on = |port, sink| TmdsSink::on(port, sink, ADAPTER_MOST_KHZ);
        assert!(on(Port::Hdmi, hdmi_sink(600_000, true)).carries(&uhd_60));
        assert!(!on(Port::Hdmi, hdmi_sink(600_000, false)).carries(&uhd_60));
        assert!(!on(Port::Hdmi, hdmi_sink(300_000, true)).carries(&uhd_60));
        let adapted = Port::DisplayPort {
            takes_adapters: true,
        };
        assert!(!on(adapted, hdmi_sink(600_000, true)).carries(&uhd_60));
    }

    #[test]
    fn a_dvi_sink_takes_one_link_s_clock_or_two_on_a_dual_link_connector() {
        let wqhd = Timing::reduced_blanking(2560, 1440, REFRESH_HZ).unwrap();
        let single = TmdsSink::on(Port::Dvi { dual_link: false }, HdmiSink::default(), 0);
        assert!(!single.carries(&wqhd));
        assert!(single.carries(&FULL_HD_60));
        assert_eq!(single.lanes(&FULL_HD_60), SINGLE_LINK_LANES);
        let dual = TmdsSink::on(Port::Dvi { dual_link: true }, HdmiSink::default(), 0);
        assert!(dual.carries(&wqhd));
        assert_eq!(dual.lanes(&wqhd), DUAL_LINK_LANES);
        let on_hdmi = TmdsSink::on(Port::Hdmi, HdmiSink::default(), 0);
        assert_eq!(on_hdmi.signal, Signal::Dvi);
        assert!(!on_hdmi.carries(&wqhd));
    }

    #[test]
    fn an_adapter_says_its_clock_only_when_it_is_of_the_second_kind() {
        let mut described = [0u8; ADAPTER_BYTES];
        assert_eq!(adapter_most_khz(None), SINGLE_LINK_KHZ);
        described[..ADAPTER_NAME.len()].copy_from_slice(ADAPTER_NAME);
        described[ADAPTER_CLOCK] = 120;
        assert_eq!(adapter_most_khz(Some(&described)), SINGLE_LINK_KHZ);
        described[ADAPTER_KIND] = ADAPTER_KIND_2;
        assert_eq!(adapter_most_khz(Some(&described)), ADAPTER_MOST_KHZ);
        described[ADAPTER_CLOCK] = 90;
        assert_eq!(adapter_most_khz(Some(&described)), 225_000);
    }
}
