//! A further pipe of AMD's DCN 3.x beside the one the firmware lit (#236): its power domains,
//! hub, DPP, blender, output processor and timing generator brought up from the lit pipe's own
//! settings, its share of the return buffer, a stream encoder and a back end of its own, and all
//! of it given back when the screen goes. The mode itself is [`DisplayEngine::set_mode`]'s.

use super::amd_dcn::{
    ADDRESS_HIGH_MASK, CURSOR_CONTROL, DIG_BE_CNTL, DIG_BE_EN_CNTL, DIG_ENABLE,
    DIG_FRONT_END_CONTROL, DP_DTO_ENABLE, DP_DTO_MODULO, DP_DTO_PHASE, DP_STREAM_CONTROL,
    DPP_CURSOR_CONTROL, DPP_STRIDE, DisplayEngine, FLIP_CONTROL, FLIP_PENDING, FLIP_TYPE_IMMEDIATE,
    FRONT_END_MASK, FRONT_END_MASK_SHIFT, Generation, HOT_PLUG_SHIFT, HUBP_STRIDE, LitOutput,
    MASTER_ENABLE, MASTER_ENABLED, OTG_CONTROL, OTG_H_TOTAL, OTG_STRIDE, OTG_V_TOTAL,
    PIXEL_RATE_CONTROL, PRIMARY_ADDRESS, PRIMARY_ADDRESS_HIGH, SOURCE_SELECT_MASK, STREAM_ENABLE,
    STREAM_RUNNING, STREAM_STRIDE, TIMING_MASK, VTG_STRIDE,
};
use super::amd_dmub_command::{MODE_DISPLAY_PORT, MODE_DVI, MODE_HDMI};
use crate::io::RegisterIo;

const HUBP_CONTROL: u32 = 0x05f3;
const HUBP_CLOCK: u32 = 0x05f4;
const HUB_SETTINGS: [core::ops::RangeInclusive<u32>; 9] = [
    0x05e5..=0x05e7,
    0x05f1..=0x05f2,
    0x05f5..=0x05f5,
    0x0607..=0x0609,
    0x061a..=0x061a,
    0x0629..=0x0636,
    0x0643..=0x065e,
    0x0663..=0x0668,
    0x066c..=0x066c,
];
const DPP_CONTROL: u32 = 0x0cc5;
const DPP_SETTINGS: [core::ops::RangeInclusive<u32>; 5] = [
    0x0ccf..=0x0cdb,
    0x0cdd..=0x0cee,
    0x0cfb..=0x0d0a,
    0x0d0c..=0x0d15,
    0x0d19..=0x0d19,
];
const COLOR_CONTROL: u32 = 0x0d20;
const OUTPUT_SETTINGS: [core::ops::RangeInclusive<u32>; 2] = [0x183c..=0x1847, 0x1849..=0x1849];
const TEST_PATTERN_CONTROL: u32 = 0x1854;
const OUTPUT_BUFFER: u32 = 0x1884;
const OUTPUT_PIPE_CONTROL: u32 = 0x188c;
const OUTPUT_STRIDE: u32 = 0x5a;
const COMBINER_SOURCE: u32 = 0x1acb;
const COMBINER_FORMAT: u32 = 0x1acc;
const COMBINER_BYTES: u32 = 0x1acd;
const COMBINER_CLOCK: u32 = 0x1acf;
const COMBINER_MEMORY: u32 = 0x1ad0;
const COMBINER_STRIDE: u32 = 0x10;
const OTG_H_DIVIDER: u32 = 0x1b2e;
const OTG_V_TOTAL_CONTROL: u32 = 0x1b33;
pub(super) const OTG_INTERLACE: u32 = 0x1b44;
const OTG_FRAME_COUNT: u32 = 0x1b4c;
pub(super) const OTG_DOUBLE_BUFFER: u32 = 0x1b5b;
pub(super) const OTG_UPDATE_MODE: u32 = 0x1b85;
const OTG_CLOCK: u32 = 0x1b86;
const OTG_STARTUP: u32 = 0x1b87;
const OTG_UPDATE: u32 = 0x1b88;
const OTG_READY: u32 = 0x1b89;
pub(super) const OTG_UPDATE_LOCK: u32 = 0x1b8b;
pub(super) const DIG_FIFO_CONTROL: u32 = 0x2091;
const DP_PIXEL_FORMAT: u32 = 0x2109;
const DP_COLORIMETRY: u32 = 0x210a;
const DP_STEER_FIFO: u32 = 0x210d;
const DP_MISC: u32 = 0x210e;
const DP_VIDEO_TIMING: u32 = 0x2110;
const DP_VIDEO_N: u32 = 0x2111;
const DP_VIDEO_M: u32 = 0x2112;
const DP_FRAMING: u32 = 0x2113;
const DP_SECONDARY: u32 = 0x212b;
const HOT_PLUG_STATUS: u32 = 0x1f14;
const HOT_PLUG_CONTROL: u32 = 0x1f16;
const HOT_PLUG_STRIDE: u32 = 8;
const FRONT_CLOCK_35: u32 = 0x2094;
const FRONT_ENABLE_35: u32 = 0x2095;
const BACK_CLOCK_35: u32 = 0x20bb;
pub(super) const DPP_CLOCK_RATE: u32 = 0x0099;
const DPP_CLOCK_CONTROL: u32 = 0x00b6;
const SYMBOL_CLOCK: u32 = 0x00a0;
const PIXEL_RATE_DIVIDERS: u32 = 0x006f;

/// A DPP clock rate that is the whole of the DPPs' common clock.
pub(super) const DPP_CLOCK_FULL: u32 = 0x00ff_00ff;
const HUB_BLANK: u32 = 1;
const HUB_IDLE: u32 = 1 << 1;
const HUB_GENERATOR_SHIFT: u32 = 4;
const HUB_GENERATOR_MASK: u32 = 0xf;
const HUB_UNBOUNDED: u32 = 1 << 10;
const HUB_CARRIED: u32 = 0x0300_f300;
const CLOCK_ENABLE: u32 = 1;
const DPP_CLOCK_ENABLE: u32 = 1 << 4;
const COLOR_BYPASS: u32 = 1;
const NOTHING: u32 = 0xf;
const BUFFER_WIDTH_MASK: u32 = 0x3fff;
const COMBINER_ONE_SOURCE: u32 = 0x00ff_f000;
const COMBINER_CLOCK_ON: u32 = 1 << 2;
const COMBINER_CLOCK_WANTED: u32 = 0x3;
const GENERATOR_CLOCK_ON: u32 = 1 << 8;
const GENERATOR_CLOCK_WANTED: u32 = 0x3;
const STARTUP_MASK: u32 = 0x3ff;
const VTG_ENABLE: u32 = 1 << 31;
const DTO_SOURCE_MASK: u32 = 0x3 << 12;
const DTO_SOURCE_DP: u32 = 1 << 12;
const DOMAIN_CONTROL: u32 = 0x0080;
const DOMAIN_GATED: u32 = 1 << 8;
const DOMAIN_STATE: u32 = 0x3 << 30;
const FRAME_COUNT_MASK: u32 = 0x00ff_ffff;
const EIGHT_BITS_A_COLOR: u32 = 1 << 24;
const COLORIMETRY_SRGB_8: u32 = 0x20 << 24;
const FRAMING_ENHANCED: u32 = 1 << 28;
const FRAMING_BLANK_START: u32 = 0x2000;
const VIDEO_N: u32 = 0x8000;
const VIDEO_AUTO: u32 = 1 << 8;
const VIDEO_N_MULTIPLY: u32 = 0x3 << 10;
const FRONT_START: u32 = 1 << 10;
const FRONT_CLOCK_ON: u32 = 1 << 24;
const FIFO_ENABLE: u32 = 1;
const FIFO_RESET: u32 = 1 << 1;
const FIFO_LEVEL_MASK: u32 = 0x1f << 2;
const FIFO_HALF_FULL: u32 = 7 << 2;
const FIFO_RESET_DONE: u32 = 1 << 20;
const DIG_MODE_SHIFT: u32 = 16;
const DIG_MODE_MASK: u32 = 0x7 << DIG_MODE_SHIFT;
const H_DIVIDER_MASK: u32 = 0x3;
const CLOCK_35_MODE_MASK: u32 = 0x7;
const CLOCK_35_ENABLE: u32 = 1 << 4;
const HOT_PLUG_SENSE: u32 = 1 << 1;
const HOT_PLUG_ENABLE: u32 = 1 << 28;
const BUFFER_SHARE_MASK: u32 = 0x1f;
const BUFFER_CURRENT_SHIFT: u32 = 8;
const WANTED_SHARE: u32 = 3;
const LEAST_SHARE: u32 = 2;
const FRAME_MEASURE_US: u32 = 250_000;
const MEASURES_A_SECOND: u32 = 4;
const COMMON_REFRESH_HZ: [u32; 12] = [24, 30, 48, 50, 60, 75, 90, 100, 120, 144, 165, 240];

/// The register segments (dwords) the pipes' blocks count from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segments {
    pub clocks: u32,
    pub pipes: u32,
    pub blender: u32,
}

/// The lit pipe a further one starts from: its hub, its timing generator and its pixel clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub pipe: usize,
    pub generator: usize,
    pub pixel_hz: u32,
}

/// What a further pipe took: the hub, DPP, blender, output processor and generator of one index,
/// a stream encoder, and shares of the return buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub index: usize,
    pub stream: usize,
    pub shares: u32,
}

/// The board's wiring of a further output: its PHY (which is its back end) and hot-plug pin
/// (from 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wiring {
    pub back_end: usize,
    pub hot_plug: u8,
}

/// What a stream encoder sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    DisplayPort,
    Dvi,
    Hdmi,
}

impl Signal {
    /// Its encoder mode, as the DIG blocks and the video BIOS number it.
    pub fn mode(self) -> u8 {
        match self {
            Self::DisplayPort => MODE_DISPLAY_PORT,
            Self::Dvi => MODE_DVI,
            Self::Hdmi => MODE_HDMI,
        }
    }
}

/// How many whole pipes the display block of `version` has.
pub fn pipes_of(version: (u8, u8, u8)) -> usize {
    match version {
        (3, 0, 0) => 6,
        (3, 0, 2) => 5,
        (3, 0, 3) => 2,
        _ => 4,
    }
}

/// The DisplayPort DTO's reference clock of `version`, in hertz, when no lit pipe shows it.
pub fn reference_hz(version: (u8, u8, u8)) -> u32 {
    match version {
        (3, 0, 1) | (3, 1 | 5, _) => 600_000_000,
        (3, 2, _) => 716_666_000,
        _ => 730_000_000,
    }
}

impl Generation {
    fn request_control(self) -> u32 {
        match self {
            Self::Dcn2 | Self::Dcn30 => 0x00b2,
            Self::Dcn31 => 0x0093,
            Self::Dcn314 | Self::Dcn32 => 0x0095,
            Self::Dcn35 => 0x00a0,
        }
    }

    fn buffer_share(self) -> Option<u32> {
        match self {
            Self::Dcn2 | Self::Dcn30 => None,
            Self::Dcn31 => Some(0x04cc),
            Self::Dcn314 | Self::Dcn32 | Self::Dcn35 => Some(0x04bb),
        }
    }

    fn blender_stride(self) -> u32 {
        match self {
            Self::Dcn32 | Self::Dcn35 => 0x15,
            _ => 0x20,
        }
    }

    fn blender_settings(self) -> core::ops::RangeInclusive<u32> {
        match self {
            Self::Dcn32 | Self::Dcn35 => 6..=9,
            _ => 6..=8,
        }
    }

    fn blender_output(self) -> u32 {
        match self {
            Self::Dcn32 | Self::Dcn35 => 0x03d8,
            _ => 0x0580,
        }
    }

    fn divides_pixel_rate(self) -> bool {
        matches!(self, Self::Dcn314 | Self::Dcn32 | Self::Dcn35)
    }
}

fn refresh_near(frames_a_second: u32) -> u32 {
    COMMON_REFRESH_HZ
        .into_iter()
        .min_by_key(|refresh| refresh.abs_diff(frames_a_second))
        .unwrap_or(frames_a_second)
}

impl<R: RegisterIo> DisplayEngine<R> {
    fn update_at(&self, place: u32, stride: u32, index: usize, clear: u32, set: u32) {
        let value = self.read_at(place, stride, index);
        self.write_at(place, stride, index, value & !clear | set);
    }

    fn copy_settings(
        &self,
        ranges: &[core::ops::RangeInclusive<u32>],
        stride: u32,
        (from, to): (usize, usize),
    ) {
        for place in ranges.iter().cloned().flatten() {
            self.write_at(place, stride, to, self.read_at(place, stride, from));
        }
    }

    fn blender_offset(&self, place: u32, index: usize) -> usize {
        let from = self.blender_segment_base + index as u32 * self.generation.blender_stride();
        (from + place) as usize * 4
    }

    fn blender_output_offset(&self, index: usize) -> usize {
        let place = self.generation.blender_output() + 4 * index as u32;
        (self.blender_segment_base + place) as usize * 4
    }

    fn clock_register(&self, place: u32) -> usize {
        (self.clock_segment_base + place) as usize * 4
    }

    fn update_clock(&self, place: u32, clear: u32, set: u32) {
        let at = self.clock_register(place);
        self.regs.write32(at, self.regs.read32(at) & !clear | set);
    }

    /// Whether the hot-plug pin `pin` senses a sink.
    pub fn senses_sink(&self, pin: u8) -> bool {
        let status = self.read_at(HOT_PLUG_STATUS, HOT_PLUG_STRIDE, usize::from(pin));
        status & HOT_PLUG_SENSE != 0
    }

    /// Lets the hot-plug pin `pin` sense.
    pub fn watch_sink(&self, pin: u8) {
        self.update_at(
            HOT_PLUG_CONTROL,
            HOT_PLUG_STRIDE,
            usize::from(pin),
            0,
            HOT_PLUG_ENABLE,
        );
    }

    /// Whether the back end `back_end` drives its PHY.
    pub fn back_end_runs(&self, back_end: usize) -> bool {
        self.read_at(DIG_BE_EN_CNTL, STREAM_STRIDE, back_end) & DIG_ENABLE != 0
    }

    /// The first pipe, of `pipes`, that shows a surface, and its pixel clock: the DisplayPort
    /// DTO's, or for any other output what its frame count says over a pause.
    pub fn source(&self, pipes: usize, pause: &mut dyn FnMut(u32)) -> Option<Source> {
        let pipe = (0..pipes).find(|&pipe| {
            let address = self.read_at(PRIMARY_ADDRESS, HUBP_STRIDE, pipe)
                | self.read_at(PRIMARY_ADDRESS_HIGH, HUBP_STRIDE, pipe) & ADDRESS_HIGH_MASK;
            let control = self.read_at(HUBP_CONTROL, HUBP_STRIDE, pipe);
            address != 0 && control & HUB_BLANK == 0
        })?;
        let control = self.read_at(HUBP_CONTROL, HUBP_STRIDE, pipe);
        let generator = (control >> HUB_GENERATOR_SHIFT & HUB_GENERATOR_MASK) as usize;
        let pixel_hz = match self.read_clock(PIXEL_RATE_CONTROL, generator) & DP_DTO_ENABLE != 0 {
            true => self.read_clock(DP_DTO_PHASE, generator),
            false => self.measured_pixel_hz(generator, pause),
        };
        (pixel_hz != 0).then_some(Source {
            pipe,
            generator,
            pixel_hz,
        })
    }

    fn measured_pixel_hz(&self, generator: usize, pause: &mut dyn FnMut(u32)) -> u32 {
        let read = |place| self.read_at(place, OTG_STRIDE, generator);
        let before = read(OTG_FRAME_COUNT);
        pause(FRAME_MEASURE_US);
        let frames = read(OTG_FRAME_COUNT).wrapping_sub(before) & FRAME_COUNT_MASK;
        if frames == 0 {
            return 0;
        }
        let total = |place| (read(place) & TIMING_MASK) + 1;
        total(OTG_H_TOTAL)
            .saturating_mul(total(OTG_V_TOTAL))
            .saturating_mul(refresh_near(frames * MEASURES_A_SECOND))
    }

    fn free_index(&self, source: Source, pipes: usize) -> Option<usize> {
        let shown_by = self
            .regs
            .read32(self.blender_output_offset(source.generator))
            & NOTHING;
        (0..pipes).find(|&index| {
            let control = self.read_at(HUBP_CONTROL, HUBP_STRIDE, index);
            let address = self.read_at(PRIMARY_ADDRESS, HUBP_STRIDE, index);
            index != source.pipe
                && index != source.generator
                && index as u32 != shown_by
                && self.read_at(OTG_CONTROL, OTG_STRIDE, index) & MASTER_ENABLE == 0
                && (address == 0 || control & HUB_BLANK != 0)
        })
    }

    fn free_stream(&self, wanted: usize, streams: usize) -> Option<usize> {
        let fed = (0..streams)
            .filter(|&back_end| self.back_end_runs(back_end))
            .fold(0, |fed, back_end| {
                fed | self.read_at(DIG_BE_CNTL, STREAM_STRIDE, back_end) >> FRONT_END_MASK_SHIFT
                    & FRONT_END_MASK
            });
        let free = |&stream: &usize| {
            fed & 1 << stream == 0
                && self.read_at(DP_STREAM_CONTROL, STREAM_STRIDE, stream) & STREAM_ENABLE == 0
        };
        [wanted]
            .into_iter()
            .chain(0..streams)
            .filter(|&stream| stream < streams)
            .find(free)
    }

    fn power_domain(&self, index: usize, on: bool, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let domains = match self.generation {
            Generation::Dcn2 | Generation::Dcn30 => [2 * index, 2 * index + 1],
            _ => [index, index],
        };
        let request = self.generation.request_control();
        let asked = self.read_at(request, 0, 0);
        self.write_at(request, 0, 0, asked | CLOCK_ENABLE);
        let mut switched = true;
        for domain in domains {
            let gate = if on { 0 } else { DOMAIN_GATED };
            self.update_at(DOMAIN_CONTROL, 2, domain, DOMAIN_GATED, gate);
            while on && self.read_at(DOMAIN_CONTROL + 1, 2, domain) & DOMAIN_STATE != 0 {
                if !keep_waiting() {
                    switched = false;
                    break;
                }
                core::hint::spin_loop();
            }
        }
        self.write_at(request, 0, 0, asked);
        switched
    }

    fn take_shares(
        &self,
        source: Source,
        index: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<u32> {
        let Some(shares) = self.generation.buffer_share() else {
            return Some(0);
        };
        self.update_at(HUBP_CONTROL, HUBP_STRIDE, source.pipe, HUB_UNBOUNDED, 0);
        let pool = shares - 1;
        let pooled = self.read_at(pool, 1, 0) & BUFFER_SHARE_MASK;
        let taken = pooled.min(WANTED_SHARE);
        if taken < LEAST_SHARE {
            return None;
        }
        let settled = |place, at, wanted, keep_waiting: &mut dyn FnMut() -> bool| {
            self.update_at(place, 1, at, BUFFER_SHARE_MASK, wanted);
            while self.read_at(place, 1, at) >> BUFFER_CURRENT_SHIFT & BUFFER_SHARE_MASK != wanted {
                if !keep_waiting() {
                    return false;
                }
                core::hint::spin_loop();
            }
            true
        };
        if !settled(pool, 0, pooled - taken, keep_waiting) {
            self.update_at(pool, 1, 0, BUFFER_SHARE_MASK, pooled);
            return None;
        }
        self.update_at(shares, 1, index, BUFFER_SHARE_MASK, taken);
        Some(taken)
    }

    fn give_shares_back(&self, place: Place) {
        if let Some(shares) = self.generation.buffer_share()
            && place.shares > 0
        {
            self.update_at(shares, 1, place.index, BUFFER_SHARE_MASK, 0);
            let pooled = self.read_at(shares - 1, 1, 0) & BUFFER_SHARE_MASK;
            self.update_at(shares - 1, 1, 0, BUFFER_SHARE_MASK, pooled + place.shares);
        }
    }

    /// Brings up a free pipe beside `source`, dark, and wires it to the output at `wiring`, which
    /// sends `signal`; this engine then drives it. `reference_hz` clocks a DisplayPort output's
    /// DTO when the source's shows none.
    pub fn open_beside(
        &mut self,
        source: Source,
        wiring: Wiring,
        signal: Signal,
        (pipes, streams): (usize, usize),
        reference_hz: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<Place, &'static str> {
        let index = self.free_index(source, pipes).ok_or("no pipe is free")?;
        let stream = self
            .free_stream(wiring.back_end, streams)
            .ok_or("no stream encoder is free")?;
        if !self.power_domain(index, true, keep_waiting) {
            return Err("the pipe's power did not come on");
        }
        let Some(shares) = self.take_shares(source, index, keep_waiting) else {
            let _ = self.power_domain(index, false, keep_waiting);
            return Err("no room in the display's buffer");
        };
        self.pipe = index;
        self.signal = signal;
        self.open_hub(source, index);
        self.open_blender(source, index);
        self.open_output(source, index);
        self.open_generator(source, index, reference_hz);
        self.open_encoder(index, stream, wiring);
        self.output = Some(LitOutput {
            timing_generator: index,
            stream,
            link_pixel_hz: source.pixel_hz,
            back_end: wiring.back_end,
            hot_plug: wiring.hot_plug,
            embedded: false,
            lanes: 4,
        });
        self.pixel_hz = source.pixel_hz;
        self.link_capacity_hz = None;
        Ok(Place {
            index,
            stream,
            shares,
        })
    }

    fn open_hub(&self, source: Source, index: usize) {
        self.write_at(HUBP_CLOCK, HUBP_STRIDE, index, CLOCK_ENABLE);
        let lit = self.read_at(HUBP_CONTROL, HUBP_STRIDE, source.pipe);
        let control = lit & HUB_CARRIED | HUB_BLANK | (index as u32) << HUB_GENERATOR_SHIFT;
        self.write_at(HUBP_CONTROL, HUBP_STRIDE, index, control);
        let both = (source.pipe, index);
        self.copy_settings(&HUB_SETTINGS, HUBP_STRIDE, both);
        let flip = self.read_at(FLIP_CONTROL, HUBP_STRIDE, source.pipe);
        let latched = flip & !(FLIP_TYPE_IMMEDIATE | FLIP_PENDING);
        self.write_at(FLIP_CONTROL, HUBP_STRIDE, index, latched);
        self.write_at(CURSOR_CONTROL, HUBP_STRIDE, index, 0);
        let rate = |pipe: usize| self.clock_register(DPP_CLOCK_RATE + pipe as u32);
        self.regs.write32(rate(index), DPP_CLOCK_FULL);
        let enables = self.regs.read32(self.clock_register(DPP_CLOCK_CONTROL));
        let enabled = enables >> (4 * source.pipe) & 0x3;
        self.update_clock(
            DPP_CLOCK_CONTROL,
            0x3 << (4 * index),
            enabled << (4 * index),
        );
        let lit = self.read_at(DPP_CONTROL, DPP_STRIDE, source.pipe);
        self.write_at(DPP_CONTROL, DPP_STRIDE, index, lit | DPP_CLOCK_ENABLE);
        self.copy_settings(&DPP_SETTINGS, DPP_STRIDE, both);
        self.write_at(DPP_CURSOR_CONTROL, DPP_STRIDE, index, 0);
        self.write_at(COLOR_CONTROL, DPP_STRIDE, index, COLOR_BYPASS);
    }

    fn open_blender(&self, source: Source, index: usize) {
        let read = |at| self.regs.read32(at);
        let shown = read(self.blender_output_offset(source.generator));
        let lit = (shown & NOTHING) as usize;
        let write = |place, value| self.regs.write32(self.blender_offset(place, index), value);
        write(0, index as u32);
        write(1, NOTHING);
        write(2, index as u32);
        write(3, read(self.blender_offset(3, lit)));
        write(4, 0);
        write(5, index as u32);
        for place in self.generation.blender_settings() {
            write(place, read(self.blender_offset(place, lit)));
        }
        self.regs.write32(
            self.blender_output_offset(index),
            shown & !NOTHING | index as u32,
        );
    }

    fn open_output(&self, source: Source, index: usize) {
        self.write_at(OUTPUT_PIPE_CONTROL, OUTPUT_STRIDE, index, CLOCK_ENABLE);
        self.copy_settings(&OUTPUT_SETTINGS, OUTPUT_STRIDE, (source.generator, index));
        self.write_at(TEST_PATTERN_CONTROL, OUTPUT_STRIDE, index, 0);
    }

    fn open_generator(&self, source: Source, index: usize, reference_hz: u32) {
        let lit = source.generator;
        let combiner = |place| self.read_at(place, COMBINER_STRIDE, lit);
        let write = |place, value| self.write_at(place, COMBINER_STRIDE, index, value);
        write(COMBINER_SOURCE, COMBINER_ONE_SOURCE | (index as u32) << 8);
        write(COMBINER_FORMAT, combiner(COMBINER_FORMAT));
        write(COMBINER_BYTES, combiner(COMBINER_BYTES));
        write(COMBINER_MEMORY, 0);
        write(COMBINER_CLOCK, COMBINER_CLOCK_WANTED);
        let write = |place, value| self.write_at(place, OTG_STRIDE, index, value);
        write(OTG_CLOCK, GENERATOR_CLOCK_WANTED);
        for place in [
            OTG_H_DIVIDER,
            OTG_DOUBLE_BUFFER,
            OTG_UPDATE_MODE,
            OTG_STARTUP,
            OTG_UPDATE,
            OTG_READY,
        ] {
            write(place, self.read_at(place, OTG_STRIDE, lit));
        }
        write(OTG_V_TOTAL_CONTROL, 0);
        write(OTG_INTERLACE, 0);
        write(OTG_UPDATE_LOCK, 0);
        let control = self.read_at(OTG_CONTROL, OTG_STRIDE, lit);
        write(OTG_CONTROL, control & !(MASTER_ENABLE | MASTER_ENABLED));
        let timer = self.generation.vertical_timer();
        self.write_at(timer, VTG_STRIDE, index, VTG_ENABLE);
        if self.generation.divides_pixel_rate() {
            let shift = 3 * index as u32;
            self.update_clock(PIXEL_RATE_DIVIDERS, 0x7 << shift, 0x6 << shift);
        }
        let rate = self.read_clock(PIXEL_RATE_CONTROL, index) & !(DTO_SOURCE_MASK | DP_DTO_ENABLE);
        let rate_at = self.clock_offset(PIXEL_RATE_CONTROL, index);
        if self.signal != Signal::DisplayPort {
            self.update_at(OTG_H_DIVIDER, OTG_STRIDE, index, H_DIVIDER_MASK, 0);
            self.regs.write32(rate_at, rate);
            return;
        }
        let modulo = match self.read_clock(PIXEL_RATE_CONTROL, lit) & DP_DTO_ENABLE != 0 {
            true => self.read_clock(DP_DTO_MODULO, lit),
            false => reference_hz,
        };
        self.regs
            .write32(self.clock_offset(DP_DTO_MODULO, index), modulo);
        let from_dto = match self.generation {
            Generation::Dcn2 | Generation::Dcn30 => DP_DTO_ENABLE,
            _ => DP_DTO_ENABLE | DTO_SOURCE_DP,
        };
        self.regs.write32(rate_at, rate | from_dto);
    }

    fn open_encoder(&self, index: usize, stream: usize, wiring: Wiring) {
        let write = |place, value| self.write_at(place, STREAM_STRIDE, stream, value);
        let mode = u32::from(self.signal.mode());
        let back_mode = match self.generation {
            Generation::Dcn35 => 0,
            _ => mode << DIG_MODE_SHIFT,
        };
        if self.generation == Generation::Dcn35 {
            write(FRONT_CLOCK_35, CLOCK_35_ENABLE | mode);
            write(FRONT_ENABLE_35, CLOCK_ENABLE);
            self.update_at(
                BACK_CLOCK_35,
                STREAM_STRIDE,
                wiring.back_end,
                CLOCK_35_MODE_MASK,
                CLOCK_35_ENABLE | mode,
            );
            let clock = SYMBOL_CLOCK + wiring.back_end as u32;
            self.update_clock(
                clock,
                0x7 << 5,
                CLOCK_ENABLE | (wiring.back_end as u32) << 5,
            );
            let clock = SYMBOL_CLOCK + stream as u32;
            self.update_clock(clock, 0x7 << 8, 1 << 4 | (wiring.back_end as u32) << 8);
        }
        self.update_at(
            DIG_FRONT_END_CONTROL,
            STREAM_STRIDE,
            stream,
            SOURCE_SELECT_MASK,
            index as u32,
        );
        let hot_plug = u32::from(wiring.hot_plug) << HOT_PLUG_SHIFT;
        let front = 1 << (stream as u32 + FRONT_END_MASK_SHIFT);
        let back = |place, value| self.write_at(place, STREAM_STRIDE, wiring.back_end, value);
        let kept = self.read_at(DIG_BE_CNTL, STREAM_STRIDE, wiring.back_end)
            & !(DIG_MODE_MASK | FRONT_END_MASK << FRONT_END_MASK_SHIFT | 0x7 << HOT_PLUG_SHIFT);
        back(DIG_BE_CNTL, kept | front | hot_plug | back_mode);
        back(DIG_BE_EN_CNTL, DIG_ENABLE);
        if self.signal == Signal::DisplayPort {
            write(DP_PIXEL_FORMAT, EIGHT_BITS_A_COLOR);
            write(DP_COLORIMETRY, COLORIMETRY_SRGB_8);
            write(DP_MISC, 0);
            write(DP_SECONDARY, 0);
            back(DP_FRAMING, FRAMING_ENHANCED | FRAMING_BLANK_START);
        }
    }

    /// Fits the opened pipe to a screen `width` pixels wide with `blank` blank lines, and readies
    /// its stream for a DisplayPort link at `link_khz` (any other signal ignores it) and modes up
    /// to `ceiling_hz`; call it before [`Self::set_mode`].
    pub fn fit_beside(
        &mut self,
        place: Place,
        (width, blank): (u32, u32),
        link_khz: u32,
        ceiling_hz: u32,
    ) {
        self.update_at(
            OUTPUT_BUFFER,
            OUTPUT_STRIDE,
            place.index,
            BUFFER_WIDTH_MASK,
            width,
        );
        let startup = self.read_at(OTG_STARTUP, OTG_STRIDE, place.index) & STARTUP_MASK;
        let fitting = startup.min(blank.saturating_sub(1));
        self.write_at(OTG_STARTUP, OTG_STRIDE, place.index, fitting);
        self.fresh_link_khz = Some(link_khz);
        if let Some(output) = self.output.as_mut() {
            output.link_pixel_hz = ceiling_hz;
        }
    }

    /// Shows the pipe's surface once its generator runs.
    pub fn unblank_beside(&self, place: Place) {
        self.update_at(HUBP_CONTROL, HUBP_STRIDE, place.index, HUB_BLANK, 0);
    }

    /// Whether the opened pipe's generator and combiner have their clocks.
    pub fn clocks_run(&self, place: Place, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let generator = (OTG_CLOCK, OTG_STRIDE, place.index);
        let combiner = (COMBINER_CLOCK, COMBINER_STRIDE, place.index);
        self.wait_for(generator, GENERATOR_CLOCK_ON, true, keep_waiting)
            .and_then(|()| self.wait_for(combiner, COMBINER_CLOCK_ON, true, keep_waiting))
            .is_ok()
    }

    /// Primes a DisplayPort stream that never ran, once its generator does, before the stream is
    /// enabled: the clock ratio M over N and the steering FIFO.
    pub(super) fn prime_stream(&self, stream: usize, (pixel_hz, link_khz): (u32, u32)) {
        let read = |place| self.read_at(place, STREAM_STRIDE, stream);
        let write = |place, value| self.write_at(place, STREAM_STRIDE, stream, value);
        let timing = read(DP_VIDEO_TIMING) & !(VIDEO_AUTO | VIDEO_N_MULTIPLY);
        write(DP_VIDEO_TIMING, timing);
        write(DP_VIDEO_N, VIDEO_N);
        let ratio = u64::from(VIDEO_N) * u64::from(pixel_hz / 1000) / u64::from(link_khz.max(1));
        write(DP_VIDEO_M, ratio as u32);
        write(DP_VIDEO_TIMING, timing | VIDEO_AUTO);
        let steer = read(DP_STEER_FIFO);
        write(DP_STEER_FIFO, steer | FIFO_ENABLE);
        let _ = read(DP_STEER_FIFO);
        write(DP_STEER_FIFO, steer & !FIFO_ENABLE);
    }

    /// Starts the FIFO between the pixel and the link clock of a stream that never ran, once its
    /// generator does.
    pub(super) fn prime_fifo(&self, stream: usize, keep_waiting: &mut dyn FnMut() -> bool) {
        let read = |place| self.read_at(place, STREAM_STRIDE, stream);
        let write = |place, value| self.write_at(place, STREAM_STRIDE, stream, value);
        let front = (DIG_FRONT_END_CONTROL, STREAM_STRIDE, stream);
        if !self.generation.divides_pixel_rate() {
            let control = read(DIG_FRONT_END_CONTROL);
            write(DIG_FRONT_END_CONTROL, control | FRONT_START);
            let _ = read(DIG_FRONT_END_CONTROL);
            write(DIG_FRONT_END_CONTROL, control & !FRONT_START);
            return;
        }
        if self.generation != Generation::Dcn35 {
            let _ = self.wait_for(front, FRONT_CLOCK_ON, true, keep_waiting);
        }
        let fifo = (DIG_FIFO_CONTROL, STREAM_STRIDE, stream);
        let level = read(DIG_FIFO_CONTROL) & !(FIFO_LEVEL_MASK | FIFO_RESET) | FIFO_HALF_FULL;
        write(DIG_FIFO_CONTROL, level | FIFO_RESET);
        let _ = self.wait_for(fifo, FIFO_RESET_DONE, true, keep_waiting);
        write(DIG_FIFO_CONTROL, level);
        let _ = self.wait_for(fifo, FIFO_RESET_DONE, false, keep_waiting);
        write(DIG_FIFO_CONTROL, level | FIFO_ENABLE);
    }

    /// Stops the pipe at `place` and gives its blocks back; the PHY is already off.
    pub fn close_beside(
        &mut self,
        place: Place,
        wiring: Wiring,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) {
        let index = place.index;
        let stream = (DP_STREAM_CONTROL, STREAM_STRIDE, place.stream);
        self.update_at(
            DP_STREAM_CONTROL,
            STREAM_STRIDE,
            place.stream,
            STREAM_ENABLE,
            0,
        );
        let _ = self.wait_for(stream, STREAM_RUNNING, false, keep_waiting);
        self.update_at(HUBP_CONTROL, HUBP_STRIDE, index, 0, HUB_BLANK);
        let hub = (HUBP_CONTROL, HUBP_STRIDE, index);
        let _ = self.wait_for(hub, HUB_IDLE, true, keep_waiting);
        self.update_at(OTG_CONTROL, OTG_STRIDE, index, MASTER_ENABLE, 0);
        let generator = (OTG_CONTROL, OTG_STRIDE, index);
        let _ = self.wait_for(generator, MASTER_ENABLED, false, keep_waiting);
        let timer = self.generation.vertical_timer();
        self.update_at(timer, VTG_STRIDE, index, VTG_ENABLE, 0);
        self.write_at(DIG_BE_EN_CNTL, STREAM_STRIDE, wiring.back_end, 0);
        let fronts = FRONT_END_MASK << FRONT_END_MASK_SHIFT;
        self.update_at(DIG_BE_CNTL, STREAM_STRIDE, wiring.back_end, fronts, 0);
        if self.generation.divides_pixel_rate() {
            self.update_at(
                DIG_FIFO_CONTROL,
                STREAM_STRIDE,
                place.stream,
                FIFO_ENABLE,
                0,
            );
        }
        self.regs
            .write32(self.blender_output_offset(index), NOTHING);
        self.regs.write32(self.blender_offset(0, index), NOTHING);
        self.regs.write32(self.blender_offset(2, index), NOTHING);
        self.write_at(OUTPUT_PIPE_CONTROL, OUTPUT_STRIDE, index, 0);
        self.write_at(COMBINER_CLOCK, COMBINER_STRIDE, index, 0);
        self.write_at(OTG_CLOCK, OTG_STRIDE, index, 0);
        self.regs
            .write32(self.clock_offset(PIXEL_RATE_CONTROL, index), 0);
        self.write_at(PRIMARY_ADDRESS_HIGH, HUBP_STRIDE, index, 0);
        self.write_at(PRIMARY_ADDRESS, HUBP_STRIDE, index, 0);
        self.update_at(DPP_CONTROL, DPP_STRIDE, index, DPP_CLOCK_ENABLE, 0);
        self.write_at(HUBP_CLOCK, HUBP_STRIDE, index, 0);
        self.give_shares_back(place);
        let _ = self.power_domain(index, false, keep_waiting);
        self.output = None;
        self.signal = Signal::DisplayPort;
        self.fresh_link_khz = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    const SEGMENTS: Segments = Segments {
        clocks: 0x100,
        pipes: 0x1000,
        blender: 0x9000,
    };

    #[test]
    fn a_measured_rate_is_the_nearest_a_screen_runs_at() {
        assert_eq!(refresh_near(56), 60);
        assert_eq!(refresh_near(64), 60);
        assert_eq!(refresh_near(140), 144);
        assert_eq!(refresh_near(28), 30);
    }

    #[test]
    fn each_version_says_how_many_pipes_it_has() {
        assert_eq!(pipes_of((3, 0, 0)), 6);
        assert_eq!(pipes_of((3, 0, 3)), 2);
        assert_eq!(pipes_of((3, 2, 1)), 4);
    }

    #[test]
    fn the_blender_s_places_follow_the_version() {
        let engine =
            |version| DisplayEngine::unlit(FakeRegs::default(), version, SEGMENTS).unwrap();
        let older = engine((3, 0, 0));
        assert_eq!(older.blender_offset(2, 1), (0x9000 + 0x20 + 2) * 4);
        assert_eq!(older.blender_output_offset(1), (0x9000 + 0x584) * 4);
        let newer = engine((3, 2, 0));
        assert_eq!(newer.blender_offset(2, 1), (0x9000 + 0x15 + 2) * 4);
        assert_eq!(newer.blender_output_offset(1), (0x9000 + 0x3dc) * 4);
    }

    #[test]
    fn an_engine_with_nothing_lit_has_no_source() {
        let engine = DisplayEngine::unlit(FakeRegs::default(), (3, 1, 2), SEGMENTS).unwrap();
        assert_eq!(engine.source(4, &mut |_| ()), None);
    }

    fn encoder_writes(version: (u8, u8, u8), signal: Signal) -> alloc::vec::Vec<(usize, u32)> {
        let regs = FakeRegs::default();
        let mut engine = DisplayEngine::unlit(&regs, version, SEGMENTS).unwrap();
        engine.signal = signal;
        let wiring = Wiring {
            back_end: 2,
            hot_plug: 1,
        };
        engine.open_encoder(1, 0, wiring);
        regs.writes()
    }

    #[test]
    fn a_tmds_back_end_takes_its_mode_and_no_displayport_settings() {
        let back_end = (0x1000 + DIG_BE_CNTL as usize + 2 * 0x100) * 4;
        let framing = (0x1000 + DP_FRAMING as usize + 2 * 0x100) * 4;
        let value_at = |writes: &[(usize, u32)], place| {
            let write = writes.iter().find(|&&(at, _)| at == place);
            write.map(|&(_, value)| value)
        };
        let hdmi = encoder_writes((3, 0, 0), Signal::Hdmi);
        assert_eq!(value_at(&hdmi, back_end), Some(0x1003_0100));
        assert_eq!(value_at(&hdmi, framing), None);
        let display_port = encoder_writes((3, 0, 0), Signal::DisplayPort);
        assert_eq!(value_at(&display_port, back_end), Some(0x1000_0100));
        assert!(value_at(&display_port, framing).is_some());
    }

    #[test]
    fn dcn_2_has_no_further_pipes() {
        assert!(DisplayEngine::unlit(FakeRegs::default(), (2, 1, 0), SEGMENTS).is_none());
    }
}
