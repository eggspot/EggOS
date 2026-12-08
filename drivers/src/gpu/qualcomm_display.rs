//! Lighting an MSM8996's MDP5 on HDMI at the screen's own mode (#198), the steps the kernel's
//! and the module's glue share: the HDMI transmitter's clocks on and the screen's EDID read over
//! its DDC for the preferred timing; then the transmitter's timing, the PHY's PLL at the pixel
//! clock, the pixel clock taken from that PLL, the MDP5's pipes, mixers and HDMI interface at
//! the timing (split across two mixers when one does not reach), and the transmitter switched
//! on in DVI mode.

use super::qualcomm_hdmi::QualcommHdmi;
use super::qualcomm_hdmi_phy::{self, HdmiPhy};
use super::qualcomm_mdp5::{HDMI_INTERFACE, Mdp5, Scanout};
use super::qualcomm_mmcc::Mmcc;
use crate::io::RegisterIo;

const LARGEST_WIDTH: u32 = 5120;
const LARGEST_HEIGHT: u32 = 4096;
const FASTEST_WITHOUT_SCRAMBLING_KHZ: u32 = 340_000;

/// The pieces HDMI needs: the transmitter, its PHY and the multimedia clocks.
#[derive(Debug)]
pub struct Msm8996Hdmi<R: RegisterIo> {
    pub hdmi: QualcommHdmi<R>,
    pub phy: HdmiPhy<R>,
    pub mmcc: Mmcc<R>,
}

impl<R: RegisterIo> Msm8996Hdmi<R> {
    /// The timing the screen on HDMI prefers, when one answers and the hardware reaches it
    /// without HDMI 2.0 scrambling: up to 340 MHz, 5120 by 4096.
    pub fn preferred_timing(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        if !self.mmcc.ungate_hdmi(keep_waiting) {
            return None;
        }
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
        let timing = crate::edid::Edid::parse(&block)?.preferred?;
        let fits = timing.width <= LARGEST_WIDTH
            && timing.height <= LARGEST_HEIGHT
            && timing.clock_khz <= FASTEST_WITHOUT_SCRAMBLING_KHZ
            && qualcomm_hdmi_phy::pll_setting(u64::from(timing.clock_khz) * 1000).is_some();
        fits.then_some(timing)
    }

    /// Shows the frame at `address` (below 4 GiB, rows `stride` bytes apart) on HDMI at
    /// `timing` through `mdp`: the scanout to flip. `pause` waits the microseconds it is given.
    pub fn light<M: RegisterIo>(
        &self,
        mdp: &Mdp5<M>,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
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
        let scanout = mdp
            .set_mode(HDMI_INTERFACE, timing, address, stride)
            .ok_or("the MDP5 does not reach the mode")?;
        self.hdmi.enable_dvi();
        Ok(scanout)
    }
}
