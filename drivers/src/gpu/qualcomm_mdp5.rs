//! Qualcomm's MDP5 (D549), the display processor of the Snapdragon 400 to 820 generation beside
//! their Adreno GPUs: the source pipe the bootloader lit, taken over at its mode. Its registers
//! are counted from the `qcom,mdp5` node's base, whose first word is the hardware revision; from
//! revision 1.5 the control paths and pipes moved further out. A flip writes the pipe's frame
//! address and flushes the pipe, its layer mixer and the control path through control path 0's
//! `CTL_FLUSH`, whose bits clear once the next frame took them.
//!
//! On the wide layout the processor is also set to a screen's own mode on an interface (#198):
//! RGB pipe 0 at the base stage of layer mixer 0, control path 0 joining them to the interface,
//! and the interface's timing generator at the screen's timing. A mode wider than one layer
//! mixer reaches splits the frame in two: RGB pipe 1 shows the right half through layer mixer 1,
//! its right-hand pair, and the control path packs both halves side by side.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the display processor's node.
pub const COMPATIBLE: &[u8] = b"qcom,mdp5";

const HARDWARE_REVISION: usize = 0x0;
const MAJOR_SHIFT: u32 = 28;
const MINOR_SHIFT: u32 = 16;
const MINOR_MASK: u32 = 0xfff;
const FIRST_WIDE_LAYOUT_MINOR: u32 = 5;
const WIDE_MIXER_MINORS: [u32; 3] = [7, 8, 11];
const NARROW_MIXER_WIDTH: u32 = 2048;
const WIDE_MIXER_WIDTH: u32 = 2560;

const INTERFACE_SELECT: usize = 0x004;
const INTERFACE_FIELD_BITS: u32 = 8;
const INTERFACE_FIELD_MASK: u32 = 0xff;
const INTERFACES: usize = 4;

const SOURCE_SIZE: usize = 0x00;
const SOURCE_IMAGE_SIZE: usize = 0x04;
const SOURCE_POSITION: usize = 0x08;
const OUTPUT_SIZE: usize = 0x0c;
const OUTPUT_POSITION: usize = 0x10;
const SOURCE_ADDRESS: usize = 0x14;
const SOURCE_STRIDE: usize = 0x24;
const SOURCE_STRIDE_B: usize = 0x28;
const STRIDE_MASK: u32 = 0xffff;
const SOURCE_FORMAT: usize = 0x30;
const BYTES_SHIFT: u32 = 9;
const BYTES_MASK: u32 = 0x3;
const FOUR_BYTES: u32 = 3;
const XRGB8888_FORMAT: u32 = 0xff | FOUR_BYTES << BYTES_SHIFT | 3 << 12 | 1 << 17;
const SOURCE_UNPACK: usize = 0x34;
const BLUE_GREEN_RED_ALPHA: u32 = 3 << 24 | 2 << 16 | 1;
const SOURCE_OPERATION: usize = 0x38;
const ADDRESS_STATUS: usize = 0x70;
const DECIMATION: usize = 0xb4;
const SCALER: usize = 0x204;
const FIFO_WATERMARKS: [usize; 3] = [0x50, 0x54, 0x58];
const SMP_WRITE_ALLOCATION: usize = 0x080;
const SMP_READ_ALLOCATION: usize = 0x130;
const SMP_CLIENTS_A_REGISTER: usize = 3;
const SMP_ENTRIES_A_BLOCK: u32 = 512;
const MSM8916_MINOR: u32 = 6;
const MSM8916_SMP_BLOCKS: usize = 8;
const MSM8916_RGB0_CLIENT: u32 = 7;
const DSI_KIND: u32 = 1;
const SIZE_MASK: u32 = 0xffff;

const CONTROL_LAYERS: [usize; 6] = [0x000, 0x004, 0x008, 0x00c, 0x010, 0x024];
const CONTROL_LAYERS_HIGH: usize = 0x040;
const CONTROL_OPERATION: usize = 0x014;
const INTERFACE_NUMBER_SHIFT: u32 = 4;
const PACK_SIDE_BY_SIDE: u32 = 1 << 19 | 1 << 20;
const CONTROL_FLUSH: usize = 0x18;
const FLUSH_CONTROL: u32 = 1 << 17;
const BASE_STAGE: u32 = 1;

const MIXER_BASE: usize = 0x44000;
const MIXER_STRIDE: usize = 0x1000;
const MIXER_COLOR_OUT: usize = 0x000;
const SPLIT_RIGHT_HALF: u32 = 1 << 31;
const MIXER_OUTPUT_SIZE: usize = 0x004;
const MIXER_BORDER: usize = 0x008;

const INTERFACE_BASE: usize = 0x6a000;
const INTERFACE_STRIDE: usize = 0x800;
const TIMING_ENGINE: usize = 0x000;
const HSYNC_CONTROL: usize = 0x008;
const VSYNC_PERIOD: usize = 0x00c;
const VSYNC_LENGTH: usize = 0x014;
const DISPLAY_VSTART: usize = 0x01c;
const DISPLAY_VEND: usize = 0x024;
const ACTIVE_VSTART: usize = 0x02c;
const ACTIVE_VEND: usize = 0x034;
const DISPLAY_HCONTROL: usize = 0x03c;
const ACTIVE_HCONTROL: usize = 0x040;
const INTERFACE_BORDER: usize = 0x044;
const UNDERFLOW_COLOR: usize = 0x048;
const HSYNC_SKEW: usize = 0x04c;
const SYNC_POLARITY: usize = 0x050;
const HSYNC_LOW: u32 = 1 << 0;
const VSYNC_LOW: u32 = 1 << 1;
const PANEL_FORMAT: usize = 0x090;
const EIGHT_BITS_A_COMPONENT: u32 = 0x213f;
const FRAME_AND_LINE_COUNTS: usize = 0x0a8;
const UNDERFLOW_BLUE: u32 = 0xff;

const PIPES: [(Pipe, u32); 4] = [
    (Pipe::Vig0, 1 << 0),
    (Pipe::Rgb0, 1 << 3),
    (Pipe::Rgb1, 1 << 4),
    (Pipe::Dma0, 1 << 11),
];

/// A source pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pipe {
    Vig0,
    Rgb0,
    Rgb1,
    Dma0,
}

impl Pipe {
    fn flush_bit(self) -> u32 {
        PIPES
            .iter()
            .find_map(|&(candidate, bit)| (candidate == self).then_some(bit))
            .unwrap_or(0)
    }

    fn stage_shift(self) -> Option<u32> {
        match self {
            Pipe::Rgb0 => Some(9),
            Pipe::Rgb1 => Some(12),
            _ => None,
        }
    }
}

/// The pipes that show the frame: one on layer mixer 0, and on a split display a second one
/// on its right-hand pair, layer mixer 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scanout {
    pub pipe: Pipe,
    pub right: Option<Pipe>,
}

/// One of the processor's interfaces: its number and the kind of output it drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interface {
    pub number: usize,
    pub kind: u32,
}

/// The HDMI transmitter's interface on the MSM8996 and its kin.
pub const HDMI_INTERFACE: Interface = Interface { number: 3, kind: 3 };

/// The first DSI host's interface on the MSM8916 and its kin.
pub const DSI_INTERFACE: Interface = Interface {
    number: 1,
    kind: DSI_KIND,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    control: usize,
    vig: usize,
    rgb: usize,
    rgb_stride: usize,
    dma: usize,
}

const NARROW: Layout = Layout {
    control: 0x500,
    vig: 0x1100,
    rgb: 0x1d00,
    rgb_stride: 0x400,
    dma: 0x2900,
};

const WIDE: Layout = Layout {
    control: 0x1000,
    vig: 0x4000,
    rgb: 0x14000,
    rgb_stride: 0x2000,
    dma: 0x24000,
};

/// What the bootloader left a pipe showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitPipe {
    pub pipe: Pipe,
    pub address: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

impl LitPipe {
    /// The scanout that keeps showing this pipe alone.
    pub fn scanout(&self) -> Scanout {
        Scanout {
            pipe: self.pipe,
            right: None,
        }
    }
}

/// The display processor, through its registers in `regs`.
#[derive(Debug)]
pub struct Mdp5<R: RegisterIo> {
    regs: R,
    layout: Layout,
    minor: u32,
}

fn mixer_base(mixer: usize) -> usize {
    MIXER_BASE + mixer * MIXER_STRIDE
}

fn mixer_flush_bit(mixer: usize) -> u32 {
    match mixer {
        5 => 1 << 20,
        _ => 1 << (6 + mixer),
    }
}

fn interface_base(interface: usize) -> usize {
    INTERFACE_BASE + interface * INTERFACE_STRIDE
}

fn timing_flush_bit(interface: usize) -> u32 {
    1 << (31 - interface)
}

fn packed(high: u32, low: u32) -> u32 {
    (high & SIZE_MASK) << 16 | (low & SIZE_MASK)
}

impl<R: RegisterIo> Mdp5<R> {
    /// The display processor behind `regs`; `None` when its revision is not an MDP5's.
    pub fn new(regs: R) -> Option<Self> {
        let revision = regs.read32(HARDWARE_REVISION);
        if revision >> MAJOR_SHIFT != 1 {
            return None;
        }
        let minor = revision >> MINOR_SHIFT & MINOR_MASK;
        let layout = match minor {
            minor if minor >= FIRST_WIDE_LAYOUT_MINOR => WIDE,
            _ => NARROW,
        };
        Some(Self {
            regs,
            layout,
            minor,
        })
    }

    fn pipe_base(&self, pipe: Pipe) -> usize {
        match pipe {
            Pipe::Vig0 => self.layout.vig,
            Pipe::Rgb0 => self.layout.rgb,
            Pipe::Rgb1 => self.layout.rgb + self.layout.rgb_stride,
            Pipe::Dma0 => self.layout.dma,
        }
    }

    /// The first of VIG0, RGB0, RGB1 and DMA0 with a frame address and four bytes a pixel.
    pub fn lit_pipe(&self) -> Option<LitPipe> {
        PIPES.iter().find_map(|&(pipe, _)| {
            let base = self.pipe_base(pipe);
            let address = self.regs.read32(base + SOURCE_ADDRESS);
            let format = self.regs.read32(base + SOURCE_FORMAT);
            if address == 0 || format >> BYTES_SHIFT & BYTES_MASK != FOUR_BYTES {
                return None;
            }
            let size = self.regs.read32(base + SOURCE_SIZE);
            Some(LitPipe {
                pipe,
                address: u64::from(address),
                width: size & SIZE_MASK,
                height: size >> 16 & SIZE_MASK,
                stride: self.regs.read32(base + SOURCE_STRIDE) & STRIDE_MASK,
            })
        })
    }

    fn flush_bits(scanout: Scanout) -> u32 {
        let mut bits = scanout.pipe.flush_bit() | mixer_flush_bit(0) | FLUSH_CONTROL;
        if let Some(right) = scanout.right {
            bits |= right.flush_bit() | mixer_flush_bit(1);
        }
        bits
    }

    /// Shows the frame at `address` (below 4 GiB) through `scanout` from the next frame.
    pub fn flip(&self, scanout: Scanout, address: u64) {
        for pipe in [Some(scanout.pipe), scanout.right].into_iter().flatten() {
            self.regs
                .write32(self.pipe_base(pipe) + SOURCE_ADDRESS, address as u32);
        }
        self.regs
            .write32(self.layout.control + CONTROL_FLUSH, Self::flush_bits(scanout));
    }

    /// Whether the last flip through `scanout` was taken.
    pub fn flipped(&self, scanout: Scanout) -> bool {
        self.regs.read32(self.layout.control + CONTROL_FLUSH) & Self::flush_bits(scanout) == 0
    }

    /// The widest line one layer mixer blends.
    pub fn mixer_width(&self) -> u32 {
        match WIDE_MIXER_MINORS.contains(&self.minor) {
            true => WIDE_MIXER_WIDTH,
            false => NARROW_MIXER_WIDTH,
        }
    }

    /// Whether `interface` is free to light: the processor has the wide layout and no other
    /// interface's timing generator is running.
    pub fn interface_free(&self, interface: Interface) -> bool {
        if self.layout != WIDE {
            return false;
        }
        let selected = self.regs.read32(INTERFACE_SELECT);
        (0..INTERFACES).all(|other| {
            let kind = selected >> (other as u32 * INTERFACE_FIELD_BITS) & INTERFACE_FIELD_MASK;
            other == interface.number
                || kind == 0
                || self.regs.read32(interface_base(other) + TIMING_ENGINE) == 0
        })
    }

    fn set_pipe(
        &self,
        pipe: Pipe,
        timing: &crate::edid::Timing,
        (column, shown): (u32, u32),
        stride: u32,
    ) {
        let base = self.pipe_base(pipe);
        let writes = [
            (SOURCE_IMAGE_SIZE, packed(timing.height, timing.width)),
            (SOURCE_SIZE, packed(timing.height, shown)),
            (SOURCE_POSITION, packed(0, column)),
            (OUTPUT_SIZE, packed(timing.height, shown)),
            (OUTPUT_POSITION, 0),
            (SOURCE_FORMAT, XRGB8888_FORMAT),
            (SOURCE_UNPACK, BLUE_GREEN_RED_ALPHA),
            (SOURCE_OPERATION, 0),
            (ADDRESS_STATUS, 0),
            (SOURCE_STRIDE, stride & STRIDE_MASK),
            (SOURCE_STRIDE_B, 0),
            (DECIMATION, 0),
            (SCALER, 0),
        ];
        for (register, value) in writes {
            self.regs.write32(base + register, value);
        }
    }

    fn set_mixer(&self, mixer: usize, width: u32, height: u32, right_half: bool) {
        let base = mixer_base(mixer);
        self.regs
            .write32(base + MIXER_OUTPUT_SIZE, packed(height, width));
        self.regs.write32(base + MIXER_BORDER, 0);
        let color_out = match right_half {
            true => SPLIT_RIGHT_HALF,
            false => 0,
        };
        self.regs.write32(base + MIXER_COLOR_OUT, color_out);
    }

    fn allocate_shared_memory(&self) {
        if self.minor != MSM8916_MINOR {
            return;
        }
        let registers = MSM8916_SMP_BLOCKS / SMP_CLIENTS_A_REGISTER + 1;
        for index in 0..registers {
            let blocks = (MSM8916_SMP_BLOCKS - index * SMP_CLIENTS_A_REGISTER)
                .min(SMP_CLIENTS_A_REGISTER);
            let value = (0..blocks).fold(0, |value, field| {
                value | MSM8916_RGB0_CLIENT << (8 * field)
            });
            self.regs
                .write32(SMP_WRITE_ALLOCATION + 4 * index, value);
            self.regs
                .write32(SMP_READ_ALLOCATION + 4 * index, value);
        }
        let quarter = MSM8916_SMP_BLOCKS as u32 * SMP_ENTRIES_A_BLOCK / 4;
        let base = self.pipe_base(Pipe::Rgb0);
        for (step, register) in FIFO_WATERMARKS.into_iter().enumerate() {
            self.regs
                .write32(base + register, quarter * (step as u32 + 1));
        }
    }

    fn set_interface_timing(&self, interface: Interface, timing: &crate::edid::Timing) {
        let base = interface_base(interface.number);
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let hsync_start = timing.width + timing.horizontal_sync_offset;
        let vsync_start = timing.height + timing.vertical_sync_offset;
        let period = v_total * h_total;
        let display_h_start = h_total - hsync_start;
        let display_h_end = h_total - timing.horizontal_sync_offset - 1;
        let mut polarity = 0;
        let dsi = interface.kind == DSI_KIND;
        if !timing.horizontal_sync_positive && !dsi {
            polarity |= HSYNC_LOW;
        }
        if !timing.vertical_sync_positive && !dsi {
            polarity |= VSYNC_LOW;
        }
        let writes = [
            (TIMING_ENGINE, 0),
            (HSYNC_CONTROL, h_total << 16 | timing.horizontal_sync_width),
            (VSYNC_PERIOD, period),
            (VSYNC_LENGTH, timing.vertical_sync_width * h_total),
            (DISPLAY_HCONTROL, display_h_end << 16 | display_h_start),
            (DISPLAY_VSTART, (v_total - vsync_start) * h_total),
            (
                DISPLAY_VEND,
                period - timing.vertical_sync_offset * h_total - 1,
            ),
            (INTERFACE_BORDER, 0),
            (UNDERFLOW_COLOR, UNDERFLOW_BLUE),
            (HSYNC_SKEW, 0),
            (SYNC_POLARITY, polarity),
            (ACTIVE_HCONTROL, 0),
            (ACTIVE_VSTART, 0),
            (ACTIVE_VEND, 0),
            (PANEL_FORMAT, EIGHT_BITS_A_COMPONENT),
            (FRAME_AND_LINE_COUNTS, 3),
        ];
        for (register, value) in writes {
            self.regs.write32(base + register, value);
        }
    }

    /// Lights `interface` at `timing`, showing the frame at `address` (below 4 GiB, rows
    /// `stride` bytes apart) through control path 0: the scanout to flip, or `None` on the
    /// narrow layout or a mode two layer mixers do not reach.
    pub fn set_mode(
        &self,
        interface: Interface,
        timing: &crate::edid::Timing,
        address: u64,
        stride: u32,
    ) -> Option<Scanout> {
        if self.layout != WIDE {
            return None;
        }
        let split = timing.width > self.mixer_width();
        if split && (timing.width > 2 * self.mixer_width() || timing.width % 2 != 0) {
            return None;
        }
        let scanout = Scanout {
            pipe: Pipe::Rgb0,
            right: split.then_some(Pipe::Rgb1),
        };
        let half = match split {
            true => timing.width / 2,
            false => timing.width,
        };
        let control = self.layout.control;
        self.allocate_shared_memory();
        self.set_pipe(Pipe::Rgb0, timing, (0, half), stride);
        self.set_mixer(0, half, timing.height, false);
        let mut layers = [0u32; 2];
        layers[0] = BASE_STAGE << Pipe::Rgb0.stage_shift().unwrap_or(0);
        if split {
            self.set_pipe(Pipe::Rgb1, timing, (half, half), stride);
            self.set_mixer(1, half, timing.height, true);
            layers[1] = BASE_STAGE << Pipe::Rgb1.stage_shift().unwrap_or(0);
        }
        for (mixer, layer) in layers.iter().enumerate() {
            self.regs
                .write32(control + CONTROL_LAYERS[mixer], *layer);
            self.regs
                .write32(control + CONTROL_LAYERS_HIGH + 4 * mixer, 0);
        }
        let mut operation = (interface.number as u32 + 1) << INTERFACE_NUMBER_SHIFT;
        if split {
            operation |= PACK_SIDE_BY_SIDE;
        }
        self.regs
            .write32(control + CONTROL_OPERATION, operation);
        let shift = interface.number as u32 * INTERFACE_FIELD_BITS;
        let selected = self.regs.read32(INTERFACE_SELECT) & !(INTERFACE_FIELD_MASK << shift);
        self.regs
            .write32(INTERFACE_SELECT, selected | interface.kind << shift);
        self.set_interface_timing(interface, timing);
        for pipe in [Some(scanout.pipe), scanout.right].into_iter().flatten() {
            self.regs
                .write32(self.pipe_base(pipe) + SOURCE_ADDRESS, address as u32);
        }
        let flush = Self::flush_bits(scanout) | timing_flush_bit(interface.number);
        self.regs.write32(control + CONTROL_FLUSH, flush);
        self.regs
            .write32(interface_base(interface.number) + TIMING_ENGINE, 1);
        Some(scanout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    fn timing(width: u32, clock_khz: u32) -> crate::edid::Timing {
        crate::edid::Timing {
            clock_khz,
            width,
            height: 2160,
            horizontal_blank: 560,
            vertical_blank: 90,
            horizontal_sync_offset: 176,
            horizontal_sync_width: 88,
            vertical_sync_offset: 8,
            vertical_sync_width: 10,
            horizontal_sync_positive: true,
            vertical_sync_positive: false,
        }
    }

    fn msm8996() -> Mdp5<FakeRegs> {
        let regs = FakeRegs::default();
        regs.script_reads(0, &[1 << 28 | 7 << 16]);
        Mdp5::new(regs).unwrap()
    }

    #[test]
    fn a_wide_layout_s_lit_rgb_pipe_is_read_and_flipped() {
        let regs = FakeRegs::default();
        regs.script_reads(0, &[1 << 28 | 6 << 16]);
        regs.script_reads(0x4014, &[0]);
        regs.script_reads(0x4030, &[0]);
        regs.script_reads(0x14014, &[0x8e00_0000]);
        regs.script_reads(0x14030, &[0x0002_37ff]);
        regs.script_reads(0x14000, &[1280 << 16 | 720]);
        regs.script_reads(0x14024, &[2880]);
        let mdp = Mdp5::new(regs).unwrap();
        let lit = mdp.lit_pipe().unwrap();
        assert_eq!(
            lit,
            LitPipe {
                pipe: Pipe::Rgb0,
                address: 0x8e00_0000,
                width: 720,
                height: 1280,
                stride: 2880,
            }
        );
        mdp.flip(lit.scanout(), 0x8f00_0000);
        assert_eq!(
            mdp.regs.writes(),
            vec![(0x14014, 0x8f00_0000), (0x1018, 1 << 3 | 1 << 6 | 1 << 17)]
        );
    }

    #[test]
    fn an_older_revision_uses_the_narrow_layout_and_a_non_mdp5_is_refused() {
        let regs = FakeRegs::default();
        regs.script_reads(0, &[1 << 28 | 2 << 16]);
        let narrow = Mdp5::new(regs).unwrap();
        assert_eq!(narrow.layout, NARROW);
        assert_eq!(narrow.mixer_width(), 2048);
        assert!(!narrow.interface_free(HDMI_INTERFACE));
        let other = FakeRegs::default();
        other.script_reads(0, &[3 << 28]);
        assert!(Mdp5::new(other).is_none());
    }

    #[test]
    fn hdmi_is_free_unless_another_interface_s_timing_generator_runs() {
        let mdp = msm8996();
        mdp.regs.script_reads(INTERFACE_SELECT, &[1 << 8, 1 << 8]);
        mdp.regs.script_reads(interface_base(1), &[1, 0]);
        assert!(!mdp.interface_free(HDMI_INTERFACE));
        assert!(mdp.interface_free(HDMI_INTERFACE));
    }

    #[test]
    fn full_hd_lights_one_pipe_on_one_mixer_and_times_the_interface() {
        let mdp = msm8996();
        let mode = timing(1920, 148_500);
        let scanout = mdp
            .set_mode(HDMI_INTERFACE, &mode, 0x9000_0000, 7680)
            .unwrap();
        assert_eq!(
            scanout,
            Scanout {
                pipe: Pipe::Rgb0,
                right: None
            }
        );
        let writes = mdp.regs.writes();
        let hdmi = interface_base(3);
        assert!(writes.contains(&(0x14000, 2160 << 16 | 1920)));
        assert!(writes.contains(&(0x44004, 2160 << 16 | 1920)));
        assert!(writes.contains(&(0x1000, 1 << 9)));
        assert!(writes.contains(&(0x1014, 4 << 4)));
        assert!(writes.contains(&(INTERFACE_SELECT, 3 << 24)));
        assert!(writes.contains(&(hdmi + HSYNC_CONTROL, 2480 << 16 | 88)));
        assert!(writes.contains(&(hdmi + VSYNC_PERIOD, 2250 * 2480)));
        assert!(writes.contains(&(hdmi + DISPLAY_HCONTROL, 2303 << 16 | 384)));
        assert!(writes.contains(&(hdmi + SYNC_POLARITY, VSYNC_LOW)));
        let flush = 1 << 3 | 1 << 6 | 1 << 17 | 1 << 28;
        assert!(writes.contains(&(0x1018, flush)));
        assert_eq!(writes.last(), Some(&(hdmi + TIMING_ENGINE, 1)));
    }

    #[test]
    fn a_mode_wider_than_a_mixer_splits_across_the_right_hand_pair() {
        let mdp = msm8996();
        let mode = timing(3840, 297_000);
        let scanout = mdp
            .set_mode(HDMI_INTERFACE, &mode, 0x9000_0000, 15360)
            .unwrap();
        assert_eq!(scanout.right, Some(Pipe::Rgb1));
        let writes = mdp.regs.writes();
        assert!(writes.contains(&(0x16008, 1920)));
        assert!(writes.contains(&(0x16000, 2160 << 16 | 1920)));
        assert!(writes.contains(&(0x45000, SPLIT_RIGHT_HALF)));
        assert!(writes.contains(&(0x1004, 1 << 12)));
        assert!(writes.contains(&(0x1014, 4 << 4 | PACK_SIDE_BY_SIDE)));
        mdp.flip(scanout, 0x9100_0000);
        let writes = mdp.regs.writes();
        assert!(writes.contains(&(0x16014, 0x9100_0000)));
        let flush = 1 << 3 | 1 << 4 | 1 << 6 | 1 << 7 | 1 << 17;
        assert_eq!(writes.last(), Some(&(0x1018, flush)));
        assert!(mdp.set_mode(HDMI_INTERFACE, &timing(5200, 600_000), 0, 0).is_none());
    }

    #[test]
    fn the_msm8916_gives_rgb0_its_shared_memory_and_drives_dsi_without_sync_polarity() {
        let regs = FakeRegs::default();
        regs.script_reads(0, &[1 << 28 | 6 << 16]);
        let mdp = Mdp5::new(regs).unwrap();
        let mode = timing(1280, 74_250);
        mdp.set_mode(DSI_INTERFACE, &mode, 0x9000_0000, 5120).unwrap();
        let writes = mdp.regs.writes();
        assert!(writes.contains(&(0x080, 7 | 7 << 8 | 7 << 16)));
        assert!(writes.contains(&(0x138, 7 | 7 << 8)));
        assert!(writes.contains(&(0x14000 + 0x58, 3072)));
        assert!(writes.contains(&(interface_base(1) + SYNC_POLARITY, 0)));
        assert!(writes.contains(&(INTERFACE_SELECT, 1 << 8)));
    }
}
