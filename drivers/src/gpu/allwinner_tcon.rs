//! Allwinner's TV timing controller on the H3, H5 and A64 (#197): its second channel turns
//! the mixer's frames into the HDMI transmitter's video timing. Its output size, totals,
//! porches and sync widths are set from the screen's timing; the vertical total counts
//! fields, twice the frame's lines on a progressive mode.

use crate::io::RegisterIo;

/// The device tree `compatible` string every TV TCON of these chips carries.
pub const COMPATIBLE: &[u8] = b"allwinner,sun8i-a83t-tcon-tv";

const GLOBAL_CONTROL: usize = 0x00;
const TCON_ENABLED: u32 = 1 << 31;
const PINS_TO_CHANNEL_1: u32 = 1 << 0;
const CHANNEL_1_CONTROL: usize = 0x90;
const CHANNEL_ENABLED: u32 = 1 << 31;
const LARGEST_START_DELAY: u32 = 30;
const START_DELAY_SHIFT: u32 = 4;
const INPUT_SIZE: usize = 0x94;
const SCALED_SIZE: usize = 0x98;
const OUTPUT_SIZE: usize = 0x9c;
const HORIZONTAL: usize = 0xa0;
const VERTICAL: usize = 0xa4;
const SYNC_WIDTHS: usize = 0xa8;
const POLARITY: usize = 0xf0;
const POLARITY_ALWAYS_SET: u32 = 1 << 26;
const HSYNC_POSITIVE: u32 = 1 << 25;
const VSYNC_POSITIVE: u32 = 1 << 24;
const SIZE_MASK: u32 = 0xfff;
const TOTAL_MASK: u32 = 0x1fff;
const SYNC_MASK: u32 = 0x3ff;

/// One TV TCON, through its registers in `regs`.
#[derive(Debug)]
pub struct Tcon<R: RegisterIo> {
    regs: R,
}

impl<R: RegisterIo> Tcon<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    /// Stops sending frames.
    pub fn stop(&self) {
        self.regs.write32(CHANNEL_1_CONTROL, 0);
        self.regs.write32(GLOBAL_CONTROL, 0);
    }

    /// Sends the mixer's frames out at `timing`, progressive, from the next frame.
    pub fn set_mode(&self, timing: &crate::edid::Timing) {
        let size = ((timing.width - 1) & SIZE_MASK) << 16 | ((timing.height - 1) & SIZE_MASK);
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let h_back = timing.horizontal_blank - timing.horizontal_sync_offset;
        let v_back = timing.vertical_blank - timing.vertical_sync_offset;
        let delay = timing
            .vertical_blank
            .saturating_sub(2)
            .min(LARGEST_START_DELAY);
        self.regs.write32(
            CHANNEL_1_CONTROL,
            CHANNEL_ENABLED | delay << START_DELAY_SHIFT,
        );
        for register in [INPUT_SIZE, SCALED_SIZE, OUTPUT_SIZE] {
            self.regs.write32(register, size);
        }
        self.regs.write32(
            HORIZONTAL,
            ((h_total - 1) & TOTAL_MASK) << 16 | ((h_back - 1) & SIZE_MASK),
        );
        self.regs.write32(
            VERTICAL,
            ((v_total * 2) & TOTAL_MASK) << 16 | ((v_back - 1) & SIZE_MASK),
        );
        self.regs.write32(
            SYNC_WIDTHS,
            ((timing.horizontal_sync_width - 1) & SYNC_MASK) << 16
                | ((timing.vertical_sync_width - 1) & SYNC_MASK),
        );
        let mut polarity = POLARITY_ALWAYS_SET;
        if timing.horizontal_sync_positive {
            polarity |= HSYNC_POSITIVE;
        }
        if timing.vertical_sync_positive {
            polarity |= VSYNC_POSITIVE;
        }
        self.regs.write32(POLARITY, polarity);
        self.regs
            .write32(GLOBAL_CONTROL, TCON_ENABLED | PINS_TO_CHANNEL_1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn full_hd_sets_the_totals_porches_and_doubled_field_count() {
        let timing = crate::edid::Timing {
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
            vertical_sync_positive: true,
        };
        let tcon = Tcon::new(FakeRegs::default());
        tcon.set_mode(&timing);
        let writes = tcon.regs.writes();
        assert!(writes.contains(&(CHANNEL_1_CONTROL, CHANNEL_ENABLED | 30 << 4)));
        assert!(writes.contains(&(OUTPUT_SIZE, 1919 << 16 | 1079)));
        assert!(writes.contains(&(HORIZONTAL, 2199 << 16 | 191)));
        assert!(writes.contains(&(VERTICAL, 2250 << 16 | 40)));
        assert!(writes.contains(&(SYNC_WIDTHS, 43 << 16 | 4)));
        assert_eq!(
            writes.last(),
            Some(&(GLOBAL_CONTROL, TCON_ENABLED | PINS_TO_CHANNEL_1))
        );
    }
}
