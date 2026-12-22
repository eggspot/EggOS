//! The clocks Allwinner's HDMI output needs on the H3, H5 and A64 (#197): the video PLL, set
//! from the 24 MHz crystal to a whole multiple of the pixel clock (the A64's second one, as its
//! panel runs from the first, #236), and the TV TCON's and the
//! HDMI transmitter's clocks divided down from it to the pixel clock; their bus gates and
//! resets; the display engine's clock; and, in the display engine's own clock block, each
//! mixer's gates and reset.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the clock units this driver knows.
pub const COMPATIBLE: [&[u8]; 3] = [
    b"allwinner,sun8i-h3-ccu",
    b"allwinner,sun50i-h5-ccu",
    b"allwinner,sun50i-a64-ccu",
];

/// The device tree `compatible` strings of the display engine's clock blocks.
pub const DISPLAY_ENGINE_COMPATIBLE: [&[u8]; 3] = [
    b"allwinner,sun8i-h3-de2-clk",
    b"allwinner,sun50i-h5-de2-clk",
    b"allwinner,sun50i-a64-de2-clk",
];

const CRYSTAL_HZ: u64 = 24_000_000;
const PLL_LOWEST_HZ: u64 = 192_000_000;
const PLL_HIGHEST_HZ: u64 = 912_000_000;
const LARGEST_FACTOR: u32 = 128;
const LARGEST_DIVIDER: u32 = 16;
const TOLERANCE_PER_MILLE: u64 = 5;

const VIDEO_PLL: usize = 0x010;
const SECOND_VIDEO_PLL: usize = 0x030;
const FROM_SECOND_VIDEO_PLL: u32 = 1 << 24;
const PLL_ENABLED: u32 = 1 << 31;
const PLL_LOCKED: u32 = 1 << 28;
const PLL_INTEGER_MODE: u32 = 1 << 24;
const BUS_GATES: usize = 0x064;
const BUS_RESETS: usize = 0x2c4;
const TCON0_BUS: u32 = 1 << 3;
const TCON1_BUS: u32 = 1 << 4;
const HDMI_PHY_RESET: u32 = 1 << 10;
const HDMI_RESET: u32 = 1 << 11;
const HDMI_BUS: u32 = 1 << 11;
const DISPLAY_ENGINE_BUS: u32 = 1 << 12;
const H3_TCON_CLOCK: usize = 0x118;
const A64_TCON1_CLOCK: usize = 0x11c;
const DISPLAY_ENGINE_CLOCK: usize = 0x104;
const DISPLAY_ENGINE_FROM_PERIPH0_2X_BY_3: u32 = 2;
const HDMI_CLOCK: usize = 0x150;
const HDMI_DDC_CLOCK: usize = 0x154;
const CLOCK_ENABLED: u32 = 1 << 31;

const MIXER_CLOCKS: usize = 0x00;
const MIXER_BUS_CLOCKS: usize = 0x04;
const MIXER_RESETS: usize = 0x08;
const MIXER_DIVIDERS: usize = 0x0c;
const WRITE_BACK_RESET: u32 = 1 << 2;

/// Which chip's clock unit: the TV TCON is the H3's and H5's first TCON, the A64's second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    H3,
    A64,
}

impl Chip {
    /// The chip of a clock unit's `compatible` string.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"allwinner,sun8i-h3-ccu" | b"allwinner,sun50i-h5-ccu" => Some(Self::H3),
            b"allwinner,sun50i-a64-ccu" => Some(Self::A64),
            _ => None,
        }
    }
}

/// The video PLL's factor and divider, and the divider that takes it down to the pixel clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoPll {
    pub factor: u32,
    pub divider: u32,
    pub pixel_divider: u32,
}

impl VideoPll {
    /// The PLL's rate in hertz.
    pub fn hz(&self) -> u64 {
        CRYSTAL_HZ * u64::from(self.factor) / u64::from(self.divider)
    }
}

/// The video PLL setting closest to `pixel_hz` times a whole divider, within half a percent.
pub fn video_pll(pixel_hz: u64) -> Option<VideoPll> {
    let mut best: Option<(u64, VideoPll)> = None;
    for pixel_divider in 1..=LARGEST_DIVIDER {
        let target = pixel_hz * u64::from(pixel_divider);
        if !(PLL_LOWEST_HZ..=PLL_HIGHEST_HZ).contains(&target) {
            continue;
        }
        for divider in 1..=LARGEST_DIVIDER {
            let factor = (target * u64::from(divider) + CRYSTAL_HZ / 2) / CRYSTAL_HZ;
            if factor == 0 || factor > u64::from(LARGEST_FACTOR) {
                continue;
            }
            let setting = VideoPll {
                factor: factor as u32,
                divider,
                pixel_divider,
            };
            let error = setting.hz().abs_diff(target) / u64::from(pixel_divider);
            if best.is_none_or(|(least, _)| error < least) {
                best = Some((error, setting));
            }
        }
    }
    let (error, setting) = best?;
    (error * 1000 <= pixel_hz * TOLERANCE_PER_MILLE).then_some(setting)
}

/// One clock unit, through its registers in `regs`.
#[derive(Debug)]
pub struct Ccu<R: RegisterIo> {
    regs: R,
    chip: Chip,
}

impl<R: RegisterIo> Ccu<R> {
    pub const fn new(regs: R, chip: Chip) -> Self {
        Self { regs, chip }
    }

    fn set_bits(&self, register: usize, bits: u32) {
        self.regs
            .write32(register, self.regs.read32(register) | bits);
    }

    fn tv_tcon(&self) -> (usize, u32) {
        match self.chip {
            Chip::H3 => (H3_TCON_CLOCK, TCON0_BUS),
            Chip::A64 => (A64_TCON1_CLOCK, TCON1_BUS),
        }
    }

    /// Whether HDMI is clocked from the chip's second video PLL, leaving the first to a panel.
    pub fn hdmi_takes_second_pll(&self) -> bool {
        self.chip == Chip::A64
    }

    fn hdmi_pll(&self) -> usize {
        match self.hdmi_takes_second_pll() {
            true => SECOND_VIDEO_PLL,
            false => VIDEO_PLL,
        }
    }

    /// Turns on the display engine's clock (from the peripheral PLL, when the firmware left
    /// it off), its bus gate and its reset line.
    pub fn ungate_display_engine(&self) {
        if self.regs.read32(DISPLAY_ENGINE_CLOCK) & CLOCK_ENABLED == 0 {
            self.regs.write32(
                DISPLAY_ENGINE_CLOCK,
                CLOCK_ENABLED | DISPLAY_ENGINE_FROM_PERIPH0_2X_BY_3,
            );
        }
        self.set_bits(BUS_RESETS, DISPLAY_ENGINE_BUS);
        self.set_bits(BUS_GATES, DISPLAY_ENGINE_BUS);
    }

    /// Turns on the HDMI transmitter's and its PHY's bus gate, resets and DDC clock, so the
    /// screen's EDID can be read.
    pub fn ungate_hdmi(&self) {
        self.set_bits(BUS_RESETS, HDMI_PHY_RESET | HDMI_RESET);
        self.set_bits(BUS_GATES, HDMI_BUS);
        self.regs.write32(HDMI_DDC_CLOCK, CLOCK_ENABLED);
    }

    /// Sets the video PLL that clocks HDMI to `setting`: whether it locked before
    /// `keep_waiting` gave up.
    pub fn set_video_pll(
        &self,
        setting: &VideoPll,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        self.regs.write32(
            self.hdmi_pll(),
            PLL_ENABLED | PLL_INTEGER_MODE | (setting.factor - 1) << 8 | (setting.divider - 1),
        );
        loop {
            if self.regs.read32(self.hdmi_pll()) & PLL_LOCKED != 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Feeds the TV TCON and the HDMI transmitter the video PLL divided by `pixel_divider`, and
    /// opens the TCON's bus gate and reset.
    pub fn feed_tcon_and_hdmi(&self, pixel_divider: u32) {
        let (clock, bus) = self.tv_tcon();
        let source = match self.hdmi_takes_second_pll() {
            true => FROM_SECOND_VIDEO_PLL,
            false => 0,
        };
        let divided = CLOCK_ENABLED | source | (pixel_divider - 1);
        self.regs.write32(clock, divided);
        self.regs.write32(HDMI_CLOCK, divided);
        self.set_bits(BUS_RESETS, bus);
        self.set_bits(BUS_GATES, bus);
    }
}

/// The display engine's own clock block, through its registers in `regs`.
#[derive(Debug)]
pub struct DisplayEngineClocks<R: RegisterIo> {
    pub regs: R,
}

impl<R: RegisterIo> DisplayEngineClocks<R> {
    /// Turns on mixer `index`'s clock (at the display engine's rate), bus gate and reset.
    pub fn ungate_mixer(&self, index: usize) {
        let bit = 1u32 << index;
        let dividers = self.regs.read32(MIXER_DIVIDERS) & !(0xf << (index * 4));
        self.regs.write32(MIXER_DIVIDERS, dividers);
        let resets = match index {
            0 => bit,
            _ => bit | WRITE_BACK_RESET,
        };
        for (register, bits) in [
            (MIXER_RESETS, resets),
            (MIXER_BUS_CLOCKS, bit),
            (MIXER_CLOCKS, bit),
        ] {
            self.regs
                .write32(register, self.regs.read32(register) | bits);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn the_video_pll_reaches_each_common_pixel_clock_through_a_whole_divider() {
        for pixel_hz in [25_175_000u64, 74_250_000, 148_500_000, 297_000_000] {
            let setting = video_pll(pixel_hz).unwrap();
            assert!((PLL_LOWEST_HZ..=PLL_HIGHEST_HZ).contains(&setting.hz()));
            let reached = setting.hz() / u64::from(setting.pixel_divider);
            assert!(reached.abs_diff(pixel_hz) * 200 <= pixel_hz);
        }
        assert_eq!(video_pll(297_000_000).unwrap().hz(), 297_000_000);
        assert_eq!(video_pll(1_000_000_000), None);
    }

    #[test]
    fn a_locked_video_pll_runs_in_integer_mode_and_the_tv_tcon_follows_the_chip() {
        let regs = FakeRegs::default();
        regs.script_reads(SECOND_VIDEO_PLL, &[PLL_LOCKED]);
        let ccu = Ccu::new(regs, Chip::A64);
        let setting = VideoPll {
            factor: 99,
            divider: 8,
            pixel_divider: 2,
        };
        assert!(ccu.set_video_pll(&setting, &mut || false));
        ccu.feed_tcon_and_hdmi(2);
        let writes = ccu.regs.writes();
        assert_eq!(
            writes[0],
            (
                SECOND_VIDEO_PLL,
                PLL_ENABLED | PLL_INTEGER_MODE | 98 << 8 | 7
            )
        );
        let divided = CLOCK_ENABLED | FROM_SECOND_VIDEO_PLL | 1;
        assert!(writes.contains(&(A64_TCON1_CLOCK, divided)));
        assert!(writes.contains(&(HDMI_CLOCK, divided)));
    }
}
