//! Lighting a DSI panel a DPU's firmware left dark (#226), the steps the kernel's and the
//! module's glue share, in the order MIPI panels expect: the panel's enable line up and its
//! reset pulsed, the DSI host reset, the D-PHY powered with its lane timings, its PLL run at
//! the panel's lane rate and the display clock controller's byte, pixel and escape clocks
//! taken from it, the panel woken with DCS commands in low power, the host switched to video
//! mode at the panel's timing, and the DPU's DSI interface lit.

use super::mipi_dsi;
use super::qualcomm_dispcc::DsiClocks;
use super::qualcomm_dpu::{Dpu, Output, Scanout};
use super::qualcomm_dsi::{CommandBuffer, DsiHost};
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
}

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

    /// Whether the PHY reaches the panel's lane rate.
    pub fn reachable(&self) -> bool {
        qualcomm_dsi_phy::pll_setting(self.phy.version, self.timing.clock_khz, self.lanes)
            .is_some()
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
        let setting = qualcomm_dsi_phy::pll_setting(version, self.timing.clock_khz, self.lanes)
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
            .run(&mipi_dsi::WAKE, commands, keep_waiting, &mut *pause)
        {
            return Err("the panel did not take its commands");
        }
        let clock_lead_trail = (timings.clock_pre, timings.clock_post);
        self.host
            .start_video(&self.timing, self.lanes, clock_lead_trail);
        let output = Output::Dsi(DSI_0_INTERFACE);
        Ok(dpu.set_mode(route, output, &self.timing, (address, stride)))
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
