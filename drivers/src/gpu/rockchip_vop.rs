//! Rockchip's VOP (D548), the RK3399's display controllers beside its Arm Mali-T860: window 0,
//! which the firmware lit, taken over at its mode. A flip writes the window's frame address and
//! `REG_CFG_DONE`, which the VOP applies at the next frame start; the raw frame-start interrupt
//! bit, cleared at the flip, says when that happened. A VOP the firmware left dark, or a mode
//! of the screen's own choosing, is set here too (#197): the output encoder chosen with its
//! sync polarities, the timings counted from the start of sync, window 0 sized and placed; and
//! window 3 (the little VOP's window 2) shows the cursor over it by the cursor's own alpha.
//! Fields are from the RK3399 TRM's VOP chapter, read alongside Linux's
//! `drivers/gpu/drm/rockchip/rockchip_vop_reg.c`.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the RK3399's two VOPs.
pub const COMPATIBLE: [&[u8]; 2] = [b"rockchip,rk3399-vop-big", b"rockchip,rk3399-vop-lit"];

const CONFIG_DONE: usize = 0x0000;
const WINDOW_CONTROL: usize = 0x0030;
const WINDOW_ENABLED: u32 = 1 << 0;
const WINDOW_FORMAT_SHIFT: u32 = 1;
const WINDOW_FORMAT_MASK: u32 = 0x7;
const FORMAT_ARGB8888: u32 = 0;
const WINDOW_VIRTUAL_WIDTH: usize = 0x003c;
const VIRTUAL_WIDTH_MASK: u32 = 0x3fff;
const WINDOW_ADDRESS: usize = 0x0040;
const WINDOW_ACTIVE_SIZE: usize = 0x0048;
const SIZE_MASK: u32 = 0x1fff;
const INTERRUPT_CLEAR: usize = 0x0284;
const INTERRUPT_RAW_STATUS: usize = 0x028c;
const FRAME_START: u32 = 1 << 0;
const WRITE_MASK_SHIFT: u32 = 16;
const BYTES_PER_PIXEL: u32 = 4;
const SYSTEM_CONTROL: usize = 0x0008;
const DISPLAY_CONTROL_0: usize = 0x0010;
const DISPLAY_CONTROL_1: usize = 0x0014;
const STANDBY: u32 = 1 << 22;
const OUTPUTS_SHIFT: u32 = 11;
const OUTPUTS_MASK: u32 = 0x1f << OUTPUTS_SHIFT;
const OUT_MODE_MASK: u32 = 0xf;
const OUT_MODE_RGB888: u32 = 0;
const HTOTAL_HSYNC_END: usize = 0x0188;
const HACTIVE_START_END: usize = 0x018c;
const VTOTAL_VSYNC_END: usize = 0x0190;
const VACTIVE_START_END: usize = 0x0194;
const POST_HACTIVE: usize = 0x0170;
const POST_VACTIVE: usize = 0x0174;
const WINDOW_DISPLAY_INFO: usize = 0x004c;
const WINDOW_DISPLAY_START: usize = 0x0050;
const WINDOW_SOURCE_ALPHA: usize = 0x0060;
const HALF_MASK: u32 = 0x1fff;
const CURSOR_WINDOW_BIG: usize = 0x0100;
const CURSOR_WINDOW_LITTLE: usize = 0x00b0;
const CURSOR_CONTROL: usize = 0x00;
const CURSOR_STRIDE: usize = 0x08;
const CURSOR_ADDRESS: usize = 0x10;
const CURSOR_DISPLAY_INFO: usize = 0x14;
const CURSOR_DISPLAY_START: usize = 0x18;
const CURSOR_SOURCE_ALPHA: usize = 0x2c;
const CURSOR_DESTINATION_ALPHA: usize = 0x3c;
const CURSOR_GATE: u32 = 1 << 0;
const CURSOR_ENABLED: u32 = 1 << 4;
const PER_PIXEL_STRAIGHT_ALPHA: u32 = 1 | 1 << 1 | 1 << 3 | 1 << 5 | 1 << 6;
const BEHIND_INVERSE_ALPHA: u32 = 3 << 6;

/// Which encoder a VOP's picture goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    DisplayPort,
    Hdmi,
    Edp,
    Mipi,
}

impl Output {
    fn enable_bit(self) -> u32 {
        1 << match self {
            Self::DisplayPort => 11,
            Self::Hdmi => 13,
            Self::Edp => 14,
            Self::Mipi => 15,
        }
    }

    fn polarity_shift(self) -> u32 {
        match self {
            Self::DisplayPort => 16,
            Self::Hdmi => 20,
            Self::Edp => 24,
            Self::Mipi => 28,
        }
    }
}

/// Where a VOP's timing registers put the active picture: its first pixel's column and row
/// within each line and frame, counted from the start of sync.
fn active_starts(timing: &crate::edid::Timing) -> (u32, u32) {
    let horizontal = timing.horizontal_blank - timing.horizontal_sync_offset;
    let vertical = timing.vertical_blank - timing.vertical_sync_offset;
    (horizontal, vertical)
}

/// What the firmware left window 0 showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitWindow {
    pub address: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

/// One VOP, through its registers in `regs`.
#[derive(Debug)]
pub struct Vop<R: RegisterIo> {
    regs: R,
    cursor: usize,
}

impl<R: RegisterIo> Vop<R> {
    pub const fn new(regs: R) -> Self {
        Self {
            regs,
            cursor: CURSOR_WINDOW_BIG,
        }
    }

    /// The VOP of device-tree `compatible` string `compatible`: the little VOP has no window 3,
    /// so its cursor is window 2.
    pub fn for_compatible(regs: R, compatible: &[u8]) -> Self {
        let cursor = match compatible == COMPATIBLE[1] {
            true => CURSOR_WINDOW_LITTLE,
            false => CURSOR_WINDOW_BIG,
        };
        Self { regs, cursor }
    }

    /// Window 0 as the firmware lit it: enabled, 32 bits a pixel; `None` otherwise.
    pub fn lit_window(&self) -> Option<LitWindow> {
        let control = self.regs.read32(WINDOW_CONTROL);
        let format = control >> WINDOW_FORMAT_SHIFT & WINDOW_FORMAT_MASK;
        if control & WINDOW_ENABLED == 0 || format != FORMAT_ARGB8888 {
            return None;
        }
        let size = self.regs.read32(WINDOW_ACTIVE_SIZE);
        let words = self.regs.read32(WINDOW_VIRTUAL_WIDTH) & VIRTUAL_WIDTH_MASK;
        let address = u64::from(self.regs.read32(WINDOW_ADDRESS));
        (address != 0).then_some(LitWindow {
            address,
            width: (size & SIZE_MASK) + 1,
            height: (size >> 16 & SIZE_MASK) + 1,
            stride: words * BYTES_PER_PIXEL,
        })
    }

    /// The output the firmware lit, when one is on.
    pub fn lit_output(&self) -> Option<Output> {
        let system = self.regs.read32(SYSTEM_CONTROL);
        [Output::DisplayPort, Output::Hdmi, Output::Edp, Output::Mipi]
            .into_iter()
            .find(|output| system & output.enable_bit() != 0)
    }

    /// Shows the frame at `address` (below 4 GiB) from the next frame start.
    pub fn flip(&self, address: u64) {
        self.regs.write32(
            INTERRUPT_CLEAR,
            FRAME_START << WRITE_MASK_SHIFT | FRAME_START,
        );
        self.regs.write32(WINDOW_ADDRESS, address as u32);
        self.regs.write32(CONFIG_DONE, 1);
    }

    /// Whether a frame started since the last flip, so the VOP shows what it named.
    pub fn flipped(&self) -> bool {
        self.regs.read32(INTERRUPT_RAW_STATUS) & FRAME_START != 0
    }

    /// Lights window 0 with the frame at `address` (below 4 GiB), rows `stride` bytes apart, at
    /// `timing` on `output` (D548, #197): the output enabled with its sync polarities, the
    /// pixels sent as 8-bit RGB, the timings written, the window sized and placed, the VOP out
    /// of standby, all taken at the next frame. The display clock is the caller's to set.
    pub fn set_mode(
        &self,
        timing: &crate::edid::Timing,
        output: Output,
        address: u64,
        stride: u32,
    ) {
        let (h_start, v_start) = active_starts(timing);
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let pair = |high: u32, low: u32| (high & HALF_MASK) << 16 | low & HALF_MASK;
        let system = self.regs.read32(SYSTEM_CONTROL) & !(OUTPUTS_MASK | STANDBY);
        self.regs
            .write32(SYSTEM_CONTROL, system | output.enable_bit());
        let display = self.regs.read32(DISPLAY_CONTROL_0) & !OUT_MODE_MASK;
        self.regs
            .write32(DISPLAY_CONTROL_0, display | OUT_MODE_RGB888);
        let polarity = u32::from(timing.horizontal_sync_positive)
            | u32::from(timing.vertical_sync_positive) << 1;
        let clock_rising = u32::from(output != Output::DisplayPort);
        let shift = output.polarity_shift();
        let pins = self.regs.read32(DISPLAY_CONTROL_1) & !(0xf << shift);
        self.regs.write32(
            DISPLAY_CONTROL_1,
            pins | (polarity | clock_rising << 3) << shift,
        );
        let horizontal = pair(h_start, h_start + timing.width);
        let vertical = pair(v_start, v_start + timing.height);
        self.regs.write32(
            HTOTAL_HSYNC_END,
            pair(h_total, timing.horizontal_sync_width),
        );
        self.regs.write32(HACTIVE_START_END, horizontal);
        self.regs.write32(POST_HACTIVE, horizontal);
        self.regs.write32(
            VTOTAL_VSYNC_END,
            pair(v_total, timing.vertical_sync_width),
        );
        self.regs.write32(VACTIVE_START_END, vertical);
        self.regs.write32(POST_VACTIVE, vertical);
        let size = pair(timing.height - 1, timing.width - 1);
        self.regs
            .write32(WINDOW_VIRTUAL_WIDTH, stride / BYTES_PER_PIXEL);
        self.regs.write32(WINDOW_ADDRESS, address as u32);
        self.regs.write32(WINDOW_ACTIVE_SIZE, size);
        self.regs.write32(WINDOW_DISPLAY_INFO, size);
        self.regs
            .write32(WINDOW_DISPLAY_START, pair(v_start, h_start));
        self.regs.write32(WINDOW_SOURCE_ALPHA, 0);
        self.regs.write32(
            WINDOW_CONTROL,
            WINDOW_ENABLED | FORMAT_ARGB8888 << WINDOW_FORMAT_SHIFT,
        );
        self.regs.write32(CONFIG_DONE, 1);
    }

    /// Shows the `size` by `size` ARGB image at `address` (below 4 GiB) as the cursor, its top
    /// left at (`x`, `y`) of the picture, over window 0 by its own alpha (#197).
    pub fn show_cursor(&self, address: u64, size: u32, x: i32, y: i32) {
        let at = |register: usize| self.cursor + register;
        self.regs.write32(at(CURSOR_STRIDE), size);
        self.regs.write32(at(CURSOR_ADDRESS), address as u32);
        let extent = (size - 1) << 16 | (size - 1);
        self.regs.write32(at(CURSOR_DISPLAY_INFO), extent);
        self.regs
            .write32(at(CURSOR_SOURCE_ALPHA), PER_PIXEL_STRAIGHT_ALPHA);
        self.regs
            .write32(at(CURSOR_DESTINATION_ALPHA), BEHIND_INVERSE_ALPHA);
        self.place_cursor(x, y);
        self.regs
            .write32(at(CURSOR_CONTROL), CURSOR_GATE | CURSOR_ENABLED);
        self.regs.write32(CONFIG_DONE, 1);
    }

    fn place_cursor(&self, x: i32, y: i32) {
        let h_start = self.regs.read32(HACTIVE_START_END) >> 16 & HALF_MASK;
        let v_start = self.regs.read32(VACTIVE_START_END) >> 16 & HALF_MASK;
        let column = (h_start as i32 + x.max(0)) as u32 & HALF_MASK;
        let row = (v_start as i32 + y.max(0)) as u32 & HALF_MASK;
        self.regs
            .write32(self.cursor + CURSOR_DISPLAY_START, row << 16 | column);
    }

    /// Moves the cursor's top left to (`x`, `y`) of the picture from the next frame.
    pub fn move_cursor(&self, x: i32, y: i32) {
        self.place_cursor(x, y);
        self.regs.write32(CONFIG_DONE, 1);
    }

    /// Hides the cursor from the next frame.
    pub fn hide_cursor(&self) {
        self.regs.write32(self.cursor + CURSOR_CONTROL, 0);
        self.regs.write32(CONFIG_DONE, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn the_lit_window_is_read_and_a_flip_names_the_new_frame() {
        let regs = FakeRegs::default();
        regs.script_reads(WINDOW_CONTROL, &[1]);
        regs.script_reads(WINDOW_ACTIVE_SIZE, &[1079 << 16 | 1919]);
        regs.script_reads(WINDOW_VIRTUAL_WIDTH, &[1920]);
        regs.script_reads(WINDOW_ADDRESS, &[0x3e00_0000]);
        let vop = Vop::new(regs);
        let lit = vop.lit_window().unwrap();
        assert_eq!(
            lit,
            LitWindow {
                address: 0x3e00_0000,
                width: 1920,
                height: 1080,
                stride: 7680,
            }
        );
        vop.flip(0x3f00_0000);
        assert_eq!(
            vop.regs.writes(),
            vec![(0x284, 1 << 16 | 1), (0x40, 0x3f00_0000), (0, 1)]
        );
    }

    #[test]
    fn a_window_in_another_format_is_not_taken() {
        let regs = FakeRegs::default();
        regs.script_reads(WINDOW_CONTROL, &[1 | 1 << 1]);
        assert_eq!(Vop::new(regs).lit_window(), None);
    }

    #[test]
    fn a_mode_writes_its_timings_from_the_start_of_sync() {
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
        let vop = Vop::new(FakeRegs::default());
        vop.set_mode(&timing, Output::Hdmi, 0x3e00_0000, 7680);
        let writes = vop.regs.writes();
        assert!(writes.contains(&(SYSTEM_CONTROL, 1 << 13)));
        assert!(writes.contains(&(DISPLAY_CONTROL_1, 0xb << 20)));
        assert!(writes.contains(&(HTOTAL_HSYNC_END, 2200 << 16 | 44)));
        assert!(writes.contains(&(HACTIVE_START_END, 192 << 16 | 2112)));
        assert!(writes.contains(&(VACTIVE_START_END, 41 << 16 | 1121)));
        assert!(writes.contains(&(WINDOW_DISPLAY_START, 41 << 16 | 192)));
        assert_eq!(writes.last(), Some(&(CONFIG_DONE, 1)));
    }

    #[test]
    fn the_little_vop_s_cursor_is_its_window_2() {
        let vop = Vop::for_compatible(FakeRegs::default(), COMPATIBLE[1]);
        vop.show_cursor(0x3f00_0000, 64, 10, 20);
        let writes = vop.regs.writes();
        assert!(writes.contains(&(CURSOR_WINDOW_LITTLE + CURSOR_ADDRESS, 0x3f00_0000)));
        assert!(writes.contains(&(CURSOR_WINDOW_LITTLE + CURSOR_DISPLAY_START, 20 << 16 | 10)));
    }
}
