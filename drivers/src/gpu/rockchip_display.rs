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
//! link rate, then link training with the screen. A 7680 by 4320 format takes two video ports of
//! the VOP2, and a format the screen's link is too slow for goes compressed over the first HDMI
//! output (#237). While such a screen is lit its link is trained again whenever it asks, and
//! when it was unplugged and is back. An HDMI output the first screen does not use
//! lights later on a video port of its own ([`LateVop2Hdmi`], #236).

use super::analogix_dp::{self, AnalogixDp};
use super::dsi_panels::KnownPanel;
use super::dw_hdmi::{self, DwHdmi};
use super::dw_hdmi_qp::{DwHdmiQp, FrlRequest};
use super::dw_mipi_dsi::{DwMipiDsi, LaneClock, lane_clock};
use super::hdmi_dsc::{self, CompressedPicture};
use super::hdmi_sink::{self, FrlLink};
use super::inno_dsi_dphy::{self, InnoDsiDphy};
use super::late_output::{LIGHT_MS, LateEngine, LateOutput, LitLink, RetryPause};
use super::mipi_dsi::Step;
use super::rockchip_cru::{self, Cru, Rk3568Clocks, Rk3588Clocks, Rk3588PhyReset};
use super::rockchip_hdptx::{self, HdptxPhy, HdptxReset};
use super::rockchip_panel::{PanelHardware, PanelPower};
use super::rockchip_vop::{Output, Vop};
use super::rockchip_vop2::{self, Chip, PortWindows, Vop2};
use super::rockchip_vop2_dsc;
use super::shared::Shared;
use crate::io::RegisterIo;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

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

fn designware_mode<R: RegisterIo>(
    hdmi: &DwHdmi<R>,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> Option<crate::edid::Timing> {
    let mut block = [0u8; crate::edid::BLOCK_BYTES];
    hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
    let preferred = crate::edid::Edid::parse(&block)?.preferred;
    let sink = hdmi_sink::sink_behind(&block, |extension| {
        hdmi.read_edid(1, extension, keep_waiting).is_ok()
    });
    hdmi_sink::mode_for(preferred, |timing| {
        timing.width <= LARGEST_WIDTH
            && timing.height <= LARGEST_HEIGHT
            && hdmi_sink::sink_takes(&sink, timing.clock_khz)
            && dw_hdmi::gen2_row(&dw_hdmi::ROCKCHIP_GEN2_PHY, timing.clock_khz).is_some()
    })
}

impl<R: RegisterIo> RockchipHdmi<R> {
    /// The timing the screen on HDMI prefers, when one answers, or Full HD when the hardware or
    /// the screen does not reach that one: no larger than 4096 by 2160, within the PHY's tables
    /// and the screen's TMDS limit, and above 340 MHz only for a sink that offers SCDC.
    pub fn preferred_timing(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        self.cru.ungate_hdmi();
        designware_mode(&self.hdmi, keep_waiting)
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
        designware_mode(&self.hdmi, keep_waiting)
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
const RK3588_LARGEST_SPLIT_HEIGHT: u32 = 4320;
const RK3588_COMPRESSED_FROM_VOP: (usize, u32) = (0x0008, 1 << 2);
const RK3588_LINK_FORMAT_MASK: u32 = 0xf | 1 << 12;
const RK3588_LINK_FORMAT_COMPRESSED: u32 = 0xb | 1 << 12;
const RK3588_COMPRESSED_OUTPUT: usize = 0;
const RK3588_MUTE_MICROSECONDS: u32 = 50_000;
const RK3588_TRAININGS: u32 = 3;
const RK3588_FFE_BOTH: u8 = 3;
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

const WATCHED_FASTEST_MASK: u32 = 0xf;
const WATCHED_SLOWEST_SHIFT: u32 = 4;
const WATCHED_SCRAMBLED: u32 = 1 << 8;
const WATCHED_UNPLUGGED: u32 = 1 << 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeptLink {
    Scrambled,
    Frl { link: FrlLink, slowest: FrlLink },
}

/// Which link of an HDMI output is looked after while it is lit, and whether its screen has
/// been away since; one that is back but does not take its link is tried less often.
#[derive(Debug, Default)]
pub struct LinkWatch {
    state: AtomicU32,
    retry: Shared<RetryPause>,
}

impl LinkWatch {
    fn keep(&self, kept: Option<KeptLink>) {
        let state = match kept {
            None => 0,
            Some(KeptLink::Scrambled) => WATCHED_SCRAMBLED,
            Some(KeptLink::Frl { link, slowest }) => {
                u32::from(link.code()) | u32::from(slowest.code()) << WATCHED_SLOWEST_SHIFT
            }
        };
        self.state.store(state, Ordering::Release);
        self.start_over();
    }

    fn start_over(&self) {
        self.retry.with(|retry| *retry = RetryPause::default());
    }

    fn may_try(&self) -> bool {
        self.retry.with(RetryPause::is_over)
    }

    fn kept(&self) -> Option<KeptLink> {
        let state = self.state.load(Ordering::Acquire);
        if state & WATCHED_SCRAMBLED != 0 {
            return Some(KeptLink::Scrambled);
        }
        let of_code = |code: u32| FrlLink::of_code((code & WATCHED_FASTEST_MASK) as u8);
        Some(KeptLink::Frl {
            link: of_code(state)?,
            slowest: of_code(state >> WATCHED_SLOWEST_SHIFT)?,
        })
    }

    fn mark_unplugged(&self) {
        self.state.fetch_or(WATCHED_UNPLUGGED, Ordering::AcqRel);
    }

    fn take_unplugged(&self) -> bool {
        self.state.fetch_and(!WATCHED_UNPLUGGED, Ordering::AcqRel) & WATCHED_UNPLUGGED != 0
    }
}

struct FrlPicture {
    link: FrlLink,
    slowest: FrlLink,
    compressed: Option<CompressedPicture>,
}

/// The pieces one of the RK3588's HDMI outputs (`output` 0 or 1) needs: its QP transmitter, its
/// HDPTX PHY, the CRU, the system, video output and VOP GRFs, and the VOP2's video port that
/// shows it; `watch` starts at its default.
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
    pub watch: LinkWatch,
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
    /// the one V0PLL clocks, over an FRL link the screen trains to; Full HD when none of them
    /// is reached. A format the link is too slow for is taken compressed where the screen and
    /// the output can (#237), and none is wider than `widest` pixels
    /// ([`Vop2::widest_line`]). The output is prepared first.
    pub fn preferred_timing(
        &self,
        widest: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        self.prepare();
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
        let detailed = crate::edid::Edid::parse(&block)?.preferred;
        let sink = self.sink(&block, keep_waiting);
        let preferred = hdmi_sink::vic_timing(sink.preferred_vic);
        hdmi_sink::mode_for([preferred, detailed].into_iter().flatten(), |timing| {
            timing.width <= widest && self.reaches(&sink, timing)
        })
    }

    fn sink(&self, base: &[u8], keep_waiting: &mut dyn FnMut() -> bool) -> hdmi_sink::HdmiSink {
        hdmi_sink::sink_behind(base, |extension| {
            self.hdmi.read_edid(1, extension, keep_waiting).is_ok()
        })
    }

    fn over_tmds(sink: &hdmi_sink::HdmiSink, timing: &crate::edid::Timing) -> bool {
        timing.clock_khz <= rockchip_hdptx::FASTEST_KHZ
            && hdmi_sink::sink_takes(sink, timing.clock_khz)
            && rockchip_hdptx::ropll_for(timing.clock_khz).is_some()
    }

    fn frl_picture(
        &self,
        sink: &hdmi_sink::HdmiSink,
        timing: &crate::edid::Timing,
    ) -> Option<FrlPicture> {
        let display_hz =
            u64::from(rockchip_vop2::rk3588_display_clock_khz(timing.clock_khz)) * 1000;
        rockchip_cru::rk3588_pll_setting(display_hz)?;
        let on_phy = |picture: &FrlPicture| {
            HdptxPhy::<R>::carries(picture.link) && HdptxPhy::<R>::carries(picture.slowest)
        };
        let plain = || {
            Some(FrlPicture {
                link: hdmi_sink::frl_link_for(sink, timing.clock_khz, RK3588_PICTURE_BITS)?,
                slowest: hdmi_sink::slowest_frl_link_for(timing.clock_khz, RK3588_PICTURE_BITS)?,
                compressed: None,
            })
        };
        let compressed = || {
            let four_pixels_a_clock = timing.clock_khz > rockchip_vop2::RK3588_FASTEST_DCLK_KHZ;
            if self.output != RK3588_COMPRESSED_OUTPUT || !four_pixels_a_clock {
                return None;
            }
            let picture = hdmi_dsc::compressed_picture(sink, timing, &rockchip_vop2_dsc::SLICES)?;
            let bits = picture.dsc.panel.bits_per_pixel;
            Some(FrlPicture {
                link: picture.link,
                slowest: hdmi_sink::slowest_frl_link_for(timing.clock_khz, bits)?,
                compressed: Some(picture),
            })
        };
        plain()
            .filter(on_phy)
            .or_else(|| compressed().filter(on_phy))
    }

    fn reaches(&self, sink: &hdmi_sink::HdmiSink, timing: &crate::edid::Timing) -> bool {
        let tallest = match timing.width > LARGEST_WIDTH {
            true => RK3588_LARGEST_SPLIT_HEIGHT,
            false => RK3588_LARGEST_HEIGHT,
        };
        timing.height <= tallest
            && (Self::over_tmds(sink, timing)
                || self.port == 0 && self.frl_picture(sink, timing).is_some())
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
        self.watch.keep(None);
        if timing.width > vop.widest_line() {
            return Err("a second screen has the video port a wide line needs");
        }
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
        self.route_compressed(false);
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
        vop.set_hdmi_mode(timing, (address, stride), self.output, None);
        if !hdmi_sink::needs_scrambling(timing.clock_khz) {
            self.hdmi.set_scrambling(false);
            if sink.scdc {
                let (register, value) = hdmi_sink::scdc_tmds_config(false);
                let _ = self.hdmi.write_scdc(register, value, &mut *keep_waiting);
            }
            self.hdmi.enable_dvi();
            return Ok(());
        }
        if !self.scramble_sink(keep_waiting) {
            return Err("the HDMI screen did not take scrambling over SCDC");
        }
        self.hdmi.set_scrambling(true);
        self.send_avi(timing);
        self.hdmi.enable_hdmi();
        self.watch.keep(Some(KeptLink::Scrambled));
        Ok(())
    }

    fn scramble_sink(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let mut write = |register: u8, value: u8| {
            self.hdmi
                .write_scdc(register, value, &mut *keep_waiting)
                .is_ok()
        };
        hdmi_sink::start_sink_scrambling(&mut write)
    }

    fn send_avi(&self, timing: &crate::edid::Timing) {
        let vic = hdmi_sink::vic_of(timing);
        self.hdmi.send_avi(&hdmi_sink::avi_infoframe(vic));
    }

    /// Stops looking after the link, the output dark.
    pub fn stop_watching(&self) {
        self.watch.keep(None);
    }

    fn route_compressed(&self, compressed: bool) {
        let (register, _) = RK3588_HDMI_PORTS[self.output.min(1)].inputs;
        let format = match compressed {
            true => RK3588_LINK_FORMAT_COMPRESSED,
            false => 0,
        };
        self.vo1_grf
            .write32(register, RK3588_LINK_FORMAT_MASK << 16 | format);
        if self.output == RK3588_COMPRESSED_OUTPUT {
            let (register, bit) = RK3588_COMPRESSED_FROM_VOP;
            let on = if compressed { bit } else { 0 };
            self.vop_grf.write32(register, bit << 16 | on);
        }
        if !compressed {
            self.hdmi.stop_announcing_compression();
        }
    }

    /// Looks after the lit output's link: trains it again when the screen asks, or drives a
    /// screen that was unplugged as before. Whether it must be looked at again within a quarter
    /// of a second, as HDMI 2.1 asks of a trained link.
    pub fn keep_link(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        let Some(kept) = self.watch.kept() else {
            return false;
        };
        if !self.hot_plugged() {
            self.watch.mark_unplugged();
            self.watch.start_over();
            return false;
        }
        let back = self.watch.take_unplugged();
        if back && !self.watch.may_try() {
            self.watch.mark_unplugged();
            return false;
        }
        let KeptLink::Frl { link, slowest } = kept else {
            match back && !self.scramble_sink(keep_waiting) {
                true => self.watch.mark_unplugged(),
                false => self.watch.start_over(),
            }
            return false;
        };
        let asked = back
            || self
                .hdmi
                .frl_update_requested(&mut *keep_waiting)
                .unwrap_or(false);
        if asked {
            self.hdmi.mute_picture();
            pause(RK3588_MUTE_MICROSECONDS);
            self.phy.set_ffe(0, RK3588_FFE_BOTH);
            if !self.train_again(link, slowest, keep_waiting, pause) {
                self.watch.mark_unplugged();
            }
        }
        true
    }

    fn train_again(
        &self,
        link: FrlLink,
        slowest: FrlLink,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        (0..RK3588_TRAININGS).any(|earlier| {
            if earlier > 0 && !self.start_link(link, keep_waiting, pause) {
                return false;
            }
            let trained = self.train(link, slowest, keep_waiting, pause);
            if let Some(link) = trained {
                self.watch.keep(Some(KeptLink::Frl { link, slowest }));
            }
            trained.is_some()
        })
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
        let FrlPicture {
            link,
            slowest,
            compressed,
        } = self
            .frl_picture(sink, timing)
            .ok_or("the HDMI screen takes no FRL link for the mode")?;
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
        self.route_compressed(compressed.is_some());
        let dsc = compressed.as_ref().map(|picture| &picture.dsc);
        vop.set_hdmi_mode(timing, (address, stride), self.output, dsc);
        self.hdmi.set_scrambling(false);
        self.send_avi(timing);
        if let Some(picture) = &compressed {
            self.hdmi.announce_compression(picture, timing);
        }
        self.hdmi.enable_hdmi();
        if !self.start_link(link, keep_waiting, pause) {
            return Err("the HDMI PHY did not lock on the FRL link");
        }
        let link = self
            .train(link, slowest, keep_waiting, pause)
            .ok_or("the HDMI screen did not train the FRL link")?;
        self.watch.keep(Some(KeptLink::Frl { link, slowest }));
        Ok(())
    }

    fn start_link(
        &self,
        link: FrlLink,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        self.hdmi.start_frl(link);
        let bits = RK3588_PICTURE_BITS_PER_COMPONENT;
        let mut reset = |line: HdptxReset, held: bool| self.reset_phy_line(line, held);
        let locked = self
            .phy
            .power_up_frl(link, bits, &mut reset, keep_waiting, pause);
        if locked {
            pause(RK3588_FRL_SETTLE_MICROSECONDS);
        }
        locked
    }

    fn train(
        &self,
        link: FrlLink,
        slowest: FrlLink,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<FrlLink> {
        let bits = RK3588_PICTURE_BITS_PER_COMPONENT;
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
            .ok()
    }
}

impl<R: RegisterIo + Send + Sync> LitLink for Arc<Rk3588Hdmi<R>> {
    fn keep(&mut self, keep_waiting: &mut dyn FnMut() -> bool, pause: &mut dyn FnMut(u32)) -> bool {
        self.keep_link(keep_waiting, pause)
    }

    fn keep_ms(&self) -> u64 {
        RK3588_HDMI_LIGHT_MS
    }
}

/// An HDMI output of a VOP2's chip.
#[derive(Debug)]
pub enum Vop2Hdmi<R: RegisterIo> {
    Rk3568(Rk3568Hdmi<R>),
    Rk3588(Rk3588Hdmi<R>),
}

/// The HDMI outputs of `vop`'s chip no video port feeds yet, each with a free video port to
/// light it on: `lit` when `vop` shows the first screen, whose port is taken. The RK3588's
/// second port comes last, so the first can take it for a line wider than its own. None beside a
/// screen on a port without windows, whose window the others could take away.
pub fn free_hdmi_outputs<V: RegisterIo>(
    vop: &Vop2<V>,
    chip: Chip,
    lit: bool,
) -> Vec<(usize, usize)> {
    if lit && vop.output_port() >= rockchip_vop2::PORTS_WITH_WINDOWS {
        return Vec::new();
    }
    let outputs = match chip {
        Chip::Rk3588 => 2,
        Chip::Rk3566 | Chip::Rk3568 => 1,
    };
    let ports = match chip {
        Chip::Rk3588 => [0, 2, 1],
        Chip::Rk3566 | Chip::Rk3568 => [0, 1, 2],
    };
    let ports = ports
        .into_iter()
        .filter(|&port| !lit || port != vop.output_port());
    (0..outputs)
        .filter(|&output| !vop.feeds_hdmi(output))
        .zip(ports)
        .collect()
}

/// An HDMI output lit after boot beside the first screen, on its own video port of the VOP2
/// behind `vop`, through that port's window of `windows`.
#[derive(Debug)]
pub struct LateVop2Hdmi<R: RegisterIo> {
    hdmi: Vop2Hdmi<R>,
    vop: Arc<R>,
    chip: Chip,
    windows: PortWindows,
    widest: u32,
}

impl<R: RegisterIo> LateVop2Hdmi<R> {
    /// The output `hdmi` of the `chip` whose VOP2 is behind `vop`.
    pub fn new(hdmi: Vop2Hdmi<R>, vop: Arc<R>, chip: Chip, windows: PortWindows) -> Self {
        Self {
            hdmi,
            vop,
            chip,
            windows,
            widest: rockchip_vop2::WIDEST_SPLIT,
        }
    }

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
            Vop2Hdmi::Rk3588(hdmi) => {
                let widest = self.widest.min(self.port_of_vop().widest_line());
                hdmi.preferred_timing(widest, keep_waiting)
            }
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

    fn darken(&mut self, _pause: &mut dyn FnMut(u32)) {
        self.port_of_vop().stop();
        self.widest = rockchip_vop2::WIDEST_SPLIT;
        if let Vop2Hdmi::Rk3588(hdmi) = &self.hdmi {
            hdmi.stop_watching();
        }
    }

    fn keep_link(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        match &self.hdmi {
            Vop2Hdmi::Rk3568(_) => false,
            Vop2Hdmi::Rk3588(hdmi) => hdmi.keep_link(keep_waiting, pause),
        }
    }

    fn prefer_smaller(&mut self) -> bool {
        core::mem::replace(&mut self.widest, rockchip_vop2::WIDEST_PORT)
            > rockchip_vop2::WIDEST_PORT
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
            [(0, 2), (1, 1)]
        );
        assert_eq!(
            free_hdmi_outputs(&vop, Chip::Rk3588, false),
            [(0, 0), (1, 2)]
        );
        assert_eq!(free_hdmi_outputs(&vop, Chip::Rk3568, true), [(0, 1)]);
    }

    fn output(output: usize) -> Rk3588Hdmi<FakeRegs> {
        Rk3588Hdmi {
            hdmi: DwHdmiQp::new(FakeRegs::default()),
            phy: HdptxPhy {
                regs: FakeRegs::default(),
                grf: FakeRegs::default(),
            },
            clocks: Rk3588Clocks {
                regs: FakeRegs::default(),
            },
            sys_grf: FakeRegs::default(),
            vo1_grf: FakeRegs::default(),
            vop_grf: FakeRegs::default(),
            output,
            port: 0,
            watch: LinkWatch::default(),
        }
    }

    #[test]
    fn an_8k60_screen_is_reached_compressed_and_only_on_the_first_output() {
        let eight_k_60 = hdmi_sink::vic_timing(199).unwrap();
        let eight_k_30 = hdmi_sink::vic_timing(196).unwrap();
        let sink = hdmi_sink::HdmiSink {
            max_frl: 5,
            dsc_1p2: true,
            dsc_max_frl: 5,
            dsc_max_slices: 7,
            dsc_chunk_kilobytes: 11,
            ..hdmi_sink::HdmiSink::default()
        };
        let first = output(0);
        let picture = first.frl_picture(&sink, &eight_k_60).unwrap();
        assert_eq!((picture.link.rate(), picture.slowest.rate()), (40, 40));
        assert!(picture.compressed.is_some());
        assert!(first.reaches(&sink, &eight_k_60));
        let plain = first.frl_picture(&sink, &eight_k_30).unwrap();
        assert!(plain.compressed.is_none());
        assert!(output(1).reaches(&sink, &eight_k_30));
        assert!(!output(1).reaches(&sink, &eight_k_60));
    }

    #[test]
    fn a_link_is_looked_after_only_while_lit_and_remembers_an_absent_screen() {
        let hdmi = output(0);
        assert!(!hdmi.keep_link(&mut || false, &mut |_| {}));
        let link = FrlLink::of_code(5).unwrap();
        let slowest = FrlLink::of_code(4).unwrap();
        let kept = KeptLink::Frl { link, slowest };
        hdmi.watch.keep(Some(kept));
        assert!(!hdmi.keep_link(&mut || false, &mut |_| {}));
        assert_eq!(hdmi.watch.kept(), Some(kept));
        assert!(hdmi.watch.take_unplugged());
        assert!(!hdmi.watch.take_unplugged());
        hdmi.stop_watching();
        assert_eq!(hdmi.watch.kept(), None);
        hdmi.watch.keep(Some(KeptLink::Scrambled));
        assert_eq!(hdmi.watch.kept(), Some(KeptLink::Scrambled));
    }

    #[test]
    fn a_screen_that_is_back_but_takes_no_link_is_tried_every_tenth_look() {
        let watch = LinkWatch::default();
        watch.keep(Some(KeptLink::Scrambled));
        let tries = (0..20).filter(|_| watch.may_try()).count();
        assert_eq!(tries, 2);
        watch.start_over();
        assert!(watch.may_try() && !watch.may_try());
    }
}
