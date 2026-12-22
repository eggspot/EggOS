//! The outputs of AMD's DCN 3.x beside the first screen's (#236): one for every DisplayPort,
//! USB-C and Mini DisplayPort connector the video BIOS lists and the first screen leaves free.
//! Each senses its hot-plug pin, reads its sink over AUX through the display microcontroller once
//! that runs, and is lit on a pipe of its own (`super::amd_pipe`) from two frames in video
//! memory, at the sink's preferred mode when the display's clocks and the link carry it.

use super::amd_atom::{Connector, DisplayPath, MOST_PATHS};
use super::amd_dcn::{DisplayEngine, PITCH_ALIGNMENT_PIXELS, Refusal, SURFACE_ALIGNMENT};
use super::amd_dmcub::{Dmcub, Mailbox};
use super::amd_dmub_command::{Transmitter, TransmitterAction};
use super::amd_dp::{self, AuxChannel, Wait};
use super::amd_pipe::{Place, Segments, Source, Wiring, pipes_of, reference_hz};
use super::late_output::{FULL_HD_60, FrameMemory, LateEngine, LateOutput, OwnFrame};
use super::shared::Shared;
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
const SINK_POWER: u32 = 0x600;
const SINK_AWAKE: u8 = 1;
const SINK_ASLEEP: u8 = 2;
const DDC_1_DATA: u32 = 0x28d1;
const DDC_STRIDE: u32 = 4;
const MOST_CHANNELS: u32 = 6;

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

#[derive(Debug, Clone, Copy)]
struct Plan {
    source: Source,
    sink: Sink,
}

/// One connector that can be lit beside the first screen.
#[derive(Debug)]
pub struct PortOutput<R: RegisterIo, M> {
    engine: DisplayEngine<R>,
    firmware: Arc<SharedFirmware<R, M>>,
    frames: Arc<FramePool>,
    slot: Option<u64>,
    wiring: Wiring,
    channel: u8,
    connector: u8,
    pipes: (usize, usize),
    reference_hz: u32,
    firmware_pixel_hz: u32,
    plan: Option<Plan>,
    place: Option<Place>,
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

    fn fits(&self, timing: Timing, plan: Plan) -> bool {
        let pitch = timing.width.next_multiple_of(PITCH_ALIGNMENT_PIXELS);
        let bytes = u64::from(pitch * BYTES_PER_PIXEL) * u64::from(timing.height);
        let pixel_hz = u64::from(timing.clock_khz) * 1000;
        bytes <= self.frames.frame_bytes
            && pixel_hz <= u64::from(self.ceiling_hz(plan.source))
            && plan.sink.rates_for(timing).next().is_some()
    }

    fn read_sink(&self, clock: &mut Clocked<'_>) -> Option<(Sink, Option<Timing>)> {
        with_aux(&self.firmware, self.channel, clock, |aux| {
            let mut capabilities = [0u8; RECEIVER_BYTES];
            aux.read_dpcd(0, &mut capabilities).ok()?;
            let mut block = [0u8; BLOCK_BYTES];
            let edid = aux.read_edid(&mut block).ok();
            let preferred = edid
                .and_then(|()| Edid::parse(&block))
                .and_then(|edid| edid.preferred);
            Some((Sink::of(&capabilities), preferred))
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

    fn light_opened(
        &mut self,
        (plan, place): (Plan, Place),
        timing: &Timing,
        (address, stride): (u64, u32),
        clock: &mut Clocked<'_>,
    ) -> Result<(), &'static str> {
        if !self.engine.clocks_run(place, &mut || clock.keep_waiting()) {
            return Err("the pipe's clocks did not start");
        }
        let transmitter = self.transmitter(place.stream, plan.sink.lanes);
        let engine = &mut self.engine;
        let trained = with_aux(&self.firmware, self.channel, clock, |aux| {
            let _ = aux.write_dpcd(SINK_POWER, &[SINK_AWAKE]);
            plan.sink.rates_for(*timing).find(|&rate| {
                amd_dp::train_dark(engine, aux, transmitter, rate, plan.sink.lanes).is_ok()
            })
        })
        .flatten()
        .ok_or("the link could not be trained")?;
        let ceiling_hz = self.ceiling_hz(plan.source);
        self.engine.fit_beside(
            place,
            (timing.width, timing.vertical_blank),
            amd_dp::rate_khz(trained),
            ceiling_hz,
        );
        let pitch = stride / BYTES_PER_PIXEL;
        self.engine
            .set_mode(timing, address, pitch, &mut || clock.keep_waiting())
            .map_err(Refusal::description)?;
        self.engine.unblank_beside(place);
        Ok(())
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
        let (sink, preferred) = self.read_sink(&mut Clocked {
            keep_waiting,
            pause: &mut *pause,
        })?;
        let source = self.engine.source(self.pipes.0, pause)?;
        let plan = Plan { source, sink };
        self.plan = Some(plan);
        [
            preferred,
            Some(FULL_HD_60),
            Timing::reduced_blanking(1920, 1080, REFRESH_HZ),
            Timing::reduced_blanking(1280, 720, REFRESH_HZ),
        ]
        .into_iter()
        .flatten()
        .find(|&timing| self.fits(timing, plan))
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
            self.pipes,
            self.reference_hz,
            keep_waiting,
        )?;
        self.place = Some(place);
        let mut clock = Clocked {
            keep_waiting,
            pause,
        };
        if let Err(reason) = self.light_opened((plan, place), timing, frame, &mut clock) {
            self.darken();
            return Err(reason);
        }
        Ok(Box::new(PipeFlips(self.engine.clone())))
    }

    fn darken(&mut self) {
        let mut polls = Polls(DARKEN_POLLS);
        if let Some(place) = self.place.take() {
            let engine = &self.engine;
            let _ = engine.run_stream(false, &mut || polls.keep_waiting());
            let transmitter = self.transmitter(place.stream, self.engine.lanes());
            let _ = with_aux(&self.firmware, self.channel, &mut polls, |aux| {
                let _ = aux.write_dpcd(SINK_POWER, &[SINK_ASLEEP]);
                let _ = aux.control(&transmitter, TransmitterAction::Disable);
            });
            let mut polls = Polls(DARKEN_POLLS);
            self.engine
                .close_beside(place, self.wiring, &mut || polls.keep_waiting());
        }
        if let Some(slot) = self.slot.take() {
            self.frames.give_back(slot);
        }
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
            if !matches!(path.connector, Connector::DisplayPort | Connector::UsbC)
                || self.segments.blender == 0
                || self.frames.screens == 0
            {
                continue;
            }
            let (Some(engine), Some(back_end), Some(hot_plug), Some(channel)) = (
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
                wiring: Wiring { back_end, hot_plug },
                channel,
                connector: path.connector_id,
                pipes: (pipes_of(self.version), streams_of(self.version)),
                reference_hz: reference_hz(self.version),
                firmware_pixel_hz: self.firmware_pixel_hz,
                plan: None,
                place: None,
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
    fn free_displayport_connectors_become_outputs_and_the_lit_one_names_the_screen() {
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
            frames: Arc::new(FramePool::new(1 << 30, 0, 0)),
        };
        let (first, outputs) = board.outputs(&regs);
        assert_eq!(first, (String::from("Built-in"), true));
        let named: Vec<_> = outputs
            .iter()
            .map(|(name, output)| (name.as_str(), output.wiring.back_end, output.channel))
            .collect();
        assert_eq!(named, [("USB-C 1", 1, 1), ("DisplayPort 1", 3, 3)]);
    }
}
