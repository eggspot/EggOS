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
//! after waking, and DSC encoder 0 compresses the route's ping-pong.

use super::dsc::{self, Dsc, DscPanel};
use super::mipi_dsi::{self, Step};
use super::qualcomm_dispcc::DsiClocks;
use super::qualcomm_dpu::{Dpu, DscRoute, Lighting, Scanout};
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
}

const DSC_ENCODER: usize = 0;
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

    /// The timing the link runs at: the panel's, or with a DSC-compressed line its compressed
    /// width (a line's bytes over three a pixel clock) and the pixel clock slowed to match.
    fn link_timing(&self, compressed: Option<&Dsc>) -> crate::edid::Timing {
        let Some(dsc) = compressed else {
            return self.timing;
        };
        let width = (dsc.chunk_bytes * dsc.panel.slice_count).div_ceil(BYTES_PER_PIXEL_CLOCK);
        let total = u64::from(self.timing.width + self.timing.horizontal_blank);
        let compressed_total = u64::from(width + self.timing.horizontal_blank);
        crate::edid::Timing {
            width,
            clock_khz: (u64::from(self.timing.clock_khz) * compressed_total / total.max(1)) as u32,
            ..self.timing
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
        let version = self.phy.version;
        let compressed = self.compression()?;
        let link = self.link_timing(compressed.as_ref());
        let setting = qualcomm_dsi_phy::pll_setting(version, link.clock_khz, self.lanes)
            .ok_or("the DSI PLL does not reach the panel's mode")?;
        let timings = qualcomm_dsi_phy::dphy_timings(version, setting.bit_hz);
        self.power_panel(pause);
        self.host.reset(pause);
        if !self
            .phy
            .enable(setting.bit_hz, &timings, keep_waiting, &mut *pause)
        {
            return Err("the DSI PHY's reference did not come up");
        }
        if !self.phy.start_pll(&setting, keep_waiting) {
            return Err("the DSI PLL did not lock");
        }
        if !self.clocks.start(keep_waiting) {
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
        let clock_lead_trail = (timings.clock_pre, timings.clock_post);
        let packing = compressed.as_ref().map(|dsc| Compression {
            chunk_bytes: dsc.chunk_bytes,
            slices: dsc.panel.slice_count,
            slices_per_packet: 1,
        });
        match (self.command_mode, packing) {
            (true, _) => {
                self.host
                    .start_command(&self.timing, self.lanes, clock_lead_trail, packing)
            }
            (false, Some(packing)) => {
                self.host.compress_video(packing);
                self.host.start_video(&link, self.lanes, clock_lead_trail);
            }
            (false, None) => self.host.start_video(&link, self.lanes, clock_lead_trail),
        }
        if let Some(dsc) = &compressed {
            dpu.set_dsc(DSC_ENCODER, route.mixer, dsc, self.command_mode);
        }
        let lighting = Lighting {
            command_mode: self.command_mode,
            dsc: compressed.as_ref().map(|_| DscRoute {
                encoder: DSC_ENCODER,
                compressed_width: link.width,
            }),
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
