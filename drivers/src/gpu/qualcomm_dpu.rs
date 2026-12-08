//! Qualcomm's DPU (#199), the display processor of the Snapdragon 845 and later, Snapdragon X
//! included: the source pipe the firmware lit, taken over at its mode. Its registers are counted
//! from the `qcom,*-dpu` node's base. The firmware's pipe is the VIG or DMA pipe with a 32-bit
//! frame staged on a layer mixer by one of the control paths, whose `CTL_LAYER` registers hold
//! each pipe's blend stage in a 3-bit field (`CTL_LAYER`) or a 4-bit one (`CTL_LAYER_EXT2` and
//! `CTL_LAYER_EXT4`). From DPU 7 the control paths moved from `0x1000` (`0x200` apart) to
//! `0x15000` (`0x1000` apart). A flip writes the pipe's frame address and flushes the pipe, its
//! layer mixer and the control path through that control path's `CTL_FLUSH`, whose bits clear
//! once the next frame took them.
//!
//! A later DPU is also set to a screen's own mode on a DisplayPort interface: DMA pipe 0 at
//! the base stage of layer mixer 0, control path 0 made active on the interface (its fetch,
//! layer and interface registers), the interface fed from ping-pong 0, and the interface's
//! timing generator at the screen's timing with DisplayPort's porches folded into the back
//! porch; the flush covers the pipe, the mixer, the interface and the DisplayPort peripheral.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the DPUs whose control paths sit at `0x1000`.
pub const EARLY_COMPATIBLE: [&[u8]; 5] = [
    b"qcom,sdm845-dpu",
    b"qcom,sc7180-dpu",
    b"qcom,sc8180x-dpu",
    b"qcom,sm8150-dpu",
    b"qcom,sm8250-dpu",
];

/// The device tree `compatible` strings of the DPUs whose control paths sit at `0x15000`.
pub const LATER_COMPATIBLE: [&[u8]; 7] = [
    b"qcom,sc7280-dpu",
    b"qcom,sc8280xp-dpu",
    b"qcom,sm8350-dpu",
    b"qcom,sm8450-dpu",
    b"qcom,sm8550-dpu",
    b"qcom,sm8650-dpu",
    b"qcom,x1e80100-dpu",
];

const SOURCE_SIZE: usize = 0x00;
const SOURCE_ADDRESS: usize = 0x14;
const SOURCE_STRIDE: usize = 0x24;
const SOURCE_FORMAT: usize = 0x30;
const BYTES_SHIFT: u32 = 9;
const BYTES_MASK: u32 = 0x3;
const FOUR_BYTES: u32 = 3;
const HALF_MASK: u32 = 0xffff;

const CONTROL_PATHS: usize = 6;
const MIXERS: usize = 6;
const LAYER_EXTENSION_2: usize = 0x70;
const LAYER_EXTENSION_4: usize = 0xb8;
const CONTROL_FLUSH: usize = 0x18;
const FLUSH_CONTROL: u32 = 1 << 17;
const FLUSH_PERIPHERAL: u32 = 1 << 30;
const FLUSH_INTERFACE: u32 = 1 << 31;
const LAYER_EXTENSION: usize = 0x40;
const LAYER_EXTENSION_3: usize = 0xa0;
const BORDER_OUT: u32 = 1 << 24;
const BASE_STAGE: u32 = 1;
const CONTROL_TOP: usize = 0x14;
const DEFAULT_GROUP: u32 = 0xf << 28;
const MERGE_ACTIVE: usize = 0xe4;
const INTERFACE_ACTIVE: usize = 0xf4;
const FETCH_ACTIVE: usize = 0xfc;
const INTERFACE_FLUSH: usize = 0x110;
const PERIPHERAL_FLUSH: usize = 0x128;

const SOURCE_POSITION: usize = 0x08;
const OUTPUT_SIZE: usize = 0x0c;
const OUTPUT_POSITION: usize = 0x10;
const SOURCE_STRIDE_1: usize = 0x28;
const XRGB8888_FORMAT: u32 = 0xff | FOUR_BYTES << BYTES_SHIFT | 3 << 12 | 1 << 17;
const SOURCE_UNPACK: usize = 0x34;
const BLUE_GREEN_RED_ALPHA: u32 = 3 << 24 | 2 << 16 | 1;
const SOURCE_OPERATION: usize = 0x38;
const ADDRESS_STATUS: usize = 0x70;

const MIXER_BASE: usize = 0x44000;
const MIXER_OPERATION: usize = 0x00;
const MIXER_OUTPUT_SIZE: usize = 0x04;
const MIXER_BORDER_0: usize = 0x08;
const MIXER_BORDER_1: usize = 0x10;

const INTERFACE_BASE: usize = 0x34000;
const INTERFACE_STRIDE: usize = 0x1000;
const TIMING_ENGINE: usize = 0x000;
const INTERFACE_CONFIG: usize = 0x004;
const ACTIVE_H_ENABLED: u32 = 1 << 29;
const ACTIVE_V_ENABLED: u32 = 1 << 30;
const HSYNC_CONTROL: usize = 0x008;
const VSYNC_PERIOD: usize = 0x00c;
const VSYNC_WIDTH: usize = 0x014;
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
const INTERFACE_CONFIG_2: usize = 0x060;
const DATA_TIMING: u32 = 1 << 4;
const DISPLAY_DATA_HCONTROL: usize = 0x064;
const ACTIVE_DATA_HCONTROL: usize = 0x068;
const PANEL_FORMAT: usize = 0x090;
const EIGHT_BITS_A_COMPONENT: u32 = 0x213f;
const FRAME_AND_LINE_COUNTS: usize = 0x0a8;
const INTERFACE_MUX: usize = 0x25c;
const PING_PONG_MASK: u32 = 0xf;
const UNDERFLOW_BLUE: u32 = 0xff;

/// Where the control paths sit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    /// DPU 4 to 6: at `0x1000`, `0x200` apart.
    Early,
    /// DPU 7 and later: at `0x15000`, `0x1000` apart.
    Later,
}

impl Generation {
    /// The generation of a DPU's `compatible` string.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        if EARLY_COMPATIBLE.contains(&compatible) {
            Some(Self::Early)
        } else if LATER_COMPATIBLE.contains(&compatible) {
            Some(Self::Later)
        } else {
            None
        }
    }

    fn control_path(self, index: usize) -> usize {
        match self {
            Self::Early => 0x1000 + index * 0x200,
            Self::Later => 0x15000 + index * 0x1000,
        }
    }
}

/// A source pipe: a VIG pipe or a DMA pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pipe {
    Vig(usize),
    Dma(usize),
}

/// Where a pipe's blend stage sits in a control path: which `CTL_LAYER` register and shift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StageField {
    Layer(u32),
    Extension2(u32),
    Extension4(u32),
}

const PIPES: [Pipe; 10] = [
    Pipe::Vig(0),
    Pipe::Vig(1),
    Pipe::Vig(2),
    Pipe::Vig(3),
    Pipe::Dma(0),
    Pipe::Dma(1),
    Pipe::Dma(2),
    Pipe::Dma(3),
    Pipe::Dma(4),
    Pipe::Dma(5),
];

impl Pipe {
    fn base(self) -> usize {
        match self {
            Pipe::Vig(index) => 0x4000 + index * 0x2000,
            Pipe::Dma(index) => 0x24000 + index * 0x2000,
        }
    }

    fn flush_bit(self) -> u32 {
        let bit = match self {
            Pipe::Vig(index) => [0, 1, 2, 18][index & 3],
            Pipe::Dma(index) => [11, 12, 24, 25, 13, 14][index.min(5)],
        };
        1 << bit
    }

    fn stage_field(self) -> StageField {
        match self {
            Pipe::Vig(index) => StageField::Layer([0, 3, 6, 26][index & 3]),
            Pipe::Dma(0) => StageField::Layer(18),
            Pipe::Dma(1) => StageField::Layer(21),
            Pipe::Dma(2) => StageField::Extension2(0),
            Pipe::Dma(3) => StageField::Extension2(4),
            Pipe::Dma(4) => StageField::Extension4(0),
            Pipe::Dma(_) => StageField::Extension4(4),
        }
    }
}

fn layer_register(mixer: usize) -> usize {
    match mixer {
        5 => 0x024,
        _ => mixer * 4,
    }
}

fn mixer_flush_bit(mixer: usize) -> u32 {
    match mixer {
        5 => 1 << 20,
        _ => 1 << (6 + mixer),
    }
}

/// A pipe shown on a layer mixer through a control path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scanout {
    pub pipe: Pipe,
    pub mixer: usize,
    pub control_path: usize,
}

/// What the firmware left a pipe showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitPipe {
    pub scanout: Scanout,
    pub address: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

/// The display processor, through its registers in `regs`.
#[derive(Debug)]
pub struct Dpu<R: RegisterIo> {
    regs: R,
    generation: Generation,
}

impl<R: RegisterIo> Dpu<R> {
    pub const fn new(regs: R, generation: Generation) -> Self {
        Self { regs, generation }
    }

    fn staged(&self, control: usize, mixer: usize, pipe: Pipe) -> bool {
        match pipe.stage_field() {
            StageField::Layer(shift) => {
                self.regs.read32(control + layer_register(mixer)) >> shift & 0x7 != 0
            }
            StageField::Extension2(shift) => {
                self.regs.read32(control + LAYER_EXTENSION_2 + 4 * mixer) >> shift & 0xf != 0
            }
            StageField::Extension4(shift) => {
                self.regs.read32(control + LAYER_EXTENSION_4 + 4 * mixer) >> shift & 0xf != 0
            }
        }
    }

    fn lit(&self, pipe: Pipe) -> Option<(u64, u32, u32, u32)> {
        let base = pipe.base();
        let address = self.regs.read32(base + SOURCE_ADDRESS);
        let format = self.regs.read32(base + SOURCE_FORMAT);
        if address == 0 || format >> BYTES_SHIFT & BYTES_MASK != FOUR_BYTES {
            return None;
        }
        let size = self.regs.read32(base + SOURCE_SIZE);
        let stride = self.regs.read32(base + SOURCE_STRIDE) & HALF_MASK;
        Some((u64::from(address), size & HALF_MASK, size >> 16 & HALF_MASK, stride))
    }

    /// The first pipe with a 32-bit frame that a control path stages on a layer mixer.
    pub fn lit_pipe(&self) -> Option<LitPipe> {
        (0..CONTROL_PATHS).find_map(|control_path| {
            let control = self.generation.control_path(control_path);
            (0..MIXERS).find_map(|mixer| {
                PIPES.iter().find_map(|&pipe| {
                    if !self.staged(control, mixer, pipe) {
                        return None;
                    }
                    let (address, width, height, stride) = self.lit(pipe)?;
                    Some(LitPipe {
                        scanout: Scanout {
                            pipe,
                            mixer,
                            control_path,
                        },
                        address,
                        width,
                        height,
                        stride,
                    })
                })
            })
        })
    }

    fn flush(&self, scanout: Scanout) -> (usize, u32) {
        let control = self.generation.control_path(scanout.control_path);
        let bits = scanout.pipe.flush_bit() | mixer_flush_bit(scanout.mixer) | FLUSH_CONTROL;
        (control + CONTROL_FLUSH, bits)
    }

    /// Shows the frame at `address` (below 4 GiB) through `scanout` from the next frame.
    pub fn flip(&self, scanout: Scanout, address: u64) {
        self.regs
            .write32(scanout.pipe.base() + SOURCE_ADDRESS, address as u32);
        let (register, bits) = self.flush(scanout);
        self.regs.write32(register, bits);
    }

    /// Whether the last flip through `scanout` was taken.
    pub fn flipped(&self, scanout: Scanout) -> bool {
        let (register, bits) = self.flush(scanout);
        self.regs.read32(register) & bits == 0
    }

    fn set_interface_timing(&self, base: usize, timing: &crate::edid::Timing) {
        let back_porch = timing.horizontal_blank - timing.horizontal_sync_width;
        let vertical_back_porch = timing.vertical_blank - timing.vertical_sync_width;
        let h_period = timing.width + timing.horizontal_blank;
        let v_period = timing.height + timing.vertical_blank;
        let hsync_start = back_porch + timing.horizontal_sync_width;
        let display_v_start =
            (timing.vertical_sync_width + vertical_back_porch) * h_period + hsync_start;
        let display_v_end = v_period * h_period - 1;
        let active_h = (hsync_start + timing.width - 1) << 16 | hsync_start;
        let active_v_end = display_v_start + timing.height * h_period - 1;
        let mut polarity = 0;
        if !timing.horizontal_sync_positive {
            polarity |= 1 << 0;
        }
        if !timing.vertical_sync_positive {
            polarity |= 1 << 1;
        }
        let configuration = self.regs.read32(base + INTERFACE_CONFIG);
        let writes = [
            (TIMING_ENGINE, 0),
            (HSYNC_CONTROL, h_period << 16 | timing.horizontal_sync_width),
            (VSYNC_PERIOD, v_period * h_period),
            (VSYNC_WIDTH, timing.vertical_sync_width * h_period),
            (DISPLAY_HCONTROL, active_h),
            (DISPLAY_VSTART, display_v_start),
            (DISPLAY_VEND, display_v_end),
            (ACTIVE_HCONTROL, active_h),
            (ACTIVE_VSTART, display_v_start),
            (ACTIVE_VEND, active_v_end),
            (INTERFACE_BORDER, 0),
            (UNDERFLOW_COLOR, UNDERFLOW_BLUE),
            (HSYNC_SKEW, 0),
            (SYNC_POLARITY, polarity),
            (FRAME_AND_LINE_COUNTS, 3),
            (
                INTERFACE_CONFIG,
                configuration | ACTIVE_H_ENABLED | ACTIVE_V_ENABLED,
            ),
            (PANEL_FORMAT, EIGHT_BITS_A_COMPONENT),
            (INTERFACE_CONFIG_2, DATA_TIMING),
            (DISPLAY_DATA_HCONTROL, active_h),
            (ACTIVE_DATA_HCONTROL, 0),
        ];
        for (register, value) in writes {
            self.regs.write32(base + register, value);
        }
    }

    /// Lights DisplayPort interface `interface` at `timing`, showing the frame at `address`
    /// (below 4 GiB, rows `stride` bytes apart) through control path 0: the scanout to flip,
    /// or `None` on an early DPU, whose control paths are not active ones.
    pub fn set_mode(
        &self,
        interface: usize,
        timing: &crate::edid::Timing,
        address: u64,
        stride: u32,
    ) -> Option<Scanout> {
        if self.generation != Generation::Later {
            return None;
        }
        let scanout = Scanout {
            pipe: Pipe::Dma(0),
            mixer: 0,
            control_path: 0,
        };
        let size = timing.height << 16 | timing.width;
        let pipe = scanout.pipe.base();
        let pipe_writes = [
            (SOURCE_SIZE, size),
            (SOURCE_POSITION, 0),
            (OUTPUT_SIZE, size),
            (OUTPUT_POSITION, 0),
            (SOURCE_ADDRESS, address as u32),
            (SOURCE_STRIDE, stride & HALF_MASK),
            (SOURCE_STRIDE_1, 0),
            (SOURCE_FORMAT, XRGB8888_FORMAT),
            (SOURCE_UNPACK, BLUE_GREEN_RED_ALPHA),
            (SOURCE_OPERATION, 0),
            (ADDRESS_STATUS, 0),
        ];
        for (register, value) in pipe_writes {
            self.regs.write32(pipe + register, value);
        }
        for (register, value) in [
            (MIXER_OPERATION, 0),
            (MIXER_OUTPUT_SIZE, size),
            (MIXER_BORDER_0, 0),
            (MIXER_BORDER_1, 0),
        ] {
            self.regs.write32(MIXER_BASE + register, value);
        }
        let control = self.generation.control_path(0);
        let interface_bit = 1u32 << interface;
        let control_writes = [
            (layer_register(0), BASE_STAGE << 18 | BORDER_OUT),
            (LAYER_EXTENSION, 0),
            (LAYER_EXTENSION_2, 0),
            (LAYER_EXTENSION_3, 0),
            (LAYER_EXTENSION_4, 0),
            (CONTROL_TOP, DEFAULT_GROUP),
            (INTERFACE_ACTIVE, interface_bit),
            (MERGE_ACTIVE, 0),
            (FETCH_ACTIVE, 1 << 0),
        ];
        for (register, value) in control_writes {
            self.regs.write32(control + register, value);
        }
        let base = INTERFACE_BASE + interface * INTERFACE_STRIDE;
        let mux = self.regs.read32(base + INTERFACE_MUX) & !PING_PONG_MASK;
        self.regs.write32(base + INTERFACE_MUX, mux);
        self.set_interface_timing(base, timing);
        self.regs
            .write32(control + INTERFACE_FLUSH, interface_bit);
        self.regs
            .write32(control + PERIPHERAL_FLUSH, interface_bit);
        let (flush, bits) = self.flush(scanout);
        self.regs
            .write32(flush, bits | FLUSH_INTERFACE | FLUSH_PERIPHERAL);
        self.regs.write32(base + TIMING_ENGINE, 1);
        Some(scanout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn snapdragon_x_s_firmware_pipe_is_found_through_its_control_path() {
        let regs = FakeRegs::default();
        let control_1 = 0x16000;
        regs.script_reads(control_1 + LAYER_EXTENSION_2, &[2 << 4, 2 << 4]);
        let dma_3 = 0x2a000;
        regs.script_reads(dma_3 + SOURCE_ADDRESS, &[0xe000_0000]);
        regs.script_reads(dma_3 + SOURCE_FORMAT, &[0x0002_37ff]);
        regs.script_reads(dma_3 + SOURCE_SIZE, &[1800 << 16 | 2880]);
        regs.script_reads(dma_3 + SOURCE_STRIDE, &[11520]);
        let dpu = Dpu::new(regs, Generation::of_compatible(b"qcom,x1e80100-dpu").unwrap());
        let lit = dpu.lit_pipe().unwrap();
        assert_eq!(
            lit,
            LitPipe {
                scanout: Scanout {
                    pipe: Pipe::Dma(3),
                    mixer: 0,
                    control_path: 1,
                },
                address: 0xe000_0000,
                width: 2880,
                height: 1800,
                stride: 11520,
            }
        );
        dpu.flip(lit.scanout, 0xe100_0000);
        let writes = dpu.regs.writes();
        assert_eq!(
            writes,
            vec![
                (dma_3 + SOURCE_ADDRESS, 0xe100_0000),
                (control_1 + CONTROL_FLUSH, 1 << 25 | 1 << 6 | 1 << 17),
            ]
        );
    }

    #[test]
    fn an_early_dpu_s_control_paths_sit_lower_and_its_mixer_5_has_its_own_register() {
        let regs = FakeRegs::default();
        regs.script_reads(0x1200 + 0x024, &[1 << 18; 5]);
        regs.script_reads(0x24000 + SOURCE_ADDRESS, &[0x9000_0000]);
        regs.script_reads(0x24000 + SOURCE_FORMAT, &[3 << 9]);
        let dpu = Dpu::new(regs, Generation::Early);
        let lit = dpu.lit_pipe().unwrap();
        assert_eq!(lit.scanout.pipe, Pipe::Dma(0));
        assert_eq!((lit.scanout.mixer, lit.scanout.control_path), (5, 1));
        assert_eq!(mixer_flush_bit(5), 1 << 20);
        assert_eq!(Generation::of_compatible(b"qcom,mdp5"), None);
        assert!(dpu.set_mode(5, &edp_timing(), 0, 0).is_none());
    }

    fn edp_timing() -> crate::edid::Timing {
        crate::edid::Timing {
            clock_khz: 347_710,
            width: 2880,
            height: 1800,
            horizontal_blank: 160,
            vertical_blank: 106,
            horizontal_sync_offset: 48,
            horizontal_sync_width: 32,
            vertical_sync_offset: 3,
            vertical_sync_width: 6,
            horizontal_sync_positive: true,
            vertical_sync_positive: false,
        }
    }

    #[test]
    fn snapdragon_x_s_edp_interface_is_lit_through_an_active_control_path() {
        let dpu = Dpu::new(FakeRegs::default(), Generation::Later);
        let scanout = dpu
            .set_mode(5, &edp_timing(), 0x9000_0000, 11520)
            .unwrap();
        assert_eq!(scanout.pipe, Pipe::Dma(0));
        let writes = dpu.regs.writes();
        let interface = 0x34000 + 5 * 0x1000;
        assert!(writes.contains(&(0x24030, XRGB8888_FORMAT)));
        assert!(writes.contains(&(0x44004, 1800 << 16 | 2880)));
        assert!(writes.contains(&(0x15000, 1 << 18 | 1 << 24)));
        assert!(writes.contains(&(0x15000 + 0xf4, 1 << 5)));
        assert!(writes.contains(&(interface + HSYNC_CONTROL, 3040 << 16 | 32)));
        assert!(writes.contains(&(interface + DISPLAY_HCONTROL, (160 + 2879) << 16 | 160)));
        let flush = 1 << 11 | 1 << 6 | 1 << 17 | 1 << 30 | 1 << 31;
        assert!(writes.contains(&(0x15018, flush)));
        assert_eq!(writes.last(), Some(&(interface + TIMING_ENGINE, 1)));
    }
}
