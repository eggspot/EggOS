//! Lighting a later DPU's eDP panel at its own mode (#199), on the SC8280XP and the Snapdragon
//! X's X1E80100, the steps the kernel's and the module's glue share: the AUX clock, the PHY's
//! AUX channel and the controller's AUX engine up, the sink's link capabilities and EDID read;
//! then the fewest bits of link that carry the mode at the most lanes the sink has, the PHY's
//! PLL at that rate, the stream configured and the link trained, the link and pixel clocks
//! taken from the PHY, the DPU's DisplayPort interface lit, and the stream sent.

use super::qualcomm_dispcc::DisplayClocks;
use super::qualcomm_dp::{QualcommDp, TrainingLink};
use super::qualcomm_dpu::{Dpu, Scanout};
use super::qualcomm_edp_phy::{self, EdpPhy};
use crate::display_port::{self, Drive};
use crate::io::RegisterIo;

const MAX_LINK_RATE: u32 = 0x001;
const RATE_CODE_KHZ: u32 = 27_000;
const LANE_COUNT_MASK: u8 = 0x1f;
const LARGEST_WIDTH: u32 = 5120;
const LARGEST_HEIGHT: u32 = 4096;

/// The DPU interface that drives DisplayPort controller `controller` on these chips.
pub const INTERFACE_OF_CONTROLLER: [usize; 4] = [0, 4, 6, 5];

/// The controller number of a DisplayPort controller whose registers start at `start`.
pub fn controller_of_address(start: u64) -> Option<usize> {
    match start & 0xf_ffff {
        0x9_0000 => Some(0),
        0x9_8000 => Some(1),
        0x9_a000 => Some(2),
        0xa_0000 => Some(3),
        _ => None,
    }
}

/// The link a mode runs on: the rate (one of the PHY's) and the lane count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkChoice {
    pub rate_khz: u32,
    pub lanes: u32,
}

/// The lowest rate at the sink's most lanes that carries `pixel_khz` of 24-bit pixels, the
/// sink reaching `sink_rate_khz` on `sink_lanes` lanes.
pub fn link_for(pixel_khz: u32, sink_rate_khz: u32, sink_lanes: u8) -> Option<LinkChoice> {
    let lanes = match sink_lanes {
        0 => return None,
        1 => 1,
        2 | 3 => 2,
        _ => 4,
    };
    qualcomm_edp_phy::RATES
        .iter()
        .copied()
        .filter(|&rate| rate <= sink_rate_khz)
        .find(|&rate| u64::from(pixel_khz) * 3 < u64::from(rate) * u64::from(lanes))
        .map(|rate_khz| LinkChoice { rate_khz, lanes })
}

fn vco_divider_khz(rate_khz: u32) -> u64 {
    let divider = match rate_khz {
        810_000 => 6,
        540_000 => 4,
        _ => 2,
    };
    u64::from(rate_khz) * 10 / divider
}

/// The pieces the eDP panel needs: the controller, its PHY, the display clocks and the DPU
/// interface that feeds the controller.
#[derive(Debug)]
pub struct EdpOutput<R: RegisterIo> {
    pub dp: QualcommDp<R>,
    pub phy: EdpPhy<R>,
    pub clocks: DisplayClocks<R>,
    pub interface: usize,
}

impl<R: RegisterIo> EdpOutput<R> {
    /// The panel's preferred timing and the link it runs on, when the panel answers and the
    /// hardware reaches the mode: up to 5120 by 4096 within the sink's link.
    pub fn preferred_timing(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<(crate::edid::Timing, LinkChoice)> {
        if !self.clocks.start_aux(keep_waiting) {
            return None;
        }
        self.phy.power_up_aux(pause);
        self.dp.enable_aux();
        let mut capabilities = [0u8; 2];
        self.dp
            .read_dpcd(MAX_LINK_RATE, &mut capabilities, keep_waiting)
            .ok()?;
        let sink_rate = u32::from(capabilities[0]) * RATE_CODE_KHZ;
        let sink_lanes = capabilities[1] & LANE_COUNT_MASK;
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.dp.read_edid(0, &mut block, keep_waiting).ok()?;
        let timing = crate::edid::Edid::parse(&block)?.preferred?;
        if timing.width > LARGEST_WIDTH || timing.height > LARGEST_HEIGHT {
            return None;
        }
        let link = link_for(timing.clock_khz, sink_rate, sink_lanes)?;
        Some((timing, link))
    }

    /// Shows the frame at `address` (below 4 GiB, rows `stride` bytes apart) on the panel at
    /// `timing` over `link` through `dpu`: the scanout to flip. `pause` waits the
    /// microseconds it is given.
    pub fn light<M: RegisterIo>(
        &self,
        dpu: &Dpu<M>,
        (timing, link): (&crate::edid::Timing, LinkChoice),
        (address, stride): (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Scanout, &'static str> {
        if !self.phy.set_link(link.rate_khz, link.lanes as usize, keep_waiting) {
            return Err("the eDP PHY's PLL did not lock");
        }
        let vco_khz = vco_divider_khz(link.rate_khz);
        let pixel_khz = u64::from(timing.clock_khz);
        if !self.clocks.start_stream(vco_khz, pixel_khz, keep_waiting) {
            return Err("the eDP link and pixel clocks did not start");
        }
        self.dp.configure_stream(timing, link.lanes, link.rate_khz);
        let rate = link.rate_khz;
        let phy = &self.phy;
        let mut set_drive = |drive: Drive| {
            phy.set_drive(rate, drive.swing, drive.pre_emphasis);
        };
        let mut training = TrainingLink {
            dp: &self.dp,
            set_drive: &mut set_drive,
            pause: &mut *pause,
            keep_waiting: &mut *keep_waiting,
        };
        let rate_code = (link.rate_khz / RATE_CODE_KHZ) as u8;
        display_port::train(&mut training, link.lanes as usize, rate_code)
            .map_err(|_| "the eDP link did not train")?;
        let scanout = dpu
            .set_mode(self.interface, timing, address, stride)
            .ok_or("the DPU cannot light DisplayPort on this generation")?;
        if !self.dp.send_video(keep_waiting) {
            return Err("the eDP stream did not start");
        }
        Ok(scanout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lowest_rate_at_the_most_lanes_carries_the_mode() {
        assert_eq!(
            link_for(347_710, 810_000, 4),
            Some(LinkChoice {
                rate_khz: 270_000,
                lanes: 4
            })
        );
        assert_eq!(
            link_for(148_500, 270_000, 2),
            Some(LinkChoice {
                rate_khz: 270_000,
                lanes: 2
            })
        );
        assert_eq!(link_for(600_000, 270_000, 4), None);
        assert_eq!(link_for(148_500, 270_000, 0), None);
    }

    #[test]
    fn snapdragon_x_s_edp_controller_is_controller_3_on_interface_5() {
        let controller = controller_of_address(0x0aea_0000).unwrap();
        assert_eq!(controller, 3);
        assert_eq!(INTERFACE_OF_CONTROLLER[controller], 5);
        assert_eq!(vco_divider_khz(540_000), 1_350_000);
    }
}
