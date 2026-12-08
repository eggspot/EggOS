//! The MSM8996's HDMI PHY (#198): a QSERDES PLL from the 19.2 MHz crystal and four TX lanes.
//! The bit clock (ten times the pixel clock) times a post-divider ratio and a lane band picks
//! the lowest VCO rate from 8 GHz up; the VCO's whole and fractional multiples of four times the
//! crystal, the loop's gains and the lock comparator follow from it, and the lanes' drive levels
//! from the bit clock's band. Above 3.4 Gbit/s the TMDS clock runs at a quarter of the pixel
//! clock (HDMI 2.0's ratio), which the transmitter then needs from the screen's scrambler.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the PHY; its six register blocks are the PLL, the
/// four lanes and the PHY's own, in that order.
pub const COMPATIBLE: &[u8] = b"qcom,hdmi-phy-8996";

/// The pixel clocks the PHY reaches, in hertz.
pub const PIXEL_HZ: core::ops::RangeInclusive<u64> = 25_000_000..=600_000_000;

const REFERENCE_HZ: u64 = 19_200_000;
const LOWEST_VCO_HZ: u64 = 8_000_000_000;
const HIGHEST_VCO_HZ: u64 = 12_000_000_000;
const HIGH_BIT_CLOCK_HZ: u64 = 3_400_000_000;
const DIGITAL_BIT_CLOCK_HZ: u64 = 1_500_000_000;
const MIDDLE_BIT_CLOCK_HZ: u64 = 750_000_000;
const COMPARE_COUNT: u64 = 1024;
const FRACTION_BITS: u32 = 20;
const LANES: usize = 4;
const RATIOS: [u32; 15] = [2, 3, 4, 5, 6, 9, 10, 12, 14, 15, 20, 21, 25, 28, 35];
const HIGH_SPEED_DIVIDERS: [u32; 15] = [0, 4, 8, 12, 1, 5, 2, 9, 3, 13, 10, 7, 14, 11, 15];
const BANDS: u32 = 4;

const PHY_CONFIG: usize = 0x00;
const PHY_POWER: usize = 0x04;
const PHY_MODE: usize = 0x08;
const PHY_LANES_0_1: usize = 0x4c;
const PHY_LANES_2_3: usize = 0x50;
const PHY_STATUS: usize = 0x9c;

const SSC_CENTER: usize = 0x010;
const SSC_PERIOD_1: usize = 0x01c;
const SSC_PERIOD_2: usize = 0x020;
const SSC_STEP_1: usize = 0x024;
const SSC_STEP_2: usize = 0x028;
const BIAS_CLOCK_BUFFERS: usize = 0x034;
const CLOCK_ENABLE_1: usize = 0x038;
const SYSTEM_CLOCK_CONTROL: usize = 0x03c;
const SYSTEM_CLOCK_BUFFER: usize = 0x040;
const PLL_IVCO: usize = 0x048;
const LOCK_COMPARE_1: usize = 0x04c;
const LOCK_COMPARE_2: usize = 0x050;
const LOCK_COMPARE_3: usize = 0x054;
const BANDGAP_TRIM: usize = 0x070;
const CHARGE_PUMP: usize = 0x078;
const PLL_RESISTOR: usize = 0x084;
const PLL_CAPACITOR: usize = 0x090;
const SYSTEM_CLOCK_SELECT: usize = 0x0ac;
const RESET_STATE_MACHINE: usize = 0x0b4;
const RESISTOR_CODE_DIVIDER: usize = 0x0c4;
const LOCK_COMPARE_ENABLE: usize = 0x0c8;
const DECIMAL_START: usize = 0x0d0;
const FRACTION_START_1: usize = 0x0dc;
const FRACTION_START_2: usize = 0x0e0;
const FRACTION_START_3: usize = 0x0e4;
const LOOP_GAIN_0: usize = 0x108;
const LOOP_GAIN_1: usize = 0x10c;
const VCO_TUNE_CONTROL: usize = 0x124;
const VCO_TUNE_MAP: usize = 0x128;
const BANDGAP_CONTROL: usize = 0x170;
const CLOCK_SELECT: usize = 0x174;
const HIGH_SPEED_CLOCK_SELECT: usize = 0x178;
const CORE_CLOCK_DIVIDER: usize = 0x184;
const CORE_CLOCK_ENABLE: usize = 0x18c;
const PLL_READY: usize = 0x190;
const COMMON_CONFIG: usize = 0x194;
const LOW_POWER_CLOCK_SELECT: usize = 0x19c;

const LANE_CLOCK_BUFFER: usize = 0x08;
const LANE_POST_EMPHASIS: usize = 0x18;
const LANE_POWER_DOWNS: usize = 0x24;
const LANE_DRIVE: usize = 0x2c;
const LANE_DRIVE_OFFSET: usize = 0x30;
const LANE_SYNC_RESET: usize = 0x34;
const LANE_BAND: usize = 0x3c;
const LANE_RESISTOR_OFFSET: usize = 0x54;
const LANE_OUTPUT_ENABLE: usize = 0x68;
const LANE_IDLE_DETECT: usize = 0x70;
const LANE_MODE: usize = 0x94;
const LANE_EMPHASIS_ENABLE: usize = 0xc8;
const LANE_VOLTAGE_1: usize = 0xf8;
const LANE_VOLTAGE_2: usize = 0xfc;

const READY_POLLS: u32 = 100;
const READY_POLL_MICROSECONDS: u32 = 150;

/// The PLL's and lanes' settings for one pixel clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PllSetting {
    pub vco_hz: u64,
    high_speed_divider: u32,
    band: u32,
    decimal: u32,
    fraction: u32,
    charge_pump: u32,
    resistor: u32,
    capacitor: u32,
    loop_gain: u32,
    lock_compare: u32,
    low_power_clock: u32,
    quarter_tmds: bool,
    drive: [u32; LANES],
    post_emphasis: [u32; LANES],
    voltage_2: [u32; LANES],
}

fn lowest_vco(bit_hz: u64) -> Option<(u64, usize, u32)> {
    let mut best: Option<(u64, usize, u32)> = None;
    for (index, &ratio) in RATIOS.iter().enumerate() {
        for band in 0..BANDS {
            let vco = bit_hz * u64::from(ratio << band);
            let reachable = (LOWEST_VCO_HZ..=HIGHEST_VCO_HZ).contains(&vco);
            if reachable && best.is_none_or(|(least, ..)| vco <= least) {
                best = Some((vco, index, band));
            }
        }
    }
    best
}

/// The settings for `pixel_hz`, within [`PIXEL_HZ`].
pub fn pll_setting(pixel_hz: u64) -> Option<PllSetting> {
    if !PIXEL_HZ.contains(&pixel_hz) {
        return None;
    }
    let bit_hz = pixel_hz * 10;
    let (vco_hz, index, band) = lowest_vco(bit_hz).or_else(|| lowest_vco(bit_hz / 2))?;
    let divisor = 4 * REFERENCE_HZ;
    let decimal = vco_hz / divisor;
    let scaled = vco_hz << FRACTION_BITS;
    let mut fraction = scaled / divisor - (decimal << FRACTION_BITS);
    if scaled % divisor > divisor / 2 {
        fraction += 1;
    }
    let fractional = fraction != 0;
    let gain_shift = match bit_hz >= DIGITAL_BIT_CLOCK_HZ {
        true => 1,
        false => 2,
    };
    let gain_base = match fractional {
        true => 64 * REFERENCE_HZ / 19_200_000,
        false => 1022 * REFERENCE_HZ / 100,
    };
    let loop_gain = (gain_base << gain_shift).min(2046) as u32;
    let compare_hz = vco_hz / u64::from(RATIOS[index]);
    let dividend = COMPARE_COUNT * compare_hz;
    let compare_divisor = REFERENCE_HZ * 10;
    let mut lock_compare = dividend / compare_divisor;
    if dividend % compare_divisor > compare_divisor / 2 {
        lock_compare += 1;
    }
    let (drive, post_emphasis, voltage_2) = match bit_hz {
        hz if hz > HIGH_BIT_CLOCK_HZ => (
            [0x25, 0x25, 0x25, 0x22],
            [0x23, 0x23, 0x23, 0x27],
            [0x0d, 0x0d, 0x0d, 0],
        ),
        hz if hz > MIDDLE_BIT_CLOCK_HZ => ([0x25; LANES], [0x23; LANES], [0x0d, 0x0d, 0x0d, 0]),
        _ => ([0x20; LANES], [0x20; LANES], [0x0e; LANES]),
    };
    Some(PllSetting {
        vco_hz,
        high_speed_divider: HIGH_SPEED_DIVIDERS[index],
        band,
        decimal: decimal as u32,
        fraction: fraction as u32,
        charge_pump: match fractional {
            true => (11_000_000 / (REFERENCE_HZ / 20)) as u32,
            false => 0x23,
        },
        resistor: match fractional {
            true => 0x16,
            false => 0x10,
        },
        capacitor: match fractional {
            true => 0x28,
            false => 0x1,
        },
        loop_gain,
        lock_compare: (lock_compare - 1) as u32,
        low_power_clock: match bit_hz > DIGITAL_BIT_CLOCK_HZ {
            true => 1,
            false => 2,
        },
        quarter_tmds: bit_hz > HIGH_BIT_CLOCK_HZ,
        drive,
        post_emphasis,
        voltage_2,
    })
}

/// The PHY's register blocks: its PLL, its four lanes and its own.
#[derive(Debug)]
pub struct HdmiPhy<R: RegisterIo> {
    pub pll: R,
    pub lanes: [R; LANES],
    pub phy: R,
}

impl<R: RegisterIo> HdmiPhy<R> {
    fn each_lane(&self, register: usize, values: [u32; LANES]) {
        for (lane, value) in self.lanes.iter().zip(values) {
            lane.write32(register, value);
        }
    }

    fn poll(&self, ready: &dyn Fn() -> bool, pause: &mut dyn FnMut(u32)) -> bool {
        for _ in 0..READY_POLLS {
            if ready() {
                return true;
            }
            pause(READY_POLL_MICROSECONDS);
        }
        false
    }

    /// Programs the PLL and lanes for `setting` and brings the PHY up: whether the PLL locked
    /// and the PHY became ready. `pause` waits the microseconds it is given.
    pub fn power_up(&self, setting: &PllSetting, pause: &mut dyn FnMut(u32)) -> bool {
        self.phy.write32(PHY_POWER, 0);
        pause(500);
        self.pll.write32(BANDGAP_CONTROL, 0x04);
        self.phy.write32(PHY_POWER, 0x1);
        self.pll.write32(RESET_STATE_MACHINE, 0x20);
        self.phy.write32(PHY_LANES_0_1, 0x0f);
        self.phy.write32(PHY_LANES_2_3, 0x0f);
        self.each_lane(LANE_CLOCK_BUFFER, [0x03; LANES]);
        self.each_lane(LANE_BAND, [setting.band + 4; LANES]);
        self.each_lane(LANE_SYNC_RESET, [0x03; LANES]);
        self.lanes[0].write32(LANE_MODE, 0x43);
        self.lanes[2].write32(LANE_MODE, 0x43);
        let fraction = setting.fraction;
        let compare = setting.lock_compare;
        let common = [
            (SYSTEM_CLOCK_BUFFER, 0x1e),
            (BIAS_CLOCK_BUFFERS, 0x07),
            (SYSTEM_CLOCK_SELECT, 0x37),
            (SYSTEM_CLOCK_CONTROL, 0x02),
            (CLOCK_ENABLE_1, 0x0e),
            (LOW_POWER_CLOCK_SELECT, setting.low_power_clock),
            (BANDGAP_TRIM, 0x0f),
            (PLL_IVCO, 0x0f),
            (VCO_TUNE_CONTROL, 0),
            (BANDGAP_CONTROL, 0x06),
            (CLOCK_SELECT, 0x30),
            (HIGH_SPEED_CLOCK_SELECT, 0x20 | setting.high_speed_divider),
            (LOCK_COMPARE_ENABLE, 0),
            (PLL_CAPACITOR, setting.capacitor),
            (PLL_RESISTOR, setting.resistor),
            (CHARGE_PUMP, setting.charge_pump),
            (DECIMAL_START, setting.decimal),
            (FRACTION_START_1, fraction & 0xff),
            (FRACTION_START_2, fraction >> 8 & 0xff),
            (FRACTION_START_3, fraction >> 16 & 0xf),
            (LOOP_GAIN_0, setting.loop_gain & 0xff),
            (LOOP_GAIN_1, setting.loop_gain >> 8 & 0xf),
            (LOCK_COMPARE_1, compare & 0xff),
            (LOCK_COMPARE_2, compare >> 8 & 0xff),
            (LOCK_COMPARE_3, compare >> 16 & 0x3),
            (VCO_TUNE_MAP, 0),
            (CORE_CLOCK_ENABLE, 0x2c),
            (CORE_CLOCK_DIVIDER, 5),
            (COMMON_CONFIG, 0x02),
            (RESISTOR_CODE_DIVIDER, 0x15),
        ];
        for (register, value) in common {
            self.pll.write32(register, value);
        }
        self.each_lane(LANE_DRIVE, setting.drive);
        self.each_lane(LANE_POST_EMPHASIS, setting.post_emphasis);
        self.each_lane(LANE_VOLTAGE_1, [0; LANES]);
        self.each_lane(LANE_VOLTAGE_2, setting.voltage_2);
        self.each_lane(LANE_DRIVE_OFFSET, [0; LANES]);
        self.each_lane(LANE_RESISTOR_OFFSET, [0; LANES]);
        self.each_lane(LANE_EMPHASIS_ENABLE, [0x03; LANES]);
        self.each_lane(LANE_IDLE_DETECT, [0x40; LANES]);
        self.each_lane(LANE_POWER_DOWNS, [0x0c, 0x0c, 0x0c, 0x03]);
        let mode = match setting.quarter_tmds {
            true => 0x10,
            false => 0,
        };
        self.phy.write32(PHY_MODE, mode);
        self.phy.write32(PHY_POWER, 0x1f);

        self.phy.write32(PHY_CONFIG, 0x1);
        pause(100);
        self.phy.write32(PHY_CONFIG, 0x19);
        pause(100);
        if !self.poll(&|| self.pll.read32(PLL_READY) & 1 != 0, pause) {
            return false;
        }
        self.each_lane(LANE_OUTPUT_ENABLE, [0x6f; LANES]);
        for register in [SSC_PERIOD_1, SSC_PERIOD_2, SSC_STEP_1, SSC_STEP_2] {
            self.pll.write32(register, 0);
        }
        self.pll.write32(SSC_CENTER, 0x2);
        if !self.poll(&|| self.phy.read32(PHY_STATUS) & 1 != 0, pause) {
            return false;
        }
        self.phy.write32(PHY_CONFIG, 0x18);
        pause(1);
        self.phy.write32(PHY_CONFIG, 0x19);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn full_hd_takes_the_lowest_vco_from_8_ghz_with_a_whole_multiple() {
        let setting = pll_setting(148_500_000).unwrap();
        assert_eq!(setting.vco_hz, 8_910_000_000);
        assert_eq!(setting.band, 0);
        assert_eq!(setting.high_speed_divider, 1);
        assert_eq!(setting.fraction, 16_384);
        assert_eq!(setting.decimal, 116);
        assert_eq!(setting.low_power_clock, 2);
        assert!(!setting.quarter_tmds);
    }

    #[test]
    fn a_4k60_clock_runs_the_tmds_clock_at_a_quarter_and_drives_harder() {
        let setting = pll_setting(594_000_000).unwrap();
        assert!(setting.quarter_tmds);
        assert_eq!(setting.drive, [0x25, 0x25, 0x25, 0x22]);
        assert_eq!(setting.low_power_clock, 1);
        assert!(pll_setting(24_000_000).is_none());
        assert!(pll_setting(600_000_001).is_none());
    }

    #[test]
    fn power_up_waits_for_the_pll_lock_then_the_phy() {
        let pll = FakeRegs::default();
        pll.script_reads(PLL_READY, &[0, 1]);
        let phy = FakeRegs::default();
        phy.script_reads(PHY_STATUS, &[1]);
        let device = HdmiPhy {
            pll,
            lanes: [
                FakeRegs::default(),
                FakeRegs::default(),
                FakeRegs::default(),
                FakeRegs::default(),
            ],
            phy,
        };
        let setting = pll_setting(148_500_000).unwrap();
        assert!(device.power_up(&setting, &mut |_| {}));
        assert!(device.pll.writes().contains(&(DECIMAL_START, 116)));
        assert_eq!(device.phy.writes().last(), Some(&(PHY_CONFIG, 0x19)));
        assert!(device.lanes[3].writes().contains(&(LANE_POWER_DOWNS, 0x03)));
    }
}
