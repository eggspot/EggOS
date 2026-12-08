//! The Samsung HDPTX combo PHY in front of the RK3588's HDMI transmitters (#223), in TMDS mode.
//! Its registers are byte-wide, four bytes apart, in four groups (common, sideband, lane top,
//! lanes). Powering it up takes it out of its APB reset, programs its common block for its
//! ring-oscillator PLL (ROPLL) at half the TMDS bit rate, from the rate's known settings or,
//! for other rates, from a PMS divider search with a sigma-delta fraction, brings the PLL up
//! through its init and common resets and its GRF enables, then programs and releases its
//! lanes and waits for the PHY to report ready and locked. The register sequences and the known
//! rates' settings are the hardware's values; the PLL's output then clocks the VOP2's video
//! port through the CRU.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the PHY.
pub const COMPATIBLE: &[u8] = b"rockchip,rk3588-hdptx-phy";

/// The device tree `compatible` string of the PHY's GRF.
pub const GRF_COMPATIBLE: &[u8] = b"rockchip,rk3588-hdptxphy-grf";

/// The highest TMDS character rate the PHY carries without FRL, in kHz.
pub const FASTEST_KHZ: u32 = 594_000;

const GRF_CONTROL: usize = 0x00;
const PLL_ENABLED: u32 = 1 << 7;
const BIAS_ENABLED: u32 = 1 << 6;
const BANDGAP_ENABLED: u32 = 1 << 5;
const GRF_STATUS: usize = 0x80;
const PLL_LOCKED: u32 = 1 << 3;
const CLOCK_READY: u32 = 1 << 2;
const PHY_READY: u32 = 1 << 1;
const HIGH_RATE_KHZ: u32 = 340_000;

const PLL_DIVIDER: u16 = 0x0051;
const PLL_DIVIDER_AFC: u16 = 0x0055;
const PLL_PRE_DIVIDERS: u16 = 0x0059;
const PLL_POST_DIVIDER: u16 = 0x005a;
const SIGMA_DELTA_ENABLE: u16 = 0x005e;
const SIGMA_DELTA_ON: u8 = 1 << 6;
const SIGMA_DELTA_DENOMINATOR: u16 = 0x0060;
const SIGMA_DELTA_SIGN: u16 = 0x0064;
const NEGATIVE: u8 = 1 << 3;
const SIGMA_DELTA_NUMERATOR: u16 = 0x0065;
const CORRECTION: u16 = 0x0069;
const CORRECTION_NUMERATOR: u16 = 0x006c;
const CORRECTION_DENOMINATOR: u16 = 0x0070;
const CLOCK_GENERATOR: u16 = 0x0086;
const CLOCK_GENERATOR_ON: u8 = 1 << 0;
const LANE_TOP: u16 = 0x0200;
const LANE_TOP_LANES: u16 = 0x0206;
const LANE_TOP_ENABLES: u16 = 0x0207;

const REFERENCE_KHZ: u32 = 24_000;
const CORRECTION_COUNTER: u32 = 8;
const DIGIT_LIMIT: u64 = 0x7f;
const DENOMINATOR_LIMIT: u64 = 0xff;

const KNOWN_RATES: [(u32, u8, u8, u8, u8, u8, bool, u8, bool, u8, u8, u8, u8); 20] = [
    (5_940_000, 124, 124, 1, 1, 0, true, 62, true, 16, 5, 0, 1),
    (3_712_500, 155, 155, 1, 1, 1, true, 62, true, 16, 5, 0, 1),
    (2_970_000, 124, 124, 1, 1, 1, true, 62, true, 16, 5, 0, 1),
    (1_620_000, 135, 135, 1, 1, 3, false, 4, false, 3, 5, 5, 16),
    (1_856_250, 155, 155, 1, 1, 3, true, 62, true, 16, 5, 0, 1),
    (1_540_000, 193, 193, 1, 1, 5, true, 193, true, 32, 2, 1, 1),
    (1_485_000, 123, 123, 1, 1, 3, true, 4, false, 3, 5, 5, 16),
    (1_462_500, 122, 122, 1, 1, 3, true, 244, true, 16, 2, 1, 1),
    (1_190_000, 149, 149, 1, 1, 5, true, 149, true, 16, 2, 1, 1),
    (1_065_000, 89, 89, 1, 1, 3, true, 89, true, 16, 1, 0, 1),
    (1_080_000, 135, 135, 1, 1, 5, false, 9, false, 5, 0, 20, 24),
    (855_000, 214, 214, 1, 1, 11, true, 214, true, 16, 2, 1, 1),
    (835_000, 105, 105, 1, 1, 5, true, 42, true, 16, 1, 0, 1),
    (928_125, 155, 155, 1, 1, 7, true, 62, true, 16, 5, 0, 1),
    (742_500, 124, 124, 1, 1, 7, true, 62, true, 16, 5, 0, 1),
    (650_000, 162, 162, 1, 1, 11, true, 54, false, 16, 4, 1, 1),
    (337_500, 112, 112, 1, 1, 15, true, 2, false, 1, 5, 1, 1),
    (400_000, 100, 100, 1, 1, 11, false, 9, false, 5, 0, 20, 24),
    (270_000, 90, 90, 1, 1, 15, false, 9, false, 5, 0, 20, 24),
    (251_750, 84, 84, 1, 1, 15, true, 168, true, 16, 4, 1, 1),
];

const COMMON_COMMON: [(u16, u8); 89] = [
    (0x0009, 0x0c),
    (0x000a, 0x83),
    (0x000b, 0x06),
    (0x000c, 0x20),
    (0x000d, 0xb8),
    (0x000e, 0x0f),
    (0x000f, 0x0f),
    (0x0010, 0x04),
    (0x0011, 0x00),
    (0x0012, 0x26),
    (0x0013, 0x22),
    (0x0014, 0x24),
    (0x0015, 0x77),
    (0x0016, 0x08),
    (0x0017, 0x00),
    (0x0018, 0x04),
    (0x0019, 0x48),
    (0x001a, 0x01),
    (0x001b, 0x00),
    (0x001c, 0x01),
    (0x001d, 0x64),
    (0x001f, 0x00),
    (0x0026, 0x53),
    (0x0029, 0x01),
    (0x0030, 0x00),
    (0x0031, 0x20),
    (0x0032, 0x30),
    (0x0033, 0x0b),
    (0x0034, 0x23),
    (0x0035, 0x00),
    (0x0038, 0x00),
    (0x0039, 0x00),
    (0x003a, 0x00),
    (0x003b, 0x00),
    (0x003c, 0x80),
    (0x003e, 0x0c),
    (0x003f, 0x83),
    (0x0040, 0x06),
    (0x0041, 0x20),
    (0x0042, 0xb8),
    (0x0043, 0x00),
    (0x0044, 0x46),
    (0x0045, 0x24),
    (0x0046, 0xff),
    (0x0047, 0x00),
    (0x0048, 0x44),
    (0x0049, 0xfa),
    (0x004a, 0x08),
    (0x004b, 0x00),
    (0x004c, 0x01),
    (0x004d, 0x64),
    (0x004e, 0x14),
    (0x004f, 0x00),
    (0x0050, 0x00),
    (0x005d, 0x0c),
    (0x005f, 0x01),
    (0x006b, 0x04),
    (0x0073, 0x30),
    (0x0074, 0x00),
    (0x0075, 0x20),
    (0x0076, 0x30),
    (0x0077, 0x08),
    (0x0078, 0x0c),
    (0x0079, 0x00),
    (0x007b, 0x00),
    (0x007c, 0x00),
    (0x007d, 0x00),
    (0x007e, 0x00),
    (0x007f, 0x00),
    (0x0080, 0x00),
    (0x0081, 0x09),
    (0x0082, 0x04),
    (0x0083, 0x24),
    (0x0084, 0x20),
    (0x0085, 0x03),
    (0x0086, 0x01),
    (0x0087, 0x0c),
    (0x008a, 0x55),
    (0x008b, 0x25),
    (0x008c, 0x2c),
    (0x008d, 0x22),
    (0x008e, 0x14),
    (0x008f, 0x20),
    (0x0090, 0x00),
    (0x0091, 0x00),
    (0x0092, 0x00),
    (0x0093, 0x00),
    (0x009a, 0x11),
    (0x009b, 0x10),
];

const TMDS_COMMON: [(u16, u8); 37] = [
    (0x0008, 0x00),
    (0x0011, 0x01),
    (0x0017, 0x20),
    (0x001e, 0x14),
    (0x0020, 0x00),
    (0x0021, 0x00),
    (0x0022, 0x11),
    (0x0023, 0x00),
    (0x0024, 0x00),
    (0x0025, 0x53),
    (0x0026, 0x00),
    (0x0027, 0x00),
    (0x0028, 0x01),
    (0x002a, 0x00),
    (0x002b, 0x00),
    (0x002c, 0x00),
    (0x002d, 0x00),
    (0x002e, 0x04),
    (0x002f, 0x00),
    (0x0030, 0x20),
    (0x0031, 0x30),
    (0x0032, 0x0b),
    (0x0033, 0x23),
    (0x0034, 0x00),
    (0x003d, 0x40),
    (0x0042, 0x78),
    (0x004e, 0x34),
    (0x005c, 0x25),
    (0x005e, 0x4f),
    (0x0074, 0x04),
    (0x0081, 0x01),
    (0x0087, 0x04),
    (0x0089, 0x00),
    (0x0095, 0x00),
    (0x0097, 0x02),
    (0x0099, 0x04),
    (0x009b, 0x00),
];

const COMMON_SIDEBAND: [(u16, u8); 4] = [
    (0x0114, 0x00),
    (0x0115, 0x00),
    (0x0116, 0x00),
    (0x0117, 0x00),
];

const TMDS_LANE_TOP_HIGH_RATE: [(u16, u8); 5] = [
    (0x0201, 0x00),
    (0x0202, 0x00),
    (0x0203, 0x0f),
    (0x0204, 0xff),
    (0x0205, 0xff),
];

const TMDS_LANE_TOP_LOW_RATE: [(u16, u8); 5] = [
    (0x0201, 0x07),
    (0x0202, 0xc1),
    (0x0203, 0xf0),
    (0x0204, 0x7c),
    (0x0205, 0x1f),
];

const COMMON_LANES: [(u16, u8); 52] = [
    (0x0303, 0x0c),
    (0x0307, 0x20),
    (0x030a, 0x17),
    (0x030b, 0x77),
    (0x030c, 0x77),
    (0x030d, 0x77),
    (0x030e, 0x38),
    (0x0310, 0x03),
    (0x0311, 0x0f),
    (0x0316, 0x02),
    (0x031b, 0x01),
    (0x031f, 0x15),
    (0x0320, 0xa0),
    (0x0403, 0x0c),
    (0x0407, 0x20),
    (0x040a, 0x17),
    (0x040b, 0x77),
    (0x040c, 0x77),
    (0x040d, 0x77),
    (0x040e, 0x38),
    (0x0410, 0x03),
    (0x0411, 0x0f),
    (0x0416, 0x02),
    (0x041b, 0x01),
    (0x041f, 0x15),
    (0x0420, 0xa0),
    (0x0503, 0x0c),
    (0x0507, 0x20),
    (0x050a, 0x17),
    (0x050b, 0x77),
    (0x050c, 0x77),
    (0x050d, 0x77),
    (0x050e, 0x38),
    (0x0510, 0x03),
    (0x0511, 0x0f),
    (0x0516, 0x02),
    (0x051b, 0x01),
    (0x051f, 0x15),
    (0x0520, 0xa0),
    (0x0603, 0x0c),
    (0x0607, 0x20),
    (0x060a, 0x17),
    (0x060b, 0x77),
    (0x060c, 0x77),
    (0x060d, 0x77),
    (0x060e, 0x38),
    (0x0610, 0x03),
    (0x0611, 0x0f),
    (0x0616, 0x02),
    (0x061b, 0x01),
    (0x061f, 0x15),
    (0x0620, 0xa0),
];

const TMDS_LANES: [(u16, u8); 20] = [
    (0x0312, 0x00),
    (0x031e, 0x00),
    (0x0412, 0x00),
    (0x041e, 0x00),
    (0x0512, 0x00),
    (0x051e, 0x00),
    (0x0612, 0x00),
    (0x061e, 0x08),
    (0x0303, 0x2f),
    (0x0403, 0x2f),
    (0x0503, 0x2f),
    (0x0603, 0x2f),
    (0x0305, 0x03),
    (0x0405, 0x03),
    (0x0505, 0x03),
    (0x0605, 0x03),
    (0x0306, 0x1c),
    (0x0406, 0x1c),
    (0x0506, 0x1c),
    (0x0606, 0x1c),
];

/// A reset line of the PHY, held in the CRU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdptxReset {
    Apb,
    Init,
    Common,
    Lanes,
}

/// The ROPLL's settings for one TMDS rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ropll {
    pub divider: u8,
    pub divider_afc: u8,
    pub pre_divider: u8,
    pub reference_divider: u8,
    pub post_divider: u8,
    pub sigma_delta: bool,
    pub denominator: u8,
    pub negative: bool,
    pub numerator: u8,
    pub correction: u8,
    pub correction_numerator: u8,
    pub correction_denominator: u8,
}

fn best_fraction(
    value: u64,
    divisor: u64,
    most_numerator: u64,
    most_denominator: u64,
) -> (u64, u64) {
    let (mut previous, mut current) = ((0u64, 1u64), (1u64, 0u64));
    let (mut value, mut divisor) = (value, divisor);
    while divisor != 0 {
        let whole = value / divisor;
        let next = (
            whole * current.0 + previous.0,
            whole * current.1 + previous.1,
        );
        if next.0 > most_numerator || next.1 > most_denominator {
            break;
        }
        previous = current;
        current = next;
        (value, divisor) = (divisor, value - whole * divisor);
    }
    match current.1 {
        0 => (0, 1),
        _ => current,
    }
}

fn computed_ropll(rate: u32) -> Option<Ropll> {
    let half = rate / 2;
    for post_divider in (1..=16u32).rev() {
        if post_divider % 2 == 1 && post_divider != 1 {
            continue;
        }
        let vco = half * post_divider;
        if !(2_000_000..=4_000_000).contains(&vco) {
            continue;
        }
        let divider = vco.div_ceil(REFERENCE_KHZ);
        if !(20..=255).contains(&divider) {
            continue;
        }
        let mut setting = Ropll {
            divider: divider as u8,
            divider_afc: divider as u8,
            pre_divider: 1,
            reference_divider: 1,
            post_divider: (post_divider - 1) as u8,
            sigma_delta: false,
            denominator: 0,
            negative: false,
            numerator: 0,
            correction: 0,
            correction_numerator: 0,
            correction_denominator: 0,
        };
        let excess = REFERENCE_KHZ * divider - vco;
        if excess != 0 {
            let reference = REFERENCE_KHZ * divider;
            let Some(correction_clock) = (264_000..=750_000)
                .step_by(REFERENCE_KHZ as usize)
                .find(|&clock: &u32| clock * CORRECTION_COUNTER > reference)
            else {
                continue;
            };
            let (numerator, denominator) = best_fraction(
                u64::from(excess),
                u64::from(correction_clock / 16),
                DIGIT_LIMIT,
                DENOMINATOR_LIMIT,
            );
            let (correction_numerator, correction_denominator) = best_fraction(
                u64::from(correction_clock * CORRECTION_COUNTER - reference),
                u64::from(correction_clock),
                DIGIT_LIMIT,
                DENOMINATOR_LIMIT,
            );
            setting.sigma_delta = numerator > 0;
            setting.denominator = denominator as u8;
            setting.negative = true;
            setting.numerator = numerator as u8;
            setting.correction = (CORRECTION_COUNTER - 3) as u8;
            setting.correction_numerator = correction_numerator as u8;
            setting.correction_denominator = correction_denominator as u8;
        }
        return Some(setting);
    }
    None
}

/// The ROPLL settings for a TMDS character rate of `tmds_khz`: the hardware's own for the
/// rates it lists, computed for the others.
pub fn ropll_for(tmds_khz: u32) -> Option<Ropll> {
    let rate = tmds_khz * 10;
    KNOWN_RATES
        .iter()
        .find(|row| row.0 == rate)
        .map(|&row| Ropll {
            divider: row.1,
            divider_afc: row.2,
            pre_divider: row.3,
            reference_divider: row.4,
            post_divider: row.5,
            sigma_delta: row.6,
            denominator: row.7,
            negative: row.8,
            numerator: row.9,
            correction: row.10,
            correction_numerator: row.11,
            correction_denominator: row.12,
        })
        .or_else(|| computed_ropll(rate))
}

/// The PHY's registers and its GRF.
#[derive(Debug)]
pub struct HdptxPhy<R: RegisterIo> {
    pub regs: R,
    pub grf: R,
}

impl<R: RegisterIo> HdptxPhy<R> {
    fn write(&self, register: u16, value: u8) {
        self.regs
            .write32(usize::from(register) * 4, u32::from(value));
    }

    fn update(&self, register: u16, mask: u8, value: u8) {
        let at = usize::from(register) * 4;
        let kept = self.regs.read32(at) & !u32::from(mask);
        self.regs
            .write32(at, kept | u32::from(value & mask));
    }

    fn write_all(&self, sequence: &[(u16, u8)]) {
        for &(register, value) in sequence {
            self.write(register, value);
        }
    }

    fn wait_status(&self, bits: u32, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        loop {
            if self.grf.read32(GRF_STATUS) & bits == bits {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Brings the PHY up in TMDS mode at `tmds_khz`: whether the PLL's clock and then the
    /// PHY came ready and locked before `keep_waiting` gave up. `reset` holds (true) or
    /// releases (false) one of the PHY's resets; `pause` waits the microseconds it is given.
    pub fn power_up(
        &self,
        tmds_khz: u32,
        reset: &mut dyn FnMut(HdptxReset, bool),
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        let Some(setting) = ropll_for(tmds_khz) else {
            return false;
        };
        let analog = BIAS_ENABLED | BANDGAP_ENABLED;
        reset(HdptxReset::Apb, true);
        pause(20);
        reset(HdptxReset::Apb, false);
        for line in [HdptxReset::Lanes, HdptxReset::Common, HdptxReset::Init] {
            reset(line, true);
        }
        self.grf
            .write32(GRF_CONTROL, (PLL_ENABLED | analog) << 16);
        self.write_all(&COMMON_COMMON);
        self.write_all(&TMDS_COMMON);
        self.write(PLL_DIVIDER, setting.divider);
        self.write(PLL_DIVIDER_AFC, setting.divider_afc);
        self.write(
            PLL_PRE_DIVIDERS,
            setting.pre_divider << 4 | setting.reference_divider,
        );
        self.write(PLL_POST_DIVIDER, setting.post_divider << 4);
        let sigma_delta = match setting.sigma_delta {
            true => SIGMA_DELTA_ON,
            false => 0,
        };
        self.update(SIGMA_DELTA_ENABLE, SIGMA_DELTA_ON, sigma_delta);
        if !setting.sigma_delta {
            self.update(SIGMA_DELTA_ENABLE, 0xf, 0);
        }
        let sign = match setting.negative {
            true => NEGATIVE,
            false => 0,
        };
        self.update(SIGMA_DELTA_SIGN, NEGATIVE, sign);
        self.write(SIGMA_DELTA_DENOMINATOR, setting.denominator);
        self.write(SIGMA_DELTA_NUMERATOR, setting.numerator);
        self.update(CORRECTION, 0x7, setting.correction);
        self.write(CORRECTION_NUMERATOR, setting.correction_numerator);
        self.write(CORRECTION_DENOMINATOR, setting.correction_denominator);
        self.update(CLOCK_GENERATOR, 0xf0, setting.post_divider << 4);
        self.update(CLOCK_GENERATOR, CLOCK_GENERATOR_ON, CLOCK_GENERATOR_ON);
        self.grf
            .write32(GRF_CONTROL, analog << 16 | analog);
        pause(10);
        reset(HdptxReset::Init, false);
        pause(10);
        self.grf
            .write32(GRF_CONTROL, PLL_ENABLED << 16 | PLL_ENABLED);
        pause(10);
        reset(HdptxReset::Common, false);
        if !self.wait_status(CLOCK_READY, keep_waiting) {
            return false;
        }
        self.write_all(&COMMON_SIDEBAND);
        self.write(LANE_TOP, 0x06);
        match tmds_khz >= HIGH_RATE_KHZ {
            true => self.write_all(&TMDS_LANE_TOP_HIGH_RATE),
            false => self.write_all(&TMDS_LANE_TOP_LOW_RATE),
        }
        self.write(LANE_TOP_LANES, 0x07);
        self.write(LANE_TOP_ENABLES, 0x0f);
        self.write_all(&COMMON_LANES);
        self.write_all(&TMDS_LANES);
        reset(HdptxReset::Lanes, false);
        self.grf
            .write32(GRF_CONTROL, analog << 16 | analog);
        self.wait_status(PHY_READY | PLL_LOCKED, keep_waiting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn full_hd_takes_the_listed_settings_and_other_rates_are_computed() {
        let listed = ropll_for(148_500).unwrap();
        assert_eq!((listed.divider, listed.post_divider), (0x7b, 3));
        let computed = ropll_for(65_000).unwrap();
        let vco = 650_000 / 2 * (u32::from(computed.post_divider) + 1);
        assert!((2_000_000..=4_000_000).contains(&vco));
        assert!(u32::from(computed.divider) * REFERENCE_KHZ >= vco);
        assert!(ropll_for(10_000).is_none());
    }

    #[test]
    fn power_up_releases_the_resets_in_order_and_waits_for_lock() {
        let phy = HdptxPhy {
            regs: FakeRegs::default(),
            grf: FakeRegs::default(),
        };
        phy.grf
            .script_reads(GRF_STATUS, &[CLOCK_READY, PHY_READY | PLL_LOCKED]);
        let mut resets = Vec::new();
        let up = phy.power_up(
            148_500,
            &mut |line, held| resets.push((line, held)),
            &mut || false,
            &mut |_| {},
        );
        assert!(up);
        assert_eq!(resets.first(), Some(&(HdptxReset::Apb, true)));
        assert_eq!(resets.last(), Some(&(HdptxReset::Lanes, false)));
        assert!(phy.regs.writes().contains(&(0x0051 * 4, 0x7b)));
    }
}
