//! The Innosilicon MIPI D-PHY beside the RK3566's and RK3568's DesignWare DSI hosts (#227), in
//! D-PHY mode. Its registers sit in parts (analog, digital, the clock lane, the four data lanes,
//! LVDS), each register a word at `(part << 5 | index) << 2`. The PLL divides half the 24 MHz
//! reference by a pre-divider and multiplies it by a feedback divider to the lane rate (at most
//! 2.5 GHz); the lanes' timing counters come from a table by lane rate and from the D-PHY
//! defaults counted in byte and escape clocks.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the RK3568's D-PHYs.
pub const RK3568_COMPATIBLE: &[u8] = b"rockchip,rk3568-dsi-dphy";

const REFERENCE_HZ: u64 = 24_000_000;
const HIGHEST_LANE_HZ: u64 = 2_500_000_000;
const ESCAPE_HZ: u64 = 20_000_000;
const PICOSECONDS: u64 = 1_000_000_000_000;

const ANALOG: u32 = 0;
const DIGITAL: u32 = 1;
const CLOCK_LANE: u32 = 2;
const DATA_LANE_3: u32 = 6;
const LVDS: u32 = 7;

const BANDGAP_DOWN: u32 = 1 << 7;
const LANES_ENABLED: u32 = 0x1f << 2;
const POWER_WORK_MASK: u32 = 0x3;
const POWER_WORK: u32 = 0x1;
const SYNC_RESET: u32 = 1 << 2;
const LDO_DOWN: u32 = 1 << 1;
const PLL_DOWN: u32 = 1 << 0;
const FEEDBACK_HIGH: u32 = 1 << 5;
const PRE_DIVIDER_MASK: u32 = 0x1f;
const POST_DIVIDER_ENABLED: u32 = 1 << 5;
const CLOCK_LANE_SWING_MASK: u32 = 0xf;
const LARGEST_SWING: u32 = 0xf;
const DIGITAL_RUNNING: u32 = 1 << 0;
const MIPI_MODE_MASK: u32 = 0x7;
const MIPI_MODE: u32 = 1 << 0;

const LP_EXIT_PS: u64 = 100_000;
const LOW_POWER_PS: u64 = 50_000;
const CLOCK_POST_PS: u64 = 60_000;
const CLOCK_POST_UNIT_INTERVALS: u64 = 52;
const CLOCK_PRE_UNIT_INTERVALS: u64 = 8;
const WAKE_UP: u32 = 0x3ff;

const TIMINGS: [(u64, u32, u32, u32, u32, u32); 19] = [
    (110_000_000, 0x02, 0x7f, 0x16, 0x02, 0x02),
    (150_000_000, 0x02, 0x7f, 0x16, 0x03, 0x02),
    (200_000_000, 0x02, 0x7f, 0x17, 0x04, 0x02),
    (250_000_000, 0x02, 0x7f, 0x17, 0x05, 0x04),
    (300_000_000, 0x02, 0x7f, 0x18, 0x06, 0x04),
    (400_000_000, 0x03, 0x7e, 0x19, 0x07, 0x04),
    (500_000_000, 0x03, 0x7c, 0x1b, 0x07, 0x08),
    (600_000_000, 0x03, 0x70, 0x1d, 0x08, 0x10),
    (700_000_000, 0x05, 0x40, 0x1e, 0x08, 0x30),
    (800_000_000, 0x05, 0x02, 0x1f, 0x09, 0x30),
    (1_000_000_000, 0x05, 0x08, 0x20, 0x09, 0x30),
    (1_200_000_000, 0x06, 0x03, 0x32, 0x14, 0x0f),
    (1_400_000_000, 0x09, 0x03, 0x32, 0x14, 0x0f),
    (1_600_000_000, 0x0d, 0x42, 0x36, 0x0e, 0x0f),
    (1_800_000_000, 0x0e, 0x47, 0x7a, 0x0e, 0x0f),
    (2_000_000_000, 0x11, 0x64, 0x7a, 0x0e, 0x0b),
    (2_200_000_000, 0x13, 0x64, 0x7e, 0x15, 0x0b),
    (2_400_000_000, 0x13, 0x33, 0x7f, 0x15, 0x6a),
    (2_500_000_000, 0x15, 0x54, 0x7f, 0x15, 0x6a),
];

/// The PLL's dividers for one lane rate and the rate they give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PllSetting {
    pub pre_divider: u32,
    pub feedback_divider: u32,
    pub lane_hz: u64,
}

/// The dividers that come nearest `lane_hz` (capped at 1 GHz, as the PHY's own driver does).
pub fn pll_setting(lane_hz: u64) -> Option<PllSetting> {
    let reference = REFERENCE_HZ / 2;
    let wanted = lane_hz.min(1_000_000_000);
    let lowest = reference.div_ceil(40_000_000);
    let highest = reference / 5_000_000;
    (lowest..=highest)
        .filter_map(|pre_divider| {
            let feedback_divider = wanted * pre_divider / reference;
            let usable = (12..=511).contains(&feedback_divider) && feedback_divider != 15;
            usable.then(|| PllSetting {
                pre_divider: pre_divider as u32,
                feedback_divider: feedback_divider as u32,
                lane_hz: feedback_divider * reference / pre_divider,
            })
        })
        .min_by_key(|setting| setting.lane_hz.abs_diff(wanted))
}

/// The D-PHY, through its registers in `regs`.
#[derive(Debug)]
pub struct InnoDsiDphy<R: RegisterIo> {
    pub regs: R,
}

impl<R: RegisterIo> InnoDsiDphy<R> {
    fn update(&self, part: u32, index: u32, mask: u32, value: u32) {
        let register = (((part & 0x7) << 5 | index & 0x1f) << 2) as usize;
        let kept = self.regs.read32(register) & !mask;
        self.regs.write32(register, kept | value & mask);
    }

    /// Powers the D-PHY up at `setting` on four lanes, its lane counters set for that rate.
    /// `pause` waits the microseconds it is given.
    pub fn power_on(&self, setting: &PllSetting, pause: &mut dyn FnMut(u32)) {
        if setting.lane_hz > HIGHEST_LANE_HZ {
            return;
        }
        self.update(ANALOG, 0x00, BANDGAP_DOWN, 0);
        self.update(ANALOG, 0x00, POWER_WORK_MASK, POWER_WORK);
        self.update(LVDS, 0x03, MIPI_MODE_MASK, MIPI_MODE);
        self.update(ANALOG, 0x03, PRE_DIVIDER_MASK, setting.pre_divider);
        self.update(
            ANALOG,
            0x03,
            FEEDBACK_HIGH,
            (setting.feedback_divider >> 8) << 5,
        );
        self.update(ANALOG, 0x04, 0xff, setting.feedback_divider & 0xff);
        self.update(ANALOG, 0x08, POST_DIVIDER_ENABLED, POST_DIVIDER_ENABLED);
        self.update(ANALOG, 0x0b, CLOCK_LANE_SWING_MASK, LARGEST_SWING);
        self.update(ANALOG, 0x01, LDO_DOWN | PLL_DOWN, 0);
        self.update(ANALOG, 0x01, SYNC_RESET, SYNC_RESET);
        pause(1);
        self.update(ANALOG, 0x01, SYNC_RESET, 0);
        self.update(DIGITAL, 0x00, DIGITAL_RUNNING, 0);
        pause(1);
        self.update(DIGITAL, 0x00, DIGITAL_RUNNING, DIGITAL_RUNNING);
        let byte_hz = setting.lane_hz / 8;
        let byte_ps = PICOSECONDS / byte_hz.max(1);
        let escape_hz = byte_hz / byte_hz.div_ceil(ESCAPE_HZ).max(1);
        let escape_ps = PICOSECONDS / escape_hz.max(1);
        let unit_interval_ps = PICOSECONDS / setting.lane_hz.max(1);
        let in_bytes = |ps: u64| ps.div_ceil(byte_ps) as u32;
        let in_escapes = |ps: u64| ps.div_ceil(escape_ps) as u32;
        let hs_exit = in_bytes(LP_EXIT_PS);
        let clock_post = in_bytes(CLOCK_POST_PS + CLOCK_POST_UNIT_INTERVALS * unit_interval_ps);
        let clock_pre = CLOCK_PRE_UNIT_INTERVALS.div_ceil(8) as u32;
        let turnaround_go = in_escapes(4 * LOW_POWER_PS);
        let turnaround_sure = in_escapes(2 * LOW_POWER_PS);
        let turnaround_get = in_escapes(5 * LOW_POWER_PS);
        let &(_, lpx, hs_prepare, clock_zero, data_zero, hs_trail) = TIMINGS
            .iter()
            .find(|&&(rate, ..)| setting.lane_hz <= rate)
            .unwrap_or(&TIMINGS[TIMINGS.len() - 1]);
        for part in CLOCK_LANE..=DATA_LANE_3 {
            let hs_zero = match part {
                CLOCK_LANE => clock_zero,
                _ => data_zero,
            };
            for (index, mask, value) in [
                (0x05, 0x3f, lpx),
                (0x06, 0x7f, hs_prepare),
                (0x06, 1 << 7, (hs_zero >> 6) << 7),
                (0x07, 0x3f, hs_zero),
                (0x08, 0x7f, hs_trail),
                (0x11, 1 << 6, (hs_exit >> 5) << 6),
                (0x09, 0x1f, hs_exit),
                (0x10, 0x3 << 6, (clock_post >> 4) << 6),
                (0x0a, 0xf, clock_post),
                (0x0e, 0xf, clock_pre),
                (0x0c, 0x3, WAKE_UP >> 8),
                (0x0d, 0xff, WAKE_UP),
                (0x10, 0x3f, turnaround_go),
                (0x11, 0x3f, turnaround_sure),
                (0x12, 0x3f, turnaround_get),
            ] {
                self.update(part, index, mask, value);
            }
        }
        self.update(ANALOG, 0x00, LANES_ENABLED, LANES_ENABLED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn the_pll_lands_on_the_lane_rate_from_half_the_reference() {
        let setting = pll_setting(912_000_000).unwrap();
        assert_eq!(setting.lane_hz, 912_000_000);
        assert_eq!(setting.feedback_divider * 12_000_000 / setting.pre_divider, 912_000_000);
        assert_eq!(pll_setting(3_000_000_000).unwrap().lane_hz, 1_000_000_000);
    }

    #[test]
    fn powering_on_enables_the_clock_lane_and_four_data_lanes() {
        let phy = InnoDsiDphy {
            regs: FakeRegs::default(),
        };
        phy.power_on(&pll_setting(912_000_000).unwrap(), &mut |_| {});
        let writes = phy.regs.writes();
        assert_eq!(writes.last(), Some(&(0, LANES_ENABLED)));
        let clock_lane_prepare = ((CLOCK_LANE << 5 | 0x06) << 2) as usize;
        let prepared = writes
            .iter()
            .any(|&(register, value)| register == clock_lane_prepare && value & 0x7f == 0x08);
        assert!(prepared);
    }
}
