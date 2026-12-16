//! The D-PHYs and PLLs of the DPU's DSI hosts (#226): the 10 nm PHY of the SDM845 (hardware
//! 3.0) and the 7 nm family that followed it (4.0 on the SM8150, 4.1 on the SC7180, SM8250 and
//! SC7280, 4.2 and 4.3 in 5 nm on the SM8350 and SM8450, 5.2 in 4 nm on the SM8550 and SM8650).
//! Each has a common block, five lane blocks (four data lanes and the clock lane) and a PLL
//! block. The PLL's VCO runs at a fraction of twice the 19.2 MHz reference with 18 fractional
//! bits; an output divider (1, 2, 4 or 8) and a bit divider give the lane bit clock, a fixed
//! eighth of it the byte clock, and a multiplexer (the bit clock or its half) with a pixel
//! divider the pixel clock. The lane timings are the MIPI D-PHY limits placed between their
//! bounds in byte periods.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the PHYs this driver knows.
pub const COMPATIBLE: [&[u8]; 8] = [
    b"qcom,dsi-phy-10nm",
    b"qcom,dsi-phy-7nm-8150",
    b"qcom,dsi-phy-7nm",
    b"qcom,sc7280-dsi-phy-7nm",
    b"qcom,sm8350-dsi-phy-5nm",
    b"qcom,sm8450-dsi-phy-5nm",
    b"qcom,sm8550-dsi-phy-4nm",
    b"qcom,sm8650-dsi-phy-4nm",
];

const REFERENCE_HZ: u64 = 19_200_000;
const FRACTION_BITS: u32 = 18;
const BITS_PER_PIXEL: u64 = 24;

const CLOCK_CONFIG_0: usize = 0x010;
const CLOCK_CONFIG_1: usize = 0x014;
const CLOCK_ENABLED: u32 = 1 << 5;
const BIT_CLOCK_SELECT_MASK: u32 = 0x3 << 2;
const EXTERNAL_BIT_CLOCK: u32 = 1 << 2;
const CLOCK_ENABLED_SELECT: u32 = 1 << 4;
const PIXEL_SOURCE_MASK: u32 = 0x3;
const GLOBAL_CONTROL: usize = 0x018;
const RESYNC_BUFFER: usize = 0x01c;
const VREG_CONTROL_0: usize = 0x020;
const CONTROL_0: usize = 0x024;
const DIGITAL_POWERED: u32 = 1 << 6;
const PLL_POWERED: u32 = 1 << 5;
const CONTROL_2: usize = 0x02c;
const FULL_RATE: u32 = 0x40;

const SEVEN_CONTROL_3: usize = 0x030;
const SEVEN_LANE_CONFIG_0: usize = 0x034;
const SEVEN_LANE_CONFIG_1: usize = 0x038;
const SEVEN_PLL_CONTROL: usize = 0x03c;
const SEVEN_LANE_CONTROL_0: usize = 0x0a0;
const SEVEN_TIMINGS: usize = 0x0b4;
const SEVEN_HIGH_SPEED_STRENGTH: usize = 0x0ec;
const SEVEN_RESISTANCE_TOP: usize = 0x0f4;
const SEVEN_RESISTANCE_BOTTOM: usize = 0x0f8;
const SEVEN_LOW_POWER_STRENGTH: usize = 0x100;
const SEVEN_PRE_EMPHASIS: usize = 0x104;
const SEVEN_SWITCH_CALIBRATION: usize = 0x10c;
const SEVEN_VREG_CONTROL_1: usize = 0x110;
const SEVEN_CONTROL_4: usize = 0x114;
const SEVEN_DIGITAL_RESET: usize = 0x128;
const SEVEN_STATUS: usize = 0x140;
const SEVEN_REFERENCE_REQUEST: usize = 0x1ac;

const TEN_LANE_CONFIG_0: usize = 0x030;
const TEN_LANE_CONFIG_1: usize = 0x034;
const TEN_PLL_CONTROL: usize = 0x038;
const TEN_LANE_CONTROL_0: usize = 0x098;
const TEN_TIMINGS: usize = 0x0ac;
const TEN_STATUS: usize = 0x0ec;

const LANE_STRIDE: usize = 0x80;
const LANES_AND_CLOCK: usize = 5;

/// The PHY's hardware version, which sets its registers and tuning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// The SDM845's 10 nm PHY.
    V3_0,
    V4_0,
    V4_1,
    V4_2,
    V4_3,
    V5_2,
}

impl Version {
    /// The version of a PHY's `compatible` string.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"qcom,dsi-phy-10nm" => Some(Self::V3_0),
            b"qcom,dsi-phy-7nm-8150" => Some(Self::V4_0),
            b"qcom,dsi-phy-7nm" | b"qcom,sc7280-dsi-phy-7nm" => Some(Self::V4_1),
            b"qcom,sm8350-dsi-phy-5nm" => Some(Self::V4_2),
            b"qcom,sm8450-dsi-phy-5nm" => Some(Self::V4_3),
            b"qcom,sm8550-dsi-phy-4nm" | b"qcom,sm8650-dsi-phy-4nm" => Some(Self::V5_2),
            _ => None,
        }
    }

    fn vco_range(self) -> (u64, u64) {
        match self {
            Self::V3_0 | Self::V4_0 => (1_000_000_000, 3_500_000_000),
            _ => (600_000_000, 5_000_000_000),
        }
    }

    fn seven(self) -> bool {
        self != Self::V3_0
    }
}

/// The PLL's settings for one mode: the VCO, its dividers and the clocks they give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PllSetting {
    pub vco_hz: u64,
    pub output_divider_log2: u32,
    pub pixel_from_half_bit_clock: bool,
    pub pixel_divider: u32,
    pub bit_hz: u64,
    pub byte_hz: u64,
    pub pixel_hz: u64,
}

/// The PLL setting that carries `pixel_khz` of 24-bit pixels on `lanes` lanes, when the VCO
/// reaches it.
pub fn pll_setting(version: Version, pixel_khz: u32, lanes: u32) -> Option<PllSetting> {
    let lanes = u64::from(lanes.clamp(1, 4));
    let bit_hz = u64::from(pixel_khz) * 1000 * BITS_PER_PIXEL / lanes;
    let (lowest, highest) = version.vco_range();
    let output_divider_log2 = (0..4).find(|&log2| bit_hz << log2 >= lowest)?;
    let vco_hz = bit_hz << output_divider_log2;
    if vco_hz > highest {
        return None;
    }
    let ratio = (BITS_PER_PIXEL / lanes) as u32;
    let (pixel_from_half_bit_clock, pixel_divider) = match ratio {
        0..=15 => (false, ratio),
        _ => (true, ratio / 2),
    };
    Some(PllSetting {
        vco_hz,
        output_divider_log2,
        pixel_from_half_bit_clock,
        pixel_divider,
        bit_hz,
        byte_hz: bit_hz / 8,
        pixel_hz: bit_hz * lanes / BITS_PER_PIXEL,
    })
}

/// The PLL's feedback divider for a VCO at `vco_hz`: its whole part and its 18-bit fraction.
pub fn feedback_divider(vco_hz: u64) -> (u32, u32) {
    let scaled = (vco_hz << FRACTION_BITS) / (REFERENCE_HZ * 2);
    (
        (scaled >> FRACTION_BITS) as u32,
        (scaled & ((1 << FRACTION_BITS) - 1)) as u32,
    )
}

/// The lane timings of the PHY's timing registers, in byte periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DphyTimings {
    pub clock_zero: u32,
    pub clock_prepare: u32,
    pub clock_trail: u32,
    pub high_speed_exit: u32,
    pub high_speed_zero: u32,
    pub high_speed_prepare: u32,
    pub high_speed_trail: u32,
    pub high_speed_request: u32,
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

/// The lane timings at lane bit rate `bit_hz` for `version`: the MIPI D-PHY bounds in byte
/// periods, each placed between its minimum and maximum.
pub fn dphy_timings(version: Version, bit_hz: u64) -> DphyTimings {
    let ui = (1_000_000_000_000 / bit_hz.max(1)) as i64;
    let byte = 8 * ui;
    let thousand = 1000;
    let clock_prepare = between((95 * thousand) / byte, up(38 * thousand, byte).max(0), 50);
    let zero_low = up(300 * thousand - clock_prepare * byte, byte) - 1;
    let zero_high = match zero_low > 255 {
        true => 511,
        false => 255,
    };
    let clock_zero = between(zero_high, zero_low, 2);
    let clock_trail = between(
        (85 * thousand + 12 * ui + 3 * ui) / byte,
        up(60 * thousand + 3 * ui, byte),
        30,
    );
    let high_speed_prepare = between(
        ((85 * thousand + 6 * ui) / byte).max(0),
        up(40 * thousand + 4 * ui, byte).max(0),
        50,
    );
    let high_speed_zero = between(
        255,
        up(145 * thousand + 10 * ui - high_speed_prepare * byte, byte) - 1,
        10,
    );
    let high_speed_trail = between(
        (85 * thousand + 12 * ui) / byte - 1,
        up(60 * thousand + 4 * ui, byte) - 1,
        30,
    );
    let high_speed_request = up(50 * thousand - 8 * ui, byte);
    let high_speed_exit = between(255, up(100 * thousand, byte) - 1, 10);
    let (clock_pre, clock_post) = match version {
        Version::V3_0 => {
            let post_low = up(60 * thousand + 9 * ui, byte) - 1;
            let pre_time = 8 * ui
                + clock_prepare * byte
                + ((clock_zero + 3) * 8 + 11) * ui
                + (high_speed_request * 8 + 8) * ui;
            let pre_low = up(pre_time, byte) - 1;
            (between(63, pre_low, 10).min(63), between(63, post_low, 10))
        }
        _ => {
            let post_low = up(
                60 * thousand + 52 * ui + (high_speed_trail + 1) * byte,
                16 * ui,
            ) - 1;
            let pre_time = 52 * thousand + (clock_prepare + clock_zero + 1) * byte + 54 * thousand;
            let pre_low = up(pre_time, 16 * ui) - 1;
            (
                up((255 - pre_low) * 125, 10_000) + pre_low,
                between(255, post_low, 5),
            )
        }
    };
    let as_register = |value: i64| value.clamp(0, 511) as u32;
    DphyTimings {
        clock_zero: as_register(clock_zero),
        clock_prepare: as_register(clock_prepare),
        clock_trail: as_register(clock_trail),
        high_speed_exit: as_register(high_speed_exit),
        high_speed_zero: as_register(high_speed_zero),
        high_speed_prepare: as_register(high_speed_prepare),
        high_speed_trail: as_register(high_speed_trail),
        high_speed_request: as_register(high_speed_request),
        clock_pre: as_register(clock_pre),
        clock_post: as_register(clock_post),
    }
}

struct DriveSettings {
    vreg_0: u32,
    vreg_1: u32,
    switch_calibration: u32,
    high_speed_strength: u32,
    resistance_top: u32,
    resistance_bottom: u32,
}

fn drive_settings(version: Version, bit_hz: u64) -> DriveSettings {
    let slow = bit_hz <= 1_500_000_000;
    let pick = |slow_value: u32, fast_value: u32| match slow {
        true => slow_value,
        false => fast_value,
    };
    let mut settings = DriveSettings {
        vreg_0: pick(0x53, 0x52),
        vreg_1: 0x5c,
        switch_calibration: 0x00,
        high_speed_strength: 0x88,
        resistance_top: 0x03,
        resistance_bottom: 0x3c,
    };
    match version {
        Version::V5_2 => {
            settings.vreg_0 = 0x44;
            settings.vreg_1 = 0x19;
            settings.resistance_top = pick(0x3c, 0x03);
            settings.resistance_bottom = pick(0x38, 0x3c);
        }
        Version::V4_3 => {
            settings.resistance_top = pick(0x3d, 0x01);
            settings.resistance_bottom = pick(0x38, 0x39);
        }
        Version::V4_2 => {
            settings.resistance_top = pick(0x3c, 0x00);
            settings.resistance_bottom = pick(0x38, 0x39);
        }
        Version::V4_1 => {
            settings.resistance_top = pick(0x3d, 0x00);
            settings.resistance_bottom = pick(0x39, 0x3c);
        }
        _ => {
            settings.vreg_0 = pick(0x5b, 0x59);
            settings.switch_calibration = pick(0x03, 0x00);
            settings.high_speed_strength = pick(0x66, 0x88);
        }
    }
    settings
}

/// The PHY's register blocks, in the device tree's order: its common block, its lanes and its
/// PLL.
#[derive(Debug)]
pub struct DsiPhy<R: RegisterIo> {
    pub phy: R,
    pub lanes: R,
    pub pll: R,
    pub version: Version,
}

impl<R: RegisterIo> DsiPhy<R> {
    fn poll(&self, regs: &R, register: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        loop {
            if regs.read32(register) & 1 != 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    fn update(&self, register: usize, mask: u32, value: u32) {
        let kept = self.phy.read32(register) & !mask;
        self.phy.write32(register, kept | value & mask);
    }

    fn write_timings(&self, timings: &DphyTimings) {
        let seven = self.version.seven();
        let base = match seven {
            true => SEVEN_TIMINGS,
            false => TEN_TIMINGS,
        };
        let mut values = timing_values(timings, seven);
        if !seven {
            values[9] = 3;
            values[10] = 4;
        }
        let count = match seven {
            true => 14,
            false => 12,
        };
        for (index, value) in values.into_iter().take(count).enumerate() {
            self.phy.write32(base + 4 * index, value);
        }
    }

    fn lane_settings(&self) {
        let lane = |index: usize, register: usize| index * LANE_STRIDE + register;
        match self.version.seven() {
            true => {
                let drive = match self.version {
                    Version::V4_0 => [0x00, 0x00, 0x00, 0x04, 0x01],
                    _ => [0x40, 0x40, 0x40, 0x46, 0x41],
                };
                for index in 0..LANES_AND_CLOCK {
                    self.lanes.write32(lane(index, 0x14), 0);
                    self.lanes.write32(lane(index, 0x10), 0);
                }
                self.lanes.write32(lane(0, 0x14), 0x3);
                for (index, value) in drive.into_iter().enumerate() {
                    let clock_lane = index == LANES_AND_CLOCK - 1;
                    self.lanes.write32(lane(index, 0x00), 0);
                    self.lanes.write32(lane(index, 0x04), 0);
                    self.lanes.write32(
                        lane(index, 0x08),
                        match clock_lane {
                            true => 0x8a,
                            false => 0x0a,
                        },
                    );
                    self.lanes.write32(lane(index, 0x18), value);
                }
            }
            false => {
                for index in 0..LANES_AND_CLOCK {
                    self.lanes.write32(lane(index, 0x24), 0x55);
                    self.lanes.write32(lane(index, 0x28), 0);
                    self.lanes.write32(lane(index, 0x14), 0);
                    self.lanes.write32(lane(index, 0x18), 0x88);
                }
                self.lanes.write32(lane(0, 0x28), 0x3);
                for (index, value) in [0x00, 0x00, 0x00, 0x04, 0x01].into_iter().enumerate() {
                    let clock_lane = index == LANES_AND_CLOCK - 1;
                    for register in [0x00, 0x04, 0x08, 0x1c, 0x20] {
                        self.lanes.write32(lane(index, register), 0);
                    }
                    self.lanes.write32(
                        lane(index, 0x0c),
                        match clock_lane {
                            true => 0x80,
                            false => 0x00,
                        },
                    );
                    self.lanes.write32(lane(index, 0x2c), value);
                }
                self.lanes.write32(lane(3, 0x2c), 0x05);
                self.lanes.write32(lane(3, 0x2c), 0x04);
            }
        }
    }

    /// Powers the PHY up for a lane bit rate of `bit_hz` with `timings`: whether its reference
    /// generator came up before `keep_waiting` gave up. `pause` waits the microseconds it is
    /// given.
    pub fn enable(
        &self,
        bit_hz: u64,
        timings: &DphyTimings,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        let seven = self.version.seven();
        if matches!(self.version, Version::V4_3 | Version::V5_2) {
            self.phy.write32(SEVEN_REFERENCE_REQUEST, 1);
            pause(500);
        }
        let status = match seven {
            true => SEVEN_STATUS,
            false => TEN_STATUS,
        };
        if !self.poll(&self.phy, status, keep_waiting) {
            return false;
        }
        self.phy.write32(CONTROL_0, DIGITAL_POWERED | PLL_POWERED);
        let (pll_control, lane_config, lane_control) = match seven {
            true => (SEVEN_PLL_CONTROL, SEVEN_LANE_CONFIG_0, SEVEN_LANE_CONTROL_0),
            false => (TEN_PLL_CONTROL, TEN_LANE_CONFIG_0, TEN_LANE_CONTROL_0),
        };
        self.phy.write32(pll_control, 0);
        self.phy.write32(RESYNC_BUFFER, 0);
        if seven {
            if self.version == Version::V5_2 {
                self.phy.write32(SEVEN_CONTROL_4, 0x04);
            }
            self.phy.write32(SEVEN_LANE_CONFIG_0, 0x21);
            self.phy.write32(SEVEN_LANE_CONFIG_1, 0x84);
            let drive = drive_settings(self.version, bit_hz);
            for (register, value) in [
                (VREG_CONTROL_0, drive.vreg_0),
                (SEVEN_VREG_CONTROL_1, drive.vreg_1),
                (SEVEN_CONTROL_3, 0x00),
                (SEVEN_SWITCH_CALIBRATION, drive.switch_calibration),
                (SEVEN_HIGH_SPEED_STRENGTH, drive.high_speed_strength),
                (SEVEN_PRE_EMPHASIS, 0x00),
                (SEVEN_RESISTANCE_TOP, drive.resistance_top),
                (SEVEN_RESISTANCE_BOTTOM, drive.resistance_bottom),
                (SEVEN_LOW_POWER_STRENGTH, 0x55),
                (CONTROL_0, 0x7f),
                (lane_control, 0x1f),
                (CONTROL_2, FULL_RATE),
            ] {
                self.phy.write32(register, value);
            }
            self.update(CLOCK_CONFIG_1, 0x3 << 2, 0);
            self.write_timings(timings);
        } else {
            self.phy.write32(GLOBAL_CONTROL, 0x10);
            self.phy.write32(VREG_CONTROL_0, 0x58);
            self.phy.write32(lane_config, 0x21);
            self.phy.write32(TEN_LANE_CONFIG_1, 0x84);
            self.write_timings(timings);
            self.phy.write32(CONTROL_0, 0x7f);
            self.phy.write32(lane_control, 0x1f);
            self.phy.write32(CONTROL_2, FULL_RATE);
            self.phy.write32(CLOCK_CONFIG_1, 0);
        }
        self.lane_settings();
        true
    }

    fn clock_inverters(&self, vco_hz: u64) -> u32 {
        match self.version {
            Version::V3_0 => match vco_hz < 1_100_000_000 {
                true => 0x08,
                false => 0x00,
            },
            Version::V4_0 => 0x28,
            Version::V5_2 => match vco_hz {
                0..=1_300_000_000 => 0xa0,
                1_300_000_001..=2_500_000_000 => 0x20,
                2_500_000_001..=4_000_000_000 => 0x00,
                _ => 0x40,
            },
            Version::V4_1 => match vco_hz {
                0..=1_000_000_000 => 0xa0,
                1_000_000_001..=2_500_000_000 => 0x20,
                2_500_000_001..=3_020_000_000 => 0x00,
                _ => 0x40,
            },
            Version::V4_2 | Version::V4_3 => match vco_hz {
                0..=1_000_000_000 => 0xa0,
                1_000_000_001..=2_500_000_000 => 0x20,
                2_500_000_001..=3_500_000_000 => 0x00,
                _ => 0x40,
            },
        }
    }

    /// Runs this PHY's PLL for `setting` for both links of a bonded panel (#232): `slave`, DSI
    /// 1's PHY, takes its bit clock from this PLL instead of its own, its dividers set the same.
    /// Whether the PLL locked before `keep_waiting` gave up.
    pub fn start_bonded_pll(
        &self,
        slave: &Self,
        setting: &PllSetting,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let seven = self.version.seven();
        let power = slave.phy.read32(CONTROL_0);
        slave.phy.write32(CONTROL_0, power | PLL_POWERED);
        slave.pll.write32(pll_layout(seven).system_muxes, 0xc0);
        slave.update(CLOCK_CONFIG_1, BIT_CLOCK_SELECT_MASK, EXTERNAL_BIT_CLOCK);
        slave
            .phy
            .write32(CLOCK_CONFIG_0, (setting.pixel_divider << 4) | 1);
        let pixel_source = u32::from(setting.pixel_from_half_bit_clock);
        slave.update(CLOCK_CONFIG_1, PIXEL_SOURCE_MASK, pixel_source);
        if !self.start_pll(setting, keep_waiting) {
            return false;
        }
        if seven {
            slave.phy.write32(SEVEN_DIGITAL_RESET, 1);
            slave.phy.write32(SEVEN_DIGITAL_RESET, 0);
        }
        let enables = match seven {
            true => CLOCK_ENABLED | CLOCK_ENABLED_SELECT,
            false => CLOCK_ENABLED,
        };
        slave.update(CLOCK_CONFIG_1, enables, enables);
        slave.phy.write32(RESYNC_BUFFER, 1);
        true
    }

    /// Runs the PLL for `setting` and hands its byte and pixel clocks to the display clock
    /// controller: whether it locked before `keep_waiting` gave up.
    pub fn start_pll(&self, setting: &PllSetting, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let seven = self.version.seven();
        let (decimal, fraction) = feedback_divider(setting.vco_hz);
        let control = self.phy.read32(CONTROL_0);
        self.phy.write32(CONTROL_0, control | PLL_POWERED);
        let layout = pll_layout(seven);
        self.pll.write32(layout.system_muxes, 0xc0);
        for (register, value) in [
            (layout.core_input_override, 0x12),
            (layout.decimal_start, decimal),
            (layout.fraction_start, fraction & 0xff),
            (layout.fraction_start + 4, fraction >> 8 & 0xff),
            (layout.fraction_start + 8, fraction >> 16 & 0x3),
            (layout.lock_detect_rate, 0x40),
            (layout.lock_delay, 0x06),
            (layout.charge_mode, 0x10),
            (layout.clock_inverters, self.clock_inverters(setting.vco_hz)),
        ] {
            self.pll.write32(register, value);
        }
        let (tuning, count) = pll_tuning(self.version, setting.vco_hz);
        for &(register, value) in &tuning[..count] {
            self.pll.write32(register, value);
        }
        self.pll
            .write32(layout.output_divider_rate, setting.output_divider_log2);
        let pixel_source = u32::from(setting.pixel_from_half_bit_clock);
        self.phy
            .write32(CLOCK_CONFIG_0, setting.pixel_divider << 4 | 1);
        self.update(CLOCK_CONFIG_1, PIXEL_SOURCE_MASK, pixel_source);
        let pll_control = match seven {
            true => SEVEN_PLL_CONTROL,
            false => TEN_PLL_CONTROL,
        };
        self.phy.write32(pll_control, 1);
        if !self.poll(&self.pll, layout.common_status, keep_waiting) {
            return false;
        }
        if seven {
            self.phy.write32(SEVEN_DIGITAL_RESET, 1);
            self.phy.write32(SEVEN_DIGITAL_RESET, 0);
            self.phy.write32(SEVEN_CONTROL_3, 0x04);
            self.update(
                CLOCK_CONFIG_1,
                CLOCK_ENABLED | CLOCK_ENABLED_SELECT,
                CLOCK_ENABLED | CLOCK_ENABLED_SELECT,
            );
        } else {
            self.update(CLOCK_CONFIG_1, CLOCK_ENABLED, CLOCK_ENABLED);
        }
        self.phy.write32(RESYNC_BUFFER, 1);
        true
    }
}

fn timing_values(timings: &DphyTimings, seven: bool) -> [u32; 14] {
    let mut values = [
        0,
        timings.clock_zero,
        timings.clock_prepare,
        timings.clock_trail,
        timings.high_speed_exit,
        timings.high_speed_zero,
        timings.high_speed_prepare,
        timings.high_speed_trail,
        timings.high_speed_request,
        0x02,
        0x04,
        0x00,
        timings.clock_pre,
        timings.clock_post,
    ];
    if !seven {
        values[12] = 0;
        values[13] = 0;
    }
    values
}

struct PllLayout {
    system_muxes: usize,
    core_input_override: usize,
    decimal_start: usize,
    fraction_start: usize,
    lock_detect_rate: usize,
    lock_delay: usize,
    charge_mode: usize,
    clock_inverters: usize,
    output_divider_rate: usize,
    common_status: usize,
}

const SEVEN_PLL: PllLayout = PllLayout {
    system_muxes: 0x028,
    core_input_override: 0x0bc,
    decimal_start: 0x0e0,
    fraction_start: 0x0e4,
    lock_detect_rate: 0x158,
    lock_delay: 0x194,
    charge_mode: 0x250,
    clock_inverters: 0x248,
    output_divider_rate: 0x154,
    common_status: 0x1b0,
};

const TEN_PLL: PllLayout = PllLayout {
    system_muxes: 0x024,
    core_input_override: 0x0a8,
    decimal_start: 0x0cc,
    fraction_start: 0x0d0,
    lock_detect_rate: 0x144,
    lock_delay: 0x184,
    charge_mode: 0x02c,
    clock_inverters: 0x18c,
    output_divider_rate: 0x140,
    common_status: 0x1a0,
};

fn pll_layout(seven: bool) -> &'static PllLayout {
    match seven {
        true => &SEVEN_PLL,
        false => &TEN_PLL,
    }
}

const TEN_TUNING: [(usize, u32); 18] = [
    (0x000, 0x80),
    (0x004, 0x03),
    (0x010, 0x00),
    (0x01c, 0x00),
    (0x020, 0x4e),
    (0x030, 0x40),
    (0x054, 0xba),
    (0x064, 0x0c),
    (0x094, 0x00),
    (0x0a4, 0x00),
    (0x0b4, 0x08),
    (0x14c, 0x08),
    (0x154, 0xc0),
    (0x15c, 0xfa),
    (0x164, 0x4c),
    (0x180, 0x80),
    (0x07c, 0x29),
    (0x080, 0x3f),
];

const TUNING_SLOTS: usize = 24;

fn pll_tuning(version: Version, vco_hz: u64) -> ([(usize, u32); TUNING_SLOTS], usize) {
    let mut writes = [(0usize, 0u32); TUNING_SLOTS];
    if version == Version::V3_0 {
        writes[..TEN_TUNING.len()].copy_from_slice(&TEN_TUNING);
        return (writes, TEN_TUNING.len());
    }
    let five_1 = match version != Version::V4_0 && vco_hz >= 3_100_000_000 {
        true => 0x03,
        false => 0x01,
    };
    let vco_config = match version {
        Version::V4_1 if vco_hz < 1_520_000_000 => 0x08,
        Version::V4_1 if vco_hz < 2_990_000_000 => 0x01,
        Version::V4_2 | Version::V4_3 if vco_hz < 1_520_000_000 => 0x08,
        Version::V4_2 | Version::V4_3 if vco_hz >= 2_990_000_000 => 0x01,
        Version::V5_2 if vco_hz < 1_557_000_000 => 0x08,
        Version::V5_2 => 0x01,
        _ => 0x00,
    };
    let final_integral_filter = match version {
        Version::V4_0 => 0x22,
        _ => 0x3f,
    };
    let list = [
        (0x258, five_1),
        (0x240, vco_config),
        (0x018, 0x01),
        (0x004, 0x03),
        (0x010, 0x00),
        (0x020, 0x00),
        (0x024, 0x4e),
        (0x044, 0x40),
        (0x068, 0xba),
        (0x078, 0x0c),
        (0x0a8, 0x00),
        (0x0b8, 0x00),
        (0x0c8, 0x08),
        (0x160, 0x0a),
        (0x168, 0xc0),
        (0x170, 0x84),
        (0x170, 0x82),
        (0x178, 0x4c),
        (0x190, 0x80),
        (0x090, 0x29),
        (0x090, 0x2f),
        (0x094, 0x2a),
        (0x094, final_integral_filter),
    ];
    writes[..list.len()].copy_from_slice(&list);
    let mut count = list.len();
    if version != Version::V4_0 {
        writes[count] = (0x260, 0x22);
        count += 1;
    }
    (writes, count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_1080p_panel_on_four_lanes_runs_the_vco_at_the_bit_rate() {
        let setting = pll_setting(Version::V4_1, 148_500, 4).unwrap();
        assert_eq!(setting.bit_hz, 891_000_000);
        assert_eq!(setting.vco_hz, 891_000_000);
        assert_eq!(setting.output_divider_log2, 0);
        assert_eq!(
            (setting.pixel_from_half_bit_clock, setting.pixel_divider),
            (false, 6)
        );
        assert_eq!(setting.pixel_hz, 148_500_000);
        let slow = pll_setting(Version::V3_0, 25_000, 2).unwrap();
        assert_eq!(slow.output_divider_log2, 2);
        let single = pll_setting(Version::V4_1, 40_000, 1).unwrap();
        assert_eq!(
            (single.pixel_from_half_bit_clock, single.pixel_divider),
            (true, 12)
        );
        assert_eq!(pll_setting(Version::V4_0, 400_000, 2), None);
    }

    #[test]
    fn the_feedback_divider_counts_twice_the_reference() {
        let (decimal, fraction) = feedback_divider(891_000_000);
        assert_eq!(decimal, 23);
        let reached = (u64::from(decimal) << 18 | u64::from(fraction)) * 38_400_000 >> 18;
        assert!(reached.abs_diff(891_000_000) < 200);
    }

    #[test]
    fn lane_timings_stay_inside_their_registers_and_bounds() {
        let timings = dphy_timings(Version::V4_1, 891_000_000);
        assert!(timings.clock_prepare > 0 && timings.high_speed_prepare > 0);
        assert!(timings.clock_zero > timings.clock_prepare);
        assert!(timings.clock_post <= 255 && timings.clock_pre <= 255);
        let older = dphy_timings(Version::V3_0, 891_000_000);
        assert!(older.clock_pre <= 63 && older.clock_post <= 63);
    }

    #[test]
    fn the_pll_takes_its_divider_and_hands_out_the_pixel_clock() {
        let phy = DsiPhy {
            phy: FakeRegs::default(),
            lanes: FakeRegs::default(),
            pll: FakeRegs::default(),
            version: Version::V4_1,
        };
        phy.pll.script_reads(SEVEN_PLL.common_status, &[1]);
        let setting = pll_setting(Version::V4_1, 148_500, 4).unwrap();
        assert!(phy.start_pll(&setting, &mut || false));
        let pll_writes = phy.pll.writes();
        assert!(pll_writes.contains(&(SEVEN_PLL.decimal_start, 23)));
        assert!(pll_writes.contains(&(SEVEN_PLL.clock_inverters, 0xa0)));
        assert!(pll_writes.contains(&(0x260, 0x22)));
        let phy_writes = phy.phy.writes();
        assert!(phy_writes.contains(&(CLOCK_CONFIG_0, 6 << 4 | 1)));
        assert_eq!(phy_writes.last(), Some(&(RESYNC_BUFFER, 1)));
    }
}
