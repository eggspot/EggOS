//! Intel's display engine, display versions 9 to 14 (Skylake to Meteor Lake; D268): the pipe and
//! primary plane the firmware left lit are taken over as they are (no mode setting), the plane
//! is flipped between two buffers the driver maps into the global GTT, and the 64x64 ARGB cursor
//! plane shows the pointer.

use crate::io::RegisterIo;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU16, Ordering};

/// Whether device `device` has a display-9 engine (Skylake to Comet Lake).
pub fn is_display_9(device: u16) -> bool {
    is_supported(device) && !DISPLAY_11_AND_LATER.contains(&((device >> 8) as u8))
}

/// Whether device `device` has a display-11 engine (Ice Lake, Jasper and Elkhart Lake).
pub fn is_display_11(device: u16) -> bool {
    DISPLAY_11.contains(&((device >> 8) as u8))
}

/// Whether device `device` has a display-12 or display-13 engine (Tiger, Rocket, Alder and
/// Raptor Lake), which D498 lights like display 11 with its moved registers.
pub fn is_display_12(device: u16) -> bool {
    DISPLAY_12_AND_13.contains(&((device >> 8) as u8))
}

/// Whether device `device` has a display-14 engine (Meteor and Arrow Lake), whose ports A and
/// B have C10 PHYs (D527).
pub fn is_display_14(device: u16) -> bool {
    (device >> 8) as u8 == DISPLAY_14
}

/// How the pipe the firmware lit reaches a screen whose link can be lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LitSignal {
    DisplayPort,
    ScrambledHdmi,
}

/// Whether [`DisplayEngine::set_mode`] lights a port on device `device`: display 9's, 11's,
/// 12's, 13's and 14's (D447, D465, D498, D527).
pub fn sets_modes(device: u16) -> bool {
    is_display_9(device) || is_display_11(device) || is_display_12(device) || is_display_14(device)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Generation {
    Display9,
    Display11,
    Display12,
    Display14,
}

impl Generation {
    fn of(device: u16) -> Self {
        if is_display_14(device) {
            Self::Display14
        } else if is_display_12(device) {
            Self::Display12
        } else if is_display_11(device) {
            Self::Display11
        } else {
            Self::Display9
        }
    }

    fn transcoder_clock_shift(self) -> u32 {
        match self {
            Self::Display12 | Self::Display14 => TRANS_CLK_PORT_SHIFT_12,
            _ => TRANS_CLK_PORT_SHIFT,
        }
    }

    fn port_select(self, port: usize) -> u32 {
        match self {
            Self::Display12 | Self::Display14 => (port as u32 + 1) << DDI_PORT_SHIFT_12,
            _ => (port as u32) << DDI_PORT_SHIFT,
        }
    }

    fn port_select_mask(self) -> u32 {
        match self {
            Self::Display12 | Self::Display14 => 0xf << DDI_PORT_SHIFT_12,
            _ => 0x7 << DDI_PORT_SHIFT,
        }
    }

    fn combo_pll_configuration(self) -> usize {
        match self {
            Self::Display12 => COMBO_PLL_CONFIGURATION_12,
            _ => COMBO_PLL_CONFIGURATION,
        }
    }

    fn pattern_register(self, port: usize, pipe: usize) -> usize {
        match self {
            Self::Display12 | Self::Display14 => DP_TP_CTL_12 + pipe * TRANSCODER_STRIDE,
            _ => DP_TP_CTL + port * PORT_REGISTER_STRIDE,
        }
    }
}

/// Intel's PCI vendor id.
pub const VENDOR_INTEL: u16 = 0x8086;
/// The bytes of one global-GTT page.
pub const GTT_PAGE: u64 = 4096;
/// The alignment of a plane's or the cursor's surface in the global GTT.
pub const SURFACE_ALIGNMENT: u64 = 256 * 1024;
/// The cursor's side, in pixels.
pub const CURSOR_SIDE: u32 = 64;
/// The bytes of the cursor's image.
pub const CURSOR_BYTES: usize = (CURSOR_SIDE * CURSOR_SIDE * 4) as usize;

/// The devices the `intel-display` driver module takes (#221): Intel's display controllers
/// (PCI class 03h, subclass 00h).
pub const MODULE_MATCHES: &[crate::module::index::ModuleMatch<'static>] =
    &[crate::module::index::ModuleMatch::PciVendorClass {
        vendor: VENDOR_INTEL,
        class: 0x03,
        subclass: 0x00,
    }];
/// How many pipes the engine may have.
pub const MAX_PIPES: usize = 4;
/// The PCI configuration register holding the graphics memory controls (`GGC`).
pub const GRAPHICS_CONTROL: u16 = 0x50;

const PIPE_STRIDE: usize = 0x1000;
const PLANE_CTL: usize = 0x70180;
const PLANE_STRIDE: usize = 0x70188;
const PLANE_SIZE: usize = 0x70190;
const PLANE_SURF: usize = 0x7019c;
const PLANE_SURFLIVE: usize = 0x701ac;
const CUR_CTL: usize = 0x70080;
const CUR_BASE: usize = 0x70084;
const CUR_POS: usize = 0x70088;
const GTT_FLUSH: usize = 0x101008;
const DDI_BUF_CTL: usize = 0x64000;
const DP_TP_CTL: usize = 0x64040;
const PORT_REGISTER_STRIDE: usize = 0x100;
const DDI_BUF_ENABLE: u32 = 1 << 31;
const DDI_PORT_WIDTH_SHIFT: u32 = 1;
const DDI_BUF_SWING_SHIFT: u32 = 24;
const TYPE_C_PHY_OWNERSHIP: u32 = 1 << 6;
const DP_TP_ENABLE: u32 = 1 << 31;
const DP_TP_PATTERN_SHIFT: u32 = 8;
const DP_TP_PATTERN_1: u32 = 0;
const DP_TP_PATTERN_2: u32 = 1;
const DP_TP_NORMAL: u32 = 3;
const DPLL_CTRL1: usize = 0x6c058;
const DPLL_CTRL2: usize = 0x6c05c;
const DPLL_STATUS: usize = 0x6c060;
const DPLL_ENABLES: [usize; 4] = [0x46010, 0x46014, 0x46040, 0x46060];
const DPLLS_FOR_PORTS: [usize; 3] = [1, 2, 3];
const PLL_ENABLE: u32 = 1 << 31;
const DDI_CLOCK_SELECT: usize = 0x46100;
const DDI_CLOCK_TYPE_C_PLL: u32 = 0x8 << 28;
const HBR2: u8 = 0x14;
const TRANSCODER: usize = 0x60000;
const TRANSCODER_STRIDE: usize = 0x1000;
const PIPE_SOURCE: usize = 0x1c;
const DATA_M: usize = 0x30;
const DATA_N: usize = 0x34;
const LINK_M: usize = 0x40;
const LINK_N: usize = 0x44;
const TU_SHIFT: u32 = 25;
const DDI_FUNC_CTL: usize = 0x60400;
const DDI_FUNC_ENABLE: u32 = 1 << 31;
const DDI_PORT_SHIFT: u32 = 28;
const DDI_MODE_MASK: u32 = 7 << 24;
const DDI_MODE_DP_SST: u32 = 2 << 24;
const DDI_BUF_IDLE: u32 = 1 << 7;
const LINK_SHAPE: u32 = 0x100;
const LANES_MASK: u8 = 0x1f;
const DDI_MODE_128B132B: u32 = 4 << 24;
const TRANS_DP2_CTL: usize = 0x600a0;
const DP2_128B132B_CODING: u32 = 1 << 31;
const DDI_BUF_PORT_REVERSAL: u32 = 1 << 16;
const MOST_DIGITAL_PORTS: usize = 9;
const PIN_ASSIGNMENT_C: u8 = 3;
const UHBR20_CENTIGBPS: u32 = 2000;
const DDI_SYNC_VERTICAL_HIGH: u32 = 1 << 17;
const DDI_SYNC_HORIZONTAL_HIGH: u32 = 1 << 16;
const DDI_BPC_10: u32 = 1 << 20;
const DDI_BPC_12: u32 = 3 << 20;
const DDI_HDMI_SCRAMBLING: u32 = 1 << 0;
const DDI_HIGH_TMDS_CHARACTER_RATE: u32 = 1 << 4;
const PIPE_BPC_10: u32 = 1 << 5;
const PIPE_BPC_12: u32 = 3 << 5;
const VIDEO_DIP_OFFSET: usize = 0x200;
const VIDEO_DIP_GCP: usize = 0x210;
const VIDEO_DIP_AVI_DATA: usize = 0x220;
const VIDEO_DIP_AVI: u32 = 1 << 12;
const VIDEO_DIP_GCP_ENABLE: u32 = 1 << 16;
const GCP_COLOUR_INDICATION: u32 = 1 << 2;
const HDMI_1_4_MAX_KHZ: u32 = 300_000;
const HDMI_2_0_MAX_KHZ: u32 = 594_000;
const TRANS_CLK_SEL: usize = 0x46140;
const TRANS_CLK_PORT_SHIFT: u32 = 29;
const PIPE_CONF: usize = 0x70008;
const PIPE_CONF_ENABLE: u32 = 1 << 31;
const BITS_PER_PIXEL: u32 = 24;
const MASTER_INTERRUPT: usize = 0x44200;
const MASTER_ENABLE: u32 = 1 << 31;
const MASTER_PIPE_SHIFT: u32 = 16;
const GFX_MASTER_INTERRUPT: usize = 0x19_0010;
const GFX_MASTER_DISPLAY: u32 = 1 << 16;
const PIPE_INTERRUPT_MASK: usize = 0x44404;
const PIPE_INTERRUPT_IDENTITY: usize = 0x44408;
const PIPE_INTERRUPT_ENABLE: usize = 0x4440c;
const PIPE_INTERRUPT_STRIDE: usize = 0x10;
const PIPE_VBLANK: u32 = 1;
const DIGITAL_PORTS: usize = 5;
const PIPE_CONF_RUNNING: u32 = 1 << 30;
const STOP_POLLS: u32 = 1_000_000;
const TRANS_MSA_MISC: usize = 0x410;
const MSA_SYNCHRONOUS_CLOCK: u32 = 1;
const MSA_8_BITS: u32 = 1 << 5;
const CORE_CLOCK: usize = 0x46000;
const CORE_CLOCK_MASK: u32 = 0x7ff;
const SOUTH_HOTPLUG_LIVE: usize = 0xc_4000;
const SOUTH_HOTPLUG_CONTROL: usize = 0xc_4030;
const SOUTH_TYPE_C_HOTPLUG_CONTROL: usize = 0xc_4034;
const SOUTH_LIVE_FIRST_BIT: u32 = 16;
const SOUTH_HOTPLUG_CAUSES: u32 = 0x3333_3333;
const SOUTH_9_HOTPLUG_CAUSES: u32 = 0x0303_0303;
const SOUTH_9_LIVE_BITS: [u32; 4] = [24, 21, 22, 23];
const SOUTH_9_ENABLE_BITS: [u32; 4] = [28, 4, 12, 20];
const HOTPLUG_NIBBLE_ENABLE: u32 = 1 << 3;
const DPLL_FIELD: u32 = 0x3f;
const DISPLAY_9_PORTS: [usize; 3] = [1, 2, 3];
const DISPLAY_11: [u8; 2] = [0x8a, 0x4e];
const DISPLAY_12_AND_13: [u8; 4] = [0x9a, 0x4c, 0x46, 0xa7];
const COMBO_PLL_CONFIGURATION_12: usize = 0x16_4284;
const DP_TP_CTL_12: usize = 0x60540;
const DDI_PORT_SHIFT_12: u32 = 27;
const TRANS_CLK_PORT_SHIFT_12: u32 = 28;
const COMBO_PORTS: usize = 2;
const COMBO_PLL_ENABLES: [usize; 2] = [0x46010, 0x46014];
const COMBO_PLL_CONFIGURATION: usize = 0x16_4000;
const COMBO_PLL_STRIDE: usize = 8;
const PLL_POWER_ENABLE: u32 = 1 << 27;
const PLL_POWER_STATE: u32 = 1 << 26;
const PLL_LOCKED: u32 = 1 << 30;
const PORT_CLOCK_ROUTING: usize = 0x16_4280;
const PORT_CLOCK_OFF_SHIFT: u32 = 10;
const STRAPS: usize = 0x51004;
const REFERENCE_SHIFT: u32 = 29;
const DPLL_CONFIGURATION: usize = 0x6c040;
const DPLL_CONFIGURATION_STRIDE: usize = 8;
const DPLL_OVERRIDE: u32 = 1;
const DPLL_HDMI_MODE: u32 = 1 << 5;
const DDI_MODE_HDMI: u32 = 0;
const DISPLAY_11_AND_LATER: [u8; 9] = [0x8a, 0x4e, 0x9a, 0x4c, 0x46, 0xa7, 0x4f, 0x56, 0x7d];
const DISPLAY_14: u8 = 0x7d;

const PLANE_ENABLE: u32 = 1 << 31;
const PLANE_FORMAT_SHIFT: u32 = 23;
const PLANE_FORMAT_MASK: u32 = 0x1f;
const PLANE_FORMAT_XRGB_8888: u32 = 8;
const PLANE_ORDER_RGBX: u32 = 1 << 20;
const PLANE_TILING_SHIFT: u32 = 10;
const PLANE_TILING_MASK: u32 = 0x7;
const PLANE_STRIDE_MASK: u32 = 0xfff;
const STRIDE_UNIT: u32 = 64;
const SURFACE_MASK: u32 = 0xffff_f000;
const CURSOR_MODE_64_ARGB: u32 = 0x27;
const CURSOR_NEGATIVE: u32 = 1 << 15;
const CURSOR_FIELD: u32 = 0x7fff;
const GTT_PRESENT: u64 = 1;
const GTT_FLUSH_ENABLE: u32 = 1;
const GTT_SIZE_SHIFT: u16 = 6;
const GTT_SIZE_MASK: u16 = 0x3;
const GTT_ENTRY_BYTES: u64 = 8;

const DISPLAY_9_TO_14: [u8; 13] = [
    0x19, 0x31, 0x3e, 0x46, 0x4c, 0x4e, 0x59, 0x7d, 0x87, 0x8a, 0x9a, 0x9b, 0xa7,
];
/// Why the display engine is not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A device this driver does not know.
    UnknownDevice,
    /// No pipe's primary plane is lit.
    NothingLit,
    /// The lit plane is tiled, or not 32-bit XRGB in BGRX order.
    UnsupportedPlane,
    /// The global GTT is too small for the driver's buffers.
    NoGttSpace,
    /// A flip did not take before the deadline.
    FlipTimedOut,
}

impl Refusal {
    /// The reason, for the console.
    pub fn description(self) -> &'static str {
        match self {
            Refusal::UnknownDevice => "an Intel graphics device this driver does not know",
            Refusal::NothingLit => "the firmware lit no display on it",
            Refusal::UnsupportedPlane => "the firmware's plane is tiled or not 32-bit XRGB",
            Refusal::NoGttSpace => "its graphics translation table has no room",
            Refusal::FlipTimedOut => "the display did not take a new frame in time",
        }
    }
}

/// Whether `device` is one of Intel's integrated graphics devices with display versions 9 to 14,
/// by its device id's high byte (discrete cards, whose surfaces live in their own memory, are
/// not).
pub fn is_supported(device: u16) -> bool {
    DISPLAY_9_TO_14.contains(&((device >> 8) as u8))
}

/// The bytes the global GTT translates, from the `GGC` register's GTT size field: 1, 2 or 4 MiB
/// of 8-byte entries, each translating one 4 KiB page.
pub fn gtt_span(graphics_control: u16) -> u64 {
    match (graphics_control >> GTT_SIZE_SHIFT) & GTT_SIZE_MASK {
        0 => 0,
        size => ((1u64 << size) << 20) / GTT_ENTRY_BYTES * GTT_PAGE,
    }
}

/// The plane the firmware left lit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitPlane {
    /// Its pipe, 0 for A.
    pub pipe: usize,
    /// Its visible width and height, in pixels.
    pub width: u32,
    pub height: u32,
    /// Its row length in bytes.
    pub stride_bytes: u32,
    /// Where its surface is in the global GTT.
    pub surface: u32,
}

/// The stride, in bytes, the driver's buffers use for `width` pixels.
pub fn stride_for(width: u32) -> u32 {
    (width * 4).next_multiple_of(STRIDE_UNIT)
}

/// The cursor position register's value for a top-left corner at (`x`, `y`), which may be off
/// the screen to the left or top.
pub fn cursor_position(x: i32, y: i32) -> u32 {
    let field = |value: i32| {
        let magnitude = value.unsigned_abs().min(CURSOR_FIELD);
        if value < 0 {
            magnitude | CURSOR_NEGATIVE
        } else {
            magnitude
        }
    };
    field(x) | (field(y) << 16)
}

/// The global GTT entry that maps the page at device address `page`.
pub fn gtt_entry(page: u64) -> u64 {
    (page & !(GTT_PAGE - 1)) | GTT_PRESENT
}

/// The display engine, through its registers in `regs` (BAR 0), whose second half is the global
/// GTT.
#[derive(Debug)]
pub struct DisplayEngine<R: RegisterIo> {
    regs: R,
    gtt_offset: usize,
    pipe: usize,
    generation: Generation,
    type_c: Option<super::intel_type_c::Flavour>,
    wiring: super::intel_vbt::Wiring,
    connected: [Option<super::intel_type_c::Connected>; MOST_DIGITAL_PORTS],
    held_type_c: Arc<AtomicU16>,
}

/// What drives a digital port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortUse {
    /// Nothing does.
    Off,
    /// The first screen's pipe.
    First,
    /// Another pipe.
    Beside(usize),
    /// The embedded panel's own transcoder.
    Embedded,
}

impl<R: RegisterIo + Clone> DisplayEngine<R> {
    /// The same engine through the same registers, driving pipe `pipe`: a further screen's.
    pub fn on_pipe(&self, pipe: usize) -> Self {
        Self {
            regs: self.regs.clone(),
            pipe,
            connected: [None; MOST_DIGITAL_PORTS],
            held_type_c: self.held_type_c.clone(),
            ..*self
        }
    }
}

impl<R: RegisterIo> DisplayEngine<R> {
    /// The engine of device `device` behind `regs`, `bar_bytes` long, and the plane the
    /// firmware lit on it.
    pub fn take(regs: R, bar_bytes: usize, device: u16) -> Result<(Self, LitPlane), Refusal> {
        let mut engine = Self {
            regs,
            gtt_offset: bar_bytes / 2,
            pipe: 0,
            generation: Generation::of(device),
            type_c: super::intel_type_c::flavour(device),
            wiring: super::intel_vbt::Wiring::default(),
            connected: [None; MOST_DIGITAL_PORTS],
            held_type_c: Arc::new(AtomicU16::new(0)),
        };
        let lit = (0..MAX_PIPES)
            .find(|&pipe| engine.plane(PLANE_CTL, pipe) & PLANE_ENABLE != 0)
            .ok_or(Refusal::NothingLit)?;
        engine.pipe = lit;
        let control = engine.plane(PLANE_CTL, lit);
        let format = (control >> PLANE_FORMAT_SHIFT) & PLANE_FORMAT_MASK;
        let tiling = (control >> PLANE_TILING_SHIFT) & PLANE_TILING_MASK;
        if format != PLANE_FORMAT_XRGB_8888 || tiling != 0 || control & PLANE_ORDER_RGBX != 0 {
            return Err(Refusal::UnsupportedPlane);
        }
        let size = engine.plane(PLANE_SIZE, lit);
        let plane = LitPlane {
            pipe: lit,
            width: (size & 0xffff) + 1,
            height: (size >> 16) + 1,
            stride_bytes: (engine.plane(PLANE_STRIDE, lit) & PLANE_STRIDE_MASK) * STRIDE_UNIT,
            surface: engine.plane(PLANE_SURF, lit) & SURFACE_MASK,
        };
        Ok((engine, plane))
    }

    fn plane(&self, register: usize, pipe: usize) -> u32 {
        self.regs.read32(register + pipe * PIPE_STRIDE)
    }

    /// Maps the device pages `pages` at global-GTT address `at` on, one entry each.
    pub fn map(&self, at: u64, pages: &mut dyn Iterator<Item = u64>) {
        let mut entry = self.gtt_offset + (at / GTT_PAGE) as usize * GTT_ENTRY_BYTES as usize;
        for page in pages {
            let value = gtt_entry(page);
            self.regs.write32(entry, value as u32);
            self.regs.write32(entry + 4, (value >> 32) as u32);
            entry += GTT_ENTRY_BYTES as usize;
        }
        let _ = self.regs.read32(entry - GTT_ENTRY_BYTES as usize);
        self.regs.write32(GTT_FLUSH, GTT_FLUSH_ENABLE);
    }

    /// Has the lit pipe interrupt at each vertical blank (D443): its interrupt unmasked and
    /// enabled, and the display's (and, on display 11 and later, the graphics') master switch
    /// on, for device `device`.
    pub fn interrupt_on_vblank(&self, device: u16) {
        let at = PIPE_INTERRUPT_STRIDE * self.pipe;
        self.regs.write32(PIPE_INTERRUPT_IDENTITY + at, PIPE_VBLANK);
        self.regs.write32(PIPE_INTERRUPT_MASK + at, !PIPE_VBLANK);
        self.regs.write32(PIPE_INTERRUPT_ENABLE + at, PIPE_VBLANK);
        self.regs.write32(
            MASTER_INTERRUPT,
            MASTER_ENABLE | 1 << (MASTER_PIPE_SHIFT + self.pipe as u32),
        );
        if DISPLAY_11_AND_LATER.contains(&((device >> 8) as u8)) {
            self.regs
                .write32(GFX_MASTER_INTERRUPT, MASTER_ENABLE | GFX_MASTER_DISPLAY);
        }
    }

    /// Clears the lit pipe's vertical-blank cause, so the next one interrupts again: the master
    /// switch off, the cause written back, the switch on.
    pub fn acknowledge_vblank(&self) {
        let master = self.regs.read32(MASTER_INTERRUPT);
        self.regs.write32(MASTER_INTERRUPT, master & !MASTER_ENABLE);
        let at = PIPE_INTERRUPT_STRIDE * self.pipe;
        let cause = self.regs.read32(PIPE_INTERRUPT_IDENTITY + at);
        self.regs.write32(PIPE_INTERRUPT_IDENTITY + at, cause);
        self.regs.write32(MASTER_INTERRUPT, master | MASTER_ENABLE);
    }

    /// What the sink on digital port `port` (0 is port A) says over its AUX channel (D445): its
    /// link capabilities and its EDID, each when it answers. A display 14 Type-C port
    /// the display's own PHY drives also offers the sink's 128b/132b rates up to 20 Gbps.
    pub fn probe_sink(
        &self,
        port: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> (
        Option<super::intel_aux::LinkCapabilities>,
        Option<crate::edid::Edid>,
    ) {
        let mut dpcd = [0u8; super::intel_aux::MOST_READ];
        let channel = self.aux_channel(port);
        let link = super::intel_aux::read_dpcd(
            &self.regs,
            channel,
            super::intel_aux::RECEIVER_CAPABILITIES,
            &mut dpcd,
            keep_waiting,
        )
        .ok()
        .and_then(|()| super::intel_aux::link_capabilities(&dpcd));
        let uhbr_centigbps = self.uhbr_centigbps(port);
        let link = link.map(|link| {
            let mut rates = [0u8];
            let listed = uhbr_centigbps > 0
                && super::intel_aux::read_dpcd(
                    &self.regs,
                    channel,
                    super::intel_aux::UHBR_RATES,
                    &mut rates,
                    keep_waiting,
                )
                .is_ok();
            let coding = dpcd[super::intel_aux::MAIN_LINK_CHANNEL_CODING as usize];
            match listed {
                true => link.with_uhbr(coding, rates[0], uhbr_centigbps),
                false => link,
            }
        });
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        let edid = super::intel_aux::read_edid(&self.regs, channel, &mut block, keep_waiting)
            .ok()
            .and_then(|()| crate::edid::Edid::parse(&block));
        (link, edid)
    }

    fn uhbr_centigbps(&self, port: usize) -> u32 {
        let own_phy = self.is_type_c(port) && !self.through_thunderbolt(port);
        match self.generation == Generation::Display14 && own_phy {
            true => UHBR20_CENTIGBPS,
            false => 0,
        }
    }

    fn aux_channel(&self, port: usize) -> super::intel_aux::Channel {
        use super::intel_aux::Channel;
        let channel = match self.generation {
            Generation::Display14 if self.is_type_c(port) => {
                Channel::meteor_type_c(port - super::intel_type_c::FIRST_PORT)
            }
            _ => Channel::of_port(port),
        };
        match self.through_thunderbolt(port) {
            true => channel.through_thunderbolt(),
            false => channel,
        }
    }

    /// How the board's VBT names its ports for this engine: display 13 and later put the
    /// Type-C ports first.
    pub fn port_names(&self) -> super::intel_vbt::PortNames {
        use super::intel_type_c::Flavour;
        match (self.generation, self.type_c) {
            (Generation::Display14, _) | (_, Some(Flavour::Alder)) => {
                super::intel_vbt::PortNames::TypeCFirst
            }
            _ => super::intel_vbt::PortNames::Direct,
        }
    }

    /// Takes the board's wiring from its VBT: which ports have their lanes reversed and which
    /// Type-C ports are legacy connectors.
    pub fn use_wiring(&mut self, wiring: super::intel_vbt::Wiring) {
        self.wiring = wiring;
    }

    /// How the board wires port `port`, when its VBT names it.
    pub fn wiring_of(&self, port: usize) -> Option<super::intel_vbt::PortWiring> {
        self.wiring.ports.get(port).copied().flatten()
    }

    fn reversed(&self, port: usize) -> bool {
        self.wiring_of(port)
            .is_some_and(|wiring| wiring.lane_reversal)
    }

    fn through_thunderbolt(&self, port: usize) -> bool {
        self.connected_on(port)
            .is_some_and(|connected| connected.mode == super::intel_type_c::Mode::Thunderbolt)
    }

    fn connected_on(&self, port: usize) -> Option<super::intel_type_c::Connected> {
        self.connected.get(port).copied().flatten()
    }

    fn pin_assignment(&self, port: usize) -> u8 {
        self.connected_on(port)
            .map_or(PIN_ASSIGNMENT_C, |connected| connected.pin_assignment)
    }

    /// Whether digital port `port` is one of the engine's Type-C ports (D525).
    pub fn is_type_c(&self, port: usize) -> bool {
        use super::intel_type_c::{first_port, ports};
        self.type_c.is_some_and(|flavour| {
            (first_port(flavour)..first_port(flavour) + ports(flavour)).contains(&port)
        })
    }

    /// The Type-C ports the engine has (D525), counted from port D.
    pub fn type_c_ports(&self) -> usize {
        match self.type_c {
            Some(super::intel_type_c::Flavour::Meteor) => super::intel_cx0::TYPE_C_PORTS,
            Some(flavour) => super::intel_type_c::ports(flavour),
            None => 0,
        }
    }

    /// Connects Type-C port `index` (0 for port D) and turns its AUX power on for what it
    /// carries (D525): DisplayPort alternate mode, Thunderbolt, or a legacy connector when the
    /// board's VBT names the port neither USB-C nor Thunderbolt.
    pub fn connect_type_c(
        &mut self,
        index: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<super::intel_type_c::Connected, super::intel_type_c::TypeCError> {
        use super::intel_type_c::{Flavour, TypeCError, connect, first_port, power_aux};
        let flavour = self.type_c.ok_or(TypeCError::NotConnected)?;
        let port = first_port(flavour) + index;
        let legacy = self
            .wiring_of(port)
            .is_some_and(|wiring| wiring.legacy_type_c());
        let connected = match flavour {
            Flavour::Meteor => {
                let channel = super::intel_aux::Channel::meteor_type_c(index);
                if !channel.power_up(&self.regs, keep_waiting) {
                    return Err(TypeCError::NoAuxPower);
                }
                connect(&self.regs, flavour, index, legacy, keep_waiting)?
            }
            _ => {
                let connected = connect(&self.regs, flavour, index, legacy, keep_waiting)?;
                match flavour {
                    Flavour::Ice => super::intel_type_c::power_ice_aux(
                        &self.regs,
                        index,
                        connected.mode,
                        keep_waiting,
                    )?,
                    _ => power_aux(&self.regs, index, connected.mode, keep_waiting)?,
                }
                connected
            }
        };
        if let Some(slot) = self.connected.get_mut(connected.port) {
            *slot = Some(connected);
            self.held_type_c
                .fetch_or(1 << connected.port, Ordering::AcqRel);
        }
        Ok(connected)
    }

    /// Gives Type-C port `port`'s PHY back (D526), once nothing the display shows goes through
    /// it; Tiger Lake's PHYs go back into TC-cold with the last one.
    pub fn disconnect_type_c(
        &mut self,
        port: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), super::intel_type_c::TypeCError> {
        let (Some(flavour), Some(connected)) = (self.type_c, self.connected_on(port)) else {
            return Ok(());
        };
        self.connected[port] = None;
        let bit = 1u16 << port;
        let last = self.held_type_c.fetch_and(!bit, Ordering::AcqRel) & !bit == 0;
        super::intel_type_c::disconnect(&self.regs, flavour, &connected, last, keep_waiting)
    }

    /// What drives digital port `port` now.
    pub fn port_use(&self, port: usize) -> PortUse {
        let select = self.generation.port_select(port);
        let mask = self.generation.port_select_mask();
        let driving = (0..MAX_PIPES).find(|&pipe| {
            let function = self.regs.read32(DDI_FUNC_CTL + pipe * TRANSCODER_STRIDE);
            function & DDI_FUNC_ENABLE != 0 && function & mask == select
        });
        match driving {
            Some(pipe) if pipe == self.pipe => PortUse::First,
            Some(pipe) => PortUse::Beside(pipe),
            None if self.buffer_on(port) => PortUse::Embedded,
            None => PortUse::Off,
        }
    }

    /// The digital port the first screen is on; `None` for a panel on the embedded transcoder.
    pub fn first_port(&self) -> Option<usize> {
        (0..MOST_DIGITAL_PORTS).find(|&port| self.port_use(port) == PortUse::First)
    }

    fn buffer_on(&self, port: usize) -> bool {
        self.regs.read32(DDI_BUF_CTL + port * PORT_REGISTER_STRIDE) & DDI_BUF_ENABLE != 0
    }

    /// The pipe the engine drives.
    pub fn pipe(&self) -> usize {
        self.pipe
    }

    pub(super) fn regs(&self) -> &R {
        &self.regs
    }

    /// How the engine's power wells and data buffer are laid out.
    pub fn pipe_layout(&self) -> super::intel_pipe::Layout {
        use super::intel_pipe::Layout;
        match (self.generation, self.type_c) {
            (Generation::Display9, _) => Layout::Skylake,
            (Generation::Display14, _) | (_, Some(super::intel_type_c::Flavour::Alder)) => {
                Layout::Alder
            }
            _ => Layout::Ice,
        }
    }

    /// Whether port `port`, not a Type-C one, is one [`Self::set_mode`] can light.
    pub fn lights_directly(&self, port: usize) -> bool {
        match self.generation {
            Generation::Display9 => DISPLAY_9_PORTS.contains(&port),
            _ => port < COMBO_PORTS && !self.is_type_c(port),
        }
    }

    /// The engine's Type-C ports.
    pub fn type_c_range(&self) -> core::ops::Range<usize> {
        let first = self.type_c.map_or(0, super::intel_type_c::first_port);
        first..first + self.type_c_ports()
    }

    /// Whether the board wires port `port`; every port may be when there is no VBT.
    pub fn board_wires(&self, port: usize) -> bool {
        self.wiring_of(port).is_some() || self.wiring.ports.iter().all(Option::is_none)
    }

    /// Has the hardware follow whether something is plugged into port `port`.
    pub fn sense_plugs(&self, port: usize) {
        let enable = |place: usize, causes: u32, bit: u32| {
            let value = self.regs.read32(place) & !causes;
            self.regs.write32(place, value | bit);
        };
        if let Some(flavour) = self.type_c.filter(|_| self.is_type_c(port)) {
            let index = port - super::intel_type_c::first_port(flavour);
            super::intel_type_c::sense_plugs(&self.regs, flavour, index);
            enable(
                SOUTH_TYPE_C_HOTPLUG_CONTROL,
                SOUTH_HOTPLUG_CAUSES,
                HOTPLUG_NIBBLE_ENABLE << (4 * index),
            );
            return;
        }
        match self.generation {
            Generation::Display9 => enable(
                SOUTH_HOTPLUG_CONTROL,
                SOUTH_9_HOTPLUG_CAUSES,
                1 << SOUTH_9_ENABLE_BITS[port % 4],
            ),
            _ => enable(
                SOUTH_HOTPLUG_CONTROL,
                SOUTH_HOTPLUG_CAUSES,
                HOTPLUG_NIBBLE_ENABLE << (4 * port),
            ),
        }
    }

    /// Whether something is plugged into port `port` now.
    pub fn plugged(&self, port: usize) -> bool {
        if let Some(connected) = self.connected_on(port)
            && let Some(flavour) = self.type_c
        {
            return super::intel_type_c::still_live(&self.regs, flavour, &connected);
        }
        if let Some(flavour) = self.type_c.filter(|_| self.is_type_c(port)) {
            let index = port - super::intel_type_c::first_port(flavour);
            return super::intel_type_c::plugged(&self.regs, flavour, index);
        }
        let live = self.regs.read32(SOUTH_HOTPLUG_LIVE);
        let bit = match self.generation {
            Generation::Display9 => SOUTH_9_LIVE_BITS[port % 4],
            _ => SOUTH_LIVE_FIRST_BIT + port as u32,
        };
        live != u32::MAX && live & 1 << bit != 0
    }

    /// What Type-C port `port` carries, connecting it first when it is not yet.
    pub fn connected_type_c(
        &mut self,
        port: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<super::intel_type_c::Connected> {
        if let Some(connected) = self.connected_on(port) {
            return Some(connected);
        }
        let first = super::intel_type_c::first_port(self.type_c?);
        self.connect_type_c(port.checked_sub(first)?, keep_waiting)
            .ok()
    }

    /// Whether the display core's clock, as the firmware set it, moves `timing`'s pixels: one a
    /// clock on display 9, two later.
    pub fn core_clock_carries(&self, timing: &crate::edid::Timing) -> bool {
        let khz = match self.regs.read32(CORE_CLOCK) & CORE_CLOCK_MASK {
            0 => return true,
            field => field * 500 + 1000,
        };
        let pixels_a_clock = match self.generation {
            Generation::Display9 => 1,
            _ => 2,
        };
        timing.clock_khz <= khz * pixels_a_clock
    }

    /// Turns off the pipe showing on digital port `port`, if one does, the port's buffer and the
    /// clock no other port uses. The first screen's own port stays on; whether the port is off.
    pub fn turn_off_port(&mut self, port: usize) -> bool {
        match self.port_use(port) {
            PortUse::First | PortUse::Embedded => return false,
            PortUse::Beside(pipe) => self.stop_pipe(pipe),
            PortUse::Off => {}
        }
        let buffer = DDI_BUF_CTL + port * PORT_REGISTER_STRIDE;
        let value = self.regs.read32(buffer);
        self.regs.write32(buffer, value & !DDI_BUF_ENABLE);
        self.stop_clock(port);
        true
    }

    fn stop_pipe(&self, pipe: usize) {
        let at = |register: usize| register + pipe * PIPE_STRIDE;
        self.regs.write32(at(PLANE_CTL), 0);
        self.regs.write32(at(PLANE_SURF), 0);
        self.regs.write32(at(PIPE_CONF), 0);
        for _ in 0..STOP_POLLS {
            if self.regs.read32(at(PIPE_CONF)) & PIPE_CONF_RUNNING == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        self.regs
            .write32(DDI_FUNC_CTL + pipe * TRANSCODER_STRIDE, 0);
        self.regs.write32(TRANS_CLK_SEL + 4 * pipe, 0);
    }

    fn display_9_pll_used(&self, pll: usize, except: usize) -> bool {
        let routing = self.regs.read32(DPLL_CTRL2);
        (0..DIGITAL_PORTS).any(|port| {
            port != except
                && self.buffer_on(port)
                && routing >> (3 * port as u32 + 1) & 0x3 == pll as u32
        })
    }

    fn free_display_9_pll(&self, port: usize) -> Option<usize> {
        let pll = DPLLS_FOR_PORTS
            .into_iter()
            .find(|&pll| !self.display_9_pll_used(pll, port))?;
        self.regs.write32(DPLL_ENABLES[pll], 0);
        Some(pll)
    }

    fn combo_pll_used(&self, pll: usize, except: usize) -> bool {
        let routing = self.regs.read32(PORT_CLOCK_ROUTING);
        (0..COMBO_PORTS).any(|port| {
            port != except
                && self.buffer_on(port)
                && routing >> (2 * port as u32) & 0x3 == pll as u32
        })
    }

    fn stop_clock(&self, port: usize) {
        if let Some(flavour) = self.type_c.filter(|_| self.is_type_c(port)) {
            if self.generation != Generation::Display14 && !self.through_thunderbolt(port) {
                let index = port - super::intel_type_c::first_port(flavour);
                self.regs
                    .write32(super::intel_type_c::pll_enable(flavour, index), 0);
            }
            return;
        }
        match self.generation {
            Generation::Display9 if DISPLAY_9_PORTS.contains(&port) => {
                let routing = self.regs.read32(DPLL_CTRL2);
                let pll = (routing >> (3 * port as u32 + 1) & 0x3) as usize;
                self.regs
                    .write32(DPLL_CTRL2, routing | 1 << (15 + port as u32));
                if pll != 0 && !self.display_9_pll_used(pll, port) {
                    self.regs.write32(DPLL_ENABLES[pll], 0);
                }
            }
            Generation::Display11 | Generation::Display12 if port < COMBO_PORTS => {
                let routing = self.regs.read32(PORT_CLOCK_ROUTING);
                let pll = (routing >> (2 * port as u32) & 0x3) as usize;
                self.regs.write32(
                    PORT_CLOCK_ROUTING,
                    routing | 1 << (PORT_CLOCK_OFF_SHIFT + port as u32),
                );
                if pll < COMBO_PLL_ENABLES.len() && !self.combo_pll_used(pll, port) {
                    self.regs.write32(COMBO_PLL_ENABLES[pll], 0);
                }
            }
            _ => {}
        }
    }

    /// Trains the DisplayPort link on digital port `port`, driven by pipe `pipe`'s transcoder
    /// (D446): `lanes` lanes at link rate code `rate`, the training patterns set through
    /// `DP_TP_CTL` (the port's, or the transcoder's from display 12 on, D498) and the drive
    /// through the port's `DDI_BUF_CTL`, the sink's side through its AUX channel. The drive it
    /// settled on.
    pub fn train_port(
        &self,
        port: usize,
        pipe: usize,
        lanes: usize,
        rate: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<crate::display_port::Drive, crate::display_port::TrainingError> {
        let buffer = DDI_BUF_CTL + port * PORT_REGISTER_STRIDE;
        use super::intel_type_c::{Flavour, first_port};
        let alder = self.type_c == Some(Flavour::Alder);
        let thunderbolt = self.through_thunderbolt(port);
        let dekel =
            self.is_type_c(port) && self.generation != Generation::Display14 && !thunderbolt;
        let type_c = self.type_c.filter(|_| dekel).map(|flavour| TypeCDrive {
            index: port - first_port(flavour),
            high_rate: rate >= HBR2,
            alder,
            mg: flavour == Flavour::Ice,
        });
        let combo = matches!(
            self.generation,
            Generation::Display11 | Generation::Display12
        ) && !self.is_type_c(port)
            && port < COMBO_PORTS;
        let mut kept = match type_c {
            Some(_) => self.regs.read32(buffer) & TYPE_C_PHY_OWNERSHIP,
            None => 0,
        };
        if self.reversed(port) && self.generation != Generation::Display14 {
            kept |= DDI_BUF_PORT_REVERSAL;
        }
        let c10 = match self.generation {
            Generation::Display14 if !thunderbolt => super::intel_modeset::port_clock_khz(rate),
            _ => None,
        };
        let mut link = PortLink {
            regs: &self.regs,
            port,
            channel: self.aux_channel(port),
            pattern_register: self.generation.pattern_register(port, pipe),
            lanes,
            type_c,
            combo: combo.then_some(port),
            c10,
            reversed: self.reversed(port),
            thunderbolt,
            kept,
            keep_waiting,
        };
        let width = (lanes.clamp(1, 4) as u32 - 1) << DDI_PORT_WIDTH_SHIFT;
        self.regs.write32(buffer, DDI_BUF_ENABLE | width | kept);
        match super::intel_modeset::is_uhbr(rate) {
            true => crate::display_port::train_128b132b(&mut link, lanes, rate)
                .map(|_| crate::display_port::Drive::default()),
            false => crate::display_port::train(&mut link, lanes, rate),
        }
    }

    /// Lights pipe `pipe` on DisplayPort port `port` with `timing` over `lanes` lanes at link
    /// rate code `rate`, showing the surface at global-GTT address `surface`, rows
    /// `stride_bytes` long (D447): the port's PLL set to the rate and routed to it (display 9's
    /// shared PLL for ports B to D, or display 11's combo PLL for ports A and B, D465), the
    /// transcoder's timings, M/N, clock and function, the link trained, then the pipe and its
    /// plane on. Polls while `keep_waiting` says to.
    #[allow(clippy::too_many_arguments)]
    pub fn set_mode(
        &self,
        pipe: usize,
        port: usize,
        timing: &crate::edid::Timing,
        lanes: usize,
        rate: u8,
        surface: u32,
        stride_bytes: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        use super::intel_modeset::{
            TRANSFER_UNIT, is_uhbr, m_n, m_n_128b132b, port_clock_khz, symbol_clock_khz,
            timing_registers,
        };
        if pipe >= MAX_PIPES - 1 {
            return Err(ModeError::Unsupported);
        }
        let symbol_khz = symbol_clock_khz(rate).ok_or(ModeError::Unsupported)?;
        let link_khz = port_clock_khz(rate).ok_or(ModeError::Unsupported)?;
        let uhbr = is_uhbr(rate);
        let thunderbolt = self.through_thunderbolt(port);
        if uhbr && (self.generation != Generation::Display14 || thunderbolt) {
            return Err(ModeError::Unsupported);
        }
        match self.generation {
            Generation::Display14 if thunderbolt => {
                self.clock_cx0_thunderbolt(port, link_khz, keep_waiting)?
            }
            Generation::Display14 => self.clock_cx0_port(port, link_khz, lanes, keep_waiting)?,
            _ if thunderbolt => self.clock_thunderbolt_port(port, link_khz, keep_waiting)?,
            _ if self.is_type_c(port) => {
                self.clock_type_c_port(port, symbol_khz, lanes, keep_waiting)?
            }
            Generation::Display11 | Generation::Display12 => {
                self.clock_combo_port(port, rate, keep_waiting)?
            }
            Generation::Display9 => self.clock_display_9_port(port, rate, keep_waiting)?,
        }
        let transcoder = TRANSCODER + pipe * TRANSCODER_STRIDE;
        for (index, value) in timing_registers(timing).iter().enumerate() {
            let at = match index {
                6 => PIPE_SOURCE,
                index => 4 * index,
            };
            self.regs.write32(transcoder + at, *value);
        }
        let ((data_m, data_n), (link_m, link_n)) = match uhbr {
            true => m_n_128b132b(timing.clock_khz, BITS_PER_PIXEL, rate, lanes as u32)
                .ok_or(ModeError::Unsupported)?,
            false => m_n(timing.clock_khz, BITS_PER_PIXEL, symbol_khz, lanes as u32),
        };
        self.regs.write32(
            transcoder + DATA_M,
            (TRANSFER_UNIT - 1) << TU_SHIFT | data_m,
        );
        self.regs.write32(transcoder + DATA_N, data_n);
        self.regs.write32(transcoder + LINK_M, link_m);
        self.regs.write32(transcoder + LINK_N, link_n);
        self.regs.write32(
            transcoder + TRANS_MSA_MISC,
            MSA_SYNCHRONOUS_CLOCK | MSA_8_BITS,
        );
        let clock_shift = self.generation.transcoder_clock_shift();
        self.regs
            .write32(TRANS_CLK_SEL + 4 * pipe, (port as u32 + 1) << clock_shift);
        let coding = match uhbr {
            true => DDI_MODE_128B132B,
            false => DDI_MODE_DP_SST,
        };
        if self.generation == Generation::Display14 {
            let channel_coding = match uhbr {
                true => DP2_128B132B_CODING,
                false => 0,
            };
            self.regs
                .write32(TRANS_DP2_CTL + pipe * TRANSCODER_STRIDE, channel_coding);
        }
        let mut function = DDI_FUNC_ENABLE
            | self.generation.port_select(port)
            | coding
            | ((lanes.clamp(1, 4) as u32 - 1) << DDI_PORT_WIDTH_SHIFT);
        if timing.vertical_sync_positive {
            function |= DDI_SYNC_VERTICAL_HIGH;
        }
        if timing.horizontal_sync_positive {
            function |= DDI_SYNC_HORIZONTAL_HIGH;
        }
        self.regs
            .write32(DDI_FUNC_CTL + pipe * TRANSCODER_STRIDE, function);
        self.train_port(port, pipe, lanes, rate, keep_waiting)
            .map_err(|_| ModeError::LinkTraining)?;
        self.regs
            .write32(PIPE_CONF + pipe * PIPE_STRIDE, PIPE_CONF_ENABLE);
        let at = |register: usize| register + pipe * PIPE_STRIDE;
        self.regs.write32(
            at(PLANE_SIZE),
            (timing.height - 1) << 16 | (timing.width - 1),
        );
        self.regs
            .write32(at(PLANE_STRIDE), stride_bytes / STRIDE_UNIT);
        self.regs.write32(
            at(PLANE_CTL),
            PLANE_ENABLE | PLANE_FORMAT_XRGB_8888 << PLANE_FORMAT_SHIFT,
        );
        self.regs.write32(at(PLANE_SURF), surface & SURFACE_MASK);
        Ok(())
    }

    /// The EDID of an HDMI sink on digital port `port`, read over GMBUS (D466), with what its
    /// first CEA extension says it takes (D787), when one answers.
    pub fn probe_hdmi_sink(
        &self,
        port: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<(crate::edid::Edid, super::intel_hdmi::HdmiSink)> {
        use super::intel_hdmi::{read_at, read_edid};
        let pins = super::intel_hdmi::gmbus_pins(port)?;
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        read_edid(&self.regs, pins, &mut block, keep_waiting).ok()?;
        let edid = crate::edid::Edid::parse(&block)?;
        let sink = super::hdmi_sink::sink_behind(&block, |extension| {
            read_at(&self.regs, pins, 128, extension, keep_waiting).is_ok()
        });
        Some((edid, sink))
    }

    /// The fastest TMDS character rate its HDMI ports send, in kHz.
    pub fn hdmi_max_khz(&self) -> u32 {
        match self.generation {
            Generation::Display9 => HDMI_1_4_MAX_KHZ,
            _ => HDMI_2_0_MAX_KHZ,
        }
    }

    /// Lights pipe `pipe` on HDMI port `port` with `timing`, showing the surface at global-GTT
    /// address `surface`, rows `stride_bytes` long (D466, D787): display 9's ports B to D or
    /// display 11 and 12's combo ports A and B. The colour depth is the deepest `sink` takes
    /// within its and the source's TMDS limits (8, 10 or 12 bits; a mode past them at 8 bits is
    /// refused); the PLL runs at the TMDS
    /// character rate, scrambling and the 1/40 clock ratio set in the sink's SCDC and the
    /// transcoder above 340 MHz; the AVI infoframe (and the general control packet for deep
    /// colour) go out in the data islands; then the port's buffer, the pipe and its plane.
    #[allow(clippy::too_many_arguments)]
    pub fn set_mode_hdmi(
        &self,
        pipe: usize,
        port: usize,
        timing: &crate::edid::Timing,
        sink: &super::intel_hdmi::HdmiSink,
        surface: u32,
        stride_bytes: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        use super::intel_hdmi::{
            SCRAMBLING_ABOVE_KHZ, avi_infoframe, deep_colour, dip_words, gmbus_pins,
            scdc_tmds_config, write_scdc,
        };
        if pipe >= MAX_PIPES - 1 {
            return Err(ModeError::Unsupported);
        }
        let (bits, tmds_khz) = deep_colour(sink, timing.clock_khz, self.hdmi_max_khz())
            .ok_or(ModeError::Unsupported)?;
        let scrambling = tmds_khz > SCRAMBLING_ABOVE_KHZ;
        match self.generation {
            Generation::Display9 if DISPLAY_9_PORTS.contains(&port) => {
                self.clock_display_9_hdmi(port, tmds_khz, keep_waiting)?
            }
            Generation::Display11 | Generation::Display12 if port < COMBO_PORTS => {
                use super::intel_combo_phy::{for_hdmi, reference_khz};
                let reference = reference_khz(self.regs.read32(STRAPS) >> REFERENCE_SHIFT & 0x7)
                    .ok_or(ModeError::Unsupported)?;
                let settings = for_hdmi(tmds_khz, reference).ok_or(ModeError::Unsupported)?;
                self.program_combo_pll(port, &settings, keep_waiting)?
            }
            _ => return Err(ModeError::Unsupported),
        }
        if scrambling || sink.scdc {
            let (register, value) = scdc_tmds_config(scrambling);
            let is_told = gmbus_pins(port).is_some_and(|pins| {
                write_scdc(&self.regs, pins, register, value, keep_waiting).is_ok()
            });
            if scrambling && !is_told {
                return Err(ModeError::Unsupported);
            }
        }
        let transcoder = TRANSCODER + pipe * TRANSCODER_STRIDE;
        for (index, value) in super::intel_modeset::timing_registers(timing)
            .iter()
            .enumerate()
        {
            let at = match index {
                6 => PIPE_SOURCE,
                index => 4 * index,
            };
            self.regs.write32(transcoder + at, *value);
        }
        let clock_shift = self.generation.transcoder_clock_shift();
        self.regs
            .write32(TRANS_CLK_SEL + 4 * pipe, (port as u32 + 1) << clock_shift);
        let depth = match bits {
            12 => (DDI_BPC_12, PIPE_BPC_12),
            10 => (DDI_BPC_10, PIPE_BPC_10),
            _ => (0, 0),
        };
        let mut function =
            DDI_FUNC_ENABLE | self.generation.port_select(port) | DDI_MODE_HDMI | depth.0;
        if scrambling {
            function |= DDI_HDMI_SCRAMBLING | DDI_HIGH_TMDS_CHARACTER_RATE;
        }
        if timing.vertical_sync_positive {
            function |= DDI_SYNC_VERTICAL_HIGH;
        }
        if timing.horizontal_sync_positive {
            function |= DDI_SYNC_HORIZONTAL_HIGH;
        }
        self.regs
            .write32(DDI_FUNC_CTL + pipe * TRANSCODER_STRIDE, function);
        let island = transcoder + VIDEO_DIP_OFFSET;
        for (index, word) in dip_words(&avi_infoframe(0)).iter().enumerate() {
            self.regs
                .write32(transcoder + VIDEO_DIP_AVI_DATA + 4 * index, *word);
        }
        let mut islands = VIDEO_DIP_AVI;
        if bits > 8 {
            self.regs
                .write32(transcoder + VIDEO_DIP_GCP, GCP_COLOUR_INDICATION);
            islands |= VIDEO_DIP_GCP_ENABLE;
        }
        self.regs.write32(island, islands);
        let reversal = match self.reversed(port) {
            true => DDI_BUF_PORT_REVERSAL,
            false => 0,
        };
        self.regs.write32(
            DDI_BUF_CTL + port * PORT_REGISTER_STRIDE,
            DDI_BUF_ENABLE | reversal,
        );
        self.regs
            .write32(PIPE_CONF + pipe * PIPE_STRIDE, PIPE_CONF_ENABLE | depth.1);
        let at = |register: usize| register + pipe * PIPE_STRIDE;
        self.regs.write32(
            at(PLANE_SIZE),
            (timing.height - 1) << 16 | (timing.width - 1),
        );
        self.regs
            .write32(at(PLANE_STRIDE), stride_bytes / STRIDE_UNIT);
        self.regs.write32(
            at(PLANE_CTL),
            PLANE_ENABLE | PLANE_FORMAT_XRGB_8888 << PLANE_FORMAT_SHIFT,
        );
        self.regs.write32(at(PLANE_SURF), surface & SURFACE_MASK);
        Ok(())
    }

    fn clock_display_9_hdmi(
        &self,
        port: usize,
        tmds_khz: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        let settings = super::intel_hdmi::hdmi_pll(tmds_khz).ok_or(ModeError::Unsupported)?;
        let pll = self
            .free_display_9_pll(port)
            .ok_or(ModeError::Unsupported)?;
        let field = 6 * pll as u32;
        let control = self.regs.read32(DPLL_CTRL1) & !(DPLL_FIELD << field);
        self.regs.write32(
            DPLL_CTRL1,
            control | (DPLL_OVERRIDE | DPLL_HDMI_MODE) << field,
        );
        let configuration = DPLL_CONFIGURATION + (pll - 1) * DPLL_CONFIGURATION_STRIDE;
        self.regs.write32(configuration, settings.configuration_1());
        self.regs
            .write32(configuration + 4, settings.configuration_2());
        self.regs.write32(DPLL_ENABLES[pll], PLL_ENABLE);
        while self.regs.read32(DPLL_STATUS) & 1 << (8 * pll) == 0 {
            if !keep_waiting() {
                return Err(ModeError::PllUnlocked);
            }
        }
        let route = 3 * port as u32;
        let routing = self.regs.read32(DPLL_CTRL2) & !(0x7 << route | 1 << (15 + port as u32));
        self.regs.write32(
            DPLL_CTRL2,
            routing | 1 << route | (pll as u32) << (route + 1),
        );
        Ok(())
    }

    fn clock_display_9_port(
        &self,
        port: usize,
        rate: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        if !DISPLAY_9_PORTS.contains(&port) {
            return Err(ModeError::Unsupported);
        }
        let code = super::intel_modeset::skylake_link_rate(rate).ok_or(ModeError::Unsupported)?;
        let setting = DPLL_OVERRIDE | code << 1;
        let running = DPLLS_FOR_PORTS.into_iter().find(|&pll| {
            self.regs.read32(DPLL_ENABLES[pll]) & PLL_ENABLE != 0
                && self.regs.read32(DPLL_CTRL1) >> (6 * pll as u32) & DPLL_FIELD == setting
        });
        let pll = running
            .or_else(|| self.free_display_9_pll(port))
            .ok_or(ModeError::Unsupported)?;
        if running.is_none() {
            let field = 6 * pll as u32;
            let control = self.regs.read32(DPLL_CTRL1) & !(DPLL_FIELD << field);
            self.regs.write32(DPLL_CTRL1, control | setting << field);
            self.regs.write32(DPLL_ENABLES[pll], PLL_ENABLE);
        }
        while self.regs.read32(DPLL_STATUS) & 1 << (8 * pll) == 0 {
            if !keep_waiting() {
                return Err(ModeError::PllUnlocked);
            }
        }
        let route = 3 * port as u32;
        let routing = self.regs.read32(DPLL_CTRL2) & !(0x7 << route | 1 << (15 + port as u32));
        self.regs.write32(
            DPLL_CTRL2,
            routing | 1 << route | (pll as u32) << (route + 1),
        );
        Ok(())
    }

    fn clock_cx0_port(
        &self,
        port: usize,
        link_khz: u32,
        lanes: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        use super::intel_cx0::{Cx0, Cx0Error};
        let reversed = self.reversed(port);
        let mut phy = Cx0::new(&self.regs, port, lanes > 2, keep_waiting)
            .map_err(|_| ModeError::Unsupported)?
            .reversed(reversed);
        phy.enable(link_khz, lanes).map_err(|error| match error {
            Cx0Error::Unsupported => ModeError::Unsupported,
            Cx0Error::Bus | Cx0Error::Timeout => ModeError::PllUnlocked,
        })?;
        phy.set_width(lanes, link_khz);
        Ok(())
    }

    fn clock_cx0_thunderbolt(
        &self,
        port: usize,
        link_khz: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        use super::intel_cx0::{Cx0, Cx0Error};
        let mut phy =
            Cx0::new(&self.regs, port, true, keep_waiting).map_err(|_| ModeError::Unsupported)?;
        phy.enable_thunderbolt(link_khz)
            .map_err(|error| match error {
                Cx0Error::Unsupported => ModeError::Unsupported,
                Cx0Error::Bus | Cx0Error::Timeout => ModeError::PllUnlocked,
            })
    }

    fn clock_thunderbolt_port(
        &self,
        port: usize,
        link_khz: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        use super::intel_combo_phy::reference_khz;
        use super::intel_type_c::{
            Flavour, first_port, thunderbolt_clock_select, thunderbolt_pll,
            thunderbolt_pll_registers, ungate_clock, ungate_ice_clock,
        };
        let flavour = self.type_c.ok_or(ModeError::Unsupported)?;
        let select = thunderbolt_clock_select(link_khz).ok_or(ModeError::Unsupported)?;
        let (enable, configuration) = thunderbolt_pll_registers(flavour);
        if self.regs.read32(enable) & PLL_ENABLE == 0 {
            let reference = reference_khz(self.regs.read32(STRAPS) >> REFERENCE_SHIFT & 0x7)
                .ok_or(ModeError::Unsupported)?;
            let wait_for = |bit: u32, keep_waiting: &mut dyn FnMut() -> bool| {
                while self.regs.read32(enable) & bit == 0 {
                    if !keep_waiting() {
                        return Err(ModeError::PllUnlocked);
                    }
                }
                Ok(())
            };
            self.regs.write32(enable, PLL_POWER_ENABLE);
            wait_for(PLL_POWER_STATE, keep_waiting)?;
            let (first, second) = thunderbolt_pll(flavour, reference);
            self.regs.write32(configuration, first);
            self.regs.write32(configuration + 4, second);
            self.regs.write32(enable, PLL_POWER_ENABLE | PLL_ENABLE);
            wait_for(PLL_LOCKED, keep_waiting)?;
        }
        self.regs.write32(DDI_CLOCK_SELECT + 4 * port, select);
        let index = port - first_port(flavour);
        match flavour {
            Flavour::Ice => ungate_ice_clock(&self.regs, index),
            _ => ungate_clock(&self.regs, index),
        }
        Ok(())
    }

    fn clock_type_c_port(
        &self,
        port: usize,
        link_khz: u32,
        lanes: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        use super::intel_combo_phy::reference_khz;
        use super::intel_type_c::{
            Flavour, first_port, pll_enable, set_lane_count, ungate_clock, ungate_ice_clock,
        };
        let flavour = self.type_c.ok_or(ModeError::Unsupported)?;
        let index = port - first_port(flavour);
        let reference = reference_khz(self.regs.read32(STRAPS) >> REFERENCE_SHIFT & 0x7)
            .ok_or(ModeError::Unsupported)?;
        let enable = pll_enable(flavour, index);
        let wait_for = |bit: u32, keep_waiting: &mut dyn FnMut() -> bool| {
            while self.regs.read32(enable) & bit == 0 {
                if !keep_waiting() {
                    return Err(ModeError::PllUnlocked);
                }
            }
            Ok(())
        };
        if flavour == Flavour::Ice {
            let setting = super::intel_mg_phy::pll_setting(link_khz, reference)
                .ok_or(ModeError::Unsupported)?;
            self.regs.write32(enable, PLL_POWER_ENABLE);
            wait_for(PLL_POWER_STATE, keep_waiting)?;
            let phy = super::intel_mg_phy::MgPhy::new(&self.regs, index);
            phy.program_pll(&setting);
            self.regs.write32(enable, PLL_POWER_ENABLE | PLL_ENABLE);
            wait_for(PLL_LOCKED, keep_waiting)?;
            self.regs
                .write32(DDI_CLOCK_SELECT + 4 * port, DDI_CLOCK_TYPE_C_PLL);
            ungate_ice_clock(&self.regs, index);
            set_lane_count(&self.regs, flavour, index, lanes, self.reversed(port))
                .map_err(|_| ModeError::Unsupported)?;
            phy.set_lane_mode(self.pin_assignment(port), lanes);
            return Ok(());
        }
        let setting =
            super::intel_dekel::pll_setting(link_khz, reference).ok_or(ModeError::Unsupported)?;
        self.regs.write32(enable, PLL_POWER_ENABLE);
        wait_for(PLL_POWER_STATE, keep_waiting)?;
        let dekel = super::intel_dekel::Dekel::new(&self.regs, index);
        dekel.program_pll(&setting);
        self.regs.write32(enable, PLL_POWER_ENABLE | PLL_ENABLE);
        wait_for(PLL_LOCKED, keep_waiting)?;
        self.regs
            .write32(DDI_CLOCK_SELECT + 4 * port, DDI_CLOCK_TYPE_C_PLL);
        ungate_clock(&self.regs, index);
        set_lane_count(&self.regs, flavour, index, lanes, self.reversed(port))
            .map_err(|_| ModeError::Unsupported)?;
        dekel.set_lane_mode(self.pin_assignment(port), lanes);
        Ok(())
    }

    fn clock_combo_port(
        &self,
        port: usize,
        rate: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        use super::intel_combo_phy::{for_display_port, reference_khz};
        if port >= COMBO_PORTS {
            return Err(ModeError::Unsupported);
        }
        let reference = reference_khz(self.regs.read32(STRAPS) >> REFERENCE_SHIFT & 0x7)
            .ok_or(ModeError::Unsupported)?;
        let settings = for_display_port(rate, reference).ok_or(ModeError::Unsupported)?;
        self.program_combo_pll(port, &settings, keep_waiting)
    }

    fn program_combo_pll(
        &self,
        port: usize,
        settings: &super::intel_combo_phy::ComboPll,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), ModeError> {
        let pll = (0..COMBO_PLL_ENABLES.len())
            .find(|&pll| !self.combo_pll_used(pll, port))
            .ok_or(ModeError::Unsupported)?;
        let enable = COMBO_PLL_ENABLES[pll];
        let wait_for = |bit: u32, keep_waiting: &mut dyn FnMut() -> bool| {
            while self.regs.read32(enable) & bit == 0 {
                if !keep_waiting() {
                    return Err(ModeError::PllUnlocked);
                }
            }
            Ok(())
        };
        self.regs.write32(enable, 0);
        self.regs.write32(enable, PLL_POWER_ENABLE);
        wait_for(PLL_POWER_STATE, keep_waiting)?;
        let configuration = self.generation.combo_pll_configuration() + pll * COMBO_PLL_STRIDE;
        self.regs.write32(configuration, settings.configuration_0());
        self.regs
            .write32(configuration + 4, settings.configuration_1());
        self.regs.write32(enable, PLL_POWER_ENABLE | PLL_ENABLE);
        wait_for(PLL_LOCKED, keep_waiting)?;
        let field = 2 * port as u32;
        let routing = self.regs.read32(PORT_CLOCK_ROUTING) & !(0x3 << field);
        self.regs
            .write32(PORT_CLOCK_ROUTING, routing | (pll as u32) << field);
        let routed = self.regs.read32(PORT_CLOCK_ROUTING);
        self.regs.write32(
            PORT_CLOCK_ROUTING,
            routed & !(1 << (PORT_CLOCK_OFF_SHIFT + port as u32)),
        );
        Ok(())
    }

    /// Loads the display microcontroller's firmware (D444): its program into the DMC's program
    /// memory, word by word, then the register writes that start it.
    pub fn load_dmc(&self, dmc: &super::intel_dmc::Dmc<'_>) {
        for (index, word) in dmc.program.as_chunks::<4>().0.iter().enumerate() {
            let value = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            self.regs
                .write32(dmc.program_base as usize + 4 * index, value);
        }
        for &(register, value) in &dmc.writes[..dmc.count] {
            self.regs.write32(register as usize, value);
        }
    }

    /// Shows the surface at global-GTT address `surface`, rows `stride_bytes` long, from the next
    /// vertical blank, on the engine's pipe.
    pub fn flip(&self, surface: u32, stride_bytes: u32) {
        let at = |register: usize| register + self.pipe * PIPE_STRIDE;
        self.regs
            .write32(at(PLANE_STRIDE), stride_bytes / STRIDE_UNIT);
        self.regs.write32(at(PLANE_SURF), surface & SURFACE_MASK);
    }

    /// The surface the engine's plane was last told to show, 0 for none.
    pub fn asked_surface(&self) -> u32 {
        self.plane(PLANE_SURF, self.pipe) & SURFACE_MASK
    }

    /// A pipe [`Self::set_mode`] may light: not the lit one, not on and driving no port.
    pub fn free_pipe(&self) -> Option<usize> {
        (0..MAX_PIPES - 1).find(|&pipe| {
            pipe != self.pipe
                && self.regs.read32(PIPE_CONF + pipe * PIPE_STRIDE) & PIPE_CONF_ENABLE == 0
                && self.regs.read32(DDI_FUNC_CTL + pipe * TRANSCODER_STRIDE) & DDI_FUNC_ENABLE == 0
        })
    }

    /// Whether the DisplayPort sink on digital port `port` still holds its link of `lanes` lanes
    /// at rate code `rate`; one that does not answer is not said to have lost it.
    pub fn link_holds(
        &self,
        port: usize,
        (lanes, rate): (usize, u8),
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let mut status = [0u8; 3];
        let read = super::intel_aux::read_dpcd(
            &self.regs,
            self.aux_channel(port),
            crate::display_port::LANE_STATUS,
            &mut status,
            keep_waiting,
        );
        let uhbr = super::intel_modeset::is_uhbr(rate);
        read.is_err() || crate::display_port::link_holds(&status, lanes, uhbr)
    }

    /// Whether the HDMI sink on digital port `port` is set to descramble, when it answers.
    pub fn sink_descrambles(
        &self,
        port: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<bool> {
        let pins = super::intel_hdmi::gmbus_pins(port)?;
        let (register, value) = super::intel_hdmi::scdc_tmds_config(true);
        super::intel_hdmi::read_scdc(&self.regs, pins, register, keep_waiting)
            .ok()
            .map(|held| held & value == value)
    }

    /// Has the HDMI sink on digital port `port` descramble again; whether it took it.
    pub fn start_descrambling(&self, port: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let Some(pins) = super::intel_hdmi::gmbus_pins(port) else {
            return false;
        };
        super::hdmi_sink::start_sink_scrambling(&mut |register, value| {
            super::intel_hdmi::write_scdc(&self.regs, pins, register, value, &mut *keep_waiting)
                .is_ok()
        })
    }

    /// What the engine's pipe sends, when it is a signal whose link a screen can lose.
    pub fn lit_signal(&self) -> Option<LitSignal> {
        let function = self
            .regs
            .read32(DDI_FUNC_CTL + self.pipe * TRANSCODER_STRIDE);
        match function & DDI_MODE_MASK {
            DDI_MODE_DP_SST => Some(LitSignal::DisplayPort),
            DDI_MODE_HDMI if function & DDI_HDMI_SCRAMBLING != 0 => Some(LitSignal::ScrambledHdmi),
            _ => None,
        }
    }

    /// The lanes and link rate code the DisplayPort sink on digital port `port` was trained with,
    /// when it answers and they are ones [`Self::train_port`] takes.
    pub fn trained_shape(
        &self,
        port: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<(usize, u8)> {
        let mut shape = [0u8; 2];
        let channel = self.aux_channel(port);
        super::intel_aux::read_dpcd(&self.regs, channel, LINK_SHAPE, &mut shape, keep_waiting)
            .ok()?;
        let (rate, lanes) = (shape[0], usize::from(shape[1] & LANES_MASK));
        let is_known = super::intel_modeset::port_clock_khz(rate).is_some();
        (is_known && matches!(lanes, 1 | 2 | 4)).then_some((lanes, rate))
    }

    /// Trains the lit pipe's DisplayPort link on digital port `port` again with `lanes` lanes at
    /// rate code `rate`, the pipe left running: the port's buffer is stopped first where the
    /// display engine and not a PHY of its own drives it.
    pub fn retrain_port(
        &self,
        port: usize,
        (lanes, rate): (usize, u8),
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        if self.generation != Generation::Display14 {
            let buffer = DDI_BUF_CTL + port * PORT_REGISTER_STRIDE;
            let value = self.regs.read32(buffer);
            self.regs.write32(buffer, value & !DDI_BUF_ENABLE);
            for _ in 0..STOP_POLLS {
                if self.regs.read32(buffer) & DDI_BUF_IDLE != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            self.regs
                .write32(self.generation.pattern_register(port, self.pipe), 0);
        }
        self.train_port(port, self.pipe, lanes, rate, keep_waiting)
            .is_ok()
    }

    /// Whether the plane scans out `surface` now.
    pub fn showing(&self, surface: u32) -> bool {
        self.plane(PLANE_SURFLIVE, self.pipe) & SURFACE_MASK == surface & SURFACE_MASK
    }

    /// Shows the cursor image at global-GTT address `image` with its top-left corner at
    /// (`x`, `y`), from the next vertical blank.
    pub fn show_cursor(&self, image: u32, x: i32, y: i32) {
        let pipe = self.pipe * PIPE_STRIDE;
        self.regs.write32(CUR_CTL + pipe, CURSOR_MODE_64_ARGB);
        self.regs.write32(CUR_POS + pipe, cursor_position(x, y));
        self.regs.write32(CUR_BASE + pipe, image & SURFACE_MASK);
    }

    /// Hides the cursor from the next vertical blank.
    pub fn hide_cursor(&self, image: u32) {
        let pipe = self.pipe * PIPE_STRIDE;
        self.regs.write32(CUR_CTL + pipe, 0);
        self.regs.write32(CUR_BASE + pipe, image & SURFACE_MASK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Registers(RefCell<BTreeMap<usize, u32>>);

    impl RegisterIo for Registers {
        fn read8(&self, _offset: usize) -> u8 {
            0
        }
        fn write8(&self, _offset: usize, _value: u8) {}
        fn read16(&self, _offset: usize) -> u16 {
            0
        }
        fn write16(&self, _offset: usize, _value: u16) {}
        fn read32(&self, offset: usize) -> u32 {
            self.0.borrow().get(&offset).copied().unwrap_or(0)
        }
        fn write32(&self, offset: usize, value: u32) {
            self.0.borrow_mut().insert(offset, value);
        }
    }

    const SKYLAKE: u16 = 0x1912;

    fn lit_on_pipe_b(control: u32) -> Registers {
        let regs = Registers::default();
        regs.write32(PLANE_CTL + PIPE_STRIDE, control);
        regs.write32(PLANE_SIZE + PIPE_STRIDE, (1079 << 16) | 1919);
        regs.write32(PLANE_STRIDE + PIPE_STRIDE, 7680 / 64);
        regs.write32(PLANE_SURF + PIPE_STRIDE, 0x0010_0000);
        regs
    }

    #[test]
    fn the_lit_plane_is_found_with_its_size_stride_and_surface() {
        let control = PLANE_ENABLE | (PLANE_FORMAT_XRGB_8888 << PLANE_FORMAT_SHIFT);
        let (_, plane) = DisplayEngine::take(lit_on_pipe_b(control), 16 << 20, SKYLAKE)
            .ok()
            .unwrap();
        assert_eq!(
            plane,
            LitPlane {
                pipe: 1,
                width: 1920,
                height: 1080,
                stride_bytes: 7680,
                surface: 0x0010_0000,
            }
        );
    }

    #[test]
    fn tiled_or_rgb_ordered_planes_and_dark_engines_are_refused() {
        let xrgb = PLANE_ENABLE | (PLANE_FORMAT_XRGB_8888 << PLANE_FORMAT_SHIFT);
        assert_eq!(
            DisplayEngine::take(
                lit_on_pipe_b(xrgb | (1 << PLANE_TILING_SHIFT)),
                16 << 20,
                SKYLAKE
            )
            .err(),
            Some(Refusal::UnsupportedPlane)
        );
        assert_eq!(
            DisplayEngine::take(lit_on_pipe_b(xrgb | PLANE_ORDER_RGBX), 16 << 20, SKYLAKE).err(),
            Some(Refusal::UnsupportedPlane)
        );
        assert_eq!(
            DisplayEngine::take(Registers::default(), 16 << 20, SKYLAKE).err(),
            Some(Refusal::NothingLit)
        );
    }

    #[test]
    fn a_flip_writes_the_stride_before_the_surface_and_maps_pages_into_the_gtt() {
        let control = PLANE_ENABLE | (PLANE_FORMAT_XRGB_8888 << PLANE_FORMAT_SHIFT);
        let (engine, _) = DisplayEngine::take(lit_on_pipe_b(control), 16 << 20, SKYLAKE)
            .ok()
            .unwrap();
        engine.flip(0x3fc0_0000, stride_for(1366));
        assert_eq!(engine.regs.read32(PLANE_STRIDE + PIPE_STRIDE), 5504 / 64);
        assert_eq!(engine.regs.read32(PLANE_SURF + PIPE_STRIDE), 0x3fc0_0000);
        engine.map(0x2000, &mut [0x1_2345_6000u64, 0x7000].into_iter());
        let first = (8 << 20) + 2 * 8;
        assert_eq!(engine.regs.read32(first), 0x2345_6001);
        assert_eq!(engine.regs.read32(first + 4), 1);
        assert_eq!(engine.regs.read32(first + 8), 0x7001);
        assert_eq!(engine.regs.read32(GTT_FLUSH), GTT_FLUSH_ENABLE);
    }

    #[test]
    fn a_port_is_turned_off_with_its_pipe_and_a_clock_no_other_port_uses() {
        let control = PLANE_ENABLE | (PLANE_FORMAT_XRGB_8888 << PLANE_FORMAT_SHIFT);
        let (mut engine, _) = DisplayEngine::take(lit_on_pipe_b(control), 16 << 20, SKYLAKE)
            .ok()
            .unwrap();
        let select = |port: usize| DDI_FUNC_ENABLE | engine.generation.port_select(port);
        let (first, second) = (select(1), select(2));
        let regs = &engine.regs;
        regs.write32(DDI_FUNC_CTL + TRANSCODER_STRIDE, first);
        regs.write32(DDI_FUNC_CTL, second);
        for port in [1, 2] {
            regs.write32(DDI_BUF_CTL + port * PORT_REGISTER_STRIDE, DDI_BUF_ENABLE);
        }
        regs.write32(DPLL_CTRL2, 1 << 4 | 2 << 7);
        regs.write32(DPLL_ENABLES[1], PLL_ENABLE);
        regs.write32(DPLL_ENABLES[2], PLL_ENABLE);
        assert_eq!(engine.port_use(1), PortUse::First);
        assert_eq!(engine.port_use(2), PortUse::Beside(0));
        assert_eq!(engine.first_port(), Some(1));
        assert!(!engine.turn_off_port(1));
        assert!(engine.turn_off_port(2));
        assert_eq!(engine.port_use(2), PortUse::Off);
        assert_eq!(engine.regs.read32(DPLL_ENABLES[1]), PLL_ENABLE);
        assert_eq!(engine.regs.read32(DPLL_ENABLES[2]), 0);
    }

    #[test]
    fn the_cursor_position_carries_signs_and_the_gtt_span_its_size_field() {
        assert_eq!(cursor_position(10, 20), (20 << 16) | 10);
        assert_eq!(cursor_position(-3, 5), (5 << 16) | 3 | CURSOR_NEGATIVE);
        assert_eq!(gtt_span(0), 0);
        assert_eq!(gtt_span(2 << GTT_SIZE_SHIFT), 2 << 30);
        assert_eq!(gtt_span(3 << GTT_SIZE_SHIFT), 4 << 30);
        assert!(is_supported(0x9a49));
        assert!(is_display_12(0x9a49) && sets_modes(0x9a49) && !is_display_9(0x9a49));
        assert_eq!(
            Generation::of(0x9a49).port_select(1),
            2 << DDI_PORT_SHIFT_12
        );
        assert_eq!(Generation::of(0x8a52).port_select(1), 1 << DDI_PORT_SHIFT);
        assert_eq!(Generation::of(0x9a49).pattern_register(1, 2), 0x62540);
        assert_eq!(Generation::of(0x5916).pattern_register(1, 2), 0x64140);
        assert!(!is_supported(0x1234));
    }
}

#[derive(Clone, Copy)]
struct TypeCDrive {
    index: usize,
    high_rate: bool,
    alder: bool,
    mg: bool,
}

struct PortLink<'a, R: RegisterIo> {
    regs: &'a R,
    port: usize,
    channel: super::intel_aux::Channel,
    pattern_register: usize,
    lanes: usize,
    type_c: Option<TypeCDrive>,
    combo: Option<usize>,
    c10: Option<u32>,
    reversed: bool,
    thunderbolt: bool,
    kept: u32,
    keep_waiting: &'a mut dyn FnMut() -> bool,
}

impl<R: RegisterIo> PortLink<'_, R> {
    fn drive_cx0(&mut self, level: usize) {
        let Some(link_khz) = self.c10 else {
            return;
        };
        let width = (self.lanes.clamp(1, 4) as u32 - 1) << DDI_PORT_WIDTH_SHIFT;
        let buffer = DDI_BUF_CTL + self.port * PORT_REGISTER_STRIDE;
        let lanes = self.lanes;
        let reversed = self.reversed;
        let waiting = &mut *self.keep_waiting;
        let phy = super::intel_cx0::Cx0::new(self.regs, self.port, lanes > 2, waiting);
        if let Ok(phy) = phy {
            let _ = phy.reversed(reversed).set_drive(level, link_khz, lanes);
        }
        self.regs.write32(buffer, DDI_BUF_ENABLE | width);
    }
}

impl<R: RegisterIo> crate::display_port::Link for PortLink<'_, R> {
    fn read(&mut self, address: u32, out: &mut [u8]) -> bool {
        super::intel_aux::read_dpcd(self.regs, self.channel, address, out, self.keep_waiting)
            .is_ok()
    }

    fn write(&mut self, address: u32, bytes: &[u8]) -> bool {
        super::intel_aux::write_dpcd(self.regs, self.channel, address, bytes, self.keep_waiting)
            .is_ok()
    }

    fn send_pattern(&mut self, pattern: u8) {
        let code = match pattern {
            1 => DP_TP_PATTERN_1,
            2 => DP_TP_PATTERN_2,
            _ => DP_TP_NORMAL,
        };
        self.regs.write32(
            self.pattern_register,
            DP_TP_ENABLE | code << DP_TP_PATTERN_SHIFT,
        );
    }

    fn set_drive(&mut self, drive: crate::display_port::Drive) {
        let width = (self.lanes.clamp(1, 4) as u32 - 1) << DDI_PORT_WIDTH_SHIFT;
        let buffer = DDI_BUF_CTL + self.port * PORT_REGISTER_STRIDE;
        if self.thunderbolt {
            self.regs
                .write32(buffer, DDI_BUF_ENABLE | width | self.kept);
            return;
        }
        if let Some(type_c) = self.type_c {
            let level = super::intel_dekel::drive_level(drive.swing, drive.pre_emphasis);
            match type_c.mg {
                true => super::intel_mg_phy::MgPhy::new(self.regs, type_c.index).set_drive(level),
                false => super::intel_dekel::Dekel::new(self.regs, type_c.index).set_drive(
                    level,
                    type_c.high_rate,
                    type_c.alder,
                ),
            }
            self.regs
                .write32(buffer, DDI_BUF_ENABLE | width | self.kept);
            return;
        }
        if self.c10.is_some() {
            let level = super::intel_dekel::drive_level(drive.swing, drive.pre_emphasis);
            self.drive_cx0(level);
            return;
        }
        if let Some(phy) = self.combo {
            let level = super::intel_dekel::drive_level(drive.swing, drive.pre_emphasis);
            super::intel_combo_phy::set_drive(self.regs, phy, level);
            self.regs
                .write32(buffer, DDI_BUF_ENABLE | width | self.kept);
            return;
        }
        let level = u32::from(drive.swing) * 4 + u32::from(drive.pre_emphasis);
        self.regs.write32(
            buffer,
            DDI_BUF_ENABLE | width | self.kept | level << DDI_BUF_SWING_SHIFT,
        );
    }

    fn set_preset(&mut self, preset: u8) {
        if self.c10.is_some() {
            self.drive_cx0(usize::from(preset));
        }
    }

    fn pause(&mut self, microseconds: u32) {
        for _ in 0..microseconds {
            if !(self.keep_waiting)() {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

/// Why a mode could not be set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeError {
    /// A port, pipe or link rate this driver does not light yet.
    Unsupported,
    /// The port's PLL did not lock.
    PllUnlocked,
    /// The sink's link did not train.
    LinkTraining,
}

impl ModeError {
    /// The reason, for the log.
    pub fn description(self) -> &'static str {
        match self {
            Self::Unsupported => "the port does not light at this mode",
            Self::PllUnlocked => "the port's clock did not lock",
            Self::LinkTraining => "the screen's link did not train",
        }
    }
}
