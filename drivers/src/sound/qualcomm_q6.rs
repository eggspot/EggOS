//! Sound played by a Snapdragon's audio DSP (#238: the MSM8996), which owns the audio hardware
//! there. The application processor talks to the services of the DSP's firmware in APR
//! packets over an SMD channel: the core says when they are ready, AFE runs the port the sound
//! leaves through (the chip's HDMI transmitter, or an I2S port wired to an ADV7533 bridge),
//! ADM the device that mixes for that port, and ASM the stream, which plays periods of a
//! buffer both processors reach. Each command is answered before the next one goes out;
//! periods are queued without waiting and each comes back as played.

use super::PcmFormat;
use crate::device_tree::{Tree, cell, follow, is_compatible};
use crate::gpu::{adv7533, qualcomm_hdmi};
use crate::io::RegisterIo;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// The SMD channel of the DSP's audio services.
pub const CHANNEL: &[u8] = b"apr_audio_svc";
/// The device tree `compatible` string of the sound card whose links say which port plays.
pub const SOUND_CARD_COMPATIBLE: &[u8] = b"qcom,apq8096-sndcard";
/// The device tree `compatible` string of the clock controller the LPASS's votes go to.
pub const GCC_COMPATIBLE: &[u8] = b"qcom,gcc-msm8996";
/// The format the stream plays.
pub const FORMAT: PcmFormat = PcmFormat {
    rate: 48_000,
    channels: 2,
};
/// The bytes of one period, the most a single write plays.
pub const PERIOD_BYTES: usize = 2048;
/// The periods of the buffer.
pub const PERIODS: usize = 8;
/// The bytes of the buffer, which the DSP maps in whole 4 KiB pages.
pub const BUFFER_BYTES: usize = PERIODS * PERIOD_BYTES;

const PORTS_COMPATIBLE: &[u8] = b"qcom,q6afe-dais";
const STREAMS_COMPATIBLE: &[u8] = b"qcom,q6asm-dais";
const HDMI_LINK: u32 = 1;
const STREAM_ID_MASK: u32 = 0xf;
const SAMPLE_BITS: u16 = 16;

const LPASS_DOMAINS: [usize; 2] = [0x7d038, 0x7d034];
const LPASS_SMMU_CLOCKS: [usize; 2] = [0x7d010, 0x7d014];
const SOFTWARE_COLLAPSE: u32 = 1 << 0;
const POWERED_ON: u32 = 1 << 31;
const CLOCK_VOTE: u32 = 1 << 0;

const HEADER_BYTES: usize = 20;
const SEQUENCED_COMMAND: u16 = 2 << 8 | ((HEADER_BYTES as u16) / 4) << 4;
const DOMAIN_ADSP: u8 = 4;
const DOMAIN_APPS: u8 = 5;
const CORE: u8 = 3;
const AFE: u8 = 4;
const ASM: u8 = 7;
const ADM: u8 = 8;

const BASIC_RESULT: u32 = 0x0001_10e8;
const CORE_GET_STATE: u32 = 0x0001_290c;
const CORE_STATE: u32 = 0x0001_290d;
const AFE_PORT_SET_PARAMETER: u32 = 0x0001_00ef;
const AFE_SERVICE_SET_PARAMETER: u32 = 0x0001_00f3;
const AFE_PORT_START: u32 = 0x0001_00e5;
const AFE_PORT_STOP: u32 = 0x0001_00e6;
const AFE_AUDIO_INTERFACE: u32 = 0x0001_020c;
const AFE_I2S_FORMAT: u32 = 0x0001_020d;
const AFE_HDMI_FORMAT: u32 = 0x0001_0210;
const AFE_CLOCK_SET: u32 = 0x0001_028f;
const AFE_CLOCK: u32 = 0x0001_0290;
const ADM_DEVICE_OPEN: u32 = 0x0001_0326;
const ADM_DEVICE_CLOSE: u32 = 0x0001_0327;
const ADM_DEVICE_OPENED: u32 = 0x0001_0329;
const ADM_ROUTE: u32 = 0x0001_0325;
const ASM_MAP_MEMORY: u32 = 0x0001_0d92;
const ASM_MEMORY_MAPPED: u32 = 0x0001_0d93;
const ASM_OPEN_WRITE: u32 = 0x0001_0db3;
const ASM_FORMAT: u32 = 0x0001_0d98;
const ASM_RUN: u32 = 0x0001_0daa;
const ASM_WRITE: u32 = 0x0001_0dab;
const ASM_WRITE_DONE: u32 = 0x0001_0d99;
const ASM_CLOSE: u32 = 0x0001_0bcd;

const PARAMETER_VERSION: u32 = 1;
const WORD_SELECT_INTERNAL: u16 = 1;
const TWO_CHANNELS_ON_A_LINE: u16 = 1;
const CLOCK_UNCOUPLED: u16 = 1;
const PLAYBACK_PATH: u16 = 1;
const PLAYBACK_MATRIX: u32 = 0;
const NO_ENDPOINT: u16 = 0xffff;
const NO_PROCESSING_DEVICE: u32 = 0x0001_0312;
const NO_PROCESSING_STREAM: u32 = 0x0001_0c68;
const MULTI_CHANNEL_PCM: u32 = 0x0001_0da5;
const INVALID_DEVICE: u16 = 0xff;
const SHARED_MEMORY_POOL: u16 = 3;
const SESSION: u16 = 1;
const STREAM_PORT: u16 = SESSION << 8 | 1;
const FRONT_LEFT_THEN_RIGHT: [u8; 8] = [1, 2, 0, 0, 0, 0, 0, 0];

struct I2sPort {
    link: u32,
    afe: u16,
    bit_clock: u32,
    first_pin: Option<u32>,
}

const I2S_PORTS: [I2sPort; 5] = [
    I2sPort {
        link: 16,
        afe: 0x1000,
        bit_clock: 0x100,
        first_pin: Some(64),
    },
    I2sPort {
        link: 18,
        afe: 0x1002,
        bit_clock: 0x102,
        first_pin: Some(79),
    },
    I2sPort {
        link: 20,
        afe: 0x1004,
        bit_clock: 0x104,
        first_pin: Some(74),
    },
    I2sPort {
        link: 22,
        afe: 0x1006,
        bit_clock: 0x106,
        first_pin: Some(57),
    },
    I2sPort {
        link: 127,
        afe: 0x1016,
        bit_clock: 0x10b,
        first_pin: None,
    },
];
const HDMI_AFE_PORT: u16 = 0x100e;
const I2S_LINES: u32 = 4;

/// The TLMM function that hands a pin to its I2S port on the MSM8996.
pub const I2S_PIN_FUNCTION: u32 = 1;

/// The port the sound leaves the chip through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Port {
    /// The chip's own HDMI transmitter.
    Hdmi,
    /// I2S port `number` (0 is the primary one), its data on line `line`.
    I2s { number: usize, line: u32 },
}

impl Port {
    fn afe(self) -> u16 {
        match self {
            Self::Hdmi => HDMI_AFE_PORT,
            Self::I2s { number, .. } => I2S_PORTS[number].afe,
        }
    }

    /// The MSM8996's pins of an I2S port: its bit clock, word select and data line.
    pub fn i2s_pins(self) -> Option<[u32; 3]> {
        let Self::I2s { number, line } = self else {
            return None;
        };
        let first = I2S_PORTS[number].first_pin?;
        Some([first + 1, first + 2, first + 3 + line])
    }
}

fn children(tree: &dyn Tree, parent: usize) -> impl Iterator<Item = usize> + '_ {
    let inside = move |node: usize| {
        core::iter::successors(tree.parent(node), move |&above| tree.parent(above))
            .take_while(|&above| above >= parent)
            .any(|above| above == parent)
    };
    (parent + 1..)
        .take_while(move |&node| inside(node))
        .filter(move |&node| tree.parent(node) == Some(parent))
}

fn port_of_link(tree: &dyn Tree, link: usize) -> Option<Port> {
    let source = tree.property(tree.child(link, b"cpu")?, b"sound-dai")?;
    let ports = tree.with_phandle(cell(source, 0)?)?;
    let sink = follow(tree, tree.child(link, b"codec")?, b"sound-dai")?;
    let wanted = cell(source, 1)?;
    if !is_compatible(tree, ports, PORTS_COMPATIBLE) {
        return None;
    }
    if wanted == HDMI_LINK {
        return is_compatible(tree, sink, qualcomm_hdmi::COMPATIBLE).then_some(Port::Hdmi);
    }
    let number = I2S_PORTS.iter().position(|port| port.link == wanted)?;
    if !is_compatible(tree, sink, adv7533::COMPATIBLE) {
        return None;
    }
    let line = children(tree, ports)
        .find(|&port| {
            tree.property(port, b"reg")
                .and_then(|value| cell(value, 0))
                .is_some_and(|reg| reg == wanted)
        })
        .and_then(|port| cell(tree.property(port, b"qcom,sd-lines")?, 0))
        .unwrap_or(0);
    (line < I2S_LINES).then_some(Port::I2s { number, line })
}

/// The first port the sound card's links lead to an HDMI output this driver knows.
pub fn hdmi_port(tree: &dyn Tree) -> Option<Port> {
    let card = tree.compatible(SOUND_CARD_COMPATIBLE)?;
    children(tree, card).find_map(|link| port_of_link(tree, link))
}

/// The address the DSP reaches the buffer at `physical` by: the device tree's stream of the
/// LPASS's IOMMU goes above the 32 address bits.
pub fn dsp_address(tree: &dyn Tree, physical: u64) -> u64 {
    let stream = tree
        .compatible(STREAMS_COMPATIBLE)
        .and_then(|node| cell(tree.property(node, b"iommus")?, 1))
        .unwrap_or(0);
    physical | u64::from(stream & STREAM_ID_MASK) << 32
}

/// Votes the power domains and clocks of the LPASS's IOMMU on in the clock controller behind
/// `gcc`: whether the domains came up.
pub fn power_lpass_iommu<R: RegisterIo>(gcc: &R, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
    for domain in LPASS_DOMAINS {
        gcc.write32(domain, gcc.read32(domain) & !SOFTWARE_COLLAPSE);
        while gcc.read32(domain) & POWERED_ON == 0 {
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }
    for clock in LPASS_SMMU_CLOCKS {
        gcc.write32(clock, gcc.read32(clock) | CLOCK_VOTE);
    }
    true
}

#[derive(Default)]
struct Fields(Vec<u8>);

impl Fields {
    fn half(mut self, value: u16) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    fn word(mut self, value: u32) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    fn address(self, value: u64) -> Self {
        self.word(value as u32).word((value >> 32) as u32)
    }

    fn bytes(mut self, value: &[u8]) -> Self {
        self.0.extend_from_slice(value);
        self
    }
}

#[derive(Clone, Copy)]
struct Route {
    service: u8,
    from: u16,
    to: u16,
    token: u32,
}

impl Route {
    const fn service(service: u8) -> Self {
        Self {
            service,
            from: 0,
            to: 0,
            token: 0,
        }
    }
}

const TO_STREAM: Route = Route {
    service: ASM,
    from: STREAM_PORT,
    to: STREAM_PORT,
    token: SESSION as u32,
};

fn packet(route: Route, opcode: u32, payload: Fields) -> Vec<u8> {
    Fields::default()
        .half(SEQUENCED_COMMAND)
        .half((HEADER_BYTES + payload.0.len()) as u16)
        .bytes(&[route.service, DOMAIN_APPS])
        .half(route.from)
        .bytes(&[route.service, DOMAIN_ADSP])
        .half(route.to)
        .word(route.token)
        .word(opcode)
        .bytes(&payload.0)
        .0
}

fn half(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

struct Message<'a> {
    opcode: u32,
    payload: &'a [u8],
}

impl<'a> Message<'a> {
    fn parse(packet: &'a [u8]) -> Option<Self> {
        let header = usize::from(half(packet, 0)? >> 4 & 0xf) * 4;
        let size = usize::from(half(packet, 2)?);
        if header < HEADER_BYTES {
            return None;
        }
        Some(Self {
            opcode: word(packet, HEADER_BYTES - 4)?,
            payload: packet.get(header..size)?,
        })
    }

    fn word(&self, index: usize) -> Option<u32> {
        word(self.payload, index * 4)
    }

    fn result_of(&self, command: u32) -> Option<u32> {
        (self.opcode == BASIC_RESULT && self.word(0)? == command).then(|| self.word(1))?
    }
}

fn parameter(module: u32, parameter: u32, data: Fields) -> Fields {
    Fields::default()
        .word(module)
        .word(parameter)
        .half(data.0.len() as u16)
        .half(0)
        .bytes(&data.0)
}

/// A command of the setup or the teardown, answered before the next goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    AskCoreState,
    StartBitClock,
    SetPortFormat,
    StartPort,
    MapBuffer,
    OpenStream,
    OpenDevice,
    RouteStream,
    SetStreamFormat,
    RunStream,
    CloseStream,
    CloseDevice,
    StopPort,
    StopBitClock,
}

impl Step {
    const fn opcode(self) -> u32 {
        match self {
            Self::AskCoreState => CORE_GET_STATE,
            Self::StartBitClock | Self::StopBitClock => AFE_SERVICE_SET_PARAMETER,
            Self::SetPortFormat => AFE_PORT_SET_PARAMETER,
            Self::StartPort => AFE_PORT_START,
            Self::MapBuffer => ASM_MAP_MEMORY,
            Self::OpenStream => ASM_OPEN_WRITE,
            Self::OpenDevice => ADM_DEVICE_OPEN,
            Self::RouteStream => ADM_ROUTE,
            Self::SetStreamFormat => ASM_FORMAT,
            Self::RunStream => ASM_RUN,
            Self::CloseStream => ASM_CLOSE,
            Self::CloseDevice => ADM_DEVICE_CLOSE,
            Self::StopPort => AFE_PORT_STOP,
        }
    }

    const fn is_teardown(self) -> bool {
        matches!(
            self,
            Self::CloseStream | Self::CloseDevice | Self::StopPort | Self::StopBitClock
        )
    }

    /// What it means when the DSP refuses this command or leaves it unanswered.
    pub const fn failure(self) -> &'static str {
        match self {
            Self::AskCoreState => "the ADSP's audio services did not become ready",
            Self::StartBitClock | Self::StopBitClock => "the ADSP did not set the I2S bit clock",
            Self::SetPortFormat => "the ADSP refused the audio port's format",
            Self::StartPort | Self::StopPort => "the ADSP did not switch the audio port",
            Self::MapBuffer => "the ADSP did not map the sound buffer",
            Self::OpenStream | Self::CloseStream => "the ADSP did not open the sound stream",
            Self::OpenDevice | Self::CloseDevice => "the ADSP did not open the sound device",
            Self::RouteStream => "the ADSP did not route the sound stream",
            Self::SetStreamFormat => "the ADSP refused the sound stream's format",
            Self::RunStream => "the ADSP did not run the sound stream",
        }
    }
}

/// What a packet from the DSP meant for the playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing this playback waits for.
    Nothing,
    /// The step under way is done; the next command can go out.
    StepDone,
    /// The services are still starting: ask again.
    NotReady,
    /// The DSP refused the step under way.
    Refused(Step),
    /// A queued period was played or dropped, so its place is free.
    PeriodPlayed,
}

/// The playback of one stream through one port: the commands that set it up and take it down,
/// and the buffer's periods.
#[derive(Debug)]
pub struct Playback {
    port: Port,
    buffer: u64,
    steps: VecDeque<Step>,
    mapped: Option<u32>,
    device: Option<u16>,
    port_running: bool,
    stream_open: bool,
    filling: usize,
    filled: usize,
    in_flight: usize,
    sequence: u32,
}

impl Playback {
    /// A playback through `port` of the buffer of [`BUFFER_BYTES`] the DSP reaches at `buffer`.
    pub fn new(port: Port, buffer: u64) -> Self {
        Self {
            port,
            buffer,
            steps: VecDeque::new(),
            mapped: None,
            device: None,
            port_running: false,
            stream_open: false,
            filling: 0,
            filled: 0,
            in_flight: 0,
            sequence: 0,
        }
    }

    /// Forgets everything the DSP held, as after its restart.
    pub fn forget(&mut self) {
        *self = Self::new(self.port, self.buffer);
    }

    /// Queues the commands that start the playback.
    pub fn start(&mut self) {
        let on_i2s = matches!(self.port, Port::I2s { .. });
        let steps = [
            (Step::AskCoreState, true),
            (Step::StartBitClock, on_i2s),
            (Step::SetPortFormat, true),
            (Step::StartPort, true),
            (Step::MapBuffer, self.mapped.is_none()),
            (Step::OpenStream, true),
            (Step::OpenDevice, true),
            (Step::RouteStream, true),
            (Step::SetStreamFormat, true),
            (Step::RunStream, true),
        ];
        self.steps = needed(&steps);
        (self.filling, self.filled, self.in_flight) = (0, 0, 0);
    }

    /// Queues the commands that take down what was set up; the DSP keeps the buffer mapped.
    pub fn stop(&mut self) {
        let on_i2s = matches!(self.port, Port::I2s { .. });
        let steps = [
            (Step::CloseStream, self.stream_open),
            (Step::CloseDevice, self.device.is_some()),
            (Step::StopPort, self.port_running),
            (Step::StopBitClock, on_i2s && self.port_running),
        ];
        self.steps = needed(&steps);
    }

    /// The step under way.
    pub fn step(&self) -> Option<Step> {
        self.steps.front().copied()
    }

    fn afe_format(&self) -> Fields {
        let data = match self.port {
            Port::Hdmi => {
                let format = Fields::default()
                    .word(PARAMETER_VERSION)
                    .half(0)
                    .half(0)
                    .word(FORMAT.rate)
                    .half(SAMPLE_BITS)
                    .half(0);
                parameter(AFE_AUDIO_INTERFACE, AFE_HDMI_FORMAT, format)
            }
            Port::I2s { line, .. } => {
                let format = Fields::default()
                    .word(PARAMETER_VERSION)
                    .half(SAMPLE_BITS)
                    .half(line as u16 + 1)
                    .half(TWO_CHANNELS_ON_A_LINE)
                    .half(WORD_SELECT_INTERNAL)
                    .word(FORMAT.rate)
                    .half(0)
                    .half(0);
                parameter(AFE_AUDIO_INTERFACE, AFE_I2S_FORMAT, format)
            }
        };
        Fields::default()
            .half(self.port.afe())
            .half(data.0.len() as u16)
            .address(0)
            .word(0)
            .bytes(&data.0)
    }

    fn bit_clock(&self, enable: bool) -> Fields {
        let clock = match self.port {
            Port::Hdmi => 0,
            Port::I2s { number, .. } => I2S_PORTS[number].bit_clock,
        };
        let hertz = FORMAT.rate * u32::from(FORMAT.channels) * u32::from(SAMPLE_BITS);
        let data = Fields::default()
            .word(PARAMETER_VERSION)
            .word(clock)
            .word(hertz)
            .half(CLOCK_UNCOUPLED)
            .half(0)
            .word(u32::from(enable));
        let data = parameter(AFE_CLOCK_SET, AFE_CLOCK, data);
        Fields::default()
            .word(data.0.len() as u32)
            .address(0)
            .word(0)
            .bytes(&data.0)
    }

    fn to_device(&self) -> Route {
        Route {
            service: ADM,
            from: self.port.afe(),
            to: self.device.unwrap_or(self.port.afe()),
            token: u32::from(self.port.afe()) << 16,
        }
    }

    /// The command of the step under way.
    pub fn command(&self) -> Option<Vec<u8>> {
        let step = self.step()?;
        let port = || Fields::default().half(self.port.afe()).half(0);
        let (route, payload) = match step {
            Step::AskCoreState => (Route::service(CORE), Fields::default()),
            Step::StartBitClock => (Route::service(AFE), self.bit_clock(true)),
            Step::StopBitClock => (Route::service(AFE), self.bit_clock(false)),
            Step::SetPortFormat => (Route::service(AFE), self.afe_format()),
            Step::StartPort | Step::StopPort => (Route::service(AFE), port()),
            Step::MapBuffer => (
                Route {
                    token: u32::from(SESSION) << 8,
                    ..Route::service(ASM)
                },
                Fields::default()
                    .half(SHARED_MEMORY_POOL)
                    .half(1)
                    .word(0)
                    .address(self.buffer)
                    .word(BUFFER_BYTES as u32),
            ),
            Step::OpenStream => (
                TO_STREAM,
                Fields::default()
                    .word(0)
                    .half(0)
                    .half(SAMPLE_BITS)
                    .word(NO_PROCESSING_STREAM)
                    .word(MULTI_CHANNEL_PCM),
            ),
            Step::OpenDevice => (
                self.to_device(),
                Fields::default()
                    .half(0)
                    .half(PLAYBACK_PATH)
                    .half(self.port.afe())
                    .half(NO_ENDPOINT)
                    .word(NO_PROCESSING_DEVICE)
                    .half(FORMAT.channels.into())
                    .half(SAMPLE_BITS)
                    .word(FORMAT.rate)
                    .bytes(&FRONT_LEFT_THEN_RIGHT),
            ),
            Step::RouteStream => (
                Route::service(ADM),
                Fields::default()
                    .word(PLAYBACK_MATRIX)
                    .word(1)
                    .half(SESSION)
                    .half(1)
                    .half(self.device.unwrap_or(INVALID_DEVICE))
                    .half(0),
            ),
            Step::SetStreamFormat => {
                let format = Fields::default()
                    .half(FORMAT.channels.into())
                    .half(SAMPLE_BITS)
                    .word(FORMAT.rate)
                    .half(1)
                    .half(0)
                    .bytes(&FRONT_LEFT_THEN_RIGHT);
                let size = format.0.len() as u32;
                (TO_STREAM, Fields::default().word(size).bytes(&format.0))
            }
            Step::RunStream => (TO_STREAM, Fields::default().word(0).address(0)),
            Step::CloseStream => (TO_STREAM, Fields::default()),
            Step::CloseDevice => (self.to_device(), Fields::default()),
        };
        Some(packet(route, step.opcode(), payload))
    }

    fn finish(&mut self, step: Step) -> Outcome {
        match step {
            Step::StartPort => self.port_running = true,
            Step::StopPort => self.port_running = false,
            Step::OpenStream => self.stream_open = true,
            Step::CloseStream => self.stream_open = false,
            Step::CloseDevice => self.device = None,
            _ => {}
        }
        self.steps.pop_front();
        Outcome::StepDone
    }

    /// Goes on past the step under way when the DSP left it unanswered: `false` when the setup
    /// can't do without it.
    pub fn skip_unanswered(&mut self) -> bool {
        match self.step() {
            Some(step) if step.is_teardown() => {
                self.finish(step);
                true
            }
            _ => false,
        }
    }

    fn answered(&mut self, step: Step, message: &Message<'_>) -> Outcome {
        if let Some(status) = message.result_of(step.opcode()) {
            let real_answer_follows = matches!(step, Step::MapBuffer | Step::OpenDevice);
            return match status {
                _ if step == Step::AskCoreState || step.is_teardown() => self.finish(step),
                0 if real_answer_follows => Outcome::Nothing,
                0 => self.finish(step),
                _ => Outcome::Refused(step),
            };
        }
        match (step, message.opcode) {
            (Step::AskCoreState, CORE_STATE) => match message.word(0) {
                Some(0) | None => Outcome::NotReady,
                Some(_) => self.finish(step),
            },
            (Step::MapBuffer, ASM_MEMORY_MAPPED) => {
                self.mapped = message.word(0);
                self.finish(step)
            }
            (Step::OpenDevice, ADM_DEVICE_OPENED) => {
                let device = half(message.payload, 4).filter(|&device| device != INVALID_DEVICE);
                match (message.word(0), device) {
                    (Some(0), Some(device)) => {
                        self.device = Some(device);
                        self.finish(step)
                    }
                    _ => Outcome::Refused(step),
                }
            }
            _ => Outcome::Nothing,
        }
    }

    /// Takes a packet the DSP sent.
    pub fn on_packet(&mut self, packet: &[u8]) -> Outcome {
        let Some(message) = Message::parse(packet) else {
            return Outcome::Nothing;
        };
        let refused_write = message
            .result_of(ASM_WRITE)
            .is_some_and(|status| status != 0);
        if message.opcode == ASM_WRITE_DONE || refused_write {
            self.in_flight = self.in_flight.saturating_sub(1);
            return Outcome::PeriodPlayed;
        }
        match self.step() {
            Some(step) => self.answered(step, &message),
            None => Outcome::Nothing,
        }
    }

    /// Whether the stream runs and takes samples.
    pub fn is_running(&self) -> bool {
        self.steps.is_empty() && self.stream_open
    }

    /// Where in the buffer the next samples go and how many bytes fit there, 0 while every
    /// period waits to be played.
    pub fn space(&self) -> (usize, usize) {
        let at = self.filling * PERIOD_BYTES + self.filled;
        match self.is_running() && self.in_flight < PERIODS {
            true => (at, PERIOD_BYTES - self.filled),
            false => (at, 0),
        }
    }

    /// Notes that `bytes` samples were put where [`Self::space`] said.
    pub fn fill(&mut self, bytes: usize) {
        self.filled = (self.filled + bytes).min(PERIOD_BYTES);
    }

    /// The command that plays the period being filled, when it is full, or holds samples and
    /// fewer than `enough` periods wait before it. Call [`Self::written`] once it was sent.
    pub fn next_write(&self, enough: usize) -> Option<Vec<u8>> {
        let due = self.filled == PERIOD_BYTES || self.filled > 0 && self.in_flight < enough;
        if !self.is_running() || !due {
            return None;
        }
        let payload = Fields::default()
            .address(self.buffer + (self.filling * PERIOD_BYTES) as u64)
            .word(self.mapped?)
            .word(self.filled as u32)
            .word(self.sequence)
            .address(0)
            .word(0);
        let route = Route {
            token: self.filling as u32,
            ..TO_STREAM
        };
        Some(packet(route, ASM_WRITE, payload))
    }

    /// Notes that the command [`Self::next_write`] gave went out.
    pub fn written(&mut self) {
        self.filling = (self.filling + 1) % PERIODS;
        self.filled = 0;
        self.in_flight += 1;
        self.sequence = self.sequence.wrapping_add(1);
    }
}

fn needed(steps: &[(Step, bool)]) -> VecDeque<Step> {
    steps
        .iter()
        .filter(|(_, needed)| *needed)
        .map(|&(step, _)| step)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_tree::fake::{FakeNode, FakeTree, cells};
    use crate::io::fake::FakeRegs;

    const BUFFER: u64 = 0x1_8000_0000;

    fn reply(opcode: u32, words: &[u32]) -> Vec<u8> {
        let payload = words
            .iter()
            .fold(Fields::default(), |fields, &value| fields.word(value));
        packet(Route::service(ASM), opcode, payload)
    }

    fn answer(playback: &mut Playback) -> Outcome {
        let step = playback.step().unwrap();
        let packet = match step {
            Step::AskCoreState => reply(CORE_STATE, &[1]),
            Step::MapBuffer => reply(ASM_MEMORY_MAPPED, &[0x77]),
            Step::OpenDevice => reply(ADM_DEVICE_OPENED, &[0, 3]),
            _ => reply(BASIC_RESULT, &[step.opcode(), 0]),
        };
        playback.on_packet(&packet)
    }

    fn running(port: Port) -> (Playback, Vec<Step>) {
        let mut playback = Playback::new(port, BUFFER);
        playback.start();
        let mut steps = Vec::new();
        while let Some(step) = playback.step() {
            steps.push(step);
            assert_eq!(answer(&mut playback), Outcome::StepDone);
        }
        (playback, steps)
    }

    fn node(
        name: &'static [u8],
        parent: Option<usize>,
        phandle: Option<u32>,
        properties: Vec<(&'static [u8], Vec<u8>)>,
    ) -> FakeNode {
        FakeNode {
            parent,
            name,
            phandle,
            registers: None,
            properties,
        }
    }

    fn board(link: u32, sink: &'static [u8]) -> FakeTree {
        let mut tree = FakeTree::default();
        let compatible = |name: &[u8]| (b"compatible".as_slice(), name.to_vec());
        tree.add(node(b"", None, None, Vec::new()));
        let ports = tree.add(node(
            b"dais",
            Some(0),
            Some(1),
            Vec::from([compatible(PORTS_COMPATIBLE)]),
        ));
        tree.add(node(
            b"dai@16",
            Some(ports),
            None,
            Vec::from([
                (b"reg".as_slice(), cells(&[22])),
                (b"qcom,sd-lines".as_slice(), cells(&[1])),
            ]),
        ));
        tree.add(node(
            b"sink",
            Some(0),
            Some(2),
            Vec::from([compatible(sink)]),
        ));
        let card = tree.add(node(
            b"sound",
            Some(0),
            None,
            Vec::from([compatible(SOUND_CARD_COMPATIBLE)]),
        ));
        for (source, target) in [(6, 9), (link, 2)] {
            let dai_link = tree.add(node(b"dai-link", Some(card), None, Vec::new()));
            tree.add(node(
                b"cpu",
                Some(dai_link),
                None,
                Vec::from([(b"sound-dai".as_slice(), cells(&[1, source]))]),
            ));
            tree.add(node(
                b"codec",
                Some(dai_link),
                None,
                Vec::from([(b"sound-dai".as_slice(), cells(&[target, 0]))]),
            ));
        }
        tree
    }

    #[test]
    fn the_sound_card_names_the_hdmi_port_or_the_i2s_port_of_a_bridge() {
        assert_eq!(
            hdmi_port(&board(HDMI_LINK, qualcomm_hdmi::COMPATIBLE)),
            Some(Port::Hdmi)
        );
        let bridge = hdmi_port(&board(22, adv7533::COMPATIBLE)).unwrap();
        assert_eq!(bridge, Port::I2s { number: 3, line: 1 });
        assert_eq!(bridge.i2s_pins(), Some([58, 59, 61]));
        assert_eq!(hdmi_port(&board(22, b"some,codec")), None);
    }

    #[test]
    fn the_port_starts_before_the_stream_and_only_i2s_needs_a_bit_clock() {
        let (playback, steps) = running(Port::Hdmi);
        assert!(playback.is_running());
        assert!(!steps.contains(&Step::StartBitClock));
        let place = |step| steps.iter().position(|&taken| taken == step);
        assert!(place(Step::StartPort) < place(Step::OpenStream));
        assert!(place(Step::OpenDevice) < place(Step::RouteStream));
        let (_, steps) = running(Port::I2s { number: 3, line: 0 });
        assert_eq!(steps[1], Step::StartBitClock);
    }

    #[test]
    fn a_command_carries_the_apr_header_and_the_port() {
        let mut playback = Playback::new(Port::Hdmi, BUFFER);
        playback.start();
        answer(&mut playback);
        assert_eq!(playback.step(), Some(Step::SetPortFormat));
        let command = playback.command().unwrap();
        assert_eq!(half(&command, 0), Some(0x250));
        assert_eq!(half(&command, 2), Some(command.len() as u16));
        assert_eq!(&command[4..6], &[AFE, DOMAIN_APPS]);
        assert_eq!(&command[8..10], &[AFE, DOMAIN_ADSP]);
        assert_eq!(word(&command, 16), Some(AFE_PORT_SET_PARAMETER));
        assert_eq!(half(&command, 20), Some(HDMI_AFE_PORT));
        assert_eq!(half(&command, 22), Some(12 + 16));
        assert_eq!(word(&command, 36), Some(AFE_AUDIO_INTERFACE));
        assert_eq!(word(&command, 40), Some(AFE_HDMI_FORMAT));
        assert_eq!(word(&command, 56), Some(48_000));
    }

    #[test]
    fn services_still_starting_are_asked_again_and_a_refusal_names_its_step() {
        let mut playback = Playback::new(Port::Hdmi, BUFFER);
        playback.start();
        assert_eq!(
            playback.on_packet(&reply(CORE_STATE, &[0])),
            Outcome::NotReady
        );
        assert_eq!(playback.step(), Some(Step::AskCoreState));
        answer(&mut playback);
        assert_eq!(
            playback.on_packet(&reply(BASIC_RESULT, &[AFE_PORT_SET_PARAMETER, 1])),
            Outcome::Refused(Step::SetPortFormat)
        );
        assert!(!playback.skip_unanswered());
    }

    #[test]
    fn full_periods_are_played_in_turn_and_a_short_one_only_when_few_wait() {
        let (mut playback, _) = running(Port::Hdmi);
        assert_eq!(playback.space(), (0, PERIOD_BYTES));
        assert_eq!(playback.next_write(1), None);
        for period in 0..PERIODS {
            assert_eq!(playback.space(), (period * PERIOD_BYTES, PERIOD_BYTES));
            playback.fill(PERIOD_BYTES);
            let write = playback.next_write(0).unwrap();
            assert_eq!(word(&write, 12), Some(period as u32));
            assert_eq!(
                word(&write, 20),
                Some(0x8000_0000 + (period * PERIOD_BYTES) as u32)
            );
            assert_eq!(word(&write, 24), Some(1));
            assert_eq!(word(&write, 28), Some(0x77));
            assert_eq!(word(&write, 32), Some(PERIOD_BYTES as u32));
            playback.written();
        }
        assert_eq!(playback.space().1, 0);
        for _ in 0..PERIODS - 1 {
            let played = playback.on_packet(&reply(ASM_WRITE_DONE, &[0, 1, 0x77, 0]));
            assert_eq!(played, Outcome::PeriodPlayed);
        }
        playback.fill(400);
        assert_eq!(playback.next_write(1), None);
        let short = playback.next_write(2).unwrap();
        assert_eq!(word(&short, 32), Some(400));
    }

    #[test]
    fn stopping_closes_what_was_opened_and_keeps_the_buffer_mapped() {
        let (mut playback, _) = running(Port::Hdmi);
        playback.stop();
        assert!(!playback.is_running());
        assert_eq!(playback.space().1, 0);
        let mut steps = Vec::new();
        while let Some(step) = playback.step() {
            steps.push(step);
            assert!(playback.skip_unanswered());
        }
        assert_eq!(
            steps,
            [Step::CloseStream, Step::CloseDevice, Step::StopPort]
        );
        playback.start();
        assert!(!playback.steps.contains(&Step::MapBuffer));
        playback.forget();
        playback.start();
        assert!(playback.steps.contains(&Step::MapBuffer));
    }

    #[test]
    fn the_iommu_s_domains_come_up_before_its_clocks_are_voted() {
        let regs = FakeRegs::default();
        for domain in LPASS_DOMAINS {
            regs.script_reads(domain, &[SOFTWARE_COLLAPSE, 0, POWERED_ON]);
        }
        assert!(power_lpass_iommu(&regs, &mut || true));
        assert_eq!(
            regs.writes(),
            [(0x7d038, 0), (0x7d034, 0), (0x7d010, 1), (0x7d014, 1)]
        );
        assert!(!power_lpass_iommu(&FakeRegs::default(), &mut || false));
    }
}
