//! The MSM8996's 14 nm DSI D-PHY and its PLL (#229), for the MDP5's DSI hosts. The PLL's VCO
//! runs between 1.3 and 2.6 GHz at a multiple of the 19.2 MHz reference with 20 fractional
//! bits, spread down by half a percent; a first post-divider (N1) gives the lane bit clock, a
//! fixed eighth of it the byte clock, and its half divided by a second post-divider (N2) the
//! pixel clock. The lane timings follow the D-PHY limits in byte periods, with a prepare delay
//! at slow rates; each of the five lanes (four data lanes and the clock lane) takes its own.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the PHY.
pub const COMPATIBLE: &[u8] = b"qcom,dsi-phy-14nm";

const REFERENCE_HZ: u64 = 19_200_000;
const LOWEST_VCO_HZ: u64 = 1_300_000_000;
const HIGHEST_VCO_HZ: u64 = 2_600_000_000;
const FRACTION_BITS: u32 = 20;
const BITS_PER_PIXEL: u64 = 24;
const LOCK_COUNT: u32 = 1;
const LOCK_DURATION: u64 = 256;
const SPREAD_PER_THOUSAND: u64 = 5;
const SPREAD_HZ: u32 = 31_500;
const SPREAD_ADJUST_PERIOD: u32 = 37;
const MEASURE_MICROSECONDS: u64 = 5;

const CLOCK_CONFIG_0: usize = 0x10;
const CLOCK_CONFIG_1: usize = 0x14;
const GLOBAL_TEST_CONTROL: usize = 0x18;
const BIT_CLOCK_FROM_OTHER: u32 = 1 << 2;
const CONTROL_0: usize = 0x1c;
const CONTROL_1: usize = 0x20;
const PLL_CONTROL: usize = 0x48;
const LDO_CONTROL: usize = 0x4c;

const LANE_STRIDE: usize = 0x80;
const CLOCK_LANE: usize = 4;

const PLL_IE_TRIM: usize = 0x000;
const PLL_IP_TRIM: usize = 0x004;
const PLL_IPTAT_TRIM: usize = 0x010;
const PLL_CLOCK_BUFFERS: usize = 0x01c;
const PLL_SYSTEM_CLOCK_RESET: usize = 0x028;
const PLL_RESET_STATE_MACHINE: [usize; 3] = [0x02c, 0x030, 0x03c];
const PLL_KVCO_DIVIDER: usize = 0x040;
const PLL_KVCO_COUNT: usize = 0x048;
const PLL_VREF: usize = 0x05c;
const PLL_VCO_DIVIDER: usize = 0x06c;
const PLL_VCO_COUNT: usize = 0x074;
const PLL_LOCK_COMPARE: usize = 0x07c;
const PLL_LOCK_COMPARE_ENABLE: usize = 0x088;
const PLL_DECIMAL_START: usize = 0x090;
const PLL_SPREAD_ENABLE: usize = 0x094;
const PLL_SPREAD_ADJUST_PERIOD: usize = 0x098;
const PLL_SPREAD_PERIOD: usize = 0x0a0;
const PLL_SPREAD_STEP: usize = 0x0a8;
const PLL_FRACTION_START: usize = 0x0b4;
const PLL_TRANSMIT_CLOCK: usize = 0x0c0;
const PLL_CHARGE_CONTROL: usize = 0x0c4;
const PLL_READY: usize = 0x0cc;
const READY: u32 = 1 << 0;
const LOCKED: u32 = 1 << 5;
const PLL_MISC: usize = 0x0e8;
const PLL_CHARGE_PUMP: usize = 0x0f0;
const PLL_CHARGE_PUMP_M: usize = 0x0f4;
const PLL_CHARGE_PUMP_C: usize = 0x0f8;
const PLL_CHARGE_PUMP_SET: usize = 0x0fc;
const PLL_LOOP_FILTER: usize = 0x100;
const PLL_LOOP_FILTER_POST_DIVIDER: usize = 0x104;

/// The PLL's settings for one mode: the VCO, its post-dividers and the lane bit rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PllSetting {
    pub vco_hz: u64,
    pub n1: u32,
    pub n2: u32,
    pub bit_hz: u64,
}

/// The PLL setting that carries `pixel_khz` of 24-bit pixels on `lanes` lanes, when the VCO
/// reaches it.
pub fn pll_setting(pixel_khz: u32, lanes: u32) -> Option<PllSetting> {
    let lanes = u64::from(lanes.clamp(1, 4));
    let bit_hz = u64::from(pixel_khz) * 1000 * BITS_PER_PIXEL / lanes;
    let n1 = (1..=15).find(|&n1| bit_hz * n1 >= LOWEST_VCO_HZ)?;
    let vco_hz = bit_hz * n1;
    (vco_hz <= HIGHEST_VCO_HZ).then_some(PllSetting {
        vco_hz,
        n1: n1 as u32,
        n2: (BITS_PER_PIXEL / lanes / 2) as u32,
        bit_hz,
    })
}

struct PllValues {
    decimal: u32,
    fraction: u32,
    lock_compare: u32,
    vco_divider: u32,
    vco_count: u32,
    kvco_divider: u32,
    kvco_count: u32,
    spread_period: u32,
    spread_step: u32,
}

fn kvco_slope(vco_hz: u64) -> u32 {
    match vco_hz {
        1_300_000_001..=1_800_000_000 => 600,
        1_800_000_001..=2_299_999_999 => 400,
        2_300_000_001..=2_599_999_999 => 280,
        _ => 0,
    }
}

fn pll_values(vco_hz: u64) -> PllValues {
    let scaled = (vco_hz << FRACTION_BITS) / REFERENCE_HZ;
    let lock_compare = LOCK_DURATION * scaled / (1 << FRACTION_BITS) / 10;
    let reference_khz = REFERENCE_HZ / 1000;
    let spread_period = (reference_khz.div_ceil(u64::from(SPREAD_HZ / 500))) - 1;
    let spread_step = ((vco_hz / reference_khz) << 20) / 1000 * SPREAD_PER_THOUSAND / 1000
        * u64::from(SPREAD_ADJUST_PERIOD + 1);
    let spread_step = spread_step.div_ceil(spread_period + 1) & 0xffff;
    PllValues {
        decimal: (scaled >> FRACTION_BITS) as u32,
        fraction: (scaled & ((1 << FRACTION_BITS) - 1)) as u32,
        lock_compare: lock_compare as u32,
        vco_divider: ((REFERENCE_HZ * MEASURE_MICROSECONDS / 1_000_000) & 0x3ff) as u32 - 2,
        vco_count: (vco_hz / 1_000_000 * MEASURE_MICROSECONDS / 10) as u32,
        kvco_divider: ((REFERENCE_HZ * MEASURE_MICROSECONDS / 1_000_000) & 0x3ff) as u32 - 1,
        kvco_count: kvco_slope(vco_hz) * 2 / 100 * MEASURE_MICROSECONDS as u32,
        spread_period: spread_period as u32,
        spread_step: spread_step as u32,
    }
}

/// One lane's timing counters, in byte periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LaneTiming {
    pub zero: u32,
    pub prepare: u32,
    pub trail: u32,
    pub request: u32,
    pub prepare_delay: u32,
}

/// The lane timings for one lane bit rate: the data lanes', the clock lane's, the shared exit
/// time, and the clock lane's lead and trail around the data in byte clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DphyTimings {
    pub data: LaneTiming,
    pub clock: LaneTiming,
    pub exit: u32,
    pub clock_pre: u32,
    pub clock_post: u32,
}

fn up(numerator: i64, denominator: i64) -> i64 {
    match numerator >= 0 {
        true => (numerator + denominator - 1) / denominator,
        false => (numerator - denominator + 1) / denominator,
    }
}

fn between(highest: i64, lowest: i64, percent: i64) -> i64 {
    (up((highest - lowest) * percent, 100) + lowest).max(0)
}

/// The lane timings at lane bit rate `bit_hz`.
pub fn dphy_timings(bit_hz: u64) -> DphyTimings {
    let ui = (1_000_000_000_000 / bit_hz.max(1)) as i64;
    let byte = 8 * ui;
    let thousand = 1000;
    let clock_delay: i64 = match bit_hz > 100_000_000 {
        true => 0,
        false => 3,
    };
    let data_delay: i64 = match bit_hz > 120_000_000 {
        true => 0,
        false => 1,
    };
    let clock_shift = clock_delay << 1;
    let data_shift = data_delay << 1;
    let clock_prepare = between(
        ((95 * thousand - clock_shift * ui) / byte).max(0),
        up(38 * thousand - clock_shift * ui, byte).max(0),
        50,
    );
    let zero_time = 300 * thousand - (clock_prepare * 8 + clock_shift) * ui;
    let zero_low = up(zero_time - 11 * ui, byte) - 3;
    let zero_high = match zero_low > 255 {
        true => 511,
        false => 255,
    };
    let clock_zero = between(zero_high, zero_low, 2);
    let trail_high = (85 * thousand + 12 * ui + 3 * ui) / byte;
    let clock_trail = between(trail_high, up(60 * thousand + 3 * ui, byte), 30);
    let data_prepare = between(
        ((85 * thousand + 6 * ui - data_shift * ui) / byte).max(0),
        up(40 * thousand + 4 * ui - data_shift * ui, byte).max(0),
        50,
    );
    let data_zero_time = 145 * thousand + 10 * ui - (data_prepare * 8 + data_shift) * ui;
    let data_zero = between(255, up(data_zero_time - 11 * ui, byte) - 3, 10);
    let data_trail = between(trail_high, up(60 * thousand + 7 * ui, byte), 30);
    let request = up(50 * thousand - 8 * ui, byte);
    let exit = between(255, up(100 * thousand, byte) - 1, 10);
    let post_low = up(60 * thousand + 9 * ui, byte) - 1;
    let pre_time = 8 * ui
        + (clock_prepare * 8 + clock_shift) * ui
        + ((clock_zero + 3) * 8 + 11 - clock_shift) * ui
        + (request * 8 + 8) * ui;
    let pre_low = up(pre_time, byte) - 1;
    let clock_pre = match pre_low > 63 {
        true => between(126, pre_low, 10) >> 1,
        false => between(63, pre_low, 10),
    };
    let register = |value: i64| value.clamp(0, 511) as u32;
    DphyTimings {
        data: LaneTiming {
            zero: register(data_zero),
            prepare: register(data_prepare),
            trail: register(data_trail),
            request: register(request),
            prepare_delay: data_delay as u32,
        },
        clock: LaneTiming {
            zero: register(clock_zero),
            prepare: register(clock_prepare),
            trail: register(clock_trail),
            request: register(request),
            prepare_delay: clock_delay as u32,
        },
        exit: register(exit),
        clock_pre: register(clock_pre).min(63),
        clock_post: register(between(63, post_low, 10)),
    }
}

/// The PHY's register blocks, in the device tree's order: its common block, its lanes and its
/// PLL.
#[derive(Debug)]
pub struct Dsi14nmPhy<R: RegisterIo> {
    pub phy: R,
    pub lanes: R,
    pub pll: R,
}

impl<R: RegisterIo> Dsi14nmPhy<R> {
    fn lane(&self, index: usize, register: usize, value: u32) {
        self.lanes.write32(index * LANE_STRIDE + register, value);
    }

    /// Powers the PHY up with `timings` on every lane. `pause` waits the microseconds it is
    /// given.
    pub fn enable(&self, timings: &DphyTimings, pause: &mut dyn FnMut(u32)) {
        self.phy.write32(LDO_CONTROL, 0x1c);
        self.phy.write32(GLOBAL_TEST_CONTROL, 0x1);
        for index in 0..=CLOCK_LANE {
            let clock_lane = index == CLOCK_LANE;
            let timing = match clock_lane {
                true => timings.clock,
                false => timings.data,
            };
            let (strength, config_3) = match clock_lane {
                true => (0x00, 0x8f),
                false => (0x06, 0x0f),
            };
            for (register, value) in [
                (0x64, 0x1d),
                (0x38, 0xff),
                (0x3c, strength),
                (0x0c, config_3),
                (0x08, 0x10),
                (0x10, 0),
                (0x14, 0x88),
                (0x18, timings.exit & 0xff),
                (0x1c, timing.zero & 0xff),
                (0x20, timing.prepare & 0xff),
                (0x24, timing.trail & 0xff),
                (0x28, timing.request & 0xff),
                (0x00, (timing.prepare_delay & 0x3) << 6),
                (0x04, 0),
                (0x2c, 3),
                (0x30, 4),
                (0x34, 0xa0),
            ] {
                self.lane(index, register, value);
            }
        }
        self.phy.write32(PLL_CONTROL, 0);
        self.phy.write32(CONTROL_1, 0x80);
        pause(100);
        self.phy.write32(CONTROL_1, 0);
        let test = self.phy.read32(GLOBAL_TEST_CONTROL) & !BIT_CLOCK_FROM_OTHER;
        self.phy.write32(GLOBAL_TEST_CONTROL, test);
        self.pll.write32(PLL_CLOCK_BUFFERS, 0x1);
        self.phy.write32(CONTROL_0, 0xff);
    }

    fn pll_pair(&self, register: usize, value: u32, high_mask: u32) {
        self.pll.write32(register, value & 0xff);
        self.pll.write32(register + 4, value >> 8 & high_mask);
    }

    /// Runs the PLL for `setting`: whether it locked and came ready before `keep_waiting`
    /// gave up. `pause` waits the microseconds it is given.
    pub fn start_pll(
        &self,
        setting: &PllSetting,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        let values = pll_values(setting.vco_hz);
        self.phy.write32(LDO_CONTROL, 0x3c);
        for (register, value) in [
            (PLL_SYSTEM_CLOCK_RESET, 0),
            (PLL_TRANSMIT_CLOCK, 1),
            (PLL_RESET_STATE_MACHINE[0], 48),
            (PLL_RESET_STATE_MACHINE[1], 4 << 3),
            (PLL_RESET_STATE_MACHINE[2], 5),
        ] {
            self.pll.write32(register, value);
        }
        self.pll_pair(PLL_VCO_DIVIDER, values.vco_divider, 0x3);
        self.pll_pair(PLL_KVCO_DIVIDER, values.kvco_divider, 0x3);
        for (register, value) in [
            (PLL_MISC, 16),
            (PLL_IE_TRIM, 4),
            (PLL_IP_TRIM, 4),
            (PLL_CHARGE_PUMP, 1 << 3 | 1),
            (PLL_CHARGE_PUMP_C, 0),
            (PLL_CHARGE_PUMP_M, 0),
            (PLL_CHARGE_PUMP_SET, 4 << 3 | 4),
            (PLL_LOOP_FILTER, 1 << 4 | 11),
            (PLL_IPTAT_TRIM, 7),
            (PLL_CHARGE_CONTROL, 1 << 4 | 2),
        ] {
            self.pll.write32(register, value);
        }
        self.phy.write32(PLL_CONTROL, 0);
        self.phy.write32(CONTROL_1, 0x20);
        pause(10);
        self.phy.write32(CONTROL_1, 0);
        self.phy.write32(CLOCK_CONFIG_1, 1);
        self.phy.write32(CONTROL_0, 0xff);
        self.pll.write32(PLL_DECIMAL_START, values.decimal);
        for (index, shift) in [0, 8, 16].into_iter().enumerate() {
            let mask = match index {
                2 => 0xf,
                _ => 0xff,
            };
            self.pll
                .write32(PLL_FRACTION_START + 4 * index, values.fraction >> shift & mask);
        }
        for (index, shift) in [0, 8, 16].into_iter().enumerate() {
            let mask = match index {
                2 => 0x3,
                _ => 0xff,
            };
            self.pll
                .write32(PLL_LOCK_COMPARE + 4 * index, values.lock_compare >> shift & mask);
        }
        self.pll
            .write32(PLL_LOCK_COMPARE_ENABLE, LOCK_COUNT << 1);
        self.pll_pair(PLL_VCO_COUNT, values.vco_count, 0xff);
        self.pll_pair(PLL_KVCO_COUNT, values.kvco_count, 0x3);
        self.pll.write32(PLL_LOOP_FILTER_POST_DIVIDER, 3);
        self.pll_pair(PLL_SPREAD_ADJUST_PERIOD, SPREAD_ADJUST_PERIOD, 0x3);
        self.pll_pair(PLL_SPREAD_PERIOD, values.spread_period, 0xff);
        self.pll_pair(PLL_SPREAD_STEP, values.spread_step, 0xff);
        self.pll.write32(PLL_SPREAD_ENABLE, 1);
        self.phy
            .write32(CLOCK_CONFIG_0, setting.n2 << 4 | setting.n1);
        self.pll.write32(PLL_VREF, 0x10);
        self.phy.write32(PLL_CONTROL, 1);
        let mut wait_for = |bit: u32| loop {
            if self.pll.read32(PLL_READY) & bit != 0 {
                break true;
            }
            if !keep_waiting() {
                break false;
            }
            core::hint::spin_loop();
        };
        wait_for(LOCKED) && wait_for(READY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_720p_bridge_link_runs_the_vco_in_range_with_its_post_dividers() {
        let setting = pll_setting(74_250, 4).unwrap();
        assert_eq!(setting.bit_hz, 445_500_000);
        assert_eq!(setting.n1, 3);
        assert_eq!(setting.vco_hz, 1_336_500_000);
        assert_eq!(setting.n2, 3);
        assert_eq!(setting.vco_hz / u64::from(setting.n1) / 2 / u64::from(setting.n2), 74_250_000);
        assert_eq!(pll_setting(300_000, 1), None);
    }

    #[test]
    fn the_feedback_count_is_the_vco_over_the_reference() {
        let values = pll_values(1_336_500_000);
        assert_eq!(values.decimal, 69);
        assert_eq!(values.vco_divider, 94);
        assert_eq!(values.kvco_divider, 95);
        assert!(values.spread_step > 0 && values.spread_step <= 0xffff);
    }

    #[test]
    fn the_pll_starts_once_locked_and_ready() {
        let phy = Dsi14nmPhy {
            phy: FakeRegs::default(),
            lanes: FakeRegs::default(),
            pll: FakeRegs::default(),
        };
        phy.pll.script_reads(PLL_READY, &[LOCKED, READY]);
        let setting = pll_setting(74_250, 4).unwrap();
        assert!(phy.start_pll(&setting, &mut || false, &mut |_| {}));
        assert!(phy.phy.writes().contains(&(CLOCK_CONFIG_0, 3 << 4 | 3)));
        let timings = dphy_timings(setting.bit_hz);
        assert!(timings.clock.zero > timings.clock.prepare);
        assert!(timings.clock_pre <= 63 && timings.clock_post <= 63);
    }
}
