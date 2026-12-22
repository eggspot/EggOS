//! Lighting an MSM8996's MDP5 on HDMI at the screen's own mode (#198), the steps the kernel's
//! and the module's glue share: the HDMI transmitter's clocks on and the screen's EDID read over
//! its DDC for the preferred timing; then the transmitter's timing, the PHY's PLL at the pixel
//! clock, the pixel clock taken from that PLL, the MDP5's pipes, mixers and HDMI interface at
//! the timing (split across two mixers when one does not reach), and the transmitter switched
//! on in DVI mode, or above 340 MHz in HDMI mode with its scrambler on once the screen took
//! scrambling over SCDC (#237). An MDP5's DSI host 0 lights the ADV7533 HDMI bridge of the
//! DragonBoard 410c and 820c (#224, #229; HDMI mode with an AVI InfoFrame for an HDMI sink) or a video-mode
//! panel (its mode, power-on steps and control lines), through the MSM8916's 28 nm PHY or the
//! MSM8996's 14 nm PHY. The MSM8974 lights its DSI outputs through its 28 nm high-performance
//! PHY and multimedia clocks; a command-mode panel takes its frames from the MDP5's control
//! start, and a panel bonded to both DSI hosts gets half its width from each, the second PHY
//! clocked from the first PHY's PLL (#234). A screen plugged into the MSM8996's HDMI beside its
//! panel lights on the MDP5's second route ([`LateMsm8996Hdmi`], #236).

use super::adv7533::{self, Adv7533};
use super::hdmi_sink::{self, HdmiSink};
use super::late_output::{LateEngine, LateOutput};
use super::mipi_dsi::Step;
use super::qualcomm_dsi::{self, CommandBuffer, Dsi28nmPhy, DsiHost, Msm8916DisplayClocks};
use super::qualcomm_dsi_output::PanelLine;
use super::qualcomm_dsi_phy_14nm::{self, Dsi14nmPhy};
use super::qualcomm_hdmi::QualcommHdmi;
use super::qualcomm_hdmi_phy::{self, HdmiPhy};
use super::qualcomm_mdp5::{
    DSI_INTERFACE, HDMI_INTERFACE, Mdp5, Output, SECOND_DSI_INTERFACE, Scanout,
};
use super::qualcomm_mmcc::Mmcc;
use crate::edid::Edid;
use crate::i2c::qup::QupI2c;
use crate::io::RegisterIo;
use alloc::boxed::Box;
use alloc::sync::Arc;

const LARGEST_WIDTH: u32 = 5120;
const LARGEST_HEIGHT: u32 = 4096;
const HDMI_FASTEST_KHZ: u32 = 594_000;

/// The pieces HDMI needs: the transmitter, its PHY and the multimedia clocks.
#[derive(Debug)]
pub struct Msm8996Hdmi<R: RegisterIo> {
    pub hdmi: QualcommHdmi<R>,
    pub phy: HdmiPhy<R>,
    pub mmcc: Mmcc<R>,
}

impl<R: RegisterIo> Msm8996Hdmi<R> {
    /// The timing the screen on HDMI prefers, when one answers, or Full HD when the hardware or
    /// the screen does not reach that one: up to 5120 by 4096 and 594 MHz, above 340 MHz only
    /// for a screen that offers SCDC.
    pub fn preferred_timing(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        self.timing_within(LARGEST_WIDTH, keep_waiting)
    }

    fn timing_within(
        &self,
        widest: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        if !self.mmcc.ungate_hdmi(keep_waiting) {
            return None;
        }
        let (edid, sink) = self.screen(keep_waiting)?;
        hdmi_sink::mode_for(edid.preferred, |timing| {
            timing.width <= widest
                && timing.height <= LARGEST_HEIGHT
                && timing.clock_khz <= HDMI_FASTEST_KHZ
                && hdmi_sink::sink_takes(&sink, timing.clock_khz)
                && qualcomm_hdmi_phy::pll_setting(u64::from(timing.clock_khz) * 1000).is_some()
        })
    }

    fn screen(&self, keep_waiting: &mut dyn FnMut() -> bool) -> Option<(Edid, HdmiSink)> {
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
        let edid = Edid::parse(&block)?;
        let sink = hdmi_sink::sink_behind(&block, |extension| {
            self.hdmi.read_edid(1, extension, keep_waiting).is_ok()
        });
        Some((edid, sink))
    }

    /// Shows the frame at `address` (below 4 GiB, rows `stride` bytes apart) on HDMI at
    /// `timing` through `mdp`, with sound's packets when the screen takes HDMI and not only
    /// DVI (#238): the scanout to flip. `pause` waits the microseconds it is given.
    pub fn light<M: RegisterIo>(
        &self,
        mdp: &Mdp5<M>,
        timing: &crate::edid::Timing,
        frame: (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Scanout, &'static str> {
        self.light_on(mdp, timing, frame, false, keep_waiting, pause)
    }

    fn light_on<M: RegisterIo>(
        &self,
        mdp: &Mdp5<M>,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        beside: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Scanout, &'static str> {
        let setting = qualcomm_hdmi_phy::pll_setting(u64::from(timing.clock_khz) * 1000)
            .ok_or("the pixel clock is out of the HDMI PLL's reach")?;
        self.hdmi.set_mode(timing);
        if !self.phy.power_up(&setting, pause) {
            return Err("the HDMI PLL did not lock");
        }
        if !self.mmcc.pixel_clock_from_hdmi_pll(keep_waiting) {
            return Err("the pixel clock did not start");
        }
        let scanout = match beside {
            true => mdp.light_beside(HDMI_INTERFACE, timing, (address, stride)),
            false => mdp.set_mode(HDMI_INTERFACE, timing, address, stride),
        };
        let scanout = scanout.ok_or("the MDP5 does not reach the mode")?;
        if !hdmi_sink::needs_scrambling(timing.clock_khz) {
            let sink = self.screen(keep_waiting).map(|(_, sink)| sink);
            if sink.is_some_and(|sink| sink.scdc) {
                let (register, value) = hdmi_sink::scdc_tmds_config(false);
                let _ = self.hdmi.write_scdc(register, value, &mut *keep_waiting);
            }
            match sink {
                Some(sink) if sink.hdmi => {
                    self.hdmi.enable_hdmi();
                    self.hdmi.start_packets(timing);
                }
                _ => self.hdmi.enable_dvi(),
            }
            return Ok(scanout);
        }
        let mut write = |register: u8, value: u8| {
            self.hdmi
                .write_scdc(register, value, &mut *keep_waiting)
                .is_ok()
        };
        if !hdmi_sink::start_sink_scrambling(&mut write) {
            return Err("the HDMI screen did not take scrambling over SCDC");
        }
        self.hdmi.enable_scrambled();
        self.hdmi.start_packets(timing);
        Ok(scanout)
    }
}

struct LateMdp5<R: RegisterIo> {
    mdp: Mdp5<Arc<R>>,
    scanout: Scanout,
}

impl<R: RegisterIo + Send + Sync> LateEngine for LateMdp5<R> {
    fn flip(&mut self, address: u64) {
        self.mdp.flip(self.scanout, address);
    }

    fn flipped(&mut self) -> bool {
        self.mdp.flipped(self.scanout)
    }
}

/// The MSM8996's HDMI lit after boot on the second route of the MDP5 behind `mdp`. A screen
/// that prefers more than one layer mixer's width is shown 1920 by 1080.
#[derive(Debug)]
pub struct LateMsm8996Hdmi<R: RegisterIo> {
    pub hdmi: Msm8996Hdmi<R>,
    pub mdp: Arc<R>,
}

impl<R: RegisterIo> LateMsm8996Hdmi<R> {
    /// Sets the output up to look for a screen; `false` when its clocks do not start or the
    /// chip has no second route.
    pub fn prepare(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let routed = Mdp5::new(&*self.mdp).is_some_and(|mdp| mdp.has_route_beside());
        if !routed || !self.hdmi.mmcc.ungate_hdmi(keep_waiting) {
            return false;
        }
        self.hdmi.hdmi.enable_hot_plug();
        true
    }
}

impl<R: RegisterIo + Send + Sync + 'static> LateOutput for LateMsm8996Hdmi<R> {
    fn sink_present(&mut self) -> bool {
        self.hdmi.hdmi.hot_plugged()
    }

    fn preferred_timing(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        _pause: &mut dyn FnMut(u32),
    ) -> Option<crate::edid::Timing> {
        let widest = Mdp5::new(&*self.mdp)?.mixer_width();
        self.hdmi.timing_within(widest, keep_waiting)
    }

    fn light(
        &mut self,
        timing: &crate::edid::Timing,
        frame: (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Box<dyn LateEngine>, &'static str> {
        let mdp = Mdp5::new(self.mdp.clone()).ok_or("the display processor is not an MDP5")?;
        let scanout = self
            .hdmi
            .light_on(&mdp, timing, frame, true, keep_waiting, pause)?;
        Ok(Box::new(LateMdp5 { mdp, scanout }))
    }

    fn darken(&mut self, _pause: &mut dyn FnMut(u32)) {
        self.hdmi.hdmi.disable();
        if let Some(mdp) = Mdp5::new(&*self.mdp) {
            mdp.stop_interface(HDMI_INTERFACE);
        }
    }
}

const MDP5_MIXER_WIDTH: u32 = 2048;

/// The D-PHY behind one of an MDP5's DSI hosts and the clock controller its PLL feeds.
#[derive(Debug)]
pub enum Mdp5DsiPhy<R: RegisterIo> {
    /// The MSM8916's 28 nm PHY, its byte, pixel and escape clocks in the global clock
    /// controller.
    TwentyEight {
        phy: Dsi28nmPhy<R>,
        clocks: Msm8916DisplayClocks<R>,
    },
    /// The MSM8974's and APQ8084's 28 nm high-performance PHY, its clocks in the multimedia
    /// clock controller.
    TwentyEightHighPerformance { phy: Dsi28nmPhy<R>, clocks: Mmcc<R> },
    /// The MSM8996's 14 nm PHY, its clocks in the multimedia clock controller.
    Fourteen { phy: Dsi14nmPhy<R>, clocks: Mmcc<R> },
}

impl<R: RegisterIo> Mdp5DsiPhy<R> {
    fn reaches(&self, pixel_khz: u32, lanes: u32) -> bool {
        match self {
            Self::TwentyEight { .. } | Self::TwentyEightHighPerformance { .. } => {
                qualcomm_dsi::dsi_clocks(pixel_khz, lanes).is_some()
            }
            Self::Fourteen { .. } => qualcomm_dsi_phy_14nm::pll_setting(pixel_khz, lanes).is_some(),
        }
    }

    fn start_vsync(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        match self {
            Self::TwentyEight { clocks, .. } => clocks.start_vsync(keep_waiting),
            Self::TwentyEightHighPerformance { clocks, .. } | Self::Fourteen { clocks, .. } => {
                clocks.start_vsync(keep_waiting)
            }
        }
    }

    fn start(
        &self,
        pixel_khz: u32,
        lanes: u32,
        host: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(u32, u32), &'static str> {
        match self {
            Self::TwentyEight { phy, clocks } => {
                let setting = qualcomm_dsi::dsi_clocks(pixel_khz, lanes)
                    .ok_or("the DSI PLL does not reach the mode")?;
                let timings = qualcomm_dsi::lane_timings(setting.bit_hz);
                if !phy.start_pll(&setting, keep_waiting, pause) {
                    return Err("the DSI PLL did not lock");
                }
                if !clocks.start(keep_waiting) {
                    return Err("the DSI clocks did not start");
                }
                phy.enable(&timings);
                Ok((timings.clock_pre, timings.clock_post))
            }
            Self::TwentyEightHighPerformance { phy, clocks } => {
                let setting = qualcomm_dsi::dsi_clocks(pixel_khz, lanes)
                    .ok_or("the DSI PLL does not reach the mode")?;
                let timings = qualcomm_dsi::lane_timings(setting.bit_hz);
                if host == 0 && !phy.start_pll(&setting, keep_waiting, pause) {
                    return Err("the DSI PLL did not lock");
                }
                if !clocks.start_dsi(host, 0, keep_waiting) {
                    return Err("the DSI clocks did not start");
                }
                phy.enable(&timings);
                if host != 0 {
                    phy.use_partner_clock();
                }
                Ok((timings.clock_pre, timings.clock_post))
            }
            Self::Fourteen { phy, clocks } => {
                let setting = qualcomm_dsi_phy_14nm::pll_setting(pixel_khz, lanes)
                    .ok_or("the DSI PLL does not reach the mode")?;
                let timings = qualcomm_dsi_phy_14nm::dphy_timings(setting.bit_hz);
                phy.enable(&timings, &mut *pause);
                if !phy.start_pll(&setting, keep_waiting, pause) {
                    return Err("the DSI PLL did not lock");
                }
                if !clocks.start_dsi(host, 0, keep_waiting) {
                    return Err("the DSI clocks did not start");
                }
                Ok((timings.clock_pre, timings.clock_post))
            }
        }
    }
}

/// The second DSI host and its PHY, for a panel bonded to both hosts.
#[derive(Debug)]
pub struct SecondDsi<R: RegisterIo> {
    pub host: DsiHost<R>,
    pub phy: Mdp5DsiPhy<R>,
}

/// What an MDP5's DSI host 0 drives.
#[derive(Debug)]
pub enum DsiSink<R: RegisterIo> {
    /// An ADV7533 DSI-to-HDMI bridge on a QUP I2C bus at `address`, with its power-down line
    /// when the device tree names one.
    Bridge {
        i2c: QupI2c<R>,
        address: u8,
        power_down: Option<PanelLine<R>>,
    },
    /// A DSI panel: its mode, whether it takes frames as commands, its power-on steps, and its
    /// enable and reset lines.
    Panel {
        timing: crate::edid::Timing,
        command_mode: bool,
        steps: &'static [Step],
        enable: Option<PanelLine<R>>,
        reset: Option<PanelLine<R>>,
    },
}

/// The pieces an MDP5's DSI output needs: DSI host 0, its D-PHY and clocks, the second host
/// when the panel is bonded to both, its lanes and what it drives.
#[derive(Debug)]
pub struct Mdp5Dsi<R: RegisterIo> {
    pub host: DsiHost<R>,
    pub phy: Mdp5DsiPhy<R>,
    pub second: Option<SecondDsi<R>>,
    pub lanes: u8,
    pub sink: DsiSink<R>,
}

impl<R: RegisterIo> Mdp5Dsi<R> {
    /// The mode to show and whether its sink takes HDMI: the preferred timing of the screen
    /// behind the bridge, when one answers and the bridge, the lanes and one layer mixer reach
    /// it, or the panel's own mode.
    pub fn preferred_timing(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<(crate::edid::Timing, bool)> {
        let lanes = u32::from(self.lanes);
        let links = match self.second {
            Some(_) => 2,
            None => 1,
        };
        let phy = &self.phy;
        let carried = |timing: &crate::edid::Timing| {
            timing.width <= MDP5_MIXER_WIDTH * links && phy.reaches(timing.clock_khz / links, lanes)
        };
        let (timing, hdmi) = match &mut self.sink {
            DsiSink::Bridge {
                i2c,
                address,
                power_down,
            } => {
                if let Some(line) = power_down {
                    line.set(false);
                }
                let mut bridge = Adv7533 {
                    bus: i2c,
                    address: *address,
                };
                bridge.power_up(keep_waiting).ok()?;
                let mut block = [0u8; crate::edid::BLOCK_BYTES];
                bridge.read_edid(0, &mut block, keep_waiting).ok()?;
                let preferred = crate::edid::Edid::parse(&block)?.preferred;
                let sink = hdmi_sink::sink_behind(&block, |extension| {
                    bridge.read_edid(1, extension, keep_waiting).is_ok()
                });
                let timing = hdmi_sink::mode_for(preferred, |timing| {
                    timing.clock_khz <= adv7533::FASTEST_KHZ && carried(timing)
                })?;
                (timing, sink.hdmi)
            }
            DsiSink::Panel { timing, .. } => (Some(*timing).filter(carried)?, false),
        };
        Some((timing, hdmi))
    }

    /// Starts the ADV7533's I2S audio input for the mode at `timing`, `channels` channels at
    /// 48 kHz; an error when the host drives a panel.
    pub fn start_bridge_audio(
        &mut self,
        timing: &crate::edid::Timing,
        channels: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), &'static str> {
        let DsiSink::Bridge { i2c, address, .. } = &mut self.sink else {
            return Err("the DSI host drives a panel, not an HDMI bridge");
        };
        let mut bridge = Adv7533 {
            bus: i2c,
            address: *address,
        };
        bridge
            .start_audio(timing.clock_khz, channels, keep_waiting)
            .map_err(|_| "the HDMI bridge did not take audio")
    }

    fn power_panel(&self, pause: &mut dyn FnMut(u32)) {
        if let DsiSink::Panel { enable, reset, .. } = &self.sink {
            if let Some(enable) = enable {
                enable.set(true);
                pause(10_000);
            }
            if let Some(reset) = reset {
                reset.set(false);
                pause(5000);
                reset.set(true);
                pause(10_000);
                reset.set(false);
                pause(20_000);
            }
        }
    }

    /// Shows the frame at `address` (below 4 GiB, rows `stride` bytes apart) on what the host
    /// drives at `timing` through `mdp`, in HDMI mode when `hdmi`: the scanout to flip. A
    /// panel's commands go out through `commands`. `pause` waits the microseconds it is given.
    pub fn light<M: RegisterIo>(
        &mut self,
        mdp: &Mdp5<M>,
        (timing, hdmi): (&crate::edid::Timing, bool),
        (address, stride): (u64, u32),
        commands: Option<&mut CommandBuffer<'_>>,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Scanout, &'static str> {
        let lanes = u32::from(self.lanes);
        self.power_panel(&mut *pause);
        self.host.reset(&mut *pause);
        let link = match self.second {
            Some(_) => super::qualcomm_dpu::halved(timing),
            None => *timing,
        };
        let clock_lead_trail =
            self.phy
                .start(link.clock_khz, lanes, 0, &mut *keep_waiting, &mut *pause)?;
        if let Some(second) = &self.second {
            second.host.reset(&mut *pause);
            second
                .phy
                .start(link.clock_khz, lanes, 1, &mut *keep_waiting, &mut *pause)?;
        }
        let command_mode = matches!(
            self.sink,
            DsiSink::Panel {
                command_mode: true,
                ..
            }
        );
        if command_mode && !self.phy.start_vsync(&mut *keep_waiting) {
            return Err("the vsync clock did not start");
        }
        let hosts = [
            Some(&self.host),
            self.second.as_ref().map(|second| &second.host),
        ];
        if let DsiSink::Panel { steps, .. } = &self.sink {
            let commands = commands.ok_or("the panel's commands have no buffer")?;
            for host in hosts.into_iter().flatten() {
                host.enable_commands(lanes);
                if !host.run(steps, &mut *commands, &mut *keep_waiting, &mut *pause) {
                    return Err("the panel did not take its commands");
                }
            }
        }
        for host in hosts.into_iter().flatten() {
            match command_mode {
                true => host.start_command(&link, lanes, clock_lead_trail, None),
                false => host.start_video(&link, lanes, clock_lead_trail),
            }
        }
        let output = Output {
            interface: DSI_INTERFACE,
            bonded: self.second.as_ref().map(|_| SECOND_DSI_INTERFACE),
            command_mode,
        };
        let scanout = mdp
            .light(output, timing, address, stride)
            .ok_or("the MDP5 does not reach the mode")?;
        if let DsiSink::Bridge { i2c, address, .. } = &mut self.sink {
            let mut bridge = Adv7533 {
                bus: i2c,
                address: *address,
            };
            bridge
                .start(timing, self.lanes, keep_waiting)
                .map_err(|_| "the DSI bridge did not answer")?;
            if hdmi {
                bridge
                    .send_hdmi(&hdmi_sink::avi_infoframe(0), keep_waiting)
                    .map_err(|_| "the DSI bridge did not take HDMI mode")?;
            }
        }
        Ok(scanout)
    }
}
