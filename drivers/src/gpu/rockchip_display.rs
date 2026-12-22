//! Lighting an RK3399 VOP on HDMI at the screen's own mode (#197), the steps the kernel's and
//! the module's glue share: the HDMI controller's clocks on, the screen's EDID read over its DDC
//! for the preferred timing, the video PLL set to the pixel clock and the VOP's display clock
//! taken from it, the HDMI encoder fed from the chosen VOP through the GRF, the VOP's window 0
//! set at the timing on its HDMI output, then the HDMI transmitter in DVI mode through its gen2
//! PHY. The GRF's register takes a write mask in its upper half, as the CRU's do. The RK3568
//! lights its VOP2's video port 0 on HDMI the same way, from its HDMI PLL. A built-in panel the
//! firmware left dark is powered from its device tree description and lit over the eDP
//! transmitter (its timing from its EDID) or the first DSI host (its `panel-timing`, #222). The
//! RK3588 lights its first HDMI output from its QP transmitter and HDPTX PHY, whose PLL clocks
//! the VOP2's port 0 (#223). An HDMI 2.1 screen beyond the PHY's TMDS rates, or whose preferred
//! CTA format is one (3840 by 2160 at 100 or 120 Hz), gets an FRL link (#233): the transmitter's
//! HDMI 2.1 mode on in the video output GRF, the VOP2's port clocked from V0PLL, the PHY at the
//! link rate, then link training with the screen. An HDMI output the first screen does not use
//! lights later on a video port of its own ([`LateVop2Hdmi`], #236).

use super::analogix_dp::{self, AnalogixDp};
use super::dsi_panels::KnownPanel;
use super::dw_hdmi::{self, DwHdmi};
use super::dw_hdmi_qp::{DwHdmiQp, FrlRequest};
use super::dw_mipi_dsi::{DwMipiDsi, LaneClock, lane_clock};
use super::hdmi_sink;
use super::inno_dsi_dphy::{self, InnoDsiDphy};
use super::late_output::{LIGHT_MS, LateEngine, LateOutput};
use super::mipi_dsi::Step;
use super::rockchip_cru::{self, Cru, Rk3568Clocks, Rk3588Clocks, Rk3588PhyReset};
use super::rockchip_hdptx::{self, HdptxPhy, HdptxReset};
use super::rockchip_panel::{PanelHardware, PanelPower};
use super::rockchip_vop::{Output, Vop};
use super::rockchip_vop2::{self, Chip, PortWindows, Vop2};
use crate::io::RegisterIo;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The device tree `compatible` string of the RK3399's general register files.
pub const GRF_COMPATIBLE: &[u8] = b"rockchip,rk3399-grf";

const GRF_SOC_CON20: usize = 0x6250;
const HDMI_FROM_LITTLE_VOP: u32 = 1 << 6;
const LARGEST_WIDTH: u32 = 4096;
const LARGEST_HEIGHT: u32 = 2160;

/// The pieces HDMI needs: the HDMI transmitter, the CRU and the GRF.
#[derive(Debug)]
pub struct RockchipHdmi<R: RegisterIo> {
    pub hdmi: DwHdmi<R>,
    pub cru: Cru<R>,
    pub grf: R,
}

fn designware_sink<R: RegisterIo>(
    hdmi: &DwHdmi<R>,
    base: &[u8],
    keep_waiting: &mut dyn FnMut() -> bool,
) -> hdmi_sink::HdmiSink {
    if hdmi_sink::extension_count(base) == 0 {
        return hdmi_sink::HdmiSink::default();
    }
    let mut extension = [0u8; crate::edid::BLOCK_BYTES];
    match hdmi.read_edid(1, &mut extension, keep_waiting) {
        Ok(()) => hdmi_sink::hdmi_sink(&extension),
        Err(_) => hdmi_sink::HdmiSink::default(),
    }
}

impl<R: RegisterIo> RockchipHdmi<R> {
    /// The timing the screen on HDMI prefers, when one answers and the hardware reaches it:
    /// no larger than 4096 by 2160, within the PHY's tables, and above 340 MHz only for a sink
    /// that offers SCDC.
    pub fn preferred_timing(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        self.cru.ungate_hdmi();
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
        let timing = crate::edid::Edid::parse(&block)?.preferred?;
        let sink = designware_sink(&self.hdmi, &block, keep_waiting);
        let fits = timing.width <= LARGEST_WIDTH
            && timing.height <= LARGEST_HEIGHT
            && hdmi_sink::sink_takes(&sink, timing.clock_khz)
            && dw_hdmi::gen2_row(&dw_hdmi::ROCKCHIP_GEN2_PHY, timing.clock_khz).is_some();
        fits.then_some(timing)
    }

    /// Shows the frame at `address` (rows `stride` bytes apart) on HDMI at `timing` through
    /// `vop` (`little` for the little VOP).
    pub fn light<V: RegisterIo>(
        &self,
        vop: &Vop<V>,
        little: bool,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), &'static str> {
        let setting = rockchip_cru::pll_setting(u64::from(timing.clock_khz) * 1000)
            .ok_or("the pixel clock is out of the video PLL's reach")?;
        if !self.cru.set_video_pll(&setting, keep_waiting) {
            return Err("the video PLL did not lock");
        }
        self.cru
            .take_display_clock_from_video_pll(usize::from(little));
        let select = match little {
            true => HDMI_FROM_LITTLE_VOP,
            false => 0,
        };
        self.grf
            .write32(GRF_SOC_CON20, HDMI_FROM_LITTLE_VOP << 16 | select);
        vop.set_mode(timing, Output::Hdmi, address, stride);
        self.hdmi
            .set_mode(
                timing,
                false,
                dw_hdmi::Phy::Gen2(&dw_hdmi::ROCKCHIP_GEN2_PHY),
                keep_waiting,
            )
            .map_err(|error| match error {
                dw_hdmi::HdmiError::NoSink => "the HDMI screen did not answer",
                dw_hdmi::HdmiError::ClockTooFast => "the HDMI PHY does not reach the mode",
                dw_hdmi::HdmiError::PhyTimedOut => "the HDMI PHY did not lock",
            })
    }
}

/// The device tree `compatible` string of the RK3568's general register files.
pub const RK3568_GRF_COMPATIBLE: &[u8] = b"rockchip,rk3568-grf";

const RK3568_GRF_VO_CON1: usize = 0x0364;
const RK3568_HDMI_DDC_INPUTS: u32 = 1 << 15 | 1 << 14;

/// The pieces the RK3568's HDMI needs: the transmitter, the clocks, the GRF and the VOP2's
/// video port that shows it.
#[derive(Debug)]
pub struct Rk3568Hdmi<R: RegisterIo> {
    pub hdmi: DwHdmi<R>,
    pub clocks: Rk3568Clocks<R>,
    pub grf: R,
    pub port: usize,
}

impl<R: RegisterIo> Rk3568Hdmi<R> {
    /// Turns the transmitter's clocks on and lets its DDC lines in through the GRF: what
    /// looking for a screen needs.
    pub fn prepare(&self) {
        self.clocks.ungate_hdmi();
        self.grf.write32(
            RK3568_GRF_VO_CON1,
            RK3568_HDMI_DDC_INPUTS << 16 | RK3568_HDMI_DDC_INPUTS,
        );
    }

    /// The timing the screen on HDMI prefers, as [`RockchipHdmi::preferred_timing`] finds it,
    /// the output prepared first.
    pub fn preferred_timing(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        self.prepare();
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
        let timing = crate::edid::Edid::parse(&block)?.preferred?;
        let sink = designware_sink(&self.hdmi, &block, keep_waiting);
        let fits = timing.width <= LARGEST_WIDTH
            && timing.height <= LARGEST_HEIGHT
            && hdmi_sink::sink_takes(&sink, timing.clock_khz)
            && dw_hdmi::gen2_row(&dw_hdmi::ROCKCHIP_GEN2_PHY, timing.clock_khz).is_some();
        fits.then_some(timing)
    }

    /// Shows the frame at `address` (rows `stride` bytes apart) on HDMI at `timing` through
    /// `vop`, which lights the same video port.
    pub fn light<V: RegisterIo>(
        &self,
        vop: &mut Vop2<V>,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), &'static str> {
        let setting = rockchip_cru::pll_setting(u64::from(timing.clock_khz) * 1000)
            .ok_or("the pixel clock is out of the HDMI PLL's reach")?;
        if !self.clocks.set_hdmi_pll(&setting, keep_waiting) {
            return Err("the HDMI PLL did not lock");
        }
        self.clocks.take_display_clock_from_hdmi_pll(self.port);
        vop.set_mode(timing, address, stride);
        self.hdmi
            .set_mode(
                timing,
                false,
                dw_hdmi::Phy::Gen2(&dw_hdmi::ROCKCHIP_GEN2_PHY),
                keep_waiting,
            )
            .map_err(|error| match error {
                dw_hdmi::HdmiError::NoSink => "the HDMI screen did not answer",
                dw_hdmi::HdmiError::ClockTooFast => "the HDMI PHY does not reach the mode",
                dw_hdmi::HdmiError::PhyTimedOut => "the HDMI PHY did not lock",
            })
    }
}

const RK3568_GRF_VO_CON2: usize = 0x0368;
const RK3568_DSI_0_LANE_CONTROLS: u32 = 0x1f << 11 | 0xf << 4 | 1 << 2 | 1 << 0;

/// The RK3566's or RK3568's built-in DSI panel: DSI host 0, its Innosilicon D-PHY, the clocks
/// and GRF, what the device tree says powers the panel, and its mode, lanes and commands (from
/// its `panel-timing`, or from the panel EggOS knows by its `compatible`).
#[derive(Debug)]
pub struct Rk3568Panel<R: RegisterIo> {
    pub host: R,
    pub phy: InnoDsiDphy<R>,
    pub clocks: Rk3568Clocks<R>,
    pub grf: R,
    pub power: PanelPower,
    pub timing: Option<crate::edid::Timing>,
    pub dsi_lanes: u32,
    pub known: Option<&'static KnownPanel>,
}

impl<R: RegisterIo> Rk3568Panel<R> {
    /// The panel's mode, when the device tree or the known panel gives one.
    pub fn timing(&self) -> Option<crate::edid::Timing> {
        self.timing.or(self.known.map(|panel| panel.timing))
    }

    /// Powers the panel up, wakes it with its commands and shows the frame at `address`
    /// (rows `stride` bytes apart) on it at `timing` through video port 0 of `vop`, then lights
    /// its backlight.
    pub fn light<V: RegisterIo, M: RegisterIo>(
        &self,
        vop: &mut Vop2<V>,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        hardware: &mut PanelHardware<'_, M>,
    ) -> Result<(), &'static str> {
        let lanes = self.known.map_or(self.dsi_lanes, |panel| panel.lanes);
        let clock = lane_clock(timing.clock_khz, lanes)
            .ok_or("the panel's lane rate is out of the D-PHY's reach")?;
        let phy_setting = inno_dsi_dphy::pll_setting(u64::from(clock.mbps) * 1_000_000)
            .ok_or("the D-PHY's PLL does not reach the lane rate")?;
        let pixel = rockchip_cru::pll_setting(u64::from(timing.clock_khz) * 1000)
            .ok_or("the pixel clock is out of the video PLL's reach")?;
        self.clocks.ungate_dsi_0();
        if !hardware.power_panel(&self.power) {
            return Err("the panel's supplies did not come up");
        }
        if !self
            .clocks
            .set_video_pll(&pixel, &mut *hardware.keep_waiting)
        {
            return Err("the video PLL did not lock");
        }
        self.clocks.take_display_clock_from_video_pll(0);
        self.grf
            .write32(RK3568_GRF_VO_CON2, RK3568_DSI_0_LANE_CONTROLS << 16);
        self.phy.power_on(&phy_setting, &mut *hardware.pause);
        vop.set_dsi_mode(timing, address, stride);
        let host = DwMipiDsi::with_external_phy(&self.host);
        if !host.prepare(timing, lanes, clock, &mut *hardware.keep_waiting) {
            return Err("the DSI PHY did not lock");
        }
        let steps = self.known.map_or(&[][..], |panel| panel.steps);
        if !host.run(steps, &mut *hardware.keep_waiting, &mut *hardware.pause) {
            return Err("the panel did not take its commands");
        }
        host.start_video(self.known.is_none_or(|panel| panel.burst));
        if let Some(backlight) = self.power.backlight.as_ref() {
            hardware.light_backlight(backlight);
        }
        Ok(())
    }
}

const GRF_SOC_CON22: usize = 0x6258;
const EDP_FROM_LITTLE_VOP: u32 = 1 << 5;
const DSI_FROM_LITTLE_VOP: u32 = 1 << 0;
const DSI_LINE_CONTROLS: u32 = 0xffff;
const MAX_LINK_RATE: u32 = 0x001;

/// How a prepared panel is driven: its eDP link, or its DSI lanes and lane clock with the
/// commands that wake it and whether it takes burst video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelLink {
    Edp {
        rate: u8,
        lanes: u8,
    },
    Dsi {
        lanes: u32,
        clock: LaneClock,
        steps: &'static [Step],
        burst: bool,
    },
}

/// A built-in panel and what drives it: its encoder (the eDP transmitter or the first DSI
/// host), the CRU and GRF, and what the device tree says powers it.
#[derive(Debug)]
pub struct RockchipPanel<R: RegisterIo> {
    pub encoder: R,
    pub dsi: bool,
    pub cru: Cru<R>,
    pub grf: R,
    pub power: PanelPower,
    pub timing: Option<crate::edid::Timing>,
    pub force_hpd: bool,
    pub dsi_lanes: u32,
    pub known: Option<&'static KnownPanel>,
}

impl<R: RegisterIo> RockchipPanel<R> {
    /// Powers the panel up and finds its timing and link: from its EDID over eDP, or over DSI
    /// from its `panel-timing` or, for a panel EggOS knows, its own mode, lanes and commands.
    pub fn prepare<M: RegisterIo>(
        &self,
        hardware: &mut PanelHardware<'_, M>,
    ) -> Option<(crate::edid::Timing, PanelLink)> {
        match self.dsi {
            true => self.cru.ungate(&rockchip_cru::DSI_GATES),
            false => self.cru.ungate(&rockchip_cru::EDP_GATES),
        }
        if !hardware.power_panel(&self.power) {
            return None;
        }
        if self.dsi {
            let timing = self.timing.or(self.known.map(|panel| panel.timing))?;
            let lanes = self.known.map_or(self.dsi_lanes, |panel| panel.lanes);
            let clock = lane_clock(timing.clock_khz, lanes)?;
            let link = PanelLink::Dsi {
                lanes,
                clock,
                steps: self.known.map_or(&[][..], |panel| panel.steps),
                burst: self.known.is_none_or(|panel| panel.burst),
            };
            return Some((timing, link));
        }
        let dp = AnalogixDp::new(&self.encoder);
        dp.initialize(self.force_hpd, &mut *hardware.pause);
        dp.power_up(&mut *hardware.pause);
        loop {
            if dp.plugged() {
                break;
            }
            if !(hardware.keep_waiting)() {
                return None;
            }
        }
        let mut capabilities = [0u8; 2];
        dp.read_dpcd(
            MAX_LINK_RATE,
            &mut capabilities,
            &mut *hardware.keep_waiting,
            &mut *hardware.pause,
        )
        .ok()?;
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        let edid = dp.read_edid(
            0,
            &mut block,
            &mut *hardware.keep_waiting,
            &mut *hardware.pause,
        );
        let timing = match edid {
            Ok(()) => crate::edid::Edid::parse(&block)
                .and_then(|edid| edid.preferred)
                .or(self.timing)?,
            Err(_) => self.timing?,
        };
        let lanes = match capabilities[1] & 0x1f {
            0 => return None,
            1 => 1,
            2 | 3 => 2,
            _ => 4,
        };
        let rate = analogix_dp::RATE_CODES
            .into_iter()
            .filter(|&rate| rate <= capabilities[0])
            .find(|&rate| {
                u64::from(timing.clock_khz) * 3 < u64::from(rate) * 27_000 * u64::from(lanes)
            })?;
        Some((timing, PanelLink::Edp { rate, lanes }))
    }

    /// Shows the frame at `address` (rows `stride` bytes apart) on the prepared panel through
    /// `vop` (`little` for the little VOP), then lights its backlight.
    pub fn light<V: RegisterIo, M: RegisterIo>(
        &self,
        vop: &Vop<V>,
        little: bool,
        (timing, link): (&crate::edid::Timing, PanelLink),
        (address, stride): (u64, u32),
        hardware: &mut PanelHardware<'_, M>,
    ) -> Result<(), &'static str> {
        let setting = rockchip_cru::pll_setting(u64::from(timing.clock_khz) * 1000)
            .ok_or("the pixel clock is out of the video PLL's reach")?;
        if !self
            .cru
            .set_video_pll(&setting, &mut *hardware.keep_waiting)
        {
            return Err("the video PLL did not lock");
        }
        self.cru
            .take_display_clock_from_video_pll(usize::from(little));
        match link {
            PanelLink::Edp { rate, lanes } => {
                let select = match little {
                    true => EDP_FROM_LITTLE_VOP,
                    false => 0,
                };
                self.grf
                    .write32(GRF_SOC_CON20, EDP_FROM_LITTLE_VOP << 16 | select);
                vop.set_mode(timing, Output::Edp, address, stride);
                let dp = AnalogixDp::new(&self.encoder);
                let keep_waiting = &mut *hardware.keep_waiting;
                let pause = &mut *hardware.pause;
                if !dp.set_link(rate, lanes, keep_waiting, pause) {
                    return Err("the eDP PLL did not lock");
                }
                if !analogix_dp::train(&dp, rate, lanes, keep_waiting, pause) {
                    return Err("the eDP link did not train");
                }
                if !dp.start_video(timing, keep_waiting, pause) {
                    return Err("the eDP stream did not start");
                }
            }
            PanelLink::Dsi {
                lanes,
                clock,
                steps,
                burst,
            } => {
                let select = match little {
                    true => DSI_FROM_LITTLE_VOP,
                    false => 0,
                };
                self.grf
                    .write32(GRF_SOC_CON20, DSI_FROM_LITTLE_VOP << 16 | select);
                self.grf.write32(GRF_SOC_CON22, DSI_LINE_CONTROLS << 16);
                vop.set_mode(timing, Output::Mipi, address, stride);
                let host = DwMipiDsi::new(&self.encoder);
                if !host.prepare(timing, lanes, clock, &mut *hardware.keep_waiting) {
                    return Err("the DSI PHY did not lock");
                }
                if !host.run(steps, &mut *hardware.keep_waiting, &mut *hardware.pause) {
                    return Err("the panel did not take its commands");
                }
                host.start_video(burst);
            }
        }
        if let Some(backlight) = self.power.backlight.as_ref() {
            hardware.light_backlight(backlight);
        }
        Ok(())
    }
}

/// The device tree `compatible` string of the RK3588's system GRF.
pub const RK3588_SYS_GRF_COMPATIBLE: &[u8] = b"rockchip,rk3588-sys-grf";

/// The device tree `compatible` string of the RK3588's video output GRF.
pub const RK3588_VO1_GRF_COMPATIBLE: &[u8] = b"rockchip,rk3588-vo1-grf";

/// The device tree `compatible` string of the RK3588's VOP GRF.
pub const RK3588_VOP_GRF_COMPATIBLE: &[u8] = b"rockchip,rk3588-vop-grf";

const RK3588_HOTPLUG_PATH: (usize, u32) = (0x031c, 0x3 << 12);
const RK3588_HOTPLUG_LEVELS: (usize, [u32; 2]) = (0x0384, [1 << 16, 1 << 24]);
const RK3588_HDMI_POLARITY: usize = 0x0000;
const RK3588_HDMI_INPUT_BITS: u32 = 1 << 9 | 1 << 10 | 1 << 11 | 1 << 13;

/// Which HDMI output (0 or 1) a QP transmitter whose registers start at `start` is.
pub fn rk3588_hdmi_output_of(start: u64) -> Option<usize> {
    match start {
        0xfde8_0000 => Some(0),
        0xfdea_0000 => Some(1),
        _ => None,
    }
}

struct Rk3588HdmiPort {
    hotplug_mask: (usize, u32),
    inputs: (usize, u32),
    grant: (usize, u32),
    from_vop: (usize, u32),
    polarity_shift: u32,
}

const RK3588_HDMI_PORTS: [Rk3588HdmiPort; 2] = [
    Rk3588HdmiPort {
        hotplug_mask: (0x0308, 1 << 13),
        inputs: (0x000c, RK3588_HDMI_INPUT_BITS),
        grant: (0x0024, 1 << 10),
        from_vop: (0x0008, 1 << 1),
        polarity_shift: 5,
    },
    Rk3588HdmiPort {
        hotplug_mask: (0x0308, 1 << 15),
        inputs: (0x0018, RK3588_HDMI_INPUT_BITS),
        grant: (0x0024, 1 << 12),
        from_vop: (0x0008, 1 << 4),
        polarity_shift: 7,
    },
];
const RK3588_LARGEST_HEIGHT: u32 = 2304;
/// How long lighting one of the RK3588's HDMI outputs may take, in milliseconds: link training
/// with an HDMI 2.1 screen included.
pub const RK3588_HDMI_LIGHT_MS: u64 = 5_000;

const RK3588_HDMI_2_1_MODE: [(usize, u32); 2] = [(0x0010, 1 << 0), (0x001c, 1 << 0)];
const RK3588_PICTURE_BITS: u32 = 24;
const RK3588_PICTURE_BITS_PER_COMPONENT: u8 = 8;
const RK3588_MOST_FFE_LEVEL: u8 = 3;
const RK3588_FRL_SETTLE_MICROSECONDS: u32 = 50_000;

fn set_bits_of(regs: &impl RegisterIo, (register, bits): (usize, u32)) {
    regs.write32(register, bits << 16 | bits);
}

/// The pieces one of the RK3588's HDMI outputs (`output` 0 or 1) needs: its QP transmitter, its
/// HDPTX PHY, the CRU, the system, video output and VOP GRFs, and the VOP2's video port that
/// shows it.
#[derive(Debug)]
pub struct Rk3588Hdmi<R: RegisterIo> {
    pub hdmi: DwHdmiQp<R>,
    pub phy: HdptxPhy<R>,
    pub clocks: Rk3588Clocks<R>,
    pub sys_grf: R,
    pub vo1_grf: R,
    pub vop_grf: R,
    pub output: usize,
    pub port: usize,
}

impl<R: RegisterIo> Rk3588Hdmi<R> {
    /// Sets up the transmitter's clocks, DDC lines and hot-plug path: what looking for a screen
    /// needs.
    pub fn prepare(&self) {
        let port = &RK3588_HDMI_PORTS[self.output.min(1)];
        self.clocks.ungate_hdmi(self.output);
        set_bits_of(&self.vo1_grf, port.inputs);
        set_bits_of(&self.sys_grf, RK3588_HOTPLUG_PATH);
        set_bits_of(&self.vo1_grf, port.grant);
        set_bits_of(&self.sys_grf, port.hotplug_mask);
        self.hdmi.initialize();
    }

    /// Whether the hot-plug line of the prepared output is up.
    pub fn hot_plugged(&self) -> bool {
        let (register, levels) = RK3588_HOTPLUG_LEVELS;
        self.sys_grf.read32(register) & levels[self.output.min(1)] != 0
    }

    /// The timing the screen on HDMI prefers, when one answers and the hardware reaches it: the
    /// CTA format its preference block names, else its first detailed timing; over TMDS up to
    /// the PHY's 594 MHz (above 340 MHz only for a sink that offers SCDC), or on video port 0,
    /// the one V0PLL clocks, over an FRL link the screen trains to. The output is prepared
    /// first.
    pub fn preferred_timing(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        self.prepare();
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
        let detailed = crate::edid::Edid::parse(&block)?.preferred;
        let sink = self.sink(&block, keep_waiting);
        let preferred = hdmi_sink::vic_timing(sink.preferred_vic);
        [preferred, detailed]
            .into_iter()
            .flatten()
            .find(|timing| self.reaches(&sink, timing))
    }

    fn sink(&self, base: &[u8], keep_waiting: &mut dyn FnMut() -> bool) -> hdmi_sink::HdmiSink {
        if hdmi_sink::extension_count(base) == 0 {
            return hdmi_sink::HdmiSink::default();
        }
        let mut extension = [0u8; crate::edid::BLOCK_BYTES];
        match self.hdmi.read_edid(1, &mut extension, keep_waiting) {
            Ok(()) => hdmi_sink::hdmi_sink(&extension),
            Err(_) => hdmi_sink::HdmiSink::default(),
        }
    }

    fn over_tmds(sink: &hdmi_sink::HdmiSink, timing: &crate::edid::Timing) -> bool {
        timing.clock_khz <= rockchip_hdptx::FASTEST_KHZ
            && hdmi_sink::sink_takes(sink, timing.clock_khz)
            && rockchip_hdptx::ropll_for(timing.clock_khz).is_some()
    }

    fn frl_link(
        sink: &hdmi_sink::HdmiSink,
        timing: &crate::edid::Timing,
    ) -> Option<(rockchip_hdptx::FrlLink, rockchip_hdptx::FrlLink)> {
        let fastest = hdmi_sink::frl_link_for(sink, timing.clock_khz, RK3588_PICTURE_BITS)?;
        let slowest = hdmi_sink::slowest_frl_link_for(timing.clock_khz, RK3588_PICTURE_BITS)?;
        let display_hz =
            u64::from(rockchip_vop2::rk3588_display_clock_khz(timing.clock_khz)) * 1000;
        let clocked = rockchip_cru::rk3588_pll_setting(display_hz).is_some();
        (clocked && HdptxPhy::<R>::carries(fastest) && HdptxPhy::<R>::carries(slowest))
            .then_some((fastest, slowest))
    }

    fn reaches(&self, sink: &hdmi_sink::HdmiSink, timing: &crate::edid::Timing) -> bool {
        timing.width <= LARGEST_WIDTH
            && timing.height <= RK3588_LARGEST_HEIGHT
            && (Self::over_tmds(sink, timing)
                || self.port == 0 && Self::frl_link(sink, timing).is_some())
    }

    /// Shows the frame at `address` (rows `stride` bytes apart) on HDMI at `timing` through
    /// `vop`, which lights the same video port. `pause` waits the microseconds it is given.
    pub fn light<V: RegisterIo>(
        &self,
        vop: &mut Vop2<V>,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), &'static str> {
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        let sink = match self.hdmi.read_edid(0, &mut block, keep_waiting) {
            Ok(()) => self.sink(&block, keep_waiting),
            Err(_) => hdmi_sink::HdmiSink::default(),
        };
        if !Self::over_tmds(&sink, timing) {
            if self.port != 0 {
                return Err("only video port 0 is clocked for an FRL link");
            }
            return self.light_frl(vop, &sink, timing, (address, stride), keep_waiting, pause);
        }
        let (mode_register, mode_bit) = RK3588_HDMI_2_1_MODE[self.output.min(1)];
        self.vo1_grf.write32(mode_register, mode_bit << 16);
        self.hdmi.stop_frl();
        let mut reset = |line: HdptxReset, held: bool| self.reset_phy_line(line, held);
        if !self
            .phy
            .power_up(timing.clock_khz, &mut reset, keep_waiting, pause)
        {
            return Err("the HDMI PHY did not lock");
        }
        let port = &RK3588_HDMI_PORTS[self.output.min(1)];
        self.clocks
            .take_display_clock_from_hdmi_phy(self.port, self.output);
        set_bits_of(&self.vop_grf, port.from_vop);
        self.set_polarity(timing);
        vop.set_hdmi_mode(timing, (address, stride), self.output);
        if !hdmi_sink::needs_scrambling(timing.clock_khz) {
            self.hdmi.enable_dvi();
            return Ok(());
        }
        let hdmi = &self.hdmi;
        let mut write =
            |register: u8, value: u8| hdmi.write_scdc(register, value, &mut *keep_waiting).is_ok();
        if !hdmi_sink::start_sink_scrambling(&mut write) {
            return Err("the HDMI screen did not take scrambling over SCDC");
        }
        self.hdmi.set_scrambling(true);
        self.hdmi.enable_hdmi();
        Ok(())
    }

    fn reset_phy_line(&self, line: HdptxReset, held: bool) {
        let line = match line {
            HdptxReset::Apb => Rk3588PhyReset::Apb,
            HdptxReset::Init => Rk3588PhyReset::Init,
            HdptxReset::Common => Rk3588PhyReset::Common,
            HdptxReset::Lanes => Rk3588PhyReset::Lanes,
        };
        self.clocks.reset_hdmi_phy(self.output, line, held);
    }

    fn set_polarity(&self, timing: &crate::edid::Timing) {
        let polarity = u32::from(!timing.horizontal_sync_positive)
            | u32::from(!timing.vertical_sync_positive) << 1;
        let shift = RK3588_HDMI_PORTS[self.output.min(1)].polarity_shift;
        self.vo1_grf.write32(
            RK3588_HDMI_POLARITY,
            0x3 << (shift + 16) | polarity << shift,
        );
    }

    fn light_frl<V: RegisterIo>(
        &self,
        vop: &mut Vop2<V>,
        sink: &hdmi_sink::HdmiSink,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), &'static str> {
        let (link, slowest) =
            Self::frl_link(sink, timing).ok_or("the HDMI screen takes no FRL link for the mode")?;
        let display_hz =
            u64::from(rockchip_vop2::rk3588_display_clock_khz(timing.clock_khz)) * 1000;
        let setting =
            rockchip_cru::rk3588_pll_setting(display_hz).ok_or("V0PLL does not reach the mode")?;
        if !self.clocks.set_video_pll_0(&setting, keep_waiting) {
            return Err("V0PLL did not lock");
        }
        self.clocks.take_display_clock_from_video_pll_0();
        let port = &RK3588_HDMI_PORTS[self.output.min(1)];
        set_bits_of(&self.vop_grf, port.from_vop);
        self.set_polarity(timing);
        set_bits_of(&self.vo1_grf, RK3588_HDMI_2_1_MODE[self.output.min(1)]);
        vop.set_hdmi_mode(timing, (address, stride), self.output);
        self.hdmi.set_scrambling(false);
        self.hdmi.enable_hdmi();
        self.hdmi.start_frl(link);
        let bits = RK3588_PICTURE_BITS_PER_COMPONENT;
        let mut reset = |line: HdptxReset, held: bool| self.reset_phy_line(line, held);
        if !self
            .phy
            .power_up_frl(link, bits, &mut reset, keep_waiting, pause)
        {
            return Err("the HDMI PHY did not lock on the FRL link");
        }
        pause(RK3588_FRL_SETTLE_MICROSECONDS);
        let phy = &self.phy;
        let mut requests = |request: FrlRequest,
                            keep_waiting: &mut dyn FnMut() -> bool,
                            pause: &mut dyn FnMut(u32)| match request {
            FrlRequest::Equalisation { level, mode } => {
                phy.set_ffe(level, mode);
                true
            }
            FrlRequest::Link(link) => {
                let mut reset = |line: HdptxReset, held: bool| self.reset_phy_line(line, held);
                phy.power_up_frl(link, bits, &mut reset, keep_waiting, pause)
            }
        };
        self.hdmi
            .train_frl(
                link,
                slowest,
                RK3588_MOST_FFE_LEVEL,
                &mut requests,
                keep_waiting,
                pause,
            )
            .map(|_| ())
            .map_err(|_| "the HDMI screen did not train the FRL link")
    }
}

/// An HDMI output of a VOP2's chip.
#[derive(Debug)]
pub enum Vop2Hdmi<R: RegisterIo> {
    Rk3568(Rk3568Hdmi<R>),
    Rk3588(Rk3588Hdmi<R>),
}

/// The HDMI outputs of `vop`'s chip no video port feeds yet, each with a free video port to
/// light it on: `lit` when `vop` shows the first screen, whose port is taken.
pub fn free_hdmi_outputs<V: RegisterIo>(
    vop: &Vop2<V>,
    chip: Chip,
    lit: bool,
) -> Vec<(usize, usize)> {
    let outputs = match chip {
        Chip::Rk3588 => 2,
        Chip::Rk3566 | Chip::Rk3568 => 1,
    };
    let ports = (0..3).filter(|&port| !lit || port != vop.output_port());
    (0..outputs)
        .filter(|&output| !vop.feeds_hdmi(output))
        .zip(ports)
        .collect()
}

/// An HDMI output lit after boot beside the first screen, on its own video port of the VOP2
/// behind `vop`, through that port's window of `windows`.
#[derive(Debug)]
pub struct LateVop2Hdmi<R: RegisterIo> {
    pub hdmi: Vop2Hdmi<R>,
    pub vop: Arc<R>,
    pub chip: Chip,
    pub windows: PortWindows,
}

impl<R: RegisterIo> LateVop2Hdmi<R> {
    /// Sets the output up to look for a screen.
    pub fn prepare(&self) {
        match &self.hdmi {
            Vop2Hdmi::Rk3568(hdmi) => hdmi.prepare(),
            Vop2Hdmi::Rk3588(hdmi) => hdmi.prepare(),
        }
    }

    fn port_of_vop(&self) -> Vop2<Arc<R>> {
        let port = match &self.hdmi {
            Vop2Hdmi::Rk3568(hdmi) => hdmi.port,
            Vop2Hdmi::Rk3588(hdmi) => hdmi.port,
        };
        Vop2::on_port(self.vop.clone(), self.chip, port, self.windows)
    }
}

impl<R: RegisterIo + Send + Sync + 'static> LateOutput for LateVop2Hdmi<R> {
    fn sink_present(&mut self) -> bool {
        match &self.hdmi {
            Vop2Hdmi::Rk3568(hdmi) => hdmi.hdmi.hot_plugged(),
            Vop2Hdmi::Rk3588(hdmi) => hdmi.hot_plugged(),
        }
    }

    fn preferred_timing(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> Option<crate::edid::Timing> {
        match &self.hdmi {
            Vop2Hdmi::Rk3568(hdmi) => hdmi.preferred_timing(keep_waiting),
            Vop2Hdmi::Rk3588(hdmi) => hdmi.preferred_timing(keep_waiting),
        }
    }

    fn light(
        &mut self,
        timing: &crate::edid::Timing,
        frame: (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Box<dyn LateEngine>, &'static str> {
        let mut vop = self.port_of_vop();
        let lit = match &self.hdmi {
            Vop2Hdmi::Rk3568(hdmi) => hdmi.light(&mut vop, timing, frame, keep_waiting),
            Vop2Hdmi::Rk3588(hdmi) => hdmi.light(&mut vop, timing, frame, keep_waiting, pause),
        };
        if lit.is_err() {
            vop.stop();
        }
        lit.map(|()| Box::new(vop) as Box<dyn LateEngine>)
    }

    fn darken(&mut self) {
        self.port_of_vop().stop();
    }

    fn light_ms(&self) -> u64 {
        match self.hdmi {
            Vop2Hdmi::Rk3568(_) => LIGHT_MS,
            Vop2Hdmi::Rk3588(_) => RK3588_HDMI_LIGHT_MS,
        }
    }
}

#[cfg(test)]
mod late_tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn each_output_no_port_feeds_gets_a_port_the_first_screen_does_not_use() {
        let vop = Vop2::new(FakeRegs::default(), Chip::Rk3588);
        assert_eq!(
            free_hdmi_outputs(&vop, Chip::Rk3588, true),
            [(0, 1), (1, 2)]
        );
        assert_eq!(
            free_hdmi_outputs(&vop, Chip::Rk3588, false),
            [(0, 0), (1, 1)]
        );
        assert_eq!(free_hdmi_outputs(&vop, Chip::Rk3568, true), [(0, 1)]);
    }
}
