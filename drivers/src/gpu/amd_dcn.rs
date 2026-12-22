//! AMD's display engine, DCN 3.x (D496): the pipe the firmware lit, taken over at its mode.
//! Each pipe's hub (HUBP) reads a surface at a GPU address and feeds its own DPP; a flip
//! writes the new address (its high half first, the low half latching both) to be taken at the
//! next vertical update, and the hub says while one is pending. The cursor is the hub's 64x64
//! ARGB cursor, enabled in the DPP too. Register places are dwords from the display block's
//! segment 2 base (IP discovery, [`super::amd_discovery`]), from AMD's published
//! `dcn_<version>_offset.h` and `_sh_mask.h` headers (`AMD-NOTICE.md`); every 3.x version
//! shares them for these registers.
//!
//! Modes (D521): when the lit pipe's timing generator feeds a DisplayPort stream whose pixel
//! clock comes from the DCCG's DisplayPort DTO, [`DisplayEngine::set_mode`] drives it at
//! another timing over the link the firmware trained, up to the firmware mode's pixel rate:
//! the stream and the generator stop, the DTO takes the new pixel clock, the generator, the
//! hub's viewport and request timing (the firmware's, rescaled to the new line time), the
//! scaler (bypassed, one to one) and the stream's attributes take the new timing, and both
//! start again.
//!
//! Links (D790): the lit output's DIG back end is the one whose front-end mask holds the
//! stream; training drives its DPHY's pattern ([`DisplayEngine::send_training_pattern`]) and
//! its lane count, while DMCUB runs the PHY itself (`super::amd_dp`). A link trained again
//! bounds new modes by what it carries as well as by the firmware's pixel clock.
//!
//! Scaling and DCN 2 (D791): [`DisplayEngine::show_scaled`] shows a surface smaller than the
//! screen's timing through the DPP's scaler (RGB, two taps with the hardware's own bilinear
//! coefficients, ratios and initial phases in 4.24 fixed point), on any lit output, HDMI
//! included, without touching its timing. DCN 2.0 and 2.1 share these registers' places
//! except the DPP's (the scaler 15 dwords lower, the cursor 17), the hub's request timing (2
//! higher) and the DIG's front- and back-end controls; 3.1.4, 3.2 and 3.5 move the request
//! timing, the end of the generator, the DIG and the DisplayPort encoder ([`Generation`]).
//! Further pipes beside the lit one are `super::amd_pipe`'s (#236).

use super::amd_hdmi::{
    HDMI_BLANK_PACKETS, HDMI_CONTROL, HDMI_DOUBLE_BUFFER, HDMI_GENERAL_CONTROL, HDMI_GENERIC_LINES,
    HDMI_GENERIC_PACKETS,
};
use super::amd_pipe::{
    DIG_FIFO_CONTROL, OTG_DOUBLE_BUFFER, OTG_INTERLACE, OTG_UPDATE_LOCK, OTG_UPDATE_MODE, Segments,
    Signal,
};
use crate::edid::Timing;
use crate::io::RegisterIo;

/// The devices the `amd-display` driver module takes (#221): AMD's display controllers (PCI
/// class 03h, subclasses 00h and 80h).
pub const MODULE_MATCHES: &[crate::module::index::ModuleMatch<'static>] = &[
    crate::module::index::ModuleMatch::PciVendorClass {
        vendor: 0x1002,
        class: 0x03,
        subclass: 0x00,
    },
    crate::module::index::ModuleMatch::PciVendorClass {
        vendor: 0x1002,
        class: 0x03,
        subclass: 0x80,
    },
];

/// The register segment these places count from.
pub const SEGMENT: usize = 2;
/// The register segment the display clocks (DCCG) count from.
pub const CLOCK_SEGMENT: usize = 1;
/// The register segment DCN 3's blender (MPC) counts from.
pub const BLENDER_SEGMENT: usize = 3;
/// The pipes a DCN 3.x engine has at most.
pub const MOST_PIPES: usize = 6;
/// The cursor's side, in pixels, and its bytes (ARGB, 4 bytes a pixel).
pub const CURSOR_SIDE: u32 = 64;
pub const CURSOR_BYTES: usize = (CURSOR_SIDE * CURSOR_SIDE * 4) as usize;
/// The alignment a surface's GPU address needs.
pub const SURFACE_ALIGNMENT: u64 = 1 << 16;

pub(super) const HUBP_STRIDE: u32 = 0xdc;
pub(super) const DPP_STRIDE: u32 = 0x16b;

const SURFACE_CONFIG: u32 = 0x05e5;
const VIEWPORT_DIMENSION: u32 = 0x05ea;
const SURFACE_PITCH: u32 = 0x0607;
pub(super) const PRIMARY_ADDRESS: u32 = 0x060a;
pub(super) const PRIMARY_ADDRESS_HIGH: u32 = 0x060b;
pub(super) const FLIP_CONTROL: u32 = 0x061b;
pub(super) const CURSOR_CONTROL: u32 = 0x0678;
const CURSOR_ADDRESS: u32 = 0x0679;
const CURSOR_ADDRESS_HIGH: u32 = 0x067a;
const CURSOR_SIZE: u32 = 0x067b;
const CURSOR_POSITION: u32 = 0x067c;
const CURSOR_HOT_SPOT: u32 = 0x067d;
pub(super) const DPP_CURSOR_CONTROL: u32 = 0x0cf1;

pub(super) const OTG_STRIDE: u32 = 0x80;
pub(super) const STREAM_STRIDE: u32 = 0x100;
const CLOCK_STRIDE: u32 = 4;
const MOST_STREAMS: usize = 6;

const VIEWPORT_START: u32 = 0x05e9;
const BLANK_OFFSET_0: u32 = 0x0644;
const BLANK_OFFSET_1: u32 = 0x0645;
const DST_DIMENSIONS: u32 = 0x0646;
const REF_FREQ_TO_PIX_FREQ: u32 = 0x065d;
const SCALER_MODE: u32 = 0x0cfb;
const SCALER_TAPS: u32 = 0x0cfc;
const SCALER_TWO_TAP: u32 = 0x0cfe;
const SCALER_H_RATIO: u32 = 0x0d00;
const SCALER_H_INIT: u32 = 0x0d01;
const SCALER_V_RATIO: u32 = 0x0d04;
const SCALER_V_INIT: u32 = 0x0d05;
const LINE_BUFFER_FORMAT: u32 = 0x0d14;
const SCALER_H_BLANK: u32 = 0x0d0f;
const SCALER_V_BLANK: u32 = 0x0d10;
const RECOUT_START: u32 = 0x0d11;
const RECOUT_SIZE: u32 = 0x0d12;
const MPC_SIZE: u32 = 0x0d13;
pub(super) const OTG_H_TOTAL: u32 = 0x1b2a;
const OTG_H_BLANK: u32 = 0x1b2b;
const OTG_H_SYNC: u32 = 0x1b2c;
const OTG_H_SYNC_CONTROL: u32 = 0x1b2d;
pub(super) const OTG_V_TOTAL: u32 = 0x1b2f;
const OTG_V_TOTAL_MIN: u32 = 0x1b30;
const OTG_V_TOTAL_MAX: u32 = 0x1b31;
const OTG_V_BLANK: u32 = 0x1b36;
const OTG_V_SYNC: u32 = 0x1b37;
const OTG_V_SYNC_CONTROL: u32 = 0x1b38;
pub(super) const OTG_CONTROL: u32 = 0x1b41;
pub(super) const DIG_FRONT_END_CONTROL: u32 = 0x208b;
pub(super) const DP_STREAM_CONTROL: u32 = 0x210c;
const DP_MSA_TOTALS: u32 = 0x214c;
const DP_MSA_STARTS: u32 = 0x214d;
const DP_MSA_SYNCS: u32 = 0x214e;
const DP_MSA_SIZE: u32 = 0x214f;
pub(super) const DIG_BE_CNTL: u32 = 0x20b0;
pub(super) const DIG_BE_EN_CNTL: u32 = 0x20b1;
const DP_LINK_CNTL: u32 = 0x2108;
const DP_CONFIG: u32 = 0x210b;
const DP_DPHY_CNTL: u32 = 0x2117;
const DP_DPHY_TRAINING_PATTERN_SEL: u32 = 0x2118;
const BACK_END_STRIDE: u32 = STREAM_STRIDE;
pub(super) const VTG_STRIDE: u32 = 1;
const STREAM_STRIDE_35: u32 = 0x124;
const REQUEST_TIMING_START: u32 = 0x0629;
const REQUEST_TIMING_END: u32 = 0x0668;
const DP_ENCODER_START: u32 = 0x2108;
const DP_ENCODER_END: u32 = 0x21ff;
const VERTICAL_TIMER_KEPT: u32 = 1 << 31;
pub(super) const FRONT_END_MASK_SHIFT: u32 = 8;
pub(super) const FRONT_END_MASK: u32 = 0x7f;
pub(super) const HOT_PLUG_SHIFT: u32 = 28;
const HOT_PLUG_MASK: u32 = 0x7;
pub(super) const DIG_ENABLE: u32 = 1;
const TRAINING_COMPLETE: u32 = 1 << 4;
const EMBEDDED_PANEL_MODE: u32 = 1 << 17;
const LANES_MASK: u32 = 0x3;
const DPHY_BYPASS: u32 = 1 << 16;
const TRAINING_PATTERN_MASK: u32 = 0x3;
pub(super) const PIXEL_RATE_CONTROL: u32 = 0x0080;
pub(super) const DP_DTO_PHASE: u32 = 0x0081;
pub(super) const DP_DTO_MODULO: u32 = 0x0082;

pub(super) const TIMING_MASK: u32 = 0x7fff;
const HIGH_HALF_SHIFT: u32 = 16;
pub(super) const MASTER_ENABLE: u32 = 1;
pub(super) const MASTER_ENABLED: u32 = 1 << 16;
const SYNC_NEGATIVE: u32 = 1;
pub(super) const SOURCE_SELECT_MASK: u32 = 0x7;
pub(super) const STREAM_ENABLE: u32 = 1;
pub(super) const STREAM_RUNNING: u32 = 1 << 16;
pub(super) const DP_DTO_ENABLE: u32 = 1 << 4;
const SCALER_MODE_MASK: u32 = 0x7;
const SCALER_MODE_RGB: u32 = 1;
const TWO_TAPS_BOTH_WAYS: u32 = 1 | 1 << 4;
const TWO_TAP_HARDWARE_COEFFICIENTS: u32 = 1 | 1 << 16;
const TAPS: u64 = 2;
const SCALE_FRACTION_BITS: u32 = 24;
const SCALE_RATIO_MASK: u32 = 0x07ff_ffff;
const SCALE_INIT_MASK: u32 = 0x0fff_ffff;
const MSA_H_SYNC_NEGATIVE: u32 = 1 << 31;
const MSA_V_SYNC_NEGATIVE: u32 = 1 << 15;
const H_BLANK_END_CYCLES_MASK: u32 = 0x1fff;
const NEXT_START_MASK: u32 = 0x3_ffff;
const CYCLES_MASK: u32 = 0x1f_ffff;
const RATIO_FRACTION_BITS: u32 = 19;
const HTOTAL_FRACTION_BITS: u32 = 8;
const NEXT_START_FRACTION_BITS: u32 = 2;
/// A surface's pitch is a multiple of this many pixels (256 bytes).
pub const PITCH_ALIGNMENT_PIXELS: u32 = 64;

const VIEWPORT_MASK: u32 = 0x3fff;
const VIEWPORT_HEIGHT_SHIFT: u32 = 16;
const PITCH_MASK: u32 = 0x3fff;
pub(super) const ADDRESS_HIGH_MASK: u32 = 0xffff;
pub(super) const FLIP_TYPE_IMMEDIATE: u32 = 1 << 1;
pub(super) const FLIP_PENDING: u32 = 1 << 8;
const PIXEL_FORMAT_MASK: u32 = 0x7f;
const PIXEL_FORMAT_ARGB8888: u32 = 8;
const CURSOR_ENABLE: u32 = 1;
const CURSOR_MODE_SHIFT: u32 = 8;
const CURSOR_PITCH_SHIFT: u32 = 16;
const CURSOR_PITCH_64: u32 = 0;
const CURSOR_MODE_STRAIGHT_ALPHA: u32 = 3;
const DPP_CURSOR_MODE_SHIFT: u32 = 4;
const SIZE_WIDTH_SHIFT: u32 = 16;
const POSITION_X_SHIFT: u32 = 16;

/// Why the engine was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The display block is not a DCN 3.x one.
    UnknownVersion,
    /// No pipe shows a surface of the firmware framebuffer's size.
    NothingLit,
    /// The lit surface is not 32-bit ARGB.
    UnknownFormat,
    /// A flip was still pending when its time ran out.
    FlipTimedOut,
    /// The lit pipe drives no DisplayPort stream clocked by the DTO, so its mode stays.
    NoDisplayPortOutput,
    /// The timing needs more pixels a second than the trained link carried at the start.
    BeyondLink,
    /// The timing's sizes do not fit the timing generator.
    UnfitTiming,
    /// The stream or the timing generator did not stop or start in time.
    ModeSetTimedOut,
}

impl Refusal {
    pub fn description(self) -> &'static str {
        match self {
            Self::UnknownVersion => "the display engine is not DCN 3",
            Self::NothingLit => "no pipe shows the firmware's framebuffer",
            Self::UnknownFormat => "the firmware's surface is not 32-bit ARGB",
            Self::FlipTimedOut => "the display did not take the last frame in time",
            Self::NoDisplayPortOutput => "the screen is not on a DisplayPort output",
            Self::BeyondLink => "the mode needs more than the screen's link carries",
            Self::UnfitTiming => "the mode's timing does not fit the display engine",
            Self::ModeSetTimedOut => "the display did not stop or start in time",
        }
    }
}

/// Whether display block version `version` is one whose places this driver knows.
pub fn knows(version: (u8, u8, u8)) -> bool {
    Generation::of(version).is_some()
}

/// The register-place families this driver knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    /// DCN 2.0 and 2.1.
    Dcn2,
    /// DCN 3.0.
    Dcn30,
    /// DCN 3.1, but 3.1.4.
    Dcn31,
    /// DCN 3.1.4.
    Dcn314,
    /// DCN 3.2.
    Dcn32,
    /// DCN 3.5.
    Dcn35,
}

impl Generation {
    pub fn of(version: (u8, u8, u8)) -> Option<Self> {
        match version {
            (2, 0 | 1, _) => Some(Self::Dcn2),
            (3, 0, _) => Some(Self::Dcn30),
            (3, 1, 4) => Some(Self::Dcn314),
            (3, 1, _) => Some(Self::Dcn31),
            (3, 2, _) => Some(Self::Dcn32),
            (3, 5, _) => Some(Self::Dcn35),
            _ => None,
        }
    }

    /// Whether this driver starts the display microcontroller on it.
    pub fn runs_firmware(self) -> bool {
        self != Self::Dcn2
    }

    pub(super) fn vertical_timer(self) -> u32 {
        match self {
            Self::Dcn2 | Self::Dcn30 => 0x0528,
            Self::Dcn31 | Self::Dcn314 => 0x052d,
            Self::Dcn32 => 0x052e,
            Self::Dcn35 => 0x0537,
        }
    }

    fn stride(self, stride: u32) -> u32 {
        match (self, stride) {
            (Self::Dcn35, STREAM_STRIDE) => STREAM_STRIDE_35,
            _ => stride,
        }
    }

    fn hdmi_place(self, place: u32) -> u32 {
        match self {
            Self::Dcn2 | Self::Dcn30 | Self::Dcn31 => place,
            Self::Dcn314 | Self::Dcn32 => place + 1,
            Self::Dcn35 => place + 0xb,
        }
    }

    fn place(self, place: u32) -> u32 {
        match (self, place) {
            (
                _,
                HDMI_CONTROL | HDMI_BLANK_PACKETS | HDMI_GENERIC_PACKETS | HDMI_GENERAL_CONTROL
                | HDMI_GENERIC_LINES | HDMI_DOUBLE_BUFFER,
            ) => self.hdmi_place(place),
            (Self::Dcn30 | Self::Dcn31, _) => place,
            (Self::Dcn32 | Self::Dcn35, REQUEST_TIMING_START..=REQUEST_TIMING_END) => place - 1,
            (Self::Dcn314 | Self::Dcn32, OTG_UPDATE_MODE..=OTG_UPDATE_LOCK) => place - 1,
            (Self::Dcn314 | Self::Dcn32, DIG_BE_CNTL | DIG_BE_EN_CNTL) => place + 1,
            (Self::Dcn314 | Self::Dcn32, _) => place,
            (Self::Dcn35, OTG_UPDATE_MODE..=OTG_UPDATE_LOCK) => place - 2,
            (Self::Dcn35, OTG_V_BLANK..=OTG_V_SYNC_CONTROL | OTG_CONTROL) => place + 2,
            (Self::Dcn35, OTG_INTERLACE..=OTG_DOUBLE_BUFFER) => place + 1,
            (Self::Dcn35, DIG_FRONT_END_CONTROL) => place + 0x8,
            (Self::Dcn35, DIG_FIFO_CONTROL) => place + 0xa,
            (Self::Dcn35, DIG_BE_CNTL | DIG_BE_EN_CNTL) => place + 0xc,
            (Self::Dcn35, DP_ENCODER_START..=DP_ENCODER_END) => place + 0x16,
            (Self::Dcn35, _) => place,
            (Self::Dcn2, DPP_CURSOR_CONTROL) => place - 0x11,
            (Self::Dcn2, SCALER_MODE..=LINE_BUFFER_FORMAT) => place - 0x0f,
            (Self::Dcn2, BLANK_OFFSET_0..=DST_DIMENSIONS | REF_FREQ_TO_PIX_FREQ) => place + 2,
            (Self::Dcn2, DIG_FRONT_END_CONTROL) => place - 0x23,
            (Self::Dcn2, DIG_BE_CNTL | DIG_BE_EN_CNTL) => place - 1,
            (Self::Dcn2, _) => place,
        }
    }
}

fn scale(source: u32, destination: u32) -> (u32, u32) {
    let ratio = (u64::from(source) << SCALE_FRACTION_BITS) / u64::from(destination.max(1));
    let init = (ratio + ((TAPS + 1) << SCALE_FRACTION_BITS)) / 2;
    (
        ratio as u32 & SCALE_RATIO_MASK,
        init as u32 & SCALE_INIT_MASK,
    )
}

/// The surface the firmware lit: its GPU address, its pitch in pixels and its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitSurface {
    pub pipe: usize,
    pub address: u64,
    pub pitch_pixels: u32,
    pub width: u32,
    pub height: u32,
}

/// The output the lit pipe drives: its timing generator, its DisplayPort stream encoder (DIG
/// front end) and back end, and the pixel clock the firmware set, in hertz, which bounds what
/// the trained link and the pipe's clocks carry; the back end's hot-plug pin (from 0), whether
/// it runs an embedded panel, and its lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitOutput {
    pub timing_generator: usize,
    pub stream: usize,
    pub link_pixel_hz: u32,
    pub back_end: usize,
    pub hot_plug: u8,
    pub embedded: bool,
    pub lanes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GeneratorTiming {
    width: u32,
    height: u32,
    h_total: u32,
    h_blank_start: u32,
    h_blank_end: u32,
    h_sync: u32,
    v_total: u32,
    v_blank_start: u32,
    v_blank_end: u32,
    v_sync: u32,
    h_sync_negative: bool,
    v_sync_negative: bool,
}

impl GeneratorTiming {
    fn of(timing: &Timing) -> Option<Self> {
        let h_total = timing.width.checked_add(timing.horizontal_blank)?;
        let v_total = timing.height.checked_add(timing.vertical_blank)?;
        let h_blank_start = h_total.checked_sub(timing.horizontal_sync_offset)?;
        let v_blank_start = v_total.checked_sub(timing.vertical_sync_offset)?;
        let h_blank_end = h_blank_start.checked_sub(timing.width)?;
        let v_blank_end = v_blank_start.checked_sub(timing.height)?;
        let fits = h_total <= TIMING_MASK
            && v_total <= TIMING_MASK
            && timing.width > 0
            && timing.height > 0
            && timing.horizontal_sync_width <= h_blank_end
            && timing.vertical_sync_width <= v_blank_end;
        fits.then_some(Self {
            width: timing.width,
            height: timing.height,
            h_total,
            h_blank_start,
            h_blank_end,
            h_sync: timing.horizontal_sync_width,
            v_total,
            v_blank_start,
            v_blank_end,
            v_sync: timing.vertical_sync_width,
            h_sync_negative: !timing.horizontal_sync_positive,
            v_sync_negative: !timing.vertical_sync_positive,
        })
    }
}

fn pair(low: u32, high: u32) -> u32 {
    high << HIGH_HALF_SHIFT | low
}

fn active(start_end: u32) -> u32 {
    (start_end & TIMING_MASK).saturating_sub(start_end >> HIGH_HALF_SHIFT & TIMING_MASK)
}

/// One DCN engine's registers, at the display block's segment bases, and the pipe it drives.
#[derive(Debug, Clone)]
pub struct DisplayEngine<R: RegisterIo> {
    pub(super) regs: R,
    pub(super) generation: Generation,
    screen: (u32, u32),
    segment_base: u32,
    pub(super) clock_segment_base: u32,
    pub(super) blender_segment_base: u32,
    pub(super) pipe: usize,
    pub(super) output: Option<LitOutput>,
    pub(super) signal: Signal,
    pub(super) pixel_hz: u32,
    pub(super) link_capacity_hz: Option<u32>,
    pub(super) fresh_link_khz: Option<u32>,
}

impl<R: RegisterIo> DisplayEngine<R> {
    /// Takes the engine whose segment 2 and segment 1 bases are `segment_base` and
    /// `clock_segment_base` (dwords) behind `regs` (the register BAR) and the pipe whose surface
    /// is `width` by `height`, as the firmware lit it.
    pub fn take(
        regs: R,
        version: (u8, u8, u8),
        (segment_base, clock_segment_base): (u32, u32),
        (width, height): (u32, u32),
    ) -> Result<(Self, LitSurface), Refusal> {
        let generation = Generation::of(version).ok_or(Refusal::UnknownVersion)?;
        let mut engine = Self {
            regs,
            generation,
            screen: (width, height),
            segment_base,
            clock_segment_base,
            blender_segment_base: 0,
            pipe: 0,
            output: None,
            signal: Signal::DisplayPort,
            pixel_hz: 0,
            link_capacity_hz: None,
            fresh_link_khz: None,
        };
        let lit = (0..MOST_PIPES)
            .map(|pipe| engine.surface_of(pipe))
            .find(|surface| {
                surface.address != 0 && (surface.width, surface.height) == (width, height)
            })
            .ok_or(Refusal::NothingLit)?;
        engine.pipe = lit.pipe;
        if engine.read(SURFACE_CONFIG, HUBP_STRIDE) & PIXEL_FORMAT_MASK != PIXEL_FORMAT_ARGB8888 {
            return Err(Refusal::UnknownFormat);
        }
        let control = engine.read(FLIP_CONTROL, HUBP_STRIDE);
        engine.write(FLIP_CONTROL, HUBP_STRIDE, control & !FLIP_TYPE_IMMEDIATE);
        engine.output = engine.find_output((width, height));
        engine.pixel_hz = engine.output.map_or(0, |output| output.link_pixel_hz);
        Ok((engine, lit))
    }

    /// The engine of `version` with no pipe of its own yet, for one brought up beside the lit
    /// pipe; `None` where that is not known.
    pub fn unlit(regs: R, version: (u8, u8, u8), segments: Segments) -> Option<Self> {
        let generation = Generation::of(version).filter(|known| known.runs_firmware())?;
        Some(Self {
            regs,
            generation,
            screen: (0, 0),
            segment_base: segments.pipes,
            clock_segment_base: segments.clocks,
            blender_segment_base: segments.blender,
            pipe: 0,
            output: None,
            signal: Signal::DisplayPort,
            pixel_hz: 0,
            link_capacity_hz: None,
            fresh_link_khz: None,
        })
    }

    /// The output whose mode [`Self::set_mode`] can change, if the lit pipe has one.
    pub fn output(&self) -> Option<LitOutput> {
        self.output
    }

    fn find_output(&self, (width, height): (u32, u32)) -> Option<LitOutput> {
        let timing_generator = (0..MOST_PIPES).find(|&generator| {
            let read = |place| self.read_at(place, OTG_STRIDE, generator);
            read(OTG_CONTROL) & MASTER_ENABLE != 0
                && active(read(OTG_H_BLANK)) == width
                && active(read(OTG_V_BLANK)) == height
        })?;
        let stream = (0..MOST_STREAMS).find(|&stream| {
            let read = |place| self.read_at(place, STREAM_STRIDE, stream);
            read(DIG_FRONT_END_CONTROL) & SOURCE_SELECT_MASK == timing_generator as u32
                && read(DP_STREAM_CONTROL) & STREAM_ENABLE != 0
        })?;
        let clock = |place| self.read_clock(place, timing_generator);
        if clock(PIXEL_RATE_CONTROL) & DP_DTO_ENABLE == 0 {
            return None;
        }
        let (phase, modulo) = (clock(DP_DTO_PHASE), clock(DP_DTO_MODULO));
        if phase == 0 || phase > modulo {
            return None;
        }
        let back_end = (0..MOST_STREAMS)
            .find(|&back_end| {
                let read = |place| self.read_at(place, BACK_END_STRIDE, back_end);
                let fronts = read(DIG_BE_CNTL) >> FRONT_END_MASK_SHIFT & FRONT_END_MASK;
                read(DIG_BE_EN_CNTL) & DIG_ENABLE != 0 && fronts & (1 << stream) != 0
            })
            .unwrap_or(stream);
        let read = |place| self.read_at(place, BACK_END_STRIDE, back_end);
        Some(LitOutput {
            timing_generator,
            stream,
            link_pixel_hz: phase,
            back_end,
            hot_plug: (read(DIG_BE_CNTL) >> HOT_PLUG_SHIFT & HOT_PLUG_MASK) as u8,
            embedded: read(DP_LINK_CNTL) & EMBEDDED_PANEL_MODE != 0,
            lanes: (read(DP_CONFIG) & LANES_MASK) as usize + 1,
        })
    }

    /// Sends DisplayPort training pattern `pattern` (1 to 4) on the lit output's back end, or
    /// pixels with 0.
    pub fn send_training_pattern(&self, pattern: u8) {
        let Some(output) = self.output else {
            return;
        };
        let read = |place| self.read_at(place, BACK_END_STRIDE, output.back_end);
        let write = |place, value| self.write_at(place, BACK_END_STRIDE, output.back_end, value);
        let link = read(DP_LINK_CNTL) & !TRAINING_COMPLETE;
        match pattern {
            0 => write(DP_LINK_CNTL, link | TRAINING_COMPLETE),
            _ => {
                let code = u32::from(pattern - 1) & TRAINING_PATTERN_MASK;
                write(DP_DPHY_TRAINING_PATTERN_SEL, code);
                write(DP_LINK_CNTL, link);
            }
        }
        write(DP_DPHY_CNTL, read(DP_DPHY_CNTL) & !DPHY_BYPASS);
    }

    /// Stops (`running` false) or starts the lit output's DisplayPort stream, waiting while
    /// `keep_waiting` allows for it to follow.
    pub fn run_stream(
        &self,
        running: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), Refusal> {
        let output = self.output.ok_or(Refusal::NoDisplayPortOutput)?;
        let control = self.read_at(DP_STREAM_CONTROL, STREAM_STRIDE, output.stream);
        let wanted = match running {
            true => control | STREAM_ENABLE,
            false => control & !STREAM_ENABLE,
        };
        self.write_at(DP_STREAM_CONTROL, STREAM_STRIDE, output.stream, wanted);
        let status = (DP_STREAM_CONTROL, STREAM_STRIDE, output.stream);
        self.wait_for(status, STREAM_RUNNING, running, keep_waiting)
    }

    /// Sets the lit output's back end to `lanes` lanes (1, 2 or 4), before its PHY is enabled.
    pub fn set_lanes(&self, lanes: usize) {
        let Some(output) = self.output else {
            return;
        };
        let lanes = lanes.clamp(1, 4) as u32 - 1;
        let config = self.read_at(DP_CONFIG, BACK_END_STRIDE, output.back_end) & !LANES_MASK;
        self.write_at(DP_CONFIG, BACK_END_STRIDE, output.back_end, config | lanes);
    }

    /// The lanes the lit output's link runs on.
    pub fn lanes(&self) -> usize {
        self.output.map_or(1, |output| output.lanes)
    }

    /// Records that the lit output's link was trained again on `lanes` lanes at `link_khz`
    /// (8b/10b, 24 bits a pixel): new modes then fit what it carries as well.
    pub fn retrained(&mut self, lanes: usize, link_khz: u32) {
        let carried = u64::from(link_khz) * 1000 * lanes as u64 / 3;
        self.link_capacity_hz = Some(carried.min(u64::from(u32::MAX)) as u32);
        if let Some(output) = self.output.as_mut() {
            output.lanes = lanes;
        }
    }

    pub(super) fn read_at(&self, place: u32, stride: u32, index: usize) -> u32 {
        self.regs.read32(self.offset(place, stride, index))
    }

    pub(super) fn write_at(&self, place: u32, stride: u32, index: usize, value: u32) {
        self.regs.write32(self.offset(place, stride, index), value);
    }

    pub(super) fn clock_offset(&self, place: u32, index: usize) -> usize {
        (self.clock_segment_base as usize + place as usize + index * CLOCK_STRIDE as usize) * 4
    }

    pub(super) fn read_clock(&self, place: u32, index: usize) -> u32 {
        self.regs.read32(self.clock_offset(place, index))
    }

    pub(super) fn wait_for(
        &self,
        (place, stride, index): (u32, u32, usize),
        bit: u32,
        set: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), Refusal> {
        while (self.read_at(place, stride, index) & bit != 0) != set {
            if !keep_waiting() {
                return Err(Refusal::ModeSetTimedOut);
            }
            core::hint::spin_loop();
        }
        Ok(())
    }

    /// Drives the lit output at `timing`, showing the surface at GPU address `surface`,
    /// `pitch_pixels` wide (a multiple of [`PITCH_ALIGNMENT_PIXELS`]), from the first frame;
    /// `keep_waiting` bounds each wait for the stream and the timing generator.
    pub fn set_mode(
        &mut self,
        timing: &Timing,
        surface: u64,
        pitch_pixels: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), Refusal> {
        let output = self.output.ok_or(Refusal::NoDisplayPortOutput)?;
        let pixel_hz = timing
            .clock_khz
            .checked_mul(1000)
            .ok_or(Refusal::BeyondLink)?;
        let ceiling = output
            .link_pixel_hz
            .min(self.link_capacity_hz.unwrap_or(u32::MAX));
        if pixel_hz == 0 || pixel_hz > ceiling {
            return Err(Refusal::BeyondLink);
        }
        let shape = GeneratorTiming::of(timing).ok_or(Refusal::UnfitTiming)?;
        if shape.width > VIEWPORT_MASK
            || shape.height > VIEWPORT_MASK
            || pitch_pixels < shape.width
            || pitch_pixels > PITCH_MASK + 1
        {
            return Err(Refusal::UnfitTiming);
        }
        let (generator, stream) = (output.timing_generator, output.stream);
        let is_display_port = self.signal == Signal::DisplayPort;
        if is_display_port {
            self.run_stream(false, keep_waiting)?;
        }
        let control = self.read_at(OTG_CONTROL, OTG_STRIDE, generator);
        self.write_at(OTG_CONTROL, OTG_STRIDE, generator, control & !MASTER_ENABLE);
        let generator_status = (OTG_CONTROL, OTG_STRIDE, generator);
        self.wait_for(generator_status, MASTER_ENABLED, false, keep_waiting)?;
        if is_display_port {
            self.regs
                .write32(self.clock_offset(DP_DTO_PHASE, generator), pixel_hz);
            self.program_stream_attributes(stream, &shape);
        }
        self.program_generator(generator, &shape);
        self.program_hub(&shape, surface, pitch_pixels, pixel_hz);
        self.program_scaler((shape.width, shape.height), (shape.width, shape.height));
        self.write_at(OTG_CONTROL, OTG_STRIDE, generator, control | MASTER_ENABLE);
        self.wait_for(generator_status, MASTER_ENABLED, true, keep_waiting)?;
        if let Some(link_khz) = self.fresh_link_khz.take() {
            if is_display_port {
                self.prime_stream(stream, (pixel_hz, link_khz));
            }
            self.prime_fifo(stream, keep_waiting);
        }
        if is_display_port {
            self.run_stream(true, keep_waiting)?;
        }
        self.pixel_hz = pixel_hz;
        self.screen = (shape.width, shape.height);
        Ok(())
    }

    /// The timing's active size the lit pipe drives.
    pub fn screen(&self) -> (u32, u32) {
        self.screen
    }

    /// Shows the surface at GPU address `surface`, `pitch_pixels` wide and `width` by `height`
    /// (at most the screen's size), stretched over the whole screen by the scaler, from the next
    /// vertical update; the timing stays.
    pub fn show_scaled(
        &mut self,
        surface: u64,
        pitch_pixels: u32,
        (width, height): (u32, u32),
    ) -> Result<(), Refusal> {
        let fits = width > 0
            && height > 0
            && width <= self.screen.0
            && height <= self.screen.1
            && pitch_pixels >= width
            && pitch_pixels <= PITCH_MASK + 1;
        if !fits {
            return Err(Refusal::UnfitTiming);
        }
        self.write(VIEWPORT_START, HUBP_STRIDE, 0);
        self.write(VIEWPORT_DIMENSION, HUBP_STRIDE, pair(width, height));
        let pitch = self.read(SURFACE_PITCH, HUBP_STRIDE) & !PITCH_MASK;
        self.write(SURFACE_PITCH, HUBP_STRIDE, pitch | (pitch_pixels - 1));
        self.program_scaler(self.screen, (width, height));
        self.flip(surface);
        Ok(())
    }

    fn program_generator(&self, generator: usize, shape: &GeneratorTiming) {
        let write = |place, value| self.write_at(place, OTG_STRIDE, generator, value);
        let polarity = |place, negative: bool| {
            let value = self.read_at(place, OTG_STRIDE, generator) & !SYNC_NEGATIVE;
            write(place, value | if negative { SYNC_NEGATIVE } else { 0 });
        };
        write(OTG_H_TOTAL, shape.h_total - 1);
        write(OTG_H_SYNC, pair(0, shape.h_sync));
        write(OTG_H_BLANK, pair(shape.h_blank_start, shape.h_blank_end));
        polarity(OTG_H_SYNC_CONTROL, shape.h_sync_negative);
        write(OTG_V_TOTAL, shape.v_total - 1);
        write(OTG_V_TOTAL_MAX, shape.v_total - 1);
        write(OTG_V_TOTAL_MIN, shape.v_total - 1);
        write(OTG_V_SYNC, pair(0, shape.v_sync));
        write(OTG_V_BLANK, pair(shape.v_blank_start, shape.v_blank_end));
        polarity(OTG_V_SYNC_CONTROL, shape.v_sync_negative);
        let timer = self.generation.vertical_timer();
        let kept = self.read_at(timer, VTG_STRIDE, generator) & VERTICAL_TIMER_KEPT;
        let count = kept | shape.v_blank_start << HIGH_HALF_SHIFT;
        self.write_at(timer, VTG_STRIDE, generator, count);
    }

    fn program_hub(&self, shape: &GeneratorTiming, surface: u64, pitch_pixels: u32, pixel_hz: u32) {
        let old_ratio = u64::from(self.read(REF_FREQ_TO_PIX_FREQ, HUBP_STRIDE) & CYCLES_MASK);
        let ratio = old_ratio * u64::from(self.pixel_hz) / u64::from(pixel_hz);
        let cycles = |pixels: u32, fraction_bits: u32| {
            ((ratio * u64::from(pixels)) >> (RATIO_FRACTION_BITS - fraction_bits)) as u32
        };
        self.write(
            REF_FREQ_TO_PIX_FREQ,
            HUBP_STRIDE,
            ratio as u32 & CYCLES_MASK,
        );
        self.write(
            DST_DIMENSIONS,
            HUBP_STRIDE,
            cycles(shape.h_total, HTOTAL_FRACTION_BITS) & CYCLES_MASK,
        );
        self.write(
            BLANK_OFFSET_0,
            HUBP_STRIDE,
            pair(
                cycles(shape.h_blank_end, 0) & H_BLANK_END_CYCLES_MASK,
                shape.v_blank_end,
            ),
        );
        self.write(
            BLANK_OFFSET_1,
            HUBP_STRIDE,
            (shape.v_blank_start << NEXT_START_FRACTION_BITS) & NEXT_START_MASK,
        );
        self.write(VIEWPORT_START, HUBP_STRIDE, 0);
        self.write(
            VIEWPORT_DIMENSION,
            HUBP_STRIDE,
            pair(shape.width, shape.height),
        );
        let pitch = self.read(SURFACE_PITCH, HUBP_STRIDE) & !PITCH_MASK;
        self.write(SURFACE_PITCH, HUBP_STRIDE, pitch | (pitch_pixels - 1));
        self.flip(surface);
    }

    fn program_scaler(&self, (width, height): (u32, u32), source: (u32, u32)) {
        let mode = self.read(SCALER_MODE, DPP_STRIDE) & !SCALER_MODE_MASK;
        match source == (width, height) {
            true => self.write(SCALER_MODE, DPP_STRIDE, mode),
            false => {
                let (h_ratio, h_init) = scale(source.0, width);
                let (v_ratio, v_init) = scale(source.1, height);
                self.write(SCALER_TAPS, DPP_STRIDE, TWO_TAPS_BOTH_WAYS);
                self.write(SCALER_TWO_TAP, DPP_STRIDE, TWO_TAP_HARDWARE_COEFFICIENTS);
                self.write(SCALER_H_RATIO, DPP_STRIDE, h_ratio);
                self.write(SCALER_H_INIT, DPP_STRIDE, h_init);
                self.write(SCALER_V_RATIO, DPP_STRIDE, v_ratio);
                self.write(SCALER_V_INIT, DPP_STRIDE, v_init);
                self.write(SCALER_MODE, DPP_STRIDE, mode | SCALER_MODE_RGB);
            }
        }
        self.write(RECOUT_START, DPP_STRIDE, 0);
        self.write(RECOUT_SIZE, DPP_STRIDE, pair(width, height));
        self.write(MPC_SIZE, DPP_STRIDE, pair(width, height));
        self.write(SCALER_H_BLANK, DPP_STRIDE, pair(width, 0));
        self.write(SCALER_V_BLANK, DPP_STRIDE, pair(height, 0));
    }

    fn program_stream_attributes(&self, stream: usize, shape: &GeneratorTiming) {
        let write = |place, value| self.write_at(place, STREAM_STRIDE, stream, value);
        let h_sync_negative = if shape.h_sync_negative {
            MSA_H_SYNC_NEGATIVE
        } else {
            0
        };
        let v_sync_negative = if shape.v_sync_negative {
            MSA_V_SYNC_NEGATIVE
        } else {
            0
        };
        write(DP_MSA_TOTALS, pair(shape.v_total, shape.h_total));
        write(DP_MSA_STARTS, pair(shape.v_blank_end, shape.h_blank_end));
        write(
            DP_MSA_SYNCS,
            h_sync_negative | shape.h_sync << HIGH_HALF_SHIFT | v_sync_negative | shape.v_sync,
        );
        write(DP_MSA_SIZE, pair(shape.height, shape.width));
    }

    fn offset(&self, place: u32, stride: u32, pipe: usize) -> usize {
        let place = self.generation.place(place);
        (self.segment_base as usize
            + place as usize
            + pipe * self.generation.stride(stride) as usize)
            * 4
    }

    fn read(&self, place: u32, stride: u32) -> u32 {
        self.regs.read32(self.offset(place, stride, self.pipe))
    }

    fn write(&self, place: u32, stride: u32, value: u32) {
        self.regs
            .write32(self.offset(place, stride, self.pipe), value);
    }

    fn surface_of(&self, pipe: usize) -> LitSurface {
        let read = |place| self.regs.read32(self.offset(place, HUBP_STRIDE, pipe));
        let dimension = read(VIEWPORT_DIMENSION);
        let high = u64::from(read(PRIMARY_ADDRESS_HIGH) & ADDRESS_HIGH_MASK);
        LitSurface {
            pipe,
            address: high << 32 | u64::from(read(PRIMARY_ADDRESS)),
            pitch_pixels: (read(SURFACE_PITCH) & PITCH_MASK) + 1,
            width: dimension & VIEWPORT_MASK,
            height: dimension >> VIEWPORT_HEIGHT_SHIFT & VIEWPORT_MASK,
        }
    }

    /// Shows the surface at GPU address `address` from the next vertical update.
    pub fn flip(&self, address: u64) {
        self.write(
            PRIMARY_ADDRESS_HIGH,
            HUBP_STRIDE,
            (address >> 32) as u32 & ADDRESS_HIGH_MASK,
        );
        self.write(PRIMARY_ADDRESS, HUBP_STRIDE, address as u32);
    }

    /// Whether the last flip was taken.
    pub fn flip_done(&self) -> bool {
        self.read(FLIP_CONTROL, HUBP_STRIDE) & FLIP_PENDING == 0
    }

    /// Shows the 64x64 straight-alpha ARGB cursor at GPU address `image` with its top left
    /// corner at (`x`, `y`), which may be off the screen's top or left: the hub then starts at
    /// the screen's edge and skips the image's hidden part through its hot spot.
    pub fn show_cursor(&self, image: u64, x: i32, y: i32) {
        let hot_x = x.min(0).unsigned_abs().min(CURSOR_SIDE - 1);
        let hot_y = y.min(0).unsigned_abs().min(CURSOR_SIDE - 1);
        let (x, y) = (x.max(0) as u32, y.max(0) as u32);
        self.write(
            CURSOR_ADDRESS_HIGH,
            HUBP_STRIDE,
            (image >> 32) as u32 & ADDRESS_HIGH_MASK,
        );
        self.write(CURSOR_ADDRESS, HUBP_STRIDE, image as u32);
        self.write(
            CURSOR_SIZE,
            HUBP_STRIDE,
            CURSOR_SIDE << SIZE_WIDTH_SHIFT | CURSOR_SIDE,
        );
        self.write(
            CURSOR_HOT_SPOT,
            HUBP_STRIDE,
            hot_x << POSITION_X_SHIFT | hot_y,
        );
        self.write(CURSOR_POSITION, HUBP_STRIDE, x << POSITION_X_SHIFT | y);
        self.write(
            CURSOR_CONTROL,
            HUBP_STRIDE,
            CURSOR_ENABLE
                | CURSOR_MODE_STRAIGHT_ALPHA << CURSOR_MODE_SHIFT
                | CURSOR_PITCH_64 << CURSOR_PITCH_SHIFT,
        );
        self.write(
            DPP_CURSOR_CONTROL,
            DPP_STRIDE,
            CURSOR_ENABLE | CURSOR_MODE_STRAIGHT_ALPHA << DPP_CURSOR_MODE_SHIFT,
        );
    }

    /// Hides the cursor.
    pub fn hide_cursor(&self) {
        let control = self.read(CURSOR_CONTROL, HUBP_STRIDE);
        self.write(CURSOR_CONTROL, HUBP_STRIDE, control & !CURSOR_ENABLE);
        let dpp = self.read(DPP_CURSOR_CONTROL, DPP_STRIDE);
        self.write(DPP_CURSOR_CONTROL, DPP_STRIDE, dpp & !CURSOR_ENABLE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use core::cell::RefCell;

    #[derive(Default)]
    struct Registers(RefCell<BTreeMap<usize, u32>>);

    impl Registers {
        fn set(&self, offset: usize, value: u32) {
            self.0.borrow_mut().insert(offset, value);
        }

        fn get(&self, offset: usize) -> u32 {
            self.0.borrow().get(&offset).copied().unwrap_or(0)
        }
    }

    impl RegisterIo for &Registers {
        fn read8(&self, offset: usize) -> u8 {
            self.get(offset) as u8
        }
        fn write8(&self, offset: usize, value: u8) {
            self.set(offset, value.into());
        }
        fn read16(&self, offset: usize) -> u16 {
            self.get(offset) as u16
        }
        fn write16(&self, offset: usize, value: u16) {
            self.set(offset, value.into());
        }
        fn read32(&self, offset: usize) -> u32 {
            self.get(offset)
        }
        fn write32(&self, offset: usize, value: u32) {
            self.set(offset, value);
        }
    }

    const BASE: u32 = 0x34c0;
    const CLOCK_BASE: u32 = 0x0100;

    fn at(place: u32, stride: u32, pipe: usize) -> usize {
        (BASE as usize + place as usize + pipe * stride as usize) * 4
    }

    fn lit_on(regs: &Registers, pipe: usize) {
        regs.set(at(VIEWPORT_DIMENSION, HUBP_STRIDE, pipe), 1080 << 16 | 1920);
        regs.set(at(PRIMARY_ADDRESS, HUBP_STRIDE, pipe), 0x0040_0000);
        regs.set(at(PRIMARY_ADDRESS_HIGH, HUBP_STRIDE, pipe), 0x00f4);
        regs.set(at(SURFACE_PITCH, HUBP_STRIDE, pipe), 1919);
        regs.set(at(SURFACE_CONFIG, HUBP_STRIDE, pipe), PIXEL_FORMAT_ARGB8888);
        regs.set(at(FLIP_CONTROL, HUBP_STRIDE, pipe), FLIP_TYPE_IMMEDIATE);
    }

    #[test]
    fn the_engine_takes_the_pipe_showing_the_firmware_framebuffer() {
        let regs = Registers::default();
        lit_on(&regs, 2);
        let (engine, lit) =
            DisplayEngine::take(&regs, (3, 1, 2), (BASE, CLOCK_BASE), (1920, 1080)).unwrap();
        assert_eq!(
            lit,
            LitSurface {
                pipe: 2,
                address: 0xf4_0040_0000,
                pitch_pixels: 1920,
                width: 1920,
                height: 1080,
            }
        );
        assert_eq!(
            regs.get(at(FLIP_CONTROL, HUBP_STRIDE, 2)) & FLIP_TYPE_IMMEDIATE,
            0
        );
        engine.flip(0xf4_0080_0000);
        assert_eq!(regs.get(at(PRIMARY_ADDRESS, HUBP_STRIDE, 2)), 0x0080_0000);
        assert_eq!(regs.get(at(PRIMARY_ADDRESS_HIGH, HUBP_STRIDE, 2)), 0xf4);
        assert!(engine.flip_done());
    }

    fn clock_at(place: u32, index: usize) -> usize {
        (CLOCK_BASE as usize + place as usize + index * CLOCK_STRIDE as usize) * 4
    }

    fn lit_output(regs: &Registers, generator: usize, stream: usize) {
        let otg = |place| at(place, OTG_STRIDE, generator);
        regs.set(otg(OTG_CONTROL), MASTER_ENABLE | MASTER_ENABLED);
        regs.set(otg(OTG_H_BLANK), pair(2120, 200));
        regs.set(otg(OTG_V_BLANK), pair(1121, 41));
        regs.set(
            at(DIG_FRONT_END_CONTROL, STREAM_STRIDE, stream),
            generator as u32,
        );
        regs.set(
            at(DP_STREAM_CONTROL, STREAM_STRIDE, stream),
            STREAM_ENABLE | STREAM_RUNNING,
        );
        regs.set(clock_at(PIXEL_RATE_CONTROL, generator), DP_DTO_ENABLE);
        regs.set(clock_at(DP_DTO_PHASE, generator), 148_500_000);
        regs.set(clock_at(DP_DTO_MODULO, generator), 600_000_000);
        regs.set(
            at(REF_FREQ_TO_PIX_FREQ, HUBP_STRIDE, 0),
            1 << RATIO_FRACTION_BITS,
        );
    }

    fn follow_enables(regs: &Registers, generator: usize, stream: usize) {
        let otg = at(OTG_CONTROL, OTG_STRIDE, generator);
        let enabled = regs.get(otg) & MASTER_ENABLE;
        regs.set(
            otg,
            (regs.get(otg) & !MASTER_ENABLED) | (enabled * MASTER_ENABLED),
        );
        let dp = at(DP_STREAM_CONTROL, STREAM_STRIDE, stream);
        let running = regs.get(dp) & STREAM_ENABLE;
        regs.set(
            dp,
            (regs.get(dp) & !STREAM_RUNNING) | (running * STREAM_RUNNING),
        );
    }

    #[test]
    fn a_new_mode_reprograms_the_generator_hub_scaler_stream_and_clock() {
        let regs = Registers::default();
        lit_on(&regs, 0);
        lit_output(&regs, 0, 3);
        let (mut engine, _) =
            DisplayEngine::take(&regs, (3, 1, 2), (BASE, CLOCK_BASE), (1920, 1080)).unwrap();
        assert_eq!(
            engine.output(),
            Some(LitOutput {
                timing_generator: 0,
                stream: 3,
                link_pixel_hz: 148_500_000,
                back_end: 3,
                hot_plug: 0,
                embedded: false,
                lanes: 1,
            })
        );
        let timing = Timing::reduced_blanking(1280, 720, 60).unwrap();
        engine
            .set_mode(&timing, 0xf4_0080_0000, 1280, &mut || {
                follow_enables(&regs, 0, 3);
                true
            })
            .unwrap();
        let otg = |place| regs.get(at(place, OTG_STRIDE, 0));
        assert_eq!(otg(OTG_H_TOTAL), 1360 - 1);
        assert_eq!(otg(OTG_H_BLANK), pair(1352, 72));
        assert_eq!(otg(OTG_H_SYNC), pair(0, 32));
        assert_eq!(otg(OTG_V_SYNC_CONTROL) & SYNC_NEGATIVE, SYNC_NEGATIVE);
        assert_eq!(otg(OTG_CONTROL) & MASTER_ENABLE, MASTER_ENABLE);
        assert_eq!(regs.get(clock_at(DP_DTO_PHASE, 0)), timing.clock_khz * 1000);
        assert_eq!(
            regs.get(at(VIEWPORT_DIMENSION, HUBP_STRIDE, 0)),
            pair(1280, 720)
        );
        assert_eq!(regs.get(at(SURFACE_PITCH, HUBP_STRIDE, 0)), 1279);
        assert_eq!(regs.get(at(RECOUT_SIZE, DPP_STRIDE, 0)), pair(1280, 720));
        let msa = |place| regs.get(at(place, STREAM_STRIDE, 3));
        assert_eq!(msa(DP_MSA_SIZE), pair(720, 1280));
        assert_eq!(msa(DP_MSA_STARTS) >> HIGH_HALF_SHIFT, 72);
        assert_eq!(msa(DP_STREAM_CONTROL) & STREAM_ENABLE, STREAM_ENABLE);
        let faster = Timing::reduced_blanking(3840, 2160, 60).unwrap();
        assert_eq!(
            engine.set_mode(&faster, 0, 3840, &mut || true),
            Err(Refusal::BeyondLink)
        );
        engine.retrained(1, 162_000);
        assert_eq!(
            engine.set_mode(&timing, 0xf4_0080_0000, 1280, &mut || true),
            Err(Refusal::BeyondLink)
        );
    }

    #[test]
    fn a_tmds_output_s_mode_leaves_the_displayport_stream_and_its_clock_alone() {
        let regs = Registers::default();
        lit_on(&regs, 0);
        lit_output(&regs, 0, 3);
        let (mut engine, _) =
            DisplayEngine::take(&regs, (3, 1, 2), (BASE, CLOCK_BASE), (1920, 1080)).unwrap();
        engine.signal = Signal::Hdmi;
        engine.fresh_link_khz = Some(0);
        let timing = Timing::reduced_blanking(1280, 720, 60).unwrap();
        engine
            .set_mode(&timing, 0xf4_0080_0000, 1280, &mut || {
                follow_enables(&regs, 0, 3);
                true
            })
            .unwrap();
        assert_eq!(regs.get(at(OTG_H_TOTAL, OTG_STRIDE, 0)), 1360 - 1);
        assert_eq!(regs.get(clock_at(DP_DTO_PHASE, 0)), 148_500_000);
        assert_eq!(regs.get(at(DP_MSA_SIZE, STREAM_STRIDE, 3)), 0);
        assert_eq!(engine.fresh_link_khz, None);
    }

    #[test]
    fn the_back_end_feeding_the_stream_takes_the_training_patterns() {
        let regs = Registers::default();
        lit_on(&regs, 0);
        lit_output(&regs, 0, 1);
        let back_end = |place| at(place, BACK_END_STRIDE, 4);
        regs.set(back_end(DIG_BE_EN_CNTL), DIG_ENABLE);
        regs.set(
            back_end(DIG_BE_CNTL),
            (1 << 1) << FRONT_END_MASK_SHIFT | 2 << HOT_PLUG_SHIFT,
        );
        regs.set(back_end(DP_CONFIG), 3);
        regs.set(back_end(DP_LINK_CNTL), TRAINING_COMPLETE);
        let (engine, _) =
            DisplayEngine::take(&regs, (3, 1, 2), (BASE, CLOCK_BASE), (1920, 1080)).unwrap();
        let output = engine.output().unwrap();
        assert_eq!((output.back_end, output.hot_plug, output.lanes), (4, 2, 4));
        engine.send_training_pattern(2);
        assert_eq!(regs.get(back_end(DP_DPHY_TRAINING_PATTERN_SEL)), 1);
        assert_eq!(regs.get(back_end(DP_LINK_CNTL)) & TRAINING_COMPLETE, 0);
        engine.send_training_pattern(0);
        assert_eq!(
            regs.get(back_end(DP_LINK_CNTL)) & TRAINING_COMPLETE,
            TRAINING_COMPLETE
        );
        engine.set_lanes(2);
        assert_eq!(regs.get(back_end(DP_CONFIG)) & LANES_MASK, 1);
    }

    #[test]
    fn a_pipe_without_a_displayport_dto_keeps_its_mode() {
        let regs = Registers::default();
        lit_on(&regs, 0);
        lit_output(&regs, 0, 0);
        regs.set(clock_at(PIXEL_RATE_CONTROL, 0), 0);
        let (mut engine, _) =
            DisplayEngine::take(&regs, (3, 0, 0), (BASE, CLOCK_BASE), (1920, 1080)).unwrap();
        let timing = Timing::reduced_blanking(1280, 720, 60).unwrap();
        assert_eq!(
            engine.set_mode(&timing, 0, 1280, &mut || true),
            Err(Refusal::NoDisplayPortOutput)
        );
    }

    #[test]
    fn other_versions_sizes_and_formats_are_refused() {
        let regs = Registers::default();
        lit_on(&regs, 0);
        assert_eq!(
            DisplayEngine::take(&regs, (4, 0, 0), (BASE, CLOCK_BASE), (1920, 1080)).err(),
            Some(Refusal::UnknownVersion)
        );
        assert_eq!(
            DisplayEngine::take(&regs, (3, 2, 0), (BASE, CLOCK_BASE), (1280, 800)).err(),
            Some(Refusal::NothingLit)
        );
        regs.set(at(SURFACE_CONFIG, HUBP_STRIDE, 0), 10);
        assert_eq!(
            DisplayEngine::take(&regs, (3, 0, 1), (BASE, CLOCK_BASE), (1920, 1080)).err(),
            Some(Refusal::UnknownFormat)
        );
    }

    #[test]
    fn dcn_2_moves_the_dpp_the_request_timing_and_the_dig_controls() {
        assert_eq!(Generation::Dcn2.place(SCALER_MODE), 0x0cec);
        assert_eq!(Generation::Dcn2.place(DPP_CURSOR_CONTROL), 0x0ce0);
        assert_eq!(Generation::Dcn2.place(RECOUT_SIZE), 0x0d03);
        assert_eq!(Generation::Dcn2.place(BLANK_OFFSET_0), 0x0646);
        assert_eq!(Generation::Dcn2.place(REF_FREQ_TO_PIX_FREQ), 0x065f);
        assert_eq!(Generation::Dcn2.place(DIG_FRONT_END_CONTROL), 0x2068);
        assert_eq!(Generation::Dcn2.place(DIG_BE_EN_CNTL), 0x20b0);
        assert_eq!(Generation::Dcn2.place(OTG_CONTROL), OTG_CONTROL);
        assert_eq!(Generation::Dcn30.place(SCALER_MODE), SCALER_MODE);
    }

    #[test]
    fn later_dcn_3_versions_move_the_request_timing_the_dig_and_the_encoder() {
        assert_eq!(Generation::Dcn31.place(DIG_BE_CNTL), 0x20b0);
        assert_eq!(Generation::Dcn314.place(DIG_BE_CNTL), 0x20b1);
        assert_eq!(Generation::Dcn314.place(DST_DIMENSIONS), 0x0646);
        assert_eq!(Generation::Dcn32.place(DST_DIMENSIONS), 0x0645);
        assert_eq!(Generation::Dcn32.place(REF_FREQ_TO_PIX_FREQ), 0x065c);
        assert_eq!(Generation::Dcn32.place(OTG_UPDATE_LOCK), 0x1b8a);
        assert_eq!(Generation::Dcn35.place(DIG_FRONT_END_CONTROL), 0x2093);
        assert_eq!(Generation::Dcn35.place(DIG_BE_EN_CNTL), 0x20bd);
        assert_eq!(Generation::Dcn35.place(DP_MSA_TOTALS), 0x2162);
        assert_eq!(Generation::Dcn35.place(OTG_UPDATE_MODE), 0x1b83);
        assert_eq!(Generation::Dcn35.place(OTG_CONTROL), 0x1b43);
        assert_eq!(Generation::Dcn35.place(OTG_V_BLANK), 0x1b38);
        assert_eq!(Generation::Dcn35.place(OTG_V_TOTAL), OTG_V_TOTAL);
        assert_eq!(Generation::Dcn35.place(OTG_DOUBLE_BUFFER), 0x1b5c);
        assert_eq!(Generation::Dcn35.stride(STREAM_STRIDE), 0x124);
        assert_eq!(Generation::Dcn35.stride(OTG_STRIDE), OTG_STRIDE);
        assert!(knows((2, 1, 0)) && !knows((2, 2, 0)) && !knows((1, 0, 0)));
    }

    #[test]
    fn a_smaller_surface_is_stretched_over_the_screen_by_the_scaler() {
        let regs = Registers::default();
        lit_on(&regs, 0);
        let (mut engine, _) =
            DisplayEngine::take(&regs, (3, 1, 2), (BASE, CLOCK_BASE), (1920, 1080)).unwrap();
        engine
            .show_scaled(0xf4_0080_0000, 1280, (1280, 720))
            .unwrap();
        assert_eq!(
            regs.get(at(VIEWPORT_DIMENSION, HUBP_STRIDE, 0)),
            pair(1280, 720)
        );
        assert_eq!(regs.get(at(RECOUT_SIZE, DPP_STRIDE, 0)), pair(1920, 1080));
        assert_eq!(regs.get(at(SCALER_H_RATIO, DPP_STRIDE, 0)), (2 << 24) / 3);
        assert_eq!(
            regs.get(at(SCALER_MODE, DPP_STRIDE, 0)) & SCALER_MODE_MASK,
            SCALER_MODE_RGB
        );
        assert_eq!(
            engine.show_scaled(0, 2560, (2560, 1440)),
            Err(Refusal::UnfitTiming)
        );
    }

    #[test]
    fn a_cursor_off_the_left_starts_at_the_edge_and_skips_its_hidden_part() {
        let regs = Registers::default();
        lit_on(&regs, 0);
        let (engine, _) =
            DisplayEngine::take(&regs, (3, 5, 0), (BASE, CLOCK_BASE), (1920, 1080)).unwrap();
        engine.show_cursor(0xf4_0100_0000, -10, 20);
        assert_eq!(regs.get(at(CURSOR_HOT_SPOT, HUBP_STRIDE, 0)), 10 << 16);
        assert_eq!(regs.get(at(CURSOR_POSITION, HUBP_STRIDE, 0)), 20);
        assert_eq!(
            regs.get(at(CURSOR_CONTROL, HUBP_STRIDE, 0)) & CURSOR_ENABLE,
            1
        );
        assert_eq!(
            regs.get(at(DPP_CURSOR_CONTROL, DPP_STRIDE, 0)) & CURSOR_ENABLE,
            1
        );
        engine.hide_cursor();
        assert_eq!(
            regs.get(at(CURSOR_CONTROL, HUBP_STRIDE, 0)) & CURSOR_ENABLE,
            0
        );
        assert_eq!(
            regs.get(at(DPP_CURSOR_CONTROL, DPP_STRIDE, 0)) & CURSOR_ENABLE,
            0
        );
    }
}
