//! Qualcomm's DPU (#199), the display processor of the Snapdragon 845 and later, Snapdragon X
//! included: the source pipe the firmware lit, taken over at its mode. Its registers are counted
//! from the `qcom,*-dpu` node's base. The firmware's pipe is the VIG or DMA pipe with a 32-bit
//! frame staged on a layer mixer by one of the control paths, whose `CTL_LAYER` registers hold
//! each pipe's blend stage in a 3-bit field (`CTL_LAYER`) or a 4-bit one (`CTL_LAYER_EXT2` and
//! `CTL_LAYER_EXT4`). From DPU 7 the control paths moved from `0x1000` (`0x200` apart) to
//! `0x15000` (`0x1000` apart). A flip writes the pipe's frame address and flushes the pipe, its
//! layer mixer and the control path through that control path's `CTL_FLUSH`, whose bits clear
//! once the next frame took them.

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
    }
}
