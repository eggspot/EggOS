//! Lighting an Allwinner H3's, H5's or A64's display engine on HDMI at the screen's own mode
//! (#197), the steps the kernel's and the module's glue share: the HDMI clocks and PHY up and
//! the screen's EDID read over its DDC for the preferred timing; the video PLL set to a whole
//! multiple of the pixel clock and the TCON and transmitter fed from it; the mixer's clocks on
//! and the mixer set at the timing; the TV TCON timed; then the transmitter in DVI mode through
//! the PHY, its predivider taking the same multiple off the PLL.

use super::allwinner_ccu::{self, Ccu, DisplayEngineClocks};
use super::allwinner_de2::Mixer;
use super::allwinner_hdmi_phy::{self, HdmiPhy};
use super::allwinner_tcon::Tcon;
use super::dw_hdmi::{self, DwHdmi};
use crate::io::RegisterIo;

const LARGEST_WIDTH: u32 = 4096;
const LARGEST_HEIGHT: u32 = 2160;

/// The pieces HDMI needs: the transmitter, its PHY, the TV TCON and the clocks.
#[derive(Debug)]
pub struct AllwinnerHdmi<R: RegisterIo> {
    pub hdmi: DwHdmi<R>,
    pub phy: HdmiPhy<R>,
    pub tcon: Tcon<R>,
    pub ccu: Ccu<R>,
    pub engine_clocks: DisplayEngineClocks<R>,
}

impl<R: RegisterIo> AllwinnerHdmi<R> {
    /// The timing the screen on HDMI prefers, when one answers and the hardware reaches it:
    /// no larger than 4096 by 2160, within the PHY's bands and the video PLL's reach. `pause`
    /// waits the microseconds it is given.
    pub fn preferred_timing(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<crate::edid::Timing> {
        self.ccu.ungate_hdmi();
        self.phy.power_up(keep_waiting, pause).ok()?;
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.hdmi.read_edid(0, &mut block, keep_waiting).ok()?;
        let timing = crate::edid::Edid::parse(&block)?.preferred?;
        let fits = timing.width <= LARGEST_WIDTH
            && timing.height <= LARGEST_HEIGHT
            && timing.clock_khz <= allwinner_hdmi_phy::FASTEST_KHZ
            && allwinner_ccu::video_pll(u64::from(timing.clock_khz) * 1000).is_some();
        fits.then_some(timing)
    }

    /// Shows the frame at `address` (rows `stride` bytes apart) on HDMI at `timing` through
    /// `mixer`, which is display engine mixer `mixer_index`: the UI channel to flip.
    pub fn light<M: RegisterIo>(
        &self,
        mixer: &Mixer<M>,
        mixer_index: usize,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<usize, &'static str> {
        let setting = allwinner_ccu::video_pll(u64::from(timing.clock_khz) * 1000)
            .ok_or("the pixel clock is out of the video PLL's reach")?;
        if !self.ccu.set_video_pll(&setting, keep_waiting) {
            return Err("the video PLL did not lock");
        }
        self.ccu.feed_tcon_and_hdmi(setting.pixel_divider);
        self.ccu.ungate_display_engine();
        self.engine_clocks.ungate_mixer(mixer_index);
        let channel = mixer.set_mode(timing.width, timing.height, address, stride);
        self.tcon.set_mode(timing);
        let mut power_up = |_: u32| {
            self.phy
                .set_mode(timing, setting.pixel_divider, &mut *pause)
                .is_ok()
        };
        self.hdmi
            .set_mode(
                timing,
                false,
                dw_hdmi::Phy::External(&mut power_up),
                keep_waiting,
            )
            .map_err(|error| match error {
                dw_hdmi::HdmiError::NoSink => "the HDMI screen did not answer",
                dw_hdmi::HdmiError::ClockTooFast => "the HDMI PHY does not reach the mode",
                dw_hdmi::HdmiError::PhyTimedOut => "the HDMI PHY did not come up",
            })?;
        Ok(channel)
    }
}
