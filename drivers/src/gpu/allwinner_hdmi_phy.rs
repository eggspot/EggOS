//! The HDMI PHY of Allwinner's H3, H5 and A64 (#197), beside their DesignWare HDMI
//! transmitter. Powering it up unlocks its registers, brings up its bias, LDO and clock in
//! order, calibrates its termination resistors and lets the DDC lines through; setting a mode
//! clocks its PLL from the video PLL through its own predivider, lets the PLL settle, reads the
//! PLL's band back and then drives the TMDS lanes with the strength the pixel clock's band
//! needs.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the PHYs this driver knows.
pub const COMPATIBLE: [&[u8]; 2] = [
    b"allwinner,sun8i-h3-hdmi-phy",
    b"allwinner,sun50i-a64-hdmi-phy",
];

/// The fastest pixel clock the PHY carries, in kHz.
pub const FASTEST_KHZ: u32 = 297_000;

const DEBUG_CONTROL: usize = 0x00;
const HSYNC_NEGATIVE: u32 = 1 << 8;
const VSYNC_NEGATIVE: u32 = 1 << 9;
const POLARITY_MASK: u32 = 0xff << 8;
const READ_ENABLE: usize = 0x10;
const READ_ENABLE_KEY: u32 = 0x5452_4545;
const UNSCRAMBLE: usize = 0x14;
const UNSCRAMBLE_KEY: u32 = 0x4249_4e47;

const ANALOG_1: usize = 0x20;
const CALIBRATION_SWITCH: u32 = 1 << 28;
const LANES_STRONG: u32 = 1 << 24 | 0xf << 20;
const RESISTOR_CALIBRATION: u32 = 1 << 19;
const CALIBRATION_LOGIC: u32 = 1 << 18;
const TMDS_CLOCK_SOURCE: u32 = 1 << 17;
const TMDS_CLOCK: u32 = 1 << 16;
const TRANSMITTERS: u32 = 0xf << 12;
const BIAS_CLOCK_LANE: u32 = 1 << 11;
const BIAS_DATA_LANES: u32 = 0x7 << 8;
const SERIALIZER_CLOCK_LANE: u32 = 1 << 7;
const SERIALIZER_DATA_LANES: u32 = 0x7 << 4;
const CLOCK: u32 = 1 << 3;
const LDO: u32 = 1 << 2;
const VOLTAGE_BIAS: u32 = 1 << 1;
const BIAS: u32 = 1 << 0;

const ANALOG_2: usize = 0x24;
const ANALOG_2_BASE: u32 = 1 << 31 | 1 << 22 | 1 << 21 | 1 << 17 | 1 << 13;
const BIG_SWING: u32 = 1 << 16 | 1 << 15;
const SLEW_SHIFT: u32 = 10;

const ANALOG_3: usize = 0x28;
const WIRE_STRENGTH: u32 = 0x3e0 << 18;
const CLOCK_AMPLITUDE_SHIFT: u32 = 14;
const AMPLITUDE_SHIFT: u32 = 7;
const EMPHASIS_SHIFT: u32 = 4;
const DDC_LINES: u32 = 1 << 2 | 1 << 0;

const PLL_1: usize = 0x2c;
const PLL_OUTPUT_DIVIDERS: u32 = 1 << 31 | 1 << 30;
const PLL_1_BASE: u32 =
    1 << 29 | 1 << 28 | 7 << 22 | 1 << 20 | 1 << 19 | 1 << 18 | 2 << 13 | 63 << 7 | 1 << 6;
const CLOCK_FROM_SECOND_PLL: u32 = 1 << 26;
const HIGH_VOLTAGE_3V3: u32 = 1 << 27;
const CLOCK_FROM_SECOND_PLL: u32 = 1 << 26;
const PLL_ENABLED: u32 = 1 << 25;
const BAND_MASK: u32 = 0x3f;

const PLL_2: usize = 0x30;
const PLL_2_BASE: u32 = 1 << 31 | 1 << 19 | 1 << 9;
const VCO_SHIFT: u32 = 12;
const STEP_SHIFT: u32 = 6;

const PLL_3: usize = 0x34;
const SERIAL_OUT_HALVED: u32 = 1 << 0;
const STATUS: usize = 0x38;
const CALIBRATED: u32 = 1 << 7;
const CALIBRATION_MASK: u32 = 0x3f;
const PLL_BAND_SHIFT: u32 = 11;
const CEC: usize = 0x3c;

const PLL_SETTLE_MICROSECONDS: u32 = 10_000;
const BAND_SETTLE_MICROSECONDS: u32 = 100_000;
const LARGEST_PREDIVIDER: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Band {
    up_to_khz: u32,
    low_voltage: bool,
    vco: u32,
    step: u32,
    big_swing: bool,
    slew: u32,
    clock_amplitude: u32,
    amplitude: u32,
    emphasis: u32,
    band_offset: u32,
}

const BANDS: [Band; 4] = [
    Band {
        up_to_khz: 27_000,
        low_voltage: true,
        vco: 4,
        step: 4,
        big_swing: false,
        slew: 4,
        clock_amplitude: 3,
        amplitude: 5,
        emphasis: 0,
        band_offset: 0,
    },
    Band {
        up_to_khz: 74_250,
        low_voltage: true,
        vco: 4,
        step: 5,
        big_swing: false,
        slew: 4,
        clock_amplitude: 5,
        amplitude: 7,
        emphasis: 0,
        band_offset: 0,
    },
    Band {
        up_to_khz: 148_500,
        low_voltage: true,
        vco: 4,
        step: 6,
        big_swing: true,
        slew: 2,
        clock_amplitude: 7,
        amplitude: 9,
        emphasis: 0,
        band_offset: 0,
    },
    Band {
        up_to_khz: FASTEST_KHZ,
        low_voltage: false,
        vco: 6,
        step: 7,
        big_swing: true,
        slew: 4,
        clock_amplitude: 9,
        amplitude: 13,
        emphasis: 3,
        band_offset: 2,
    },
];

fn band(pixel_khz: u32) -> Option<Band> {
    BANDS
        .iter()
        .copied()
        .find(|band| pixel_khz <= band.up_to_khz)
}

/// Why the PHY did not come up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhyError {
    /// Its termination resistors never finished calibrating.
    NotCalibrated,
    /// The pixel clock is beyond its bands, or the predivider beyond its reach.
    OutOfReach,
}

/// One PHY, through its registers in `regs`, with its resistors' calibration once powered.
#[derive(Debug)]
pub struct HdmiPhy<R: RegisterIo> {
    regs: R,
    calibration: Option<u32>,
}

impl<R: RegisterIo> HdmiPhy<R> {
    pub const fn new(regs: R) -> Self {
        Self {
            regs,
            calibration: None,
        }
    }

    fn set_bits(&self, register: usize, bits: u32) {
        self.regs
            .write32(register, self.regs.read32(register) | bits);
    }

    /// Powers the PHY up and calibrates it, once: the DDC lines work from then on. `pause`
    /// waits the microseconds it is given.
    pub fn power_up(
        &mut self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), PhyError> {
        if self.calibration.is_some() {
            return Ok(());
        }
        self.regs.write32(READ_ENABLE, READ_ENABLE_KEY);
        self.regs.write32(UNSCRAMBLE, UNSCRAMBLE_KEY);
        self.regs.write32(ANALOG_1, 0);
        let steps: [(u32, u32); 7] = [
            (BIAS, 5),
            (TMDS_CLOCK | VOLTAGE_BIAS, 20),
            (LDO, 5),
            (CLOCK, 100),
            (RESISTOR_CALIBRATION, 200),
            (CALIBRATION_LOGIC, 0),
            (SERIALIZER_DATA_LANES, 0),
        ];
        for (bits, settle) in steps {
            self.set_bits(ANALOG_1, bits);
            if settle != 0 {
                pause(settle);
            }
        }
        loop {
            if self.regs.read32(STATUS) & CALIBRATED != 0 {
                break;
            }
            if !keep_waiting() {
                return Err(PhyError::NotCalibrated);
            }
            core::hint::spin_loop();
        }
        self.set_bits(ANALOG_1, SERIALIZER_CLOCK_LANE);
        self.set_bits(ANALOG_1, BIAS_DATA_LANES | BIAS_CLOCK_LANE);
        self.set_bits(ANALOG_3, DDC_LINES);
        self.regs
            .write32(PLL_1, self.regs.read32(PLL_1) & !CLOCK_FROM_SECOND_PLL);
        self.regs.write32(CEC, 0);
        self.calibration = Some((self.regs.read32(STATUS) & CALIBRATION_MASK) >> 2);
        Ok(())
    }

    /// Clocks the PHY at `timing`'s pixel clock from a video PLL (the chip's second one when
    /// `second_pll`) `predivider` times faster, with the sync polarities of `timing`, and drives
    /// its lanes. `pause` waits the microseconds it is given.
    pub fn set_mode(
        &self,
        timing: &crate::edid::Timing,
        (predivider, second_pll): (u32, bool),
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), PhyError> {
        let band = band(timing.clock_khz).ok_or(PhyError::OutOfReach)?;
        if !(1..=LARGEST_PREDIVIDER).contains(&predivider) {
            return Err(PhyError::OutOfReach);
        }
        let calibration = self.calibration.ok_or(PhyError::NotCalibrated)?;
        let mut polarity = 0;
        if !timing.horizontal_sync_positive {
            polarity |= HSYNC_NEGATIVE;
        }
        if !timing.vertical_sync_positive {
            polarity |= VSYNC_NEGATIVE;
        }
        let debug = self.regs.read32(DEBUG_CONTROL) & !POLARITY_MASK;
        self.regs.write32(DEBUG_CONTROL, debug | polarity);

        let mut pll_1 = PLL_1_BASE;
        if band.low_voltage {
            pll_1 |= HIGH_VOLTAGE_3V3;
        }
        if second_pll {
            pll_1 |= CLOCK_FROM_SECOND_PLL;
        }
        let pll_2 = PLL_2_BASE | band.vco << VCO_SHIFT | band.step << STEP_SHIFT | (predivider - 1);
        let mut analog_1 = LANES_STRONG
            | RESISTOR_CALIBRATION
            | CALIBRATION_LOGIC
            | TMDS_CLOCK_SOURCE
            | TMDS_CLOCK
            | TRANSMITTERS
            | BIAS_CLOCK_LANE
            | BIAS_DATA_LANES
            | SERIALIZER_CLOCK_LANE
            | SERIALIZER_DATA_LANES
            | CLOCK
            | LDO
            | VOLTAGE_BIAS
            | BIAS;
        let mut analog_2 = ANALOG_2_BASE | band.slew << SLEW_SHIFT;
        if band.big_swing {
            analog_2 |= BIG_SWING;
        } else {
            analog_1 |= CALIBRATION_SWITCH;
            analog_2 |= calibration;
        }
        let analog_3 = WIRE_STRENGTH
            | DDC_LINES
            | band.clock_amplitude << CLOCK_AMPLITUDE_SHIFT
            | band.amplitude << AMPLITUDE_SHIFT
            | band.emphasis << EMPHASIS_SHIFT;

        self.regs
            .write32(ANALOG_1, self.regs.read32(ANALOG_1) & !TRANSMITTERS);
        self.regs.write32(PLL_1, pll_1);
        self.regs.write32(PLL_2, pll_2);
        pause(PLL_SETTLE_MICROSECONDS);
        self.regs.write32(PLL_3, SERIAL_OUT_HALVED);
        self.set_bits(PLL_1, PLL_ENABLED);
        pause(BAND_SETTLE_MICROSECONDS);
        let measured = self.regs.read32(STATUS) >> PLL_BAND_SHIFT & BAND_MASK;
        let pll_band = (measured + band.band_offset).min(BAND_MASK);
        let pll_1 = self.regs.read32(PLL_1) & !BAND_MASK;
        self.regs
            .write32(PLL_1, pll_1 | PLL_OUTPUT_DIVIDERS | pll_band);
        pause(BAND_SETTLE_MICROSECONDS);
        self.regs.write32(ANALOG_1, analog_1);
        self.regs.write32(ANALOG_2, analog_2);
        self.regs.write32(ANALOG_3, analog_3);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    fn full_hd() -> crate::edid::Timing {
        crate::edid::Timing {
            clock_khz: 148_500,
            width: 1920,
            height: 1080,
            horizontal_blank: 280,
            vertical_blank: 45,
            horizontal_sync_offset: 88,
            horizontal_sync_width: 44,
            vertical_sync_offset: 4,
            vertical_sync_width: 5,
            horizontal_sync_positive: true,
            vertical_sync_positive: false,
        }
    }

    #[test]
    fn each_pixel_clock_takes_the_first_band_that_reaches_it() {
        assert_eq!(band(25_175).unwrap().step, 4);
        assert_eq!(band(74_250).unwrap().step, 5);
        assert_eq!(band(148_500).unwrap().step, 6);
        assert_eq!(band(297_000).unwrap().band_offset, 2);
        assert_eq!(band(297_001), None);
    }

    #[test]
    fn a_mode_needs_the_calibration_and_reads_the_pll_band_back() {
        let regs = FakeRegs::default();
        regs.script_reads(STATUS, &[CALIBRATED, 0x12, 9 << PLL_BAND_SHIFT]);
        let mut phy = HdmiPhy::new(regs);
        assert_eq!(
            phy.set_mode(&full_hd(), (2, false), &mut |_| {}),
            Err(PhyError::NotCalibrated)
        );
        phy.power_up(&mut || false, &mut |_| {}).unwrap();
        assert_eq!(phy.calibration, Some(4));
        phy.set_mode(&full_hd(), (2, false), &mut |_| {}).unwrap();
        let writes = phy.regs.writes();
        assert!(writes.contains(&(DEBUG_CONTROL, VSYNC_NEGATIVE)));
        assert!(writes.contains(&(PLL_2, PLL_2_BASE | 4 << 12 | 6 << 6 | 1)));
        assert!(writes.iter().any(|&(register, value)| {
            register == PLL_1 && value & BAND_MASK == 9 && value & PLL_OUTPUT_DIVIDERS != 0
        }));
        assert_eq!(writes.last().unwrap().0, ANALOG_3);
    }
}
