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
//! Every DPU is also set to a screen's own mode on a DisplayPort interface (#199, #225): a DMA
//! pipe at the base stage of a layer mixer, the interface fed from that mixer's ping-pong, the
//! interface's timing generator at the screen's timing with DisplayPort's porches folded into
//! the back porch, and a control path that drives the interface. On DPU 5 and later the control
//! path is made active on the interface (and, from DPU 7, on the pipe it fetches) and the flush
//! covers the interface and the DisplayPort peripheral; DPU 4 names its one interface in
//! `CTL_TOP` and flushes it by the interface's own bit. A screen wider than one mixer reaches is
//! split down the middle over two pipes and mixers, which the 3D merge joins row by row for the
//! interface. Which pipes, mixers and control path a screen takes is a route
//! ([`super::qualcomm_dpu_routes`]).
//!
//! A DSI panel in command mode (#232) holds its own frame: the interface's timing generator
//! stays off, `CTL_TOP` selects command mode, a tear check on the route's ping-pong (DPU 4 to
//! 6) or on the interface (DPU 7 and later) paces frames to the panel's tear signal, and every
//! flip starts a frame through `CTL_START`.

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
const CONTROL_START: usize = 0x1c;
const COMMAND_MODE_SELECT: u32 = 1 << 17;
const DSC_ACTIVE: usize = 0xe8;
const DSC_FLUSH: usize = 0x104;
const FLUSH_DSC: u32 = 1 << 22;
const TEAR_CHECK_ENABLE: usize = 0x00;
const TEAR_SYNC_VSYNC: usize = 0x04;
const TEAR_SYNC_HEIGHT: usize = 0x08;
const TEAR_SYNC_WRITE_COUNT: usize = 0x0c;
const TEAR_VSYNC_INIT: usize = 0x10;
const TEAR_SYNC_THRESHOLD: usize = 0x18;
const TEAR_START_POSITION: usize = 0x1c;
const TEAR_READ_POINTER_IRQ: usize = 0x20;
const INTERFACE_TEAR_CHECK: usize = 0x284;
const VSYNC_COUNTER: u32 = 1 << 19;
const HARDWARE_VSYNC: u32 = 1 << 20;
const TEAR_SYNC_HEIGHT_VALUE: u32 = 0xfff0;
const TEAR_THRESHOLD: u32 = 4;
const VSYNC_CLOCK_HZ: u64 = 19_200_000;
const PING_PONG_DSC_MODE: usize = 0xa0;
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
const MERGE_FLUSH: usize = 0x100;
const FLUSH_MERGE: u32 = 1 << 23;
const MERGE_MUX: usize = 0x0;
const MERGE_MODE: usize = 0x4;
const MERGE_ROWS: u32 = 1 << 1 | 1 << 0;
const MERGE_ROWS_IN_TOP: u32 = 1 << 20 | 1 << 19;
const INTERFACE_ACTIVE: usize = 0xf4;
const FETCH_ACTIVE: usize = 0xfc;
const INTERFACE_MASTER: usize = 0x134;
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

const MIXER_STRIDE: usize = 0x1000;
const INTERFACE_SELECT_SHIFT: u32 = 4;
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
const DATA_COMPRESS: u32 = 1 << 12;
const DISPLAY_DATA_HCONTROL: usize = 0x064;
const ACTIVE_DATA_HCONTROL: usize = 0x068;
const PANEL_FORMAT: usize = 0x090;
const EIGHT_BITS_A_COMPONENT: u32 = 0x213f;
const FRAME_AND_LINE_COUNTS: usize = 0x0a8;
const INTERFACE_MUX: usize = 0x25c;
const PING_PONG_MASK: u32 = 0xf;
const UNDERFLOW_BLUE: u32 = 0xff;

/// Where the control paths and interfaces sit and how a control path drives an interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    /// DPU 4 (SDM845): control paths at `0x1000`, `0x200` apart, each naming its one
    /// interface in `CTL_TOP`; interfaces at `0x6a000`, `0x800` apart, fixed to their ping-pong.
    Four,
    /// DPU 5 and 6: active control paths at `0x1000`, `0x200` apart; interfaces at `0x6a000`.
    Early,
    /// DPU 7 and later: active control paths at `0x15000`, `0x1000` apart, with fetch-active
    /// pipes; interfaces at `0x34000`, `0x1000` apart.
    Later,
}

impl Generation {
    /// The generation of a DPU's `compatible` string.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        if compatible == b"qcom,sdm845-dpu" {
            Some(Self::Four)
        } else if EARLY_COMPATIBLE.contains(&compatible) {
            Some(Self::Early)
        } else if LATER_COMPATIBLE.contains(&compatible) {
            Some(Self::Later)
        } else {
            None
        }
    }

    fn control_path(self, index: usize) -> usize {
        match self {
            Self::Four | Self::Early => 0x1000 + index * 0x200,
            Self::Later => 0x15000 + index * 0x1000,
        }
    }

    fn ping_pong(self, index: usize) -> usize {
        match self {
            Self::Four | Self::Early => 0x70000 + index * 0x800,
            Self::Later => 0x69000 + index * 0x1000,
        }
    }

    fn merge(self, index: usize) -> Option<usize> {
        match self {
            Self::Four => None,
            Self::Early => Some(0x83000 + index * 0x100),
            Self::Later => Some(0x4e000 + index * 0x1000),
        }
    }

    /// Whether a panel can be bonded to two DSI hosts (DPU 5 and later).
    pub fn bonds_dsi(self) -> bool {
        self != Self::Four
    }

    /// Whether the DSC encoders are DSC 1.2's (DPU 7 and later).
    pub fn dsc_1_2(self) -> bool {
        self == Self::Later
    }

    fn interface(self, index: usize) -> usize {
        match self {
            Self::Four | Self::Early => 0x6a000 + index * 0x800,
            Self::Later => 0x34000 + index * 0x1000,
        }
    }
}

/// A source pipe: a VIG pipe or a DMA pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pipe {
    Vig(usize),
    Dma(usize),
}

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
    fn fetch_bit(self) -> u32 {
        match self {
            Pipe::Vig(index) => 1 << (16 + index),
            Pipe::Dma(index) => 1 << index,
        }
    }

    fn base(self) -> usize {
        match self {
            Pipe::Vig(index) => 0x4000 + index * 0x2000,
            Pipe::Dma(index) => 0x24000 + index * 0x2000,
        }
    }

    fn partner(self) -> Pipe {
        match self {
            Pipe::Vig(index) => Pipe::Vig(index + 1),
            Pipe::Dma(index) => Pipe::Dma(index + 1),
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
    /// Whether each flip starts a frame itself: a command-mode panel (#232).
    pub command_mode: bool,
    /// Whether the picture is split across two pipes, mixers and interfaces for a panel bonded
    /// to two DSI hosts (#232): the right half on the next pipe and mixer.
    pub bonded: bool,
    /// Whether the picture is split the same way for one interface, whose two halves the 3D
    /// merge joins.
    pub merged: bool,
}

impl Scanout {
    fn is_split(&self) -> bool {
        self.bonded || self.merged
    }
}

#[derive(Debug, Clone, Copy)]
struct Link {
    pipe: Pipe,
    mixer: usize,
    interface: usize,
    x: u32,
}

/// One link's half of `timing` for a panel bonded to two DSI hosts: half the width, the
/// horizontal blanking and the pixel clock.
pub fn halved(timing: &crate::edid::Timing) -> crate::edid::Timing {
    crate::edid::Timing {
        clock_khz: timing.clock_khz / 2,
        width: timing.width / 2,
        horizontal_blank: timing.horizontal_blank / 2,
        horizontal_sync_offset: timing.horizontal_sync_offset / 2,
        horizontal_sync_width: timing.horizontal_sync_width / 2,
        ..*timing
    }
}

/// What a DPU interface drives: a DisplayPort controller or a DSI host, by interface number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    DisplayPort(usize),
    Dsi(usize),
}

impl Output {
    fn interface(self) -> usize {
        match self {
            Self::DisplayPort(interface) | Self::Dsi(interface) => interface,
        }
    }
}

/// The route [`Dpu::set_mode`] lights a first screen through: DMA pipe 0, layer mixer 0,
/// control path 0.
pub const FIRST_ROUTE: Scanout = Scanout {
    pipe: Pipe::Dma(0),
    mixer: 0,
    control_path: 0,
    command_mode: false,
    bonded: false,
    merged: false,
};

/// How a DSI interface is lit beyond video mode (#232): in command mode, and with the DSC
/// encoder `dsc` compressing the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Lighting {
    pub command_mode: bool,
    pub dsc: Option<DscRoute>,
    /// Whether the panel is bonded to this interface and the next (DPU 5 and later).
    pub bonded: bool,
}

/// The DSC encoder compressing a route's picture, and the width of a compressed line in
/// pixel clocks, which the interface's timing generator runs at in video mode (#232).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DscRoute {
    pub encoder: usize,
    pub compressed_width: u32,
}

/// How a DSC encoder's picture is sent: in command mode or video mode, and whether it is one
/// of two encoders splitting a panel bonded to two DSI hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DscLayout {
    pub command_mode: bool,
    pub split: bool,
}

impl DscLayout {
    fn encoders(self) -> u32 {
        match self.split {
            true => 2,
            false => 1,
        }
    }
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

    /// Its generation.
    pub fn generation(&self) -> Generation {
        self.generation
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
        Some((
            u64::from(address),
            size & HALF_MASK,
            size >> 16 & HALF_MASK,
            stride,
        ))
    }

    fn lit_on(&self, control_path: usize, mixer: usize, pipe: Pipe) -> Option<LitPipe> {
        let control = self.generation.control_path(control_path);
        if !self.staged(control, mixer, pipe) {
            return None;
        }
        let (address, width, height, stride) = self.lit(pipe)?;
        let top = self.regs.read32(control + CONTROL_TOP);
        Some(LitPipe {
            scanout: Scanout {
                pipe,
                mixer,
                control_path,
                command_mode: top & COMMAND_MODE_SELECT != 0,
                bonded: false,
                merged: false,
            },
            address,
            width,
            height,
            stride,
        })
    }

    /// The pipes with a 32-bit frame that a control path stages on a layer mixer.
    pub fn lit_pipes(&self) -> impl Iterator<Item = LitPipe> {
        (0..CONTROL_PATHS).flat_map(move |control_path| {
            (0..MIXERS).flat_map(move |mixer| {
                PIPES
                    .iter()
                    .filter_map(move |&pipe| self.lit_on(control_path, mixer, pipe))
            })
        })
    }

    /// The first of [`Self::lit_pipes`].
    pub fn lit_pipe(&self) -> Option<LitPipe> {
        self.lit_pipes().next()
    }

    /// The interface the control path of `scanout` drives, the first when it drives two.
    pub fn interface_of(&self, scanout: Scanout) -> Option<usize> {
        let control = self.generation.control_path(scanout.control_path);
        match self.generation {
            Generation::Four => {
                let top = self.regs.read32(control + CONTROL_TOP);
                (top >> INTERFACE_SELECT_SHIFT & 0xf)
                    .checked_sub(1)
                    .map(|interface| interface as usize)
            }
            Generation::Early | Generation::Later => {
                let active = self.regs.read32(control + INTERFACE_ACTIVE);
                (active != 0).then(|| active.trailing_zeros() as usize)
            }
        }
    }

    /// Stops the timing of `output` at the end of its frame.
    pub fn stop_interface(&self, output: Output) {
        let base = self.generation.interface(output.interface());
        self.regs.write32(base + TIMING_ENGINE, 0);
    }

    /// Takes the two mixers of `scanout` apart again, its interface stopped.
    pub fn unmerge(&self, scanout: Scanout) {
        if scanout.merged {
            self.set_merge(scanout.mixer, 0);
        }
    }

    fn set_merge(&self, mixer: usize, mode: u32) {
        if let Some(merge) = self.generation.merge(mixer / 2) {
            self.regs.write32(merge + MERGE_MODE, mode);
            self.regs.write32(merge + MERGE_MUX, mode);
        }
    }

    fn flush(&self, scanout: Scanout) -> (usize, u32) {
        let control = self.generation.control_path(scanout.control_path);
        let mut bits = scanout.pipe.flush_bit() | mixer_flush_bit(scanout.mixer) | FLUSH_CONTROL;
        if scanout.is_split() {
            bits |= scanout.pipe.partner().flush_bit() | mixer_flush_bit(scanout.mixer + 1);
        }
        (control + CONTROL_FLUSH, bits)
    }

    /// Shows the frame at `address` (below 4 GiB) through `scanout` from the next frame.
    pub fn flip(&self, scanout: Scanout, address: u64) {
        self.regs
            .write32(scanout.pipe.base() + SOURCE_ADDRESS, address as u32);
        if scanout.is_split() {
            let partner = scanout.pipe.partner().base();
            self.regs.write32(partner + SOURCE_ADDRESS, address as u32);
        }
        let (register, bits) = self.flush(scanout);
        self.regs.write32(register, bits);
        if scanout.command_mode {
            let control = self.generation.control_path(scanout.control_path);
            self.regs.write32(control + CONTROL_START, 1);
        }
    }

    /// Whether the last flip through `scanout` was taken.
    pub fn flipped(&self, scanout: Scanout) -> bool {
        let (register, bits) = self.flush(scanout);
        self.regs.read32(register) & bits == 0
    }

    fn set_dsi_timing(&self, base: usize, timing: &crate::edid::Timing) {
        let h_period = timing.width + timing.horizontal_blank;
        let v_period = timing.height + timing.vertical_blank;
        let h_back_porch =
            timing.horizontal_blank - timing.horizontal_sync_offset - timing.horizontal_sync_width;
        let v_back_porch =
            timing.vertical_blank - timing.vertical_sync_offset - timing.vertical_sync_width;
        let hsync_start = h_back_porch + timing.horizontal_sync_width;
        let hsync_end = h_period - timing.horizontal_sync_offset - 1;
        let display_h = hsync_end << 16 | hsync_start;
        let configuration =
            self.regs.read32(base + INTERFACE_CONFIG) & !(ACTIVE_H_ENABLED | ACTIVE_V_ENABLED);
        let writes = [
            (TIMING_ENGINE, 0),
            (HSYNC_CONTROL, h_period << 16 | timing.horizontal_sync_width),
            (VSYNC_PERIOD, v_period * h_period),
            (VSYNC_WIDTH, timing.vertical_sync_width * h_period),
            (DISPLAY_HCONTROL, display_h),
            (
                DISPLAY_VSTART,
                (timing.vertical_sync_width + v_back_porch) * h_period,
            ),
            (
                DISPLAY_VEND,
                (v_period - timing.vertical_sync_offset) * h_period - 1,
            ),
            (ACTIVE_HCONTROL, 0),
            (ACTIVE_VSTART, 0),
            (ACTIVE_VEND, 0),
            (INTERFACE_BORDER, 0),
            (UNDERFLOW_COLOR, UNDERFLOW_BLUE),
            (HSYNC_SKEW, 0),
            (SYNC_POLARITY, 0),
            (FRAME_AND_LINE_COUNTS, 3),
            (INTERFACE_CONFIG, configuration),
            (PANEL_FORMAT, EIGHT_BITS_A_COMPONENT),
        ];
        for (register, value) in writes {
            self.regs.write32(base + register, value);
        }
        if self.generation != Generation::Four {
            for (register, value) in [
                (INTERFACE_CONFIG_2, DATA_TIMING),
                (DISPLAY_DATA_HCONTROL, display_h),
                (ACTIVE_DATA_HCONTROL, 0),
            ] {
                self.regs.write32(base + register, value);
            }
        }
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
        ];
        for (register, value) in writes {
            self.regs.write32(base + register, value);
        }
        if self.generation != Generation::Four {
            for (register, value) in [
                (INTERFACE_CONFIG_2, DATA_TIMING),
                (DISPLAY_DATA_HCONTROL, active_h),
                (ACTIVE_DATA_HCONTROL, 0),
            ] {
                self.regs.write32(base + register, value);
            }
        }
    }

    /// Lights `output` in video mode at `timing` through `route` (its pipe, its layer mixer,
    /// whose ping-pong feeds the interface, and its control path), showing the frame at
    /// `address` (below 4 GiB, rows `stride` bytes apart): the scanout to flip.
    pub fn set_mode(
        &self,
        route: Scanout,
        output: Output,
        timing: &crate::edid::Timing,
        framebuffer: (u64, u32),
    ) -> Scanout {
        self.light(route, output, timing, framebuffer, Lighting::default())
    }

    /// Lights DSI interface `interface` for a panel in command mode or with DSC (#232), as
    /// [`Self::set_mode`] lights a video-mode one: `lighting` says which, and which DSC
    /// encoder compresses the picture.
    pub fn set_dsi_mode(
        &self,
        route: Scanout,
        interface: usize,
        timing: &crate::edid::Timing,
        framebuffer: (u64, u32),
        lighting: Lighting,
    ) -> Scanout {
        self.light(route, Output::Dsi(interface), timing, framebuffer, lighting)
    }

    /// Sets DSC encoder `encoder` to compress `dsc` from ping-pong `ping_pong` (#232): DSC
    /// 1.1's encoders on DPU 4 to 6, DSC 1.2's (two to a block) from DPU 7. With
    /// `layout.split` it is one of two encoders sharing a panel bonded to two DSI hosts.
    pub fn set_dsc(
        &self,
        encoder: usize,
        ping_pong: usize,
        dsc: &super::dsc::Dsc,
        layout: DscLayout,
    ) {
        match self.generation.dsc_1_2() {
            true => self.set_dsc_1_2(encoder, ping_pong, dsc, layout),
            false => self.set_dsc_1_1(encoder, ping_pong, dsc, layout),
        }
    }

    fn set_dsc_1_1(
        &self,
        encoder: usize,
        ping_pong: usize,
        dsc: &super::dsc::Dsc,
        layout: DscLayout,
    ) {
        let (command, encoders) = (layout.command_mode, layout.encoders());
        let base = 0x80000 + encoder * 0x400;
        let video = if command { 0 } else { 1 << 2 };
        let mode = video | u32::from(layout.split);
        let ten_bits = u32::from(dsc.panel.bits_per_component == 10);
        let last_group = (dsc.panel.slice_width + 2) % 3;
        let encoding = dsc.initial_lines(command, encoders) << 20
            | last_group << 18
            | dsc.bits_per_pixel_x16 << 8
            | u32::from(dsc.panel.block_prediction) << 7
            | dsc.line_buffer_depth << 3
            | 1 << 1
            | ten_bits;
        let writes = [
            (0x000, mode),
            (0x004, encoding),
            (0x008, dsc.width << 16 | dsc.height),
            (0x00c, dsc.panel.slice_width << 16 | dsc.panel.slice_height),
            (0x010, dsc.chunk_bytes << 16),
            (
                0x014,
                dsc.initial_decode_delay << 16 | dsc.initial_transmit_delay,
            ),
            (0x018, dsc.initial_scale),
            (0x01c, dsc.scale_decrement_interval),
            (0x020, dsc.scale_increment_interval),
            (0x024, dsc.first_line_bpg_offset),
            (0x028, dsc.next_line_bpg_offset << 16 | dsc.slice_bpg_offset),
            (0x02c, dsc.initial_offset << 16 | dsc.final_offset),
            (
                0x030,
                dsc.flatness_threshold() << 10 | dsc.flatness_max_qp << 5 | dsc.flatness_min_qp,
            ),
            (0x034, dsc.model_size),
            (
                0x038,
                super::dsc::TARGET_OFFSETS.1 << 18
                    | super::dsc::TARGET_OFFSETS.0 << 14
                    | dsc.quant_increment_limits.1 << 9
                    | dsc.quant_increment_limits.0 << 4
                    | super::dsc::EDGE_FACTOR,
            ),
        ];
        for (register, value) in writes {
            self.regs.write32(base + register, value);
        }
        for (index, threshold) in dsc.buffer_thresholds.iter().enumerate() {
            self.regs.write32(base + 0x03c + index * 4, *threshold);
        }
        for (index, range) in dsc.ranges.iter().enumerate() {
            self.regs
                .write32(base + 0x074 + index * 4, u32::from(range.min_qp));
            self.regs
                .write32(base + 0x0b0 + index * 4, u32::from(range.max_qp));
            let offset = u32::from(range.bpg_offset as u8 & 0x3f);
            self.regs.write32(base + 0x0ec + index * 4, offset);
        }
        if self.generation != Generation::Four {
            let control = base + 0x1800 - 0x3fc * encoder;
            self.regs.write32(control, ping_pong as u32 & 0x7);
        }
    }

    fn set_dsc_1_2(
        &self,
        encoder: usize,
        ping_pong: usize,
        dsc: &super::dsc::Dsc,
        layout: DscLayout,
    ) {
        let (command, encoders) = (layout.command_mode, layout.encoders());
        let block = 0x80000 + (encoder / 2) * 0x1000;
        let encoding = block + 0x100 + (encoder % 2) * 0x100;
        let control = block + 0xf00 + (encoder % 2) * 0x80;
        let slices = dsc.panel.slice_count;
        self.regs
            .write32(block, ((slices & 0x3) << 7) | u32::from(layout.split));
        let buffer_top = 2400 / slices.max(1) - 1;
        let video = if command { 0 } else { 1 << 9 };
        self.regs.write32(
            encoding,
            (dsc.initial_lines(command, encoders) & 0xff) | video | buffer_top << 18,
        );
        let main = u32::from(dsc.panel.version_minor & 0xf) << 28
            | dsc.bits_per_pixel_x16 << 10
            | u32::from(dsc.panel.block_prediction) << 20
            | 1 << 4
            | (dsc.line_buffer_depth & 0xf) << 6
            | (dsc.panel.bits_per_component & 0xf);
        let flatness = (dsc.flatness_min_qp & 0x1f)
            | (dsc.flatness_max_qp & 0x1f) << 5
            | (dsc.flatness_threshold() & 0xff) << 10;
        let rate_control = super::dsc::EDGE_FACTOR
            | (dsc.quant_increment_limits.0 & 0x1f) << 8
            | (dsc.quant_increment_limits.1 & 0x1f) << 13
            | super::dsc::TARGET_OFFSETS.0 << 20
            | super::dsc::TARGET_OFFSETS.1 << 24;
        let writes = [
            (0x30, main),
            (0x34, dsc.width & 0xffff | (dsc.height & 0xffff) << 16),
            (
                0x38,
                dsc.panel.slice_width & 0xffff | (dsc.panel.slice_height & 0xffff) << 16,
            ),
            (0x3c, dsc.chunk_bytes & 0xffff),
            (
                0x40,
                dsc.initial_transmit_delay & 0xffff | (dsc.initial_decode_delay & 0xffff) << 16,
            ),
            (0x44, dsc.initial_scale & 0x3f),
            (
                0x48,
                dsc.scale_increment_interval & 0xffff
                    | (dsc.scale_decrement_interval & 0x7ff) << 16,
            ),
            (0x4c, dsc.first_line_bpg_offset & 0x1f),
            (
                0x50,
                dsc.next_line_bpg_offset & 0xffff | (dsc.slice_bpg_offset & 0xffff) << 16,
            ),
            (
                0x54,
                dsc.initial_offset & 0xffff | (dsc.final_offset & 0xffff) << 16,
            ),
            (0x58, 0),
            (0x5c, flatness),
            (0x60, dsc.model_size & 0xffff),
            (0x64, rate_control),
        ];
        for (register, value) in writes {
            self.regs.write32(encoding + register, value);
        }
        let thresholds = dsc.buffer_thresholds;
        for (word, group) in thresholds.chunks(4).enumerate() {
            let packed = group
                .iter()
                .enumerate()
                .fold(0, |packed, (index, &threshold)| {
                    packed | threshold << (8 * index)
                });
            self.regs.write32(encoding + 0x68 + word * 4, packed);
        }
        for (word, group) in dsc.ranges.chunks(5).enumerate() {
            let (mut minimum, mut maximum, mut offsets) = (0, 0, 0);
            for (index, range) in group.iter().enumerate() {
                minimum |= u32::from(range.min_qp) << (5 * index);
                maximum |= u32::from(range.max_qp) << (5 * index);
                offsets |= u32::from(range.bpg_offset as u8 & 0x3f) << (6 * index);
            }
            self.regs.write32(encoding + 0x78 + word * 4, minimum);
            self.regs.write32(encoding + 0x84 + word * 4, maximum);
            self.regs.write32(encoding + 0x90 + word * 4, offsets);
        }
        let mut wrapper = 1 << 0;
        if dsc.panel.bits_per_component == 8 {
            wrapper |= 1 << 11;
        }
        if command {
            wrapper |= 1 << 17;
        }
        if layout.split {
            wrapper |= 1 << 12;
        }
        self.regs.write32(control + 0x04, wrapper);
        self.regs.write32(control, ping_pong as u32 & 0x7);
    }

    fn set_tear_check(&self, block: usize, timing: &crate::edid::Timing) {
        let h_total = u64::from(timing.width + timing.horizontal_blank);
        let pixel_hz = u64::from(timing.clock_khz).max(1) * 1000;
        let vsync_count = (VSYNC_CLOCK_HZ * h_total / pixel_hz) as u32;
        let height = timing.height;
        for (register, value) in [
            (
                TEAR_SYNC_VSYNC,
                VSYNC_COUNTER | HARDWARE_VSYNC | (vsync_count & 0x7_ffff),
            ),
            (TEAR_SYNC_HEIGHT, TEAR_SYNC_HEIGHT_VALUE),
            (TEAR_VSYNC_INIT, height),
            (TEAR_READ_POINTER_IRQ, height + 1),
            (TEAR_START_POSITION, height),
            (TEAR_SYNC_THRESHOLD, TEAR_THRESHOLD << 16 | TEAR_THRESHOLD),
            (TEAR_SYNC_WRITE_COUNT, height + TEAR_THRESHOLD + 1),
            (TEAR_CHECK_ENABLE, 1),
        ] {
            self.regs.write32(block + register, value);
        }
    }

    fn stage_link(
        &self,
        link: &Link,
        control: usize,
        timing: &crate::edid::Timing,
        framebuffer: (u64, u32),
    ) {
        let (address, stride) = framebuffer;
        let size = (timing.height << 16) | timing.width;
        let pipe = link.pipe.base();
        let pipe_writes = [
            (SOURCE_SIZE, size),
            (SOURCE_POSITION, link.x),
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
        let mixer = MIXER_BASE + link.mixer * MIXER_STRIDE;
        for (register, value) in [
            (MIXER_OPERATION, 0),
            (MIXER_OUTPUT_SIZE, size),
            (MIXER_BORDER_0, 0),
            (MIXER_BORDER_1, 0),
        ] {
            self.regs.write32(mixer + register, value);
        }
        let per_mixer = 4 * link.mixer;
        let mut stages = [
            (layer_register(link.mixer), BORDER_OUT),
            (LAYER_EXTENSION + per_mixer, 0),
            (LAYER_EXTENSION_2 + per_mixer, 0),
            (LAYER_EXTENSION_3 + per_mixer, 0),
            (LAYER_EXTENSION_4 + per_mixer, 0),
        ];
        match link.pipe.stage_field() {
            StageField::Layer(shift) => stages[0].1 |= BASE_STAGE << shift,
            StageField::Extension2(shift) => stages[2].1 |= BASE_STAGE << shift,
            StageField::Extension4(shift) => stages[4].1 |= BASE_STAGE << shift,
        }
        for (register, value) in stages {
            self.regs.write32(control + register, value);
        }
    }

    fn time_link(
        &self,
        link: &Link,
        display_port: bool,
        timing: &crate::edid::Timing,
        lighting: &Lighting,
    ) {
        let base = self.generation.interface(link.interface);
        if self.generation != Generation::Four {
            let mux = self.regs.read32(base + INTERFACE_MUX) & !PING_PONG_MASK;
            self.regs
                .write32(base + INTERFACE_MUX, mux | link.mixer as u32);
        }
        if lighting.dsc.is_some() && !self.generation.dsc_1_2() {
            let ping_pong = self.generation.ping_pong(link.mixer);
            self.regs.write32(ping_pong + PING_PONG_DSC_MODE, 1);
        }
        match (display_port, lighting.command_mode) {
            (true, _) => self.set_interface_timing(base, timing),
            (false, false) => match lighting.dsc {
                Some(dsc) => {
                    let compressed = crate::edid::Timing {
                        width: dsc.compressed_width,
                        ..*timing
                    };
                    self.set_dsi_timing(base, &compressed);
                    if self.generation != Generation::Four {
                        let configuration = self.regs.read32(base + INTERFACE_CONFIG_2);
                        self.regs
                            .write32(base + INTERFACE_CONFIG_2, configuration | DATA_COMPRESS);
                    }
                }
                None => self.set_dsi_timing(base, timing),
            },
            (false, true) => {
                if self.generation != Generation::Four {
                    let compressed = match lighting.dsc {
                        Some(_) => DATA_COMPRESS,
                        None => 0,
                    };
                    self.regs.write32(base + INTERFACE_CONFIG_2, compressed);
                }
                let tear_check = match self.generation {
                    Generation::Later => base + INTERFACE_TEAR_CHECK,
                    _ => self.generation.ping_pong(link.mixer),
                };
                self.set_tear_check(tear_check, timing);
            }
        }
    }

    fn light(
        &self,
        route: Scanout,
        output: Output,
        timing: &crate::edid::Timing,
        framebuffer: (u64, u32),
        lighting: Lighting,
    ) -> Scanout {
        let interface = output.interface();
        let display_port = matches!(output, Output::DisplayPort(_));
        let bonded = lighting.bonded && self.generation != Generation::Four && !display_port;
        let merged = route.merged && !bonded;
        let link_timing = match bonded || merged {
            true => halved(timing),
            false => *timing,
        };
        let interface_timing = match merged {
            true => *timing,
            false => link_timing,
        };
        let first = Link {
            pipe: route.pipe,
            mixer: route.mixer,
            interface,
            x: 0,
        };
        let second = Link {
            pipe: route.pipe.partner(),
            mixer: route.mixer + 1,
            interface: interface + 1,
            x: link_timing.width,
        };
        let pair = [first, second];
        let links = match bonded || merged {
            true => &pair[..],
            false => &pair[..1],
        };
        let timed_links = match merged {
            true => &pair[..1],
            false => links,
        };
        let control = self.generation.control_path(route.control_path);
        for link in links {
            self.stage_link(link, control, &link_timing, framebuffer);
        }
        let scanout = Scanout {
            command_mode: lighting.command_mode,
            bonded,
            merged,
            ..route
        };
        let interfaces = timed_links
            .iter()
            .fold(0u32, |bits, link| bits | (1 << link.interface));
        let (flush, mut bits) = self.flush(scanout);
        match self.generation {
            Generation::Four => {
                let mut selected = (interface as u32 + 1) << INTERFACE_SELECT_SHIFT;
                if lighting.command_mode {
                    selected |= COMMAND_MODE_SELECT;
                }
                if merged {
                    selected |= MERGE_ROWS_IN_TOP;
                }
                self.regs.write32(control + CONTROL_TOP, selected);
                bits |= 1 << (31 - interface.min(3));
            }
            Generation::Early | Generation::Later => {
                let mut top = match self.generation {
                    Generation::Later => DEFAULT_GROUP,
                    _ => 0,
                };
                if lighting.command_mode {
                    top |= COMMAND_MODE_SELECT;
                }
                self.regs.write32(control + CONTROL_TOP, top);
                let encoders = lighting.dsc.map_or(0, |dsc| match bonded {
                    true => 0b11 << dsc.encoder,
                    false => 1 << dsc.encoder,
                });
                self.regs.write32(control + DSC_ACTIVE, encoders);
                if encoders != 0 {
                    bits |= FLUSH_DSC;
                    self.regs.write32(control + DSC_FLUSH, encoders);
                }
                self.regs.write32(control + INTERFACE_ACTIVE, interfaces);
                let merges = u32::from(merged) << (route.mixer / 2);
                self.regs.write32(control + MERGE_ACTIVE, merges);
                if merged {
                    self.set_merge(route.mixer, MERGE_ROWS);
                    self.regs.write32(control + MERGE_FLUSH, merges);
                    bits |= FLUSH_MERGE;
                }
                if bonded && lighting.command_mode {
                    self.regs
                        .write32(control + INTERFACE_MASTER, 1 << interface);
                }
                if self.generation == Generation::Later {
                    let fetch = links
                        .iter()
                        .fold(0u32, |bits, link| bits | link.pipe.fetch_bit());
                    self.regs.write32(control + FETCH_ACTIVE, fetch);
                }
                bits |= FLUSH_INTERFACE;
                if display_port {
                    bits |= FLUSH_PERIPHERAL;
                }
            }
        }
        for link in timed_links {
            self.time_link(link, display_port, &interface_timing, &lighting);
        }
        if self.generation != Generation::Four {
            self.regs.write32(control + INTERFACE_FLUSH, interfaces);
            if display_port {
                self.regs.write32(control + PERIPHERAL_FLUSH, interfaces);
            }
        }
        self.regs.write32(flush, bits);
        if lighting.command_mode {
            self.regs.write32(control + CONTROL_START, 1);
        } else {
            for link in timed_links {
                let base = self.generation.interface(link.interface);
                self.regs.write32(base + TIMING_ENGINE, 1);
            }
        }
        scanout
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
        let dpu = Dpu::new(
            regs,
            Generation::of_compatible(b"qcom,x1e80100-dpu").unwrap(),
        );
        let lit = dpu.lit_pipe().unwrap();
        assert_eq!(
            lit,
            LitPipe {
                scanout: Scanout {
                    pipe: Pipe::Dma(3),
                    mixer: 0,
                    control_path: 1,
                    command_mode: false,
                    bonded: false,
                    merged: false,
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
        assert_eq!(
            Generation::of_compatible(b"qcom,sdm845-dpu"),
            Some(Generation::Four)
        );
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
        let frame = (0x9000_0000, 11520);
        let scanout = dpu.set_mode(FIRST_ROUTE, Output::DisplayPort(5), &edp_timing(), frame);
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

    #[test]
    fn a_wide_picture_s_halves_are_merged_for_one_interface() {
        let dpu = Dpu::new(FakeRegs::default(), Generation::Later);
        let route = Scanout {
            pipe: Pipe::Dma(2),
            mixer: 2,
            control_path: 1,
            merged: true,
            ..FIRST_ROUTE
        };
        let frame = (0x9000_0000, 11520);
        let scanout = dpu.set_mode(route, Output::DisplayPort(4), &edp_timing(), frame);
        assert!(scanout.merged);
        let writes = dpu.regs.writes();
        let (control, interface) = (0x16000, 0x34000 + 4 * 0x1000);
        for mixer in [0x46000, 0x47000] {
            assert!(writes.contains(&(mixer + MIXER_OUTPUT_SIZE, 1800 << 16 | 1440)));
        }
        assert!(writes.contains(&(0x28000 + SOURCE_POSITION, 0)));
        assert!(writes.contains(&(0x2a000 + SOURCE_POSITION, 1440)));
        assert!(writes.contains(&(0x4f000 + MERGE_MODE, MERGE_ROWS)));
        assert!(writes.contains(&(control + MERGE_ACTIVE, 1 << 1)));
        assert!(writes.contains(&(control + MERGE_FLUSH, 1 << 1)));
        assert!(writes.contains(&(control + INTERFACE_ACTIVE, 1 << 4)));
        assert!(writes.contains(&(interface + HSYNC_CONTROL, 3040 << 16 | 32)));
        assert_eq!(writes.last(), Some(&(interface + TIMING_ENGINE, 1)));
        dpu.flip(scanout, 0xa000_0000);
        let flipped = dpu.regs.writes();
        for pipe in [0x28000, 0x2a000] {
            assert!(flipped.contains(&(pipe + SOURCE_ADDRESS, 0xa000_0000)));
        }
        dpu.stop_interface(Output::DisplayPort(4));
        dpu.unmerge(scanout);
        assert_eq!(dpu.regs.writes().last(), Some(&(0x4f000 + MERGE_MUX, 0)));
    }

    #[test]
    fn the_interface_a_firmware_screen_is_on_is_read_back() {
        let dpu = Dpu::new(FakeRegs::default(), Generation::Later);
        assert_eq!(dpu.interface_of(FIRST_ROUTE), None);
        dpu.regs.script_reads(0x15000 + INTERFACE_ACTIVE, &[1 << 6]);
        assert_eq!(dpu.interface_of(FIRST_ROUTE), Some(6));
        let four = Dpu::new(FakeRegs::default(), Generation::Four);
        four.regs.script_reads(0x1000 + CONTROL_TOP, &[1 << 4]);
        assert_eq!(four.interface_of(FIRST_ROUTE), Some(0));
    }

    #[test]
    fn an_sdm845_names_its_display_port_interface_in_ctl_top_and_flushes_it_by_bit_31() {
        let dpu = Dpu::new(FakeRegs::default(), Generation::Four);
        dpu.set_mode(
            FIRST_ROUTE,
            Output::DisplayPort(0),
            &edp_timing(),
            (0x9000_0000, 11520),
        );
        let writes = dpu.regs.writes();
        assert!(writes.contains(&(0x1000 + CONTROL_TOP, 1 << 4)));
        assert!(
            !writes
                .iter()
                .any(|&(register, _)| register == 0x1000 + INTERFACE_ACTIVE)
        );
        assert!(
            !writes
                .iter()
                .any(|&(register, _)| register == 0x6a000 + INTERFACE_MUX)
        );
        assert!(writes.contains(&(0x1018, 1 << 11 | 1 << 6 | 1 << 17 | 1 << 31)));
        assert_eq!(writes.last(), Some(&(0x6a000 + TIMING_ENGINE, 1)));
    }

    #[test]
    fn a_second_screen_takes_dma_1_mixer_1_and_control_path_1() {
        let dpu = Dpu::new(FakeRegs::default(), Generation::Early);
        let route = Scanout {
            pipe: Pipe::Dma(1),
            mixer: 1,
            control_path: 1,
            ..FIRST_ROUTE
        };
        dpu.set_mode(
            route,
            Output::DisplayPort(0),
            &edp_timing(),
            (0x9000_0000, 11520),
        );
        let writes = dpu.regs.writes();
        assert!(writes.contains(&(0x26000 + SOURCE_FORMAT, XRGB8888_FORMAT)));
        assert!(writes.contains(&(0x45004, 1800 << 16 | 2880)));
        assert!(writes.contains(&(0x1200 + 4, 1 << 21 | BORDER_OUT)));
        assert!(writes.contains(&(0x6a000 + INTERFACE_MUX, 1)));
        assert!(
            !writes
                .iter()
                .any(|&(register, _)| register == 0x1200 + FETCH_ACTIVE)
        );
    }

    #[test]
    fn a_dsi_interface_keeps_its_porches_and_takes_no_peripheral_flush() {
        let dpu = Dpu::new(FakeRegs::default(), Generation::Early);
        let timing = crate::edid::Timing {
            clock_khz: 148_500,
            width: 1080,
            height: 1920,
            horizontal_blank: 140,
            vertical_blank: 30,
            horizontal_sync_offset: 76,
            horizontal_sync_width: 20,
            vertical_sync_offset: 10,
            vertical_sync_width: 4,
            horizontal_sync_positive: true,
            vertical_sync_positive: true,
        };
        dpu.set_mode(FIRST_ROUTE, Output::Dsi(1), &timing, (0x9000_0000, 4320));
        let writes = dpu.regs.writes();
        let interface = 0x6a800;
        assert!(writes.contains(&(interface + DISPLAY_HCONTROL, (1220 - 76 - 1) << 16 | 64)));
        assert!(writes.contains(&(interface + DISPLAY_VSTART, 20 * 1220)));
        assert!(writes.contains(&(interface + ACTIVE_HCONTROL, 0)));
        assert!(writes.contains(&(0x1018, 1 << 11 | 1 << 6 | 1 << 17 | 1 << 31)));
        assert!(
            !writes
                .iter()
                .any(|&(register, _)| register == 0x1000 + PERIPHERAL_FLUSH)
        );
    }
}
