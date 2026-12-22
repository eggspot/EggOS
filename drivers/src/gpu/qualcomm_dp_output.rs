//! Lighting a DPU's DisplayPort output at the screen's own mode (#199, #225), the steps the
//! kernel's and the module's glue share: the eDP panel of the SC7280, SC8280XP and the
//! Snapdragon X's X1E80100 through the eDP PHY, and a monitor on a DisplayPort connector or a
//! USB-C port of the SDM845 and later through the QMP USB3/DP combo PHY. The AUX clock, the
//! PHY's AUX channel, the controller's hot-plug detection and AUX engine come up, and the
//! sink's link capabilities and EDID are read; then the fewest bits of link that carry the mode
//! at the most lanes both the sink and the wiring have, the PHY's PLL at that rate, the stream
//! configured and the link trained, the link and pixel clocks taken from the PHY, the DPU's
//! DisplayPort interface lit, and the stream sent. A USB-C plug the PHY may own the orientation
//! of is tried the firmware's way first and reversed when the link does not train.

use super::late_output::FULL_HD_60;
use super::qualcomm_dispcc::DisplayClocks;
use super::qualcomm_dp::{QualcommDp, TrainingLink};
use super::qualcomm_dpu::{Dpu, Output, Scanout};
use super::qualcomm_edp_phy::{self, EdpPhy};
use super::qualcomm_qmp_dp::{self, QmpDpPhy};
use crate::display_port::{self, Drive, LANE_STATUS};
use crate::io::RegisterIo;

const MAX_LINK_RATE: u32 = 0x001;
const RATE_CODE_KHZ: u32 = 27_000;
const LANE_COUNT_MASK: u8 = 0x1f;
const LINK_SET: u32 = 0x100;
const IDLE_US: u32 = 20_000;
const SLOWEST_FRAME_US: u32 = 42_000;
const LARGEST_HEIGHT: u32 = 4096;
const AUX_ATTEMPTS: usize = 3;

/// The DPU interface that drives DisplayPort controller `controller`; DisplayPort controller
/// 0 is on interface 0 on every DPU.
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

/// The link a mode runs on: the rate (one of the PHYs') and the lane count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkChoice {
    pub rate_khz: u32,
    pub lanes: u32,
}

/// The lowest rate at the most lanes that carries `pixel_khz` of 24-bit pixels, the sink
/// reaching `sink_rate_khz` on `sink_lanes` lanes and the wiring giving at most `most_lanes`.
pub fn link_for(
    pixel_khz: u32,
    sink_rate_khz: u32,
    sink_lanes: u8,
    most_lanes: u32,
) -> Option<LinkChoice> {
    let lanes = match u32::from(sink_lanes).min(most_lanes) {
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

fn edp_vco_divider_khz(rate_khz: u32) -> u64 {
    let divider = match rate_khz {
        810_000 => 6,
        540_000 => 4,
        _ => 2,
    };
    u64::from(rate_khz) * 10 / divider
}

/// The PHY behind a DisplayPort controller.
#[derive(Debug)]
pub enum DpPhy<R: RegisterIo> {
    /// The eDP and DisplayPort PHY of an eDP panel or a dedicated connector.
    Edp(EdpPhy<R>),
    /// The DisplayPort half of a QMP USB3/DP combo PHY.
    Combo(QmpDpPhy<R>),
}

impl<R: RegisterIo> DpPhy<R> {
    fn power_up_aux(&self, pause: &mut dyn FnMut(u32)) {
        match self {
            Self::Edp(phy) => phy.power_up_aux(pause),
            Self::Combo(phy) => phy.power_up_aux(pause),
        }
    }

    fn calibrate_aux(&self, attempt: usize) {
        if let Self::Combo(phy) = self {
            phy.calibrate_aux(attempt);
        }
    }

    fn most_lanes(&self) -> u32 {
        match self {
            Self::Edp(_) => 4,
            Self::Combo(phy) => phy.most_lanes(),
        }
    }

    fn is_embedded(&self) -> bool {
        matches!(self, Self::Edp(phy) if phy.embedded)
    }

    fn orientations(&self) -> ([bool; 2], usize) {
        match self {
            Self::Edp(_) => ([false, true], 1),
            Self::Combo(phy) => {
                let reversed = phy.reversed();
                let tries = match phy.orientation_known() {
                    true => 1,
                    false => 2,
                };
                ([reversed, !reversed], tries)
            }
        }
    }

    fn set_link(
        &self,
        link: LinkChoice,
        reversed: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        match self {
            Self::Edp(phy) => phy.set_link(link.rate_khz, link.lanes as usize, keep_waiting),
            Self::Combo(phy) => {
                phy.set_link(link.rate_khz, link.lanes, reversed, keep_waiting, pause)
            }
        }
    }

    fn set_drive(&self, rate_khz: u32, drive: Drive) -> bool {
        match self {
            Self::Edp(phy) => phy.set_drive(rate_khz, drive.swing, drive.pre_emphasis),
            Self::Combo(phy) => phy.set_drive(rate_khz, drive.swing, drive.pre_emphasis),
        }
    }

    fn vco_khz(&self, rate_khz: u32) -> u64 {
        match self {
            Self::Edp(_) => edp_vco_divider_khz(rate_khz),
            Self::Combo(_) => qualcomm_qmp_dp::vco_divider(rate_khz).map_or(0, |(_, khz)| khz),
        }
    }
}

/// The pieces a DisplayPort output needs: the controller, its PHY, the display clocks, the
/// DPU interface that feeds the controller and the lanes the board wired (the device tree's
/// `data-lanes`, four when it names none).
#[derive(Debug)]
pub struct DpOutput<R: RegisterIo> {
    pub dp: QualcommDp<R>,
    pub phy: DpPhy<R>,
    pub clocks: DisplayClocks<R>,
    pub interface: usize,
    pub wired_lanes: u32,
}

impl<R: RegisterIo> DpOutput<R> {
    fn read_capabilities(&self, keep_waiting: &mut dyn FnMut() -> bool) -> Option<[u8; 2]> {
        let mut capabilities = [0u8; 2];
        for attempt in 0..AUX_ATTEMPTS {
            if self
                .dp
                .read_dpcd(MAX_LINK_RATE, &mut capabilities, keep_waiting)
                .is_ok()
            {
                return Some(capabilities);
            }
            self.phy.calibrate_aux(attempt);
        }
        None
    }

    /// The sink's preferred timing and the link it runs on, when a sink answers and the
    /// hardware reaches the mode: up to `widest` by 4096 within the sink's link and the wiring.
    /// A monitor whose preferred mode is out of reach is shown 1920 by 1080.
    pub fn preferred_timing(
        &self,
        widest: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Option<(crate::edid::Timing, LinkChoice)> {
        if !self.clocks.start_aux(keep_waiting) {
            return None;
        }
        self.phy.power_up_aux(pause);
        self.dp.enable_hot_plug();
        self.dp.enable_aux();
        let capabilities = self.read_capabilities(keep_waiting)?;
        let sink_rate = u32::from(capabilities[0]) * RATE_CODE_KHZ;
        let sink_lanes = capabilities[1] & LANE_COUNT_MASK;
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        self.dp.read_edid(0, &mut block, keep_waiting).ok()?;
        let preferred = crate::edid::Edid::parse(&block)?.preferred;
        let most_lanes = self.phy.most_lanes().min(self.wired_lanes);
        let fallback = (!self.phy.is_embedded()).then_some(FULL_HD_60);
        [preferred, fallback]
            .into_iter()
            .flatten()
            .filter(|timing| timing.width <= widest && timing.height <= LARGEST_HEIGHT)
            .find_map(|timing| {
                let link = link_for(timing.clock_khz, sink_rate, sink_lanes, most_lanes)?;
                Some((timing, link))
            })
    }

    /// The link the sink was trained to, on an output lit already.
    pub fn trained_link(&self, keep_waiting: &mut dyn FnMut() -> bool) -> Option<LinkChoice> {
        let mut set = [0u8; 2];
        self.dp.read_dpcd(LINK_SET, &mut set, keep_waiting).ok()?;
        let link = LinkChoice {
            rate_khz: u32::from(set[0]) * RATE_CODE_KHZ,
            lanes: u32::from(set[1] & LANE_COUNT_MASK),
        };
        let is_known = qualcomm_edp_phy::RATES.contains(&link.rate_khz);
        (is_known && matches!(link.lanes, 1 | 2 | 4)).then_some(link)
    }

    /// Whether the sink still holds `link`; `None` when it does not answer.
    pub fn holds_link(
        &self,
        link: LinkChoice,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Option<bool> {
        let mut status = [0u8; 3];
        self.dp
            .read_dpcd(LANE_STATUS, &mut status, keep_waiting)
            .ok()?;
        Some(display_port::link_holds(
            &status,
            link.lanes as usize,
            false,
        ))
    }

    fn train(
        &self,
        link: LinkChoice,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), &'static str> {
        let phy = &self.phy;
        let mut set_drive = |drive: Drive| {
            phy.set_drive(link.rate_khz, drive);
        };
        let mut training = TrainingLink {
            dp: &self.dp,
            set_drive: &mut set_drive,
            pause,
            keep_waiting,
        };
        let rate_code = (link.rate_khz / RATE_CODE_KHZ) as u8;
        display_port::train(&mut training, link.lanes as usize, rate_code)
            .map_err(|_| "the DisplayPort link did not train")
            .map(|_| ())
    }

    /// Trains a lit output's `link` again and sends its stream on: whether both worked.
    pub fn retrain(
        &self,
        link: LinkChoice,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        self.dp.push_idle();
        let trained = self.train(link, keep_waiting, pause).is_ok();
        self.dp.send_video(keep_waiting) && trained
    }

    /// Turns the output off, lit through `route` of `dpu` or left halfway there: the stream
    /// idles, the interface stops after its frame, then the link and its clocks.
    pub fn darken<M: RegisterIo>(&self, dpu: &Dpu<M>, route: Scanout, pause: &mut dyn FnMut(u32)) {
        if !self.clocks.stream_runs() {
            return;
        }
        self.dp.push_idle();
        pause(IDLE_US);
        dpu.stop_interface(Output::DisplayPort(self.interface));
        pause(SLOWEST_FRAME_US);
        dpu.unmerge(route);
        self.dp.stop_link();
        self.clocks.stop_stream();
    }

    fn bring_up_link(
        &self,
        timing: &crate::edid::Timing,
        link: LinkChoice,
        reversed: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), &'static str> {
        if !self.phy.set_link(link, reversed, keep_waiting, &mut *pause) {
            return Err("the DisplayPort PHY's PLL did not lock");
        }
        let vco_khz = self.phy.vco_khz(link.rate_khz);
        let pixel_khz = u64::from(timing.clock_khz);
        if !self.clocks.start_stream(vco_khz, pixel_khz, keep_waiting) {
            return Err("the DisplayPort link and pixel clocks did not start");
        }
        self.dp.configure_stream(timing, link.lanes, link.rate_khz);
        self.train(link, keep_waiting, pause)
    }

    /// Shows the frame at `address` (below 4 GiB, rows `stride` bytes apart) on the sink at
    /// `timing` over `link` through `route` of `dpu`: the scanout to flip. `pause` waits the
    /// microseconds it is given.
    pub fn light<M: RegisterIo>(
        &self,
        dpu: &Dpu<M>,
        route: Scanout,
        (timing, link): (&crate::edid::Timing, LinkChoice),
        (address, stride): (u64, u32),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<Scanout, &'static str> {
        let (orientations, tries) = self.phy.orientations();
        let mut trained = Err("the DisplayPort link did not train");
        for &reversed in &orientations[..tries] {
            trained = self.bring_up_link(timing, link, reversed, keep_waiting, pause);
            if trained.is_ok() {
                break;
            }
        }
        trained?;
        let output = Output::DisplayPort(self.interface);
        let scanout = dpu.set_mode(route, output, timing, (address, stride));
        if !self.dp.send_video(keep_waiting) {
            return Err("the DisplayPort stream did not start");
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
            link_for(347_710, 810_000, 4, 4),
            Some(LinkChoice {
                rate_khz: 270_000,
                lanes: 4
            })
        );
        assert_eq!(
            link_for(148_500, 270_000, 2, 4),
            Some(LinkChoice {
                rate_khz: 270_000,
                lanes: 2
            })
        );
        assert_eq!(link_for(600_000, 270_000, 4, 4), None);
        assert_eq!(link_for(148_500, 270_000, 0, 4), None);
    }

    #[test]
    fn a_usb_c_port_sharing_its_lanes_with_usb3_runs_on_two() {
        assert_eq!(
            link_for(533_250, 810_000, 4, 2),
            Some(LinkChoice {
                rate_khz: 810_000,
                lanes: 2
            })
        );
        assert_eq!(link_for(594_000, 810_000, 4, 2), None);
    }

    #[test]
    fn snapdragon_x_s_edp_controller_is_controller_3_on_interface_5() {
        let controller = controller_of_address(0x0aea_0000).unwrap();
        assert_eq!(controller, 3);
        assert_eq!(INTERFACE_OF_CONTROLLER[controller], 5);
        assert_eq!(edp_vco_divider_khz(540_000), 1_350_000);
        assert_eq!(controller_of_address(0x0ae9_0000), Some(0));
    }
}
