//! The high-speed USB PHYs of Qualcomm Snapdragon chips (#239): the X1E80100's eUSB2 PHY with
//! the repeater in a PMIC that turns eUSB2 into USB 2, the SC8280XP's Synopsys PHY and the
//! MSM8996's QUSB2 PHY.

use super::spmi::{PmicArbiter, SpmiError};
use crate::io::RegisterIo;

/// Which PHY it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Eusb2,
    Femto,
    Qusb2,
}

impl Model {
    /// The PHY with the device tree `compatible` string `compatible`.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"qcom,sm8550-snps-eusb2-phy" => Some(Self::Eusb2),
            b"qcom,usb-snps-hs-5nm-phy" => Some(Self::Femto),
            b"qcom,msm8996-qusb2-phy" => Some(Self::Qusb2),
            _ => None,
        }
    }
}

/// How long the PHY's block reset is held, in microseconds.
pub const RESET_US: u32 = 150;

const UTMI_CONTROL_0: usize = 0x3c;
const SLEEP_N: u32 = 1 << 0;
const UTMI_CONTROL_5: usize = 0x50;
const POWER_ON_RESET: u32 = 1 << 1;
const COMMON_0: usize = 0x54;
const COMMON_1: usize = 0x58;
const COMMON_2: usize = 0x5c;
const PHY_ENABLED: u32 = 1 << 0;
const POWERED_DOWN_SELECT: u32 = 1 << 1;
const POWERED_DOWN: u32 = 1 << 2;
const RETENTION_OFF: u32 = 1 << 3;
const REFERENCE_FREQUENCY: u32 = 0x7 << 4;
const CONTROL_1: usize = 0x60;
const VBUS_VALID: u32 = 1 << 0;
const CONTROL_2: usize = 0x64;
const SUSPEND_N: u32 = 1 << 2;
const SUSPEND_N_SELECT: u32 = 1 << 3;
const VBUS_FROM_OUTSIDE: u32 = 1 << 4;
const CONFIGURATION_0: usize = 0x94;
const COMMON_OVERRIDE: u32 = 1 << 1;

const FEMTO_PLL_TUNE: u32 = 1 << 5;
const FEMTO_VBUS_VALID_SELECT: u32 = 1 << 4;
const FEMTO_REGULATOR_BYPASS: u32 = 1 << 0;
const FEMTO_REFERENCE: usize = 0xa0;
const FEMTO_REFERENCE_SELECT: u32 = 0x3;
const FEMTO_REFERENCE_DEFAULT: u32 = 0x2;

const EUSB2_BIAS: usize = 0x58;
const EUSB2_DIVIDER_LOW: usize = 0x5c;
const EUSB2_DIVIDER_HIGH: usize = 0x60;
const EUSB2_PLL_INTEGRAL: usize = 0x68;
const EUSB2_PLL_PROPORTIONAL: usize = 0x6c;
const EUSB2_PLL_VCO: usize = 0x70;
const EUSB2_TRANSMITTER_LEVEL: usize = 0x78;
const EUSB2_TRANSMITTER_SHAPE: usize = 0x7c;
const EUSB2_BURN_IN: (usize, u32) = (0x98, 1 << 6);
const EUSB2_FREQUENCY_SELECT: (usize, u32) = (0xb8, 1 << 0);
const EUSB2_ACCESS_RESET: (usize, u32) = (0x130, 1 << 2);
const EUSB2_DIVIDER_AT_19_2_MHZ: u32 = 0x190;

const QUSB2_PLL_TEST: usize = 0x04;
const QUSB2_SINGLE_ENDED_CLOCK: u32 = 1 << 7;
const QUSB2_PLL_STATUS: usize = 0x38;
const QUSB2_PLL_LOCKED: u32 = 1 << 5;
const QUSB2_POWER_DOWN: usize = 0xb4;
const QUSB2_OFF: u32 = 1 << 0;
const QUSB2_CLAMP_AND_FREEZE: u32 = 1 << 5 | 1 << 1;
const QUSB2_SETTINGS: [(usize, u32); 10] = [
    (0x80, 0xf8),
    (0x84, 0xb3),
    (0x88, 0x83),
    (0x8c, 0xc0),
    (0x08, 0x30),
    (0x0c, 0x79),
    (0x10, 0x21),
    (0x9c, 0x14),
    (0x1c, 0x9f),
    (0x18, 0x00),
];

/// A high-speed PHY, through its registers in `regs`.
#[derive(Debug)]
pub struct Usb2Phy<R: RegisterIo> {
    pub regs: R,
    pub model: Model,
}

impl<R: RegisterIo> Usb2Phy<R> {
    fn update(&self, register: usize, mask: u32, value: u32) {
        let old = self.regs.read32(register);
        self.regs.write32(register, (old & !mask) | value);
    }

    fn set(&self, register: usize, bits: u32) {
        self.update(register, bits, bits);
    }

    fn clear(&self, register: usize, bits: u32) {
        self.update(register, bits, 0);
    }

    fn release(&self) {
        self.clear(COMMON_0, POWERED_DOWN);
        self.clear(UTMI_CONTROL_5, POWER_ON_RESET);
        self.clear(CONTROL_2, SUSPEND_N_SELECT);
        self.clear(CONFIGURATION_0, COMMON_OVERRIDE);
    }

    fn start_eusb2(&self) {
        self.set(CONFIGURATION_0, COMMON_OVERRIDE);
        self.set(UTMI_CONTROL_5, POWER_ON_RESET);
        self.set(COMMON_0, PHY_ENABLED | RETENTION_OFF);
        self.set(EUSB2_ACCESS_RESET.0, EUSB2_ACCESS_RESET.1);
        self.clear(EUSB2_BURN_IN.0, EUSB2_BURN_IN.1);
        self.set(EUSB2_FREQUENCY_SELECT.0, EUSB2_FREQUENCY_SELECT.1);
        self.clear(COMMON_0, REFERENCE_FREQUENCY);
        self.update(EUSB2_DIVIDER_LOW, 0xff, EUSB2_DIVIDER_AT_19_2_MHZ & 0xff);
        self.update(EUSB2_DIVIDER_HIGH, 0xff, EUSB2_DIVIDER_AT_19_2_MHZ >> 8);
        self.clear(EUSB2_BIAS, 0x7f << 1);
        self.update(EUSB2_PLL_INTEGRAL, 0xff, 0x8 << 2 | 0x1);
        self.update(EUSB2_PLL_PROPORTIONAL, 0x3 << 6 | 0x1f, 0x1 << 6 | 0x10);
        self.clear(EUSB2_PLL_VCO, 0x7);
        self.set(CONTROL_2, VBUS_FROM_OUTSIDE);
        self.update(EUSB2_TRANSMITTER_SHAPE, 0x7f, 0x2 << 5 | 0x1 << 3);
        self.update(EUSB2_TRANSMITTER_LEVEL, 0x3 << 6 | 0x7 << 3, 0x3 << 3);
        self.set(CONTROL_2, SUSPEND_N_SELECT | SUSPEND_N);
        self.set(UTMI_CONTROL_0, SLEEP_N);
        self.set(COMMON_0, POWERED_DOWN_SELECT);
        self.release();
    }

    fn start_femto(&self) {
        self.set(CONFIGURATION_0, COMMON_OVERRIDE);
        self.set(UTMI_CONTROL_5, POWER_ON_RESET);
        self.clear(COMMON_0, REFERENCE_FREQUENCY);
        self.set(COMMON_1, FEMTO_PLL_TUNE);
        self.update(
            FEMTO_REFERENCE,
            FEMTO_REFERENCE_SELECT,
            FEMTO_REFERENCE_DEFAULT,
        );
        self.set(COMMON_1, FEMTO_VBUS_VALID_SELECT);
        self.set(CONTROL_1, VBUS_VALID);
        self.set(COMMON_2, FEMTO_REGULATOR_BYPASS);
        self.set(CONTROL_2, SUSPEND_N_SELECT | SUSPEND_N);
        self.set(UTMI_CONTROL_0, SLEEP_N);
        self.release();
    }

    fn start_qusb2(&self, pause: &mut dyn FnMut(u32)) -> bool {
        self.set(QUSB2_POWER_DOWN, QUSB2_CLAMP_AND_FREEZE | QUSB2_OFF);
        let test = self.regs.read32(QUSB2_PLL_TEST);
        for (register, value) in QUSB2_SETTINGS {
            self.regs.write32(register, value);
        }
        self.clear(QUSB2_POWER_DOWN, QUSB2_OFF);
        pause(150);
        self.regs
            .write32(QUSB2_PLL_TEST, test | QUSB2_SINGLE_ENDED_CLOCK);
        let _ = self.regs.read32(QUSB2_PLL_TEST);
        pause(100);
        self.regs.read32(QUSB2_PLL_STATUS) & QUSB2_PLL_LOCKED != 0
    }

    /// Starts the PHY, whose supplies, clocks and reset the caller saw to: whether its PLL
    /// locked, where it says so. `pause` waits the microseconds it is given.
    pub fn start(&self, pause: &mut dyn FnMut(u32)) -> bool {
        match self.model {
            Model::Eusb2 => self.start_eusb2(),
            Model::Femto => self.start_femto(),
            Model::Qusb2 => return self.start_qusb2(pause),
        }
        true
    }
}

/// The device tree `compatible` strings of the eUSB2 repeaters, with their USB 2 transmitter's
/// current and pre-emphasis.
pub const REPEATER_COMPATIBLE: [(&[u8], u8, u8); 2] = [
    (b"qcom,smb2360-eusb2-repeater", 0x5, 0x2),
    (b"qcom,pm8550b-eusb2-repeater", 0x8, 0x5),
];

const REPEATER_STATUS: u16 = 0x08;
const REPEATER_OK: u8 = 1 << 7;
const REPEATER_ENABLE: u16 = 0x46;
const REPEATER_ENABLED: u8 = 1 << 7;
const REPEATER_TUNING: u16 = 0x50;
const REPEATER_TUNINGS: usize = 12;
const TUNE_CURRENT: usize = 1;
const TUNE_DISCONNECT: usize = 3;
const TUNE_SQUELCH: usize = 4;
const TUNE_PRE_EMPHASIS: usize = 7;
const SQUELCH: u8 = 0x3;
const REPEATER_CLOCK_FORCED: u16 = 0xe8;
const REPEATER_CLOCK_VALUE: u16 = 0xed;
const REPEATER_CLOCK: u8 = 1 << 6;

/// The eUSB2 repeater at `base` of PMIC slave `slave`, and what the device tree tunes of it:
/// its transmitter's current and pre-emphasis and its disconnect threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Repeater {
    pub slave: u8,
    pub base: u16,
    pub current: u8,
    pub pre_emphasis: u8,
    pub disconnect: u8,
}

impl Repeater {
    /// Switches the repeater on through `arbiter` and tunes it, for a host or a device:
    /// whether it says it runs.
    pub fn start<R: RegisterIo>(
        &self,
        arbiter: &PmicArbiter<R>,
        as_host: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<bool, SpmiError> {
        let mut write = |register: u16, value: u8| {
            arbiter.write(self.slave, self.base + register, &[value], keep_waiting)
        };
        write(REPEATER_ENABLE, REPEATER_ENABLED)?;
        let mut tuning = [0u8; REPEATER_TUNINGS];
        tuning[TUNE_CURRENT] = self.current;
        tuning[TUNE_DISCONNECT] = self.disconnect;
        tuning[TUNE_SQUELCH] = SQUELCH;
        tuning[TUNE_PRE_EMPHASIS] = self.pre_emphasis;
        for (register, value) in (REPEATER_TUNING..).zip(tuning) {
            write(register, value)?;
        }
        let clock = if as_host { REPEATER_CLOCK } else { 0 };
        write(REPEATER_CLOCK_FORCED, clock)?;
        write(REPEATER_CLOCK_VALUE, clock)?;
        loop {
            let mut status = [0u8];
            arbiter.read(
                self.slave,
                self.base + REPEATER_STATUS,
                &mut status,
                keep_waiting,
            )?;
            if status[0] & REPEATER_OK != 0 {
                return Ok(true);
            }
            if !keep_waiting() {
                return Ok(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn the_eusb2_phy_leaves_reset_last_with_its_pll_at_19_2_mhz() {
        let phy = Usb2Phy {
            regs: FakeRegs::default(),
            model: Model::Eusb2,
        };
        assert!(phy.start(&mut |_| ()));
        let writes = phy.regs.writes();
        assert!(writes.contains(&(EUSB2_DIVIDER_LOW, 0x90)));
        assert!(writes.contains(&(EUSB2_DIVIDER_HIGH, 0x1)));
        let into_reset = writes
            .iter()
            .position(|write| *write == (UTMI_CONTROL_5, POWER_ON_RESET));
        let out_of_reset = writes
            .iter()
            .rposition(|write| *write == (UTMI_CONTROL_5, 0));
        assert!(into_reset < out_of_reset);
        assert_eq!(writes.last(), Some(&(CONFIGURATION_0, 0)));
    }

    #[test]
    fn a_qusb2_phy_whose_pll_does_not_lock_fails() {
        let phy = Usb2Phy {
            regs: FakeRegs::default(),
            model: Model::Qusb2,
        };
        phy.regs
            .script_reads(QUSB2_PLL_STATUS, &[0, QUSB2_PLL_LOCKED]);
        assert!(!phy.start(&mut |_| ()));
        assert!(phy.start(&mut |_| ()));
        assert!(
            phy.regs
                .writes()
                .contains(&(QUSB2_PLL_TEST, QUSB2_SINGLE_ENDED_CLOCK))
        );
    }

    #[test]
    fn the_femto_phy_takes_the_boards_reference_clock() {
        let phy = Usb2Phy {
            regs: FakeRegs::default(),
            model: Model::Femto,
        };
        assert!(phy.start(&mut |_| ()));
        assert!(
            phy.regs
                .writes()
                .contains(&(FEMTO_REFERENCE, FEMTO_REFERENCE_DEFAULT))
        );
    }
}
