//! Lighting a DSI panel a DPU's firmware left dark (#226), the steps the kernel's and the
//! module's glue share, in the order MIPI panels expect: the panel's enable line up and its
//! reset pulsed, the DSI host reset, the D-PHY powered with its lane timings, its PLL run at
//! the panel's lane rate and the display clock controller's byte, pixel and escape clocks
//! taken from it, the panel woken with DCS commands in low power, the host switched to video
//! mode at the panel's timing, and the DPU's DSI interface lit.
//!
//! A panel the table knows (#232) runs its own power-on sequence instead of the plain wake-up,
//! and may take its frames in command mode, paced by its tear signal, or DSC-compressed: then
//! the link runs at the compressed line's rate, the panel is sent its picture parameter set
//! after waking, and DSC encoder 0 compresses the route's ping-pong. A panel bonded to both
//! DSI hosts takes half of every line from each: DSI 1's PHY runs from DSI 0's PLL, both hosts
//! send at half the timing, and the DPU splits the picture over two pipes and interfaces.

use super::dsc::{self, Dsc, DscPanel};
use super::mipi_dsi::{self, Step};
use super::qualcomm_dispcc::DsiClocks;
use super::qualcomm_dpu::{self, Dpu, DscLayout, DscRoute, Lighting, Scanout};
use super::qualcomm_dsi::{CommandBuffer, Compression, DsiHost};
use super::qualcomm_dsi_phy::{self, DsiPhy};
use crate::gpio::qualcomm as tlmm;
use crate::io::RegisterIo;

/// The DPU interface of DSI host 0.
pub const DSI_0_INTERFACE: usize = 1;

/// A panel control line on a TLMM pin: the pin's registers at `offset` of `regs`, and whether
/// the line is active when low.
#[derive(Debug)]
pub struct PanelLine<R: RegisterIo> {
    pub regs: R,
    pub offset: usize,
    pub active_low: bool,
}

impl<R: RegisterIo> PanelLine<R> {
    /// Drives the line to its active level, or its inactive one.
    pub fn set(&self, active: bool) {
        tlmm::drive(&self.regs, self.offset, active != self.active_low);
    }
}

/// The pieces a DSI panel needs: the host, its PHY, the display clocks, the panel's timing and
/// wired lanes, and its enable and reset lines when the device tree names them.
#[derive(Debug)]
pub struct DsiPanelOutput<R: RegisterIo> {
    pub host: DsiHost<R>,
    pub phy: DsiPhy<R>,
    pub clocks: DsiClocks<R>,
    pub timing: crate::edid::Timing,
    pub lanes: u32,
    pub enable: Option<PanelLine<R>>,
    pub reset: Option<PanelLine<R>>,
    /// The panel's power-on sequence: [`mipi_dsi::WAKE`] for a panel with none of its own.
    pub steps: &'static [Step],
    pub command_mode: bool,
    pub dsc: Option<DscPanel>,
    /// An OLED panel's brightest DCS brightness, set once it is woken.
    pub dcs_brightness: Option<u16>,
    /// DSI 1's host, PHY and clocks when the panel is bonded to both hosts, each link carrying
    /// half of every line.
    pub bonded: Option<BondedLink<R>>,
}

/// DSI host 1 and its PHY and clocks, the second link of a bonded panel (#232).
#[derive(Debug)]
pub struct BondedLink<R: RegisterIo> {
    pub host: DsiHost<R>,
    pub phy: DsiPhy<R>,
    pub clocks: DsiClocks<R>,
}

const DSC_ENCODER: usize = 0;
const SET_DISPLAY_BRIGHTNESS: u8 = 0x51;
const BYTES_PER_PIXEL_CLOCK: u32 = 3;

impl<R: RegisterIo> DsiPanelOutput<R> {
    fn power_panel(&self, pause: &mut dyn FnMut(u32)) {
        if let Some(enable) = &self.enable {
            enable.set(true);
            pause(10_000);
        }
        if let Some(reset) = &self.reset {
            reset.set(false);
            pause(5000);
            reset.set(true);
            pause(10_000);
            reset.set(false);
            pause(20_000);
        }
    }

    fn compression(&self) -> Result<Option<Dsc>, &'static str> {
        match &self.dsc {
            None => Ok(None),
            Some(panel) => dsc::configure(panel, self.timing.width, self.timing.height)
                .map(Some)
                .ok_or("the panel's DSC settings are ones the encoder does not take"),
        }
    }

    fn links(&self) -> u32 {
        match self.bonded {
            Some(_) => 2,
            None => 1,
        }
    }

    /// The timing each link runs at: the panel's (one link's half of it when bonded), or with
    /// a DSC-compressed line the link's share of its bytes over three a pixel clock, the pixel
    /// clock slowed to match.
    fn link_timing(&self, compressed: Option<&Dsc>) -> crate::edid::Timing {
        let links = self.links();
        let timing = match links {
            2 => qualcomm_dpu::halved(&self.timing),
            _ => self.timing,
        };
        let Some(dsc) = compressed else {
            return timing;
        };
        let bytes = dsc.chunk_bytes * dsc.panel.slice_count / links;
        let width = bytes.div_ceil(BYTES_PER_PIXEL_CLOCK);
        let total = u64::from(timing.width + timing.horizontal_blank);
        let compressed_total = u64::from(width + timing.horizontal_blank);
        crate::edid::Timing {
            width,
            clock_khz: (u64::from(timing.clock_khz) * compressed_total / total.max(1)) as u32,
            ..timing
        }
    }

    /// Whether the PHY reaches the panel's lane rate.
    pub fn reachable(&self) -> bool {
        let compressed = self.compression().ok().flatten();
        let link = self.link_timing(compressed.as_ref());
        qualcomm_dsi_phy::pll_setting(self.phy.version, link.clock_khz, self.lanes).is_some()
    }

    fn send_parameters(
        &self,
        dsc: &Dsc,
        commands: &mut CommandBuffer<'_>,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let pps = dsc.pps();
        if !self.host.send(
            &mipi_dsi::picture_parameter_set(&pps),
            commands,
            keep_waiting,
        ) {
            return false;
        }
        !dsc.panel.compression_mode_command
            || self
                .host
                .send(&mipi_dsi::compression_mode(true), commands, keep_waiting)
    }

    /// Shows the frame at `address` (below 4 GiB, rows `stride` bytes apart) on the panel
    /// through `route` of `dpu`, the panel's commands going out through `commands`: the
    /// scanout to flip. `pause` waits the microseconds it is given.
    pub fn light<M: RegisterIo>(
        &self,
        dpu: &Dpu<M>,
        route: Scanout,
        (address, stride): (u64, u32),
        commands: &mut CommandBuffer<'_>,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Scanout, &'static str> {
        if self.bonded.is_some() && !dpu.generation().bonds_dsi() {
            return Err("a panel bonded to two DSI hosts needs DPU 5 or later");
        }
        let version = self.phy.version;
        let compressed = self.compression()?;
        let link = self.link_timing(compressed.as_ref());
        let setting = qualcomm_dsi_phy::pll_setting(version, link.clock_khz, self.lanes)
            .ok_or("the DSI PLL does not reach the panel's mode")?;
        let timings = qualcomm_dsi_phy::dphy_timings(version, setting.bit_hz);
        self.power_panel(pause);
        self.host.reset(pause);
        let mut phys =
            core::iter::once(&self.phy).chain(self.bonded.as_ref().map(|second| &second.phy));
        if let Some(second) = &self.bonded {
            second.host.reset(pause);
        }
        if !phys.all(|phy| phy.enable(setting.bit_hz, &timings, &mut *keep_waiting, &mut *pause)) {
            return Err("the DSI PHY's reference did not come up");
        }
        let locked = match &self.bonded {
            Some(second) => self
                .phy
                .start_bonded_pll(&second.phy, &setting, keep_waiting),
            None => self.phy.start_pll(&setting, keep_waiting),
        };
        if !locked {
            return Err("the DSI PLL did not lock");
        }
        let second_clocks = self.bonded.as_ref().map(|second| &second.clocks);
        if !core::iter::once(&self.clocks)
            .chain(second_clocks)
            .all(|clocks| clocks.start(&mut *keep_waiting))
        {
            return Err("the DSI clocks did not start");
        }
        self.host.enable_commands(self.lanes);
        if !self
            .host
            .run(self.steps, commands, keep_waiting, &mut *pause)
        {
            return Err("the panel did not take its commands");
        }
        if let Some(dsc) = &compressed
            && !self.send_parameters(dsc, commands, keep_waiting)
        {
            return Err("the panel did not take its DSC parameters");
        }
        if let Some(brightness) = self.dcs_brightness {
            let [high, low] = brightness.to_be_bytes();
            let command = [SET_DISPLAY_BRIGHTNESS, high, low];
            let sent = mipi_dsi::dcs_write(&command)
                .is_some_and(|packet| self.host.send(&packet, commands, keep_waiting));
            if !sent {
                return Err("the panel did not take its brightness");
            }
        }
        let clock_lead_trail = (timings.clock_pre, timings.clock_post);
        let packing = compressed.as_ref().map(|dsc| Compression {
            chunk_bytes: dsc.chunk_bytes,
            slices: dsc.panel.slice_count / self.links(),
            slices_per_packet: 1,
        });
        let second_host = self.bonded.as_ref().map(|second| &second.host);
        for host in core::iter::once(&self.host).chain(second_host) {
            match (self.command_mode, packing) {
                (true, _) => host.start_command(&link, self.lanes, clock_lead_trail, packing),
                (false, Some(packing)) => {
                    host.compress_video(packing);
                    host.start_video(&link, self.lanes, clock_lead_trail);
                }
                (false, None) => host.start_video(&link, self.lanes, clock_lead_trail),
            }
        }
        let bonded = self.bonded.is_some();
        if let Some(dsc) = &compressed {
            let layout = DscLayout {
                command_mode: self.command_mode,
                split: bonded,
            };
            dpu.set_dsc(DSC_ENCODER, route.mixer, dsc, layout);
            if bonded {
                dpu.set_dsc(DSC_ENCODER + 1, route.mixer + 1, dsc, layout);
            }
        }
        let lighting = Lighting {
            command_mode: self.command_mode,
            dsc: compressed.as_ref().map(|_| DscRoute {
                encoder: DSC_ENCODER,
                compressed_width: link.width,
            }),
            bonded,
        };
        Ok(dpu.set_dsi_mode(
            route,
            DSI_0_INTERFACE,
            &self.timing,
            (address, stride),
            lighting,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn an_active_low_reset_line_is_driven_low_when_asserted() {
        let line = PanelLine {
            regs: FakeRegs::default(),
            offset: 0x6000,
            active_low: true,
        };
        line.set(true);
        assert!(line.regs.writes().contains(&(0x6004, 0)));
        line.set(false);
        assert!(line.regs.writes().contains(&(0x6004, 1 << 1)));
    }
}
