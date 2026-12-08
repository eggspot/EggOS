//! The eDP and DisplayPort PHY beside the DPU's DisplayPort controllers on the SC7280, SC8180X,
//! SC8280XP and the Snapdragon X's X1E80100 (#199). Its four register blocks are the PHY's own,
//! its two TX blocks (two lanes each) and its QSERDES PLL, whose register layout changed from
//! version 4 to version 6. Powering it up opens its AUX channel; setting a link rate programs
//! the PLL for that rate from fixed per-rate values, brings the lanes up for the lane count and
//! leaves the link clock at a tenth of the rate; the drive levels the sink asks for are looked
//! up in the eDP or DisplayPort tables by swing and pre-emphasis.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the PHYs with a version 4 PLL.
pub const VERSION_4_COMPATIBLE: [&[u8]; 4] = [
    b"qcom,sc7280-edp-phy",
    b"qcom,sc8180x-edp-phy",
    b"qcom,sc8280xp-dp-phy",
    b"qcom,sc8280xp-edp-phy",
];

/// The device tree `compatible` string of the PHY with a version 6 PLL.
pub const VERSION_6_COMPATIBLE: &[u8] = b"qcom,x1e80100-dp-phy";

/// The link rates the PHY runs, in units of 10 kHz of the link symbol clock (RBR to HBR3).
pub const RATES: [u32; 4] = [162_000, 270_000, 540_000, 810_000];

const CONFIG: usize = 0x10;
const CONFIG_1: usize = 0x14;
const POWER_DOWN: usize = 0x1c;
const POWERED_DOWN: u32 = 0x01;
const PSR_POWERED_DOWN: u32 = 0x02;
const AUX_POWERED_DOWN: u32 = 0x04;
const LANES_0_1_POWERED_DOWN: u32 = 0x08;
const LANES_2_3_POWERED_DOWN: u32 = 0x10;
const PLL_POWERED_DOWN: u32 = 0x20;
const CLAMP: u32 = 0x40;
const MODE: usize = 0x20;
const AUX_CONFIGS: usize = 0x24;
const AUX_INTERRUPT_MASK: usize = 0x58;
const AUX_ERRORS: u32 = 0x1f;
const VCO_DIVIDER: usize = 0x74;
const LANES_0_1_CONTROL: usize = 0x7c;
const LANES_2_3_CONTROL: usize = 0xa0;

const TX_CLOCK_BUFFER: usize = 0x00;
const TX_POST_EMPHASIS: usize = 0x04;
const TX_DRIVE: usize = 0x14;
const TX_DRIVE_OFFSET: usize = 0x18;
const TX_SYNC_RESET: usize = 0x1c;
const TX_BAND: usize = 0x28;
const TX_RESISTOR_OFFSET_0: usize = 0x44;
const TX_RESISTOR_OFFSET_1: usize = 0x48;
const TX_BIAS: usize = 0x54;
const TX_DRIVER_ENABLE: usize = 0x58;
const TX_POLARITY: usize = 0x5c;
const TX_LANE_MODE: usize = 0x64;
const TX_EMPHASIS_ENABLE: usize = 0x78;
const TX_LDO: usize = 0x84;

const UNREACHABLE: u8 = 0xff;
const DP_SWING_LOW: [[u8; 4]; 4] = [
    [0x08, 0x0f, 0x16, 0x1f],
    [0x11, 0x1e, 0x1f, 0xff],
    [0x16, 0x1f, 0xff, 0xff],
    [0x1f, 0xff, 0xff, 0xff],
];
const DP_EMPHASIS_LOW: [[u8; 4]; 4] = [
    [0x00, 0x0d, 0x14, 0x1a],
    [0x00, 0x0e, 0x15, 0xff],
    [0x00, 0x0e, 0xff, 0xff],
    [0x03, 0xff, 0xff, 0xff],
];
const DP_SWING_HIGH: [[u8; 4]; 4] = [
    [0x02, 0x12, 0x16, 0x1a],
    [0x09, 0x19, 0x1f, 0xff],
    [0x10, 0x1f, 0xff, 0xff],
    [0x1f, 0xff, 0xff, 0xff],
];
const DP_EMPHASIS_HIGH: [[u8; 4]; 4] = [
    [0x00, 0x0c, 0x15, 0x1b],
    [0x02, 0x0e, 0x16, 0xff],
    [0x02, 0x11, 0xff, 0xff],
    [0x04, 0xff, 0xff, 0xff],
];
const EDP_SWING_LOW: [[u8; 4]; 4] = [
    [0x07, 0x0f, 0x16, 0x1f],
    [0x0d, 0x16, 0x1e, 0xff],
    [0x11, 0x1b, 0xff, 0xff],
    [0x16, 0xff, 0xff, 0xff],
];
const EDP_EMPHASIS_LOW: [[u8; 4]; 4] = [
    [0x05, 0x12, 0x17, 0x1d],
    [0x05, 0x11, 0x18, 0xff],
    [0x06, 0x11, 0xff, 0xff],
    [0x00, 0xff, 0xff, 0xff],
];
const EDP_SWING_HIGH: [[u8; 4]; 4] = [
    [0x0b, 0x11, 0x17, 0x1c],
    [0x10, 0x19, 0x1f, 0xff],
    [0x19, 0x1f, 0xff, 0xff],
    [0x1f, 0xff, 0xff, 0xff],
];
const EDP_EMPHASIS_HIGH: [[u8; 4]; 4] = [
    [0x08, 0x11, 0x17, 0x1b],
    [0x00, 0x0c, 0x13, 0xff],
    [0x05, 0x10, 0xff, 0xff],
    [0x00, 0xff, 0xff, 0xff],
];

/// The PLL's register layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PllVersion {
    Four,
    Six,
}

struct PllRegisters {
    bias: usize,
    bias_on: u32,
    clock_enable_1: usize,
    system_clock_control: usize,
    system_clock_buffer: usize,
    ivco: usize,
    ivco_value: u32,
    charge_pump: usize,
    resistor: usize,
    capacitor: usize,
    system_clock_select: usize,
    reset_state_machine: usize,
    lock_compare_enable: usize,
    lock_compare_1: usize,
    lock_compare_2: usize,
    decimal_start: usize,
    fraction_start_1: usize,
    fraction_start_2: usize,
    fraction_start_3: usize,
    loop_gain_0: usize,
    loop_gain_1: usize,
    vco_tune_control: usize,
    vco_tune_map: usize,
    vco_tune_1: usize,
    vco_tune_2: usize,
    common_status: usize,
    clock_select: usize,
    high_speed_clock_select: usize,
    core_clock_divider: usize,
    core_clock_enable: usize,
    ready: usize,
    common_config: usize,
    common_config_value: u32,
    low_power_clock_select: usize,
    bandgap_timer: usize,
    vco_calibration: Option<(usize, usize)>,
}

const VERSION_4: PllRegisters = PllRegisters {
    bias: 0x044,
    bias_on: 0x17,
    clock_enable_1: 0x048,
    system_clock_control: 0x04c,
    system_clock_buffer: 0x050,
    ivco: 0x058,
    ivco_value: 0x0f,
    charge_pump: 0x074,
    resistor: 0x07c,
    capacitor: 0x084,
    system_clock_select: 0x094,
    reset_state_machine: 0x09c,
    lock_compare_enable: 0x0a4,
    lock_compare_1: 0x0ac,
    lock_compare_2: 0x0b0,
    decimal_start: 0x0bc,
    fraction_start_1: 0x0cc,
    fraction_start_2: 0x0d0,
    fraction_start_3: 0x0d4,
    loop_gain_0: 0x0ec,
    loop_gain_1: 0x0f0,
    vco_tune_control: 0x108,
    vco_tune_map: 0x10c,
    vco_tune_1: 0x110,
    vco_tune_2: 0x114,
    common_status: 0x140,
    clock_select: 0x154,
    high_speed_clock_select: 0x158,
    core_clock_divider: 0x168,
    core_clock_enable: 0x174,
    ready: 0x178,
    common_config: 0x17c,
    common_config_value: 0x02,
    low_power_clock_select: 0x184,
    bandgap_timer: 0x00c,
    vco_calibration: None,
};

const VERSION_6: PllRegisters = PllRegisters {
    bias: 0x0dc,
    bias_on: 0x1f,
    clock_enable_1: 0x0e0,
    system_clock_control: 0x0e4,
    system_clock_buffer: 0x0e8,
    ivco: 0x0f4,
    ivco_value: 0x07,
    charge_pump: 0x070,
    resistor: 0x074,
    capacitor: 0x078,
    system_clock_select: 0x110,
    reset_state_machine: 0x118,
    lock_compare_enable: 0x120,
    lock_compare_1: 0x080,
    lock_compare_2: 0x084,
    decimal_start: 0x088,
    fraction_start_1: 0x090,
    fraction_start_2: 0x094,
    fraction_start_3: 0x098,
    loop_gain_0: 0x0a0,
    loop_gain_1: 0x0a4,
    vco_tune_control: 0x13c,
    vco_tune_map: 0x140,
    vco_tune_1: 0x0a8,
    vco_tune_2: 0x0ac,
    common_status: 0x1d0,
    clock_select: 0x164,
    high_speed_clock_select: 0x03c,
    core_clock_divider: 0x07c,
    core_clock_enable: 0x170,
    ready: 0x1f8,
    common_config: 0x174,
    common_config_value: 0x12,
    low_power_clock_select: 0x17c,
    bandgap_timer: 0x0bc,
    vco_calibration: Some((0x058, 0x05c)),
};

/// One rate's PLL values: high-speed divider, decimal and fractional starts, lock comparator
/// and, on version 6, the VCO calibration codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RateSetting {
    high_speed_divider: u32,
    decimal: u32,
    fraction_2: u32,
    fraction_3: u32,
    lock_1: u32,
    lock_2: u32,
    calibration: (u32, u32),
    vco_divider: u32,
}

fn rate_setting(version: PllVersion, rate: u32) -> Option<RateSetting> {
    let index = RATES.iter().position(|&known| known == rate)?;
    let high_speed_divider = [0x5, 0x3, 0x1, 0x0][index];
    let vco_divider = [0x1, 0x1, 0x2, 0x0][index];
    let setting = match version {
        PllVersion::Four => {
            let (decimal, fraction_2, fraction_3) = match index {
                2 => (0x8c, 0x00, 0x0a),
                _ => (0x69, 0x80, 0x07),
            };
            let (lock_1, lock_2) = [(0x6f, 0x08), (0x0f, 0x0e), (0x1f, 0x1c), (0x2f, 0x2a)][index];
            RateSetting {
                high_speed_divider,
                decimal,
                fraction_2,
                fraction_3,
                lock_1,
                lock_2,
                calibration: (0, 0),
                vco_divider,
            }
        }
        PllVersion::Six => {
            let (decimal, fraction_2, fraction_3, calibration) = match index {
                2 => (0x46, 0x00, 0x05, (0x97, 0x10)),
                _ => (0x34, 0xc0, 0x0b, (0x71, 0x0c)),
            };
            let (lock_1, lock_2) = [(0x37, 0x04), (0x07, 0x07), (0x0f, 0x0e), (0x17, 0x15)][index];
            RateSetting {
                high_speed_divider,
                decimal,
                fraction_2,
                fraction_3,
                lock_1,
                lock_2,
                calibration,
                vco_divider,
            }
        }
    };
    Some(setting)
}

/// The PHY's register blocks and whether it drives an eDP panel or a DisplayPort connector.
#[derive(Debug)]
pub struct EdpPhy<R: RegisterIo> {
    pub phy: R,
    pub tx: [R; 2],
    pub pll: R,
    pub version: PllVersion,
    pub embedded: bool,
}

impl<R: RegisterIo> EdpPhy<R> {
    fn pll_registers(&self) -> &'static PllRegisters {
        match self.version {
            PllVersion::Four => &VERSION_4,
            PllVersion::Six => &VERSION_6,
        }
    }

    fn each_tx(&self, register: usize, value: u32) {
        for tx in &self.tx {
            tx.write32(register, value);
        }
    }

    fn poll(&self, register: usize, bit: u32, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        loop {
            if self.pll.read32(register) & bit != 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Powers the PHY's bias and AUX channel up, so the controller's AUX transactions reach
    /// the sink. `pause` waits the microseconds it is given.
    pub fn power_up_aux(&self, pause: &mut dyn FnMut(u32)) {
        let pll = self.pll_registers();
        let down = POWERED_DOWN | AUX_POWERED_DOWN | PLL_POWERED_DOWN | CLAMP;
        self.phy.write32(POWER_DOWN, down);
        self.pll.write32(pll.bias, pll.bias_on);
        self.phy.write32(POWER_DOWN, PSR_POWERED_DOWN);
        pause(20_000);
        self.phy.write32(
            POWER_DOWN,
            down | LANES_0_1_POWERED_DOWN | LANES_2_3_POWERED_DOWN,
        );
        let last = match !self.embedded {
            true => 0xb7,
            false => 0x37,
        };
        let aux = [0x00, 0x13, 0x24, 0x00, 0x0a, 0x26, 0x0a, 0x03, last, 0x03];
        self.phy.write32(MODE, 0xfc);
        for (index, value) in aux.into_iter().enumerate() {
            self.phy.write32(AUX_CONFIGS + 4 * index, value);
        }
        self.phy.write32(AUX_INTERRUPT_MASK, AUX_ERRORS);
        pause(20_000);
    }

    /// Brings the link up at link rate `rate` (one of [`RATES`]) on `lanes` lanes (1, 2 or
    /// 4): whether the PLL settled and locked before `keep_waiting` gave up.
    pub fn set_link(
        &self,
        rate: u32,
        lanes: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let Some(setting) = rate_setting(self.version, rate) else {
            return false;
        };
        let pll = self.pll_registers();
        let down = POWERED_DOWN
            | AUX_POWERED_DOWN
            | LANES_0_1_POWERED_DOWN
            | LANES_2_3_POWERED_DOWN
            | PLL_POWERED_DOWN
            | CLAMP;
        self.phy.write32(POWER_DOWN, down);
        self.phy.write32(MODE, 0xfc);
        if !self.poll(pll.common_status, 1 << 7, keep_waiting) {
            return false;
        }
        self.each_tx(TX_LDO, u32::from(!self.embedded));
        self.each_tx(TX_LANE_MODE, 0);
        let writes = [
            (pll.low_power_clock_select, 0x01),
            (pll.system_clock_select, 0x0b),
            (pll.system_clock_control, 0x02),
            (pll.clock_enable_1, 0x0c),
            (pll.system_clock_buffer, 0x06),
            (pll.clock_select, 0x30),
            (pll.high_speed_clock_select, setting.high_speed_divider),
            (pll.ivco, pll.ivco_value),
            (pll.lock_compare_enable, 0x08),
            (pll.capacitor, 0x36),
            (pll.resistor, 0x16),
            (pll.charge_pump, 0x06),
            (pll.decimal_start, setting.decimal),
            (pll.fraction_start_1, 0x00),
            (pll.fraction_start_2, setting.fraction_2),
            (pll.fraction_start_3, setting.fraction_3),
            (pll.common_config, pll.common_config_value),
            (pll.loop_gain_0, 0x3f),
            (pll.loop_gain_1, 0x00),
            (pll.vco_tune_map, 0x00),
            (pll.lock_compare_1, setting.lock_1),
            (pll.lock_compare_2, setting.lock_2),
            (pll.bandgap_timer, 0x0a),
            (pll.core_clock_divider, 0x14),
            (pll.vco_tune_control, 0x00),
            (pll.bias, pll.bias_on),
            (pll.core_clock_enable, 0x0f),
            (pll.vco_tune_1, 0xa0),
            (pll.vco_tune_2, 0x03),
        ];
        for (register, value) in writes {
            self.pll.write32(register, value);
        }
        if let Some((code_1, code_2)) = pll.vco_calibration {
            self.pll.write32(code_1, setting.calibration.0);
            self.pll.write32(code_2, setting.calibration.1);
        }
        self.phy.write32(LANES_0_1_CONTROL, 0x05);
        self.phy.write32(LANES_2_3_CONTROL, 0x05);
        for (register, value) in [
            (TX_BIAS, 0x03),
            (TX_CLOCK_BUFFER, 0x0f),
            (TX_SYNC_RESET, 0x03),
            (TX_EMPHASIS_ENABLE, 0x01),
            (TX_BAND, 0x04),
        ] {
            self.each_tx(register, value);
        }
        self.phy.write32(VCO_DIVIDER, setting.vco_divider);
        for value in [0x01, 0x05, 0x01, 0x09] {
            self.phy.write32(CONFIG, value);
        }
        self.pll.write32(pll.reset_state_machine, 0x20);
        if !self.poll(pll.ready, 1, keep_waiting) {
            return false;
        }
        self.phy.write32(CONFIG, 0x19);
        for (register, value) in [
            (TX_DRIVER_ENABLE, 0x1f),
            (TX_DRIVER_ENABLE, 0x04),
            (TX_POLARITY, 0x00),
            (TX_DRIVE_OFFSET, 0x10),
            (TX_RESISTOR_OFFSET_0, 0x11),
            (TX_RESISTOR_OFFSET_1, 0x11),
            (TX_POST_EMPHASIS, 0x10),
            (TX_DRIVE, 0x1f),
        ] {
            self.each_tx(register, value);
        }
        let (bias, drivers, config_1) = match lanes {
            1 => ([0x01, 0x00], [0x06, 0x07], 0x1),
            2 => ([0x03, 0x00], [0x04, 0x07], 0x3),
            _ => ([0x03, 0x03], [0x04, 0x04], 0xf),
        };
        for (index, tx) in self.tx.iter().enumerate() {
            tx.write32(TX_DRIVER_ENABLE, drivers[index]);
            tx.write32(TX_BIAS, bias[index]);
        }
        self.phy.write32(CONFIG_1, config_1);
        self.phy.write32(CONFIG, 0x18);
        self.phy.write32(CONFIG, 0x19);
        self.poll(pll.ready, 1, keep_waiting)
    }

    /// Drives every lane at `swing` and `pre_emphasis` (0 to 3 each) for link rate `rate`:
    /// whether the pair is one the PHY reaches.
    pub fn set_drive(&self, rate: u32, swing: u8, pre_emphasis: u8) -> bool {
        let high = rate > 270_000;
        let (swings, emphases) = match (self.embedded, high) {
            (true, false) => (&EDP_SWING_LOW, &EDP_EMPHASIS_LOW),
            (true, true) => (&EDP_SWING_HIGH, &EDP_EMPHASIS_HIGH),
            (false, false) => (&DP_SWING_LOW, &DP_EMPHASIS_LOW),
            (false, true) => (&DP_SWING_HIGH, &DP_EMPHASIS_HIGH),
        };
        let row = usize::from(swing.min(3));
        let column = usize::from(pre_emphasis.min(3));
        let (level, emphasis) = (swings[row][column], emphases[row][column]);
        if level == UNREACHABLE || emphasis == UNREACHABLE {
            return false;
        }
        self.each_tx(TX_LDO, u32::from(!self.embedded));
        self.each_tx(TX_DRIVE, u32::from(level));
        self.each_tx(TX_POST_EMPHASIS, u32::from(emphasis));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    fn phy(version: PllVersion, embedded: bool) -> EdpPhy<FakeRegs> {
        EdpPhy {
            phy: FakeRegs::default(),
            tx: [FakeRegs::default(), FakeRegs::default()],
            pll: FakeRegs::default(),
            version,
            embedded,
        }
    }

    #[test]
    fn hbr2_on_version_6_takes_its_own_divider_starts_and_calibration_codes() {
        let device = phy(PllVersion::Six, true);
        device.pll.script_reads(0x1d0, &[1 << 7]);
        device.pll.script_reads(0x1f8, &[1, 1]);
        assert!(device.set_link(540_000, 4, &mut || false));
        let writes = device.pll.writes();
        assert!(writes.contains(&(0x03c, 0x1)));
        assert!(writes.contains(&(0x088, 0x46)));
        assert!(writes.contains(&(0x058, 0x97)));
        assert!(device.phy.writes().contains(&(VCO_DIVIDER, 0x2)));
        assert_eq!(device.phy.writes().last(), Some(&(CONFIG, 0x19)));
        assert!(device.tx[1].writes().contains(&(TX_BIAS, 0x03)));
    }

    #[test]
    fn an_unknown_rate_or_an_unreachable_drive_is_refused() {
        let device = phy(PllVersion::Four, false);
        assert!(!device.set_link(432_000, 2, &mut || false));
        assert!(!device.set_drive(270_000, 3, 1));
        assert!(device.set_drive(810_000, 1, 1));
        assert!(device.tx[0].writes().contains(&(TX_DRIVE, 0x19)));
        assert!(device.tx[0].writes().contains(&(TX_LDO, 1)));
    }
}
