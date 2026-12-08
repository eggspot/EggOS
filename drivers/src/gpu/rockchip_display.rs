//! Lighting an RK3399 VOP on HDMI at the screen's own mode (#197), the steps the kernel's and
//! the module's glue share: the HDMI controller's clocks on, the screen's EDID read over its DDC
//! for the preferred timing, the video PLL set to the pixel clock and the VOP's display clock
//! taken from it, the HDMI encoder fed from the chosen VOP through the GRF, the VOP's window 0
//! set at the timing on its HDMI output, then the HDMI transmitter in DVI mode through its gen2
//! PHY. The GRF's register takes a write mask in its upper half, as the CRU's do.

use super::dw_hdmi::{self, DwHdmi};
use super::rockchip_cru::{self, Cru};
use super::rockchip_vop::{Output, Vop};
use crate::io::RegisterIo;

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

impl<R: RegisterIo> RockchipHdmi<R> {
    /// The timing the screen on HDMI prefers, when one answers and the hardware reaches it:
    /// no larger than 4096 by 2160 and within the PHY's tables.
    pub fn preferred_timing(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<crate::edid::Timing> {
        self.cru.ungate_hdmi();
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
        let timing = crate::edid::Edid::parse(&block)?.preferred?;
        let fits = timing.width <= LARGEST_WIDTH
            && timing.height <= LARGEST_HEIGHT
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
