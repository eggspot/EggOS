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
//!
//! The older narrow layout (MSM8974, APQ8084) lights the same way (#234), its mixers, ping-pongs
//! and interfaces at their own places, and every chip with a shared memory pool hands its RGB
//! pipes their blocks. A command-mode panel's frames go out when control path 0 is started, the
//! ping-pong's tear check pacing them from the 19.2 MHz vsync clock. A panel bonded to both DSI
//! hosts takes its left half from interface 1 through control path 0 and its right half from
//! interface 2 through control path 1, the split display registers keeping the two in step.
//!
//! A chip with three display mixers and no shared memory pool to split (the MSM8996) shows a
//! second screen beside all that (#236): RGB pipe 2 through layer mixer 2 and control path 2,
//! which the first screen never uses.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the display processor's node.
pub const COMPATIBLE: &[u8] = b"qcom,mdp5";

const HARDWARE_REVISION: usize = 0x0;
const MAJOR_SHIFT: u32 = 28;
const MINOR_SHIFT: u32 = 16;
const MINOR_MASK: u32 = 0xfff;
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
const SMP_CLIENT_BITS: usize = 8;
const SMP_BYTES_AN_ENTRY: u32 = 16;
const FIRST_SINGLE_FLUSH_MINOR: u32 = 3;
const DSI_KIND: u32 = 1;
const SPARE: usize = 0x028;
const SINGLE_FLUSH: u32 = 1 << 0;
const SPLIT_DISPLAY: usize = 0x2f4;
const SPLIT_DISPLAY_UPPER: usize = 0x2f8;
const SPLIT_DISPLAY_LOWER: usize = 0x3f0;
const SMART_PANEL: u32 = 1 << 1;
const INTERFACE_2_SOFTWARE_TRIGGER: u32 = 1 << 8;
const INTERFACE_2_TIMING_SYNC: u32 = 1 << 8;
const SIZE_MASK: u32 = 0xffff;

const CONTROL_LAYERS: [usize; 6] = [0x000, 0x004, 0x008, 0x00c, 0x010, 0x024];
const CONTROL_LAYERS_HIGH: usize = 0x040;
const CONTROL_OPERATION: usize = 0x014;
const INTERFACE_NUMBER_SHIFT: u32 = 4;
const PACK_SIDE_BY_SIDE: u32 = 1 << 19 | 1 << 20;
const COMMAND_MODE: u32 = 1 << 17;
const CONTROL_FLUSH: usize = 0x18;
const CONTROL_START: usize = 0x1c;
const FLUSH_CONTROL: u32 = 1 << 17;
const BASE_STAGE: u32 = 1;

const MIXER_COLOR_OUT: usize = 0x000;
const SPLIT_RIGHT_HALF: u32 = 1 << 31;
const MIXER_OUTPUT_SIZE: usize = 0x004;
const MIXER_BORDER: usize = 0x008;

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

const TEAR_CHECK: usize = 0x000;
const SYNC_CONFIG_VSYNC: usize = 0x004;
const VSYNC_COUNTER: u32 = 1 << 19;
const VSYNC_IN: u32 = 1 << 20;
const VSYNC_COUNT_MASK: u32 = 0x7ffff;
const SYNC_CONFIG_HEIGHT: usize = 0x008;
const VSYNC_INIT_VALUE: usize = 0x010;
const SYNC_THRESHOLD: usize = 0x018;
const SYNC_THRESHOLD_LINES: u32 = 4;
const START_POSITION: usize = 0x01c;
const READ_POINTER_INTERRUPT: usize = 0x020;
const AUTOREFRESH: usize = 0x030;
const VSYNC_CLOCK_HZ: u32 = 19_200_000;

const BESIDE_ROUTE: usize = 2;

const PIPES: [(Pipe, u32); 5] = [
    (Pipe::Vig0, 1 << 0),
    (Pipe::Rgb0, 1 << 3),
    (Pipe::Rgb1, 1 << 4),
    (Pipe::Rgb2, 1 << 5),
    (Pipe::Dma0, 1 << 11),
];

/// A source pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pipe {
    Vig0,
    Rgb0,
    Rgb1,
    Rgb2,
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
            Pipe::Rgb2 => Some(15),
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
    /// Whether the right half goes through control path 1 to a second DSI interface.
    pub bonded: bool,
    /// Whether each frame is sent by starting control path 0.
    pub command_mode: bool,
    /// Whether it is the second screen's, through layer mixer 2 and control path 2.
    pub beside: bool,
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

/// The second DSI host's interface, which shows the right half of a panel bonded to both
/// hosts.
pub const SECOND_DSI_INTERFACE: Interface = Interface {
    number: 2,
    kind: DSI_KIND,
};

/// How a frame reaches its screen or panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    pub interface: Interface,
    /// The interface that shows the right half of a panel bonded to two DSI hosts.
    pub bonded: Option<Interface>,
    /// Whether the panel takes its frames as commands, each sent when control path 0 is
    /// started and paced by the ping-pong's tear check.
    pub command_mode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SharedMemory {
    blocks: usize,
    block_bytes: u32,
    first_free: usize,
    reserved_a_pipe: u32,
    rgb_clients: [u32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    wide: bool,
    control: usize,
    control_stride: usize,
    vig: usize,
    rgb: usize,
    rgb_stride: usize,
    dma: usize,
    mixer: usize,
    mixer_stride: usize,
    display_mixers: usize,
    ping_pong: usize,
    ping_pong_stride: usize,
    interface: usize,
    interface_stride: usize,
    shared_memory: Option<SharedMemory>,
}

const NARROW: Layout = Layout {
    wide: false,
    control: 0x500,
    control_stride: 0x100,
    vig: 0x1100,
    rgb: 0x1d00,
    rgb_stride: 0x400,
    dma: 0x2900,
    mixer: 0x3100,
    mixer_stride: 0x400,
    display_mixers: 3,
    ping_pong: 0x12c00,
    ping_pong_stride: 0x100,
    interface: 0x12400,
    interface_stride: 0x200,
    shared_memory: Some(SharedMemory {
        blocks: 22,
        block_bytes: 4096,
        first_free: 0,
        reserved_a_pipe: 0,
        rgb_clients: [16, 17],
    }),
};

const WIDE: Layout = Layout {
    wide: true,
    control: 0x1000,
    control_stride: 0x200,
    vig: 0x4000,
    rgb: 0x14000,
    rgb_stride: 0x2000,
    dma: 0x24000,
    mixer: 0x44000,
    mixer_stride: 0x1000,
    display_mixers: 2,
    ping_pong: 0x70000,
    ping_pong_stride: 0x800,
    interface: 0x6a000,
    interface_stride: 0x800,
    shared_memory: None,
};

const SMALL_POOL: SharedMemory = SharedMemory {
    blocks: 8,
    block_bytes: 8192,
    first_free: 0,
    reserved_a_pipe: 0,
    rgb_clients: [7, 8],
};

fn layout_of(minor: u32) -> Layout {
    match minor {
        7 => Layout {
            display_mixers: 3,
            ..WIDE
        },
        0 => Layout {
            ping_pong: 0x21a00,
            interface: 0x21000,
            ..NARROW
        },
        1 => Layout {
            ping_pong: 0x21a00,
            interface: 0x21000,
            display_mixers: 1,
            shared_memory: Some(SharedMemory {
                blocks: 7,
                block_bytes: 4096,
                ..SMALL_POOL
            }),
            ..NARROW
        },
        2 | 4 => NARROW,
        3 => Layout {
            rgb: 0x2100,
            dma: 0x3100,
            mixer: 0x3900,
            ping_pong: 0x12e00,
            shared_memory: Some(SharedMemory {
                blocks: 44,
                block_bytes: 8192,
                first_free: 8,
                reserved_a_pipe: 2,
                rgb_clients: [16, 17],
            }),
            ..NARROW
        },
        6 => Layout {
            display_mixers: 1,
            shared_memory: Some(SMALL_POOL),
            ..WIDE
        },
        8 => Layout {
            display_mixers: 1,
            shared_memory: Some(SharedMemory {
                block_bytes: 10240,
                ..SMALL_POOL
            }),
            ..WIDE
        },
        9 => Layout {
            shared_memory: Some(SharedMemory {
                blocks: 44,
                block_bytes: 8192,
                first_free: 24,
                reserved_a_pipe: 5,
                rgb_clients: [16, 17],
            }),
            ..WIDE
        },
        11 => Layout {
            shared_memory: Some(SharedMemory {
                blocks: 10,
                block_bytes: 10240,
                ..SMALL_POOL
            }),
            ..WIDE
        },
        _ => WIDE,
    }
}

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
            bonded: false,
            command_mode: false,
            beside: false,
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

fn mixer_flush_bit(mixer: usize) -> u32 {
    match mixer {
        5 => 1 << 20,
        _ => 1 << (6 + mixer),
    }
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
        Some(Self {
            regs,
            layout: layout_of(minor),
            minor,
        })
    }

    fn pipe_base(&self, pipe: Pipe) -> usize {
        match pipe {
            Pipe::Vig0 => self.layout.vig,
            Pipe::Rgb0 => self.layout.rgb,
            Pipe::Rgb1 => self.layout.rgb + self.layout.rgb_stride,
            Pipe::Rgb2 => self.layout.rgb + 2 * self.layout.rgb_stride,
            Pipe::Dma0 => self.layout.dma,
        }
    }

    /// The first of VIG0, RGB0, RGB1, RGB2 and DMA0 with a frame address and four bytes a pixel.
    pub fn lit_pipe(&self) -> Option<LitPipe> {
        PIPES.iter().find_map(|&(pipe, _)| {
            if pipe == Pipe::Rgb2 && self.layout.display_mixers <= BESIDE_ROUTE {
                return None;
            }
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

    fn control(&self, path: usize) -> usize {
        self.layout.control + path * self.layout.control_stride
    }

    fn mixer_base(&self, mixer: usize) -> usize {
        self.layout.mixer + mixer * self.layout.mixer_stride
    }

    fn interface_base(&self, interface: usize) -> usize {
        self.layout.interface + interface * self.layout.interface_stride
    }

    fn ping_pong_base(&self, ping_pong: usize) -> usize {
        self.layout.ping_pong + ping_pong * self.layout.ping_pong_stride
    }

    fn single_flush(&self, scanout: Scanout) -> bool {
        scanout.bonded && !scanout.command_mode && self.minor >= FIRST_SINGLE_FLUSH_MINOR
    }

    fn flushes(&self, scanout: Scanout, timing: [u32; 2]) -> [(usize, u32); 2] {
        if scanout.beside {
            let bits = scanout.pipe.flush_bit()
                | mixer_flush_bit(BESIDE_ROUTE)
                | FLUSH_CONTROL
                | timing[0];
            return [(self.control(BESIDE_ROUTE) + CONTROL_FLUSH, bits), (0, 0)];
        }
        let left = scanout.pipe.flush_bit() | mixer_flush_bit(0) | FLUSH_CONTROL | timing[0];
        let right = scanout
            .right
            .map_or(0, |pipe| pipe.flush_bit() | mixer_flush_bit(1))
            | timing[1];
        match (scanout.bonded, self.single_flush(scanout)) {
            (true, false) => [
                (self.control(0) + CONTROL_FLUSH, left),
                (self.control(1) + CONTROL_FLUSH, right | FLUSH_CONTROL),
            ],
            _ => [(self.control(0) + CONTROL_FLUSH, left | right), (0, 0)],
        }
    }

    /// Shows the frame at `address` (below 4 GiB) through `scanout` from the next frame.
    pub fn flip(&self, scanout: Scanout, address: u64) {
        for pipe in [Some(scanout.pipe), scanout.right].into_iter().flatten() {
            self.regs
                .write32(self.pipe_base(pipe) + SOURCE_ADDRESS, address as u32);
        }
        for (register, bits) in self.flushes(scanout, [0, 0]) {
            if bits != 0 {
                self.regs.write32(register, bits);
            }
        }
        if scanout.command_mode {
            self.regs.write32(self.control(0) + CONTROL_START, 1);
        }
    }

    /// Whether the last flip through `scanout` was taken.
    pub fn flipped(&self, scanout: Scanout) -> bool {
        self.flushes(scanout, [0, 0])
            .into_iter()
            .all(|(register, bits)| bits == 0 || self.regs.read32(register) & bits == 0)
    }

    /// The widest line one layer mixer blends.
    pub fn mixer_width(&self) -> u32 {
        match WIDE_MIXER_MINORS.contains(&self.minor) {
            true => WIDE_MIXER_WIDTH,
            false => NARROW_MIXER_WIDTH,
        }
    }

    /// Whether `interface` is free to light: no other interface's timing generator is running.
    pub fn interface_free(&self, interface: Interface) -> bool {
        let selected = self.regs.read32(INTERFACE_SELECT);
        (0..INTERFACES).all(|other| {
            let kind = selected >> (other as u32 * INTERFACE_FIELD_BITS) & INTERFACE_FIELD_MASK;
            other == interface.number
                || kind == 0
                || self.regs.read32(self.interface_base(other) + TIMING_ENGINE) == 0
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
        let base = self.mixer_base(mixer);
        self.regs
            .write32(base + MIXER_OUTPUT_SIZE, packed(height, width));
        self.regs.write32(base + MIXER_BORDER, 0);
        let color_out = match right_half {
            true => SPLIT_RIGHT_HALF,
            false => 0,
        };
        self.regs.write32(base + MIXER_COLOR_OUT, color_out);
    }

    fn allocate_shared_memory(&self, pipes: usize) {
        let Some(pool) = self.layout.shared_memory else {
            return;
        };
        let free = pool.blocks - pool.first_free;
        let each = free / pipes;
        let registers = pool.blocks.div_ceil(SMP_CLIENTS_A_REGISTER);
        for index in 0..registers {
            let mut value = self.regs.read32(SMP_WRITE_ALLOCATION + 4 * index);
            for field in 0..SMP_CLIENTS_A_REGISTER {
                let block = index * SMP_CLIENTS_A_REGISTER + field;
                if block < pool.first_free || block >= pool.first_free + each * pipes {
                    continue;
                }
                let client = pool.rgb_clients[(block - pool.first_free) / each];
                let shift = SMP_CLIENT_BITS * field;
                value = value & !(0xff << shift) | client << shift;
            }
            self.regs.write32(SMP_WRITE_ALLOCATION + 4 * index, value);
            self.regs.write32(SMP_READ_ALLOCATION + 4 * index, value);
        }
        let entries = (each as u32 + pool.reserved_a_pipe) * pool.block_bytes / SMP_BYTES_AN_ENTRY;
        let quarter = entries / 4;
        for pipe in [Pipe::Rgb0, Pipe::Rgb1].into_iter().take(pipes) {
            let base = self.pipe_base(pipe);
            for (step, register) in FIFO_WATERMARKS.into_iter().enumerate() {
                self.regs
                    .write32(base + register, quarter * (step as u32 + 1));
            }
        }
    }

    fn set_tear_check(&self, ping_pong: usize, timing: &crate::edid::Timing) {
        let base = self.ping_pong_base(ping_pong);
        let v_total = timing.height + timing.vertical_blank;
        let refresh_hz = (timing.refresh_mhz() / 1000).max(1);
        let clocks_a_line = VSYNC_CLOCK_HZ / (v_total * refresh_hz).max(1);
        let writes = [
            (
                SYNC_CONFIG_VSYNC,
                VSYNC_COUNTER | VSYNC_IN | clocks_a_line & VSYNC_COUNT_MASK,
            ),
            (SYNC_CONFIG_HEIGHT, 2 * v_total),
            (VSYNC_INIT_VALUE, timing.height),
            (READ_POINTER_INTERRUPT, timing.height + 1),
            (START_POSITION, timing.height),
            (
                SYNC_THRESHOLD,
                SYNC_THRESHOLD_LINES << 16 | SYNC_THRESHOLD_LINES,
            ),
            (AUTOREFRESH, 0),
            (TEAR_CHECK, 1),
        ];
        for (register, value) in writes {
            self.regs.write32(base + register, value);
        }
    }

    fn set_interface_timing(&self, interface: Interface, timing: &crate::edid::Timing) {
        let base = self.interface_base(interface.number);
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
    /// `stride` bytes apart) through control path 0: the scanout to flip, or `None` for a mode
    /// two layer mixers do not reach.
    pub fn set_mode(
        &self,
        interface: Interface,
        timing: &crate::edid::Timing,
        address: u64,
        stride: u32,
    ) -> Option<Scanout> {
        let output = Output {
            interface,
            bonded: None,
            command_mode: false,
        };
        self.light(output, timing, address, stride)
    }

    /// Whether a second screen can be lit beside the first ([`Self::light_beside`]).
    pub fn has_route_beside(&self) -> bool {
        self.layout.display_mixers > BESIDE_ROUTE && self.layout.shared_memory.is_none()
    }

    /// Lights `interface` at `timing` beside the screen already shown, from the frame at
    /// `address` (below 4 GiB, rows `stride` bytes apart), through a pipe, a layer mixer and a
    /// control path of its own: the scanout to flip, or `None` on a chip without them or for a
    /// mode one layer mixer does not reach.
    pub fn light_beside(
        &self,
        interface: Interface,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
    ) -> Option<Scanout> {
        if !self.has_route_beside() || timing.width > self.mixer_width() {
            return None;
        }
        let scanout = Scanout {
            pipe: Pipe::Rgb2,
            right: None,
            bonded: false,
            command_mode: false,
            beside: true,
        };
        self.set_pipe(scanout.pipe, timing, (0, timing.width), stride);
        self.set_mixer(BESIDE_ROUTE, timing.width, timing.height, false);
        let control = self.control(BESIDE_ROUTE);
        for (mixer, register) in CONTROL_LAYERS.into_iter().enumerate() {
            let layer = match mixer == BESIDE_ROUTE {
                true => BASE_STAGE << scanout.pipe.stage_shift().unwrap_or(0),
                false => 0,
            };
            self.regs.write32(control + register, layer);
            self.regs
                .write32(control + CONTROL_LAYERS_HIGH + 4 * mixer, 0);
        }
        self.regs.write32(
            control + CONTROL_OPERATION,
            (interface.number as u32 + 1) << INTERFACE_NUMBER_SHIFT,
        );
        self.select_interface(interface);
        self.set_interface_timing(interface, timing);
        self.regs.write32(
            self.pipe_base(scanout.pipe) + SOURCE_ADDRESS,
            address as u32,
        );
        let [(register, bits), _] = self.flushes(scanout, [timing_flush_bit(interface.number), 0]);
        self.regs.write32(register, bits);
        self.regs
            .write32(self.interface_base(interface.number) + TIMING_ENGINE, 1);
        Some(scanout)
    }

    /// Whether `interface`'s timing generator runs.
    pub fn interface_running(&self, interface: Interface) -> bool {
        self.regs
            .read32(self.interface_base(interface.number) + TIMING_ENGINE)
            != 0
    }

    /// Stops `interface`'s timing generator.
    pub fn stop_interface(&self, interface: Interface) {
        self.regs
            .write32(self.interface_base(interface.number) + TIMING_ENGINE, 0);
    }

    fn select_interface(&self, interface: Interface) {
        let shift = interface.number as u32 * INTERFACE_FIELD_BITS;
        let selected = self.regs.read32(INTERFACE_SELECT) & !(INTERFACE_FIELD_MASK << shift);
        self.regs
            .write32(INTERFACE_SELECT, selected | interface.kind << shift);
    }

    fn set_split_display(&self, output: Output) {
        let Some(_) = output.bonded else {
            self.regs.write32(SPLIT_DISPLAY, 0);
            self.regs.write32(SPARE, 0);
            return;
        };
        let (upper, lower) = match output.command_mode {
            true => (INTERFACE_2_SOFTWARE_TRIGGER | SMART_PANEL, SMART_PANEL),
            false => (0, INTERFACE_2_TIMING_SYNC),
        };
        self.regs.write32(SPLIT_DISPLAY_UPPER, upper);
        self.regs.write32(SPLIT_DISPLAY_LOWER, lower);
        self.regs.write32(SPLIT_DISPLAY, 1);
        let single = !output.command_mode && self.minor >= FIRST_SINGLE_FLUSH_MINOR;
        self.regs
            .write32(SPARE, if single { SINGLE_FLUSH } else { 0 });
    }

    /// Lights `output` at `timing`, showing the frame at `address` (below 4 GiB, rows `stride`
    /// bytes apart): the scanout to flip, or `None` for a mode the layer mixers do not reach or
    /// a bonded output that is not DSI interfaces 1 and 2.
    pub fn light(
        &self,
        output: Output,
        timing: &crate::edid::Timing,
        address: u64,
        stride: u32,
    ) -> Option<Scanout> {
        let bonded = output.bonded.is_some();
        if bonded
            && (output.interface != DSI_INTERFACE || output.bonded != Some(SECOND_DSI_INTERFACE))
        {
            return None;
        }
        let split = bonded || timing.width > self.mixer_width();
        let fits = timing.width <= 2 * self.mixer_width()
            && timing.width % 2 == 0
            && self.layout.display_mixers >= 2;
        if split && !fits {
            return None;
        }
        let scanout = Scanout {
            pipe: Pipe::Rgb0,
            right: split.then_some(Pipe::Rgb1),
            bonded,
            command_mode: output.command_mode,
            beside: false,
        };
        let half = match split {
            true => timing.width / 2,
            false => timing.width,
        };
        self.allocate_shared_memory(if split { 2 } else { 1 });
        self.set_pipe(Pipe::Rgb0, timing, (0, half), stride);
        self.set_mixer(0, half, timing.height, false);
        let rgb0 = BASE_STAGE << Pipe::Rgb0.stage_shift().unwrap_or(0);
        let rgb1 = BASE_STAGE << Pipe::Rgb1.stage_shift().unwrap_or(0);
        let mut layers = [[rgb0, 0], [0, 0]];
        if split {
            self.set_pipe(Pipe::Rgb1, timing, (half, half), stride);
            self.set_mixer(1, half, timing.height, !bonded);
            match bonded {
                true => layers[1][1] = rgb1,
                false => layers[0][1] = rgb1,
            }
        }
        let paths = if bonded { 2 } else { 1 };
        let command = match output.command_mode {
            true => COMMAND_MODE,
            false => 0,
        };
        let interfaces = [Some(output.interface), output.bonded];
        for (path, interface) in interfaces.into_iter().enumerate().take(paths) {
            let control = self.control(path);
            for (mixer, layer) in layers[path].iter().enumerate() {
                self.regs.write32(control + CONTROL_LAYERS[mixer], *layer);
                self.regs
                    .write32(control + CONTROL_LAYERS_HIGH + 4 * mixer, 0);
            }
            let interface = interface.unwrap_or(output.interface);
            let mut operation = (interface.number as u32 + 1) << INTERFACE_NUMBER_SHIFT | command;
            if split && !bonded {
                operation |= PACK_SIDE_BY_SIDE;
            }
            self.regs.write32(control + CONTROL_OPERATION, operation);
        }
        let shown = match bonded {
            true => super::qualcomm_dpu::halved(timing),
            false => *timing,
        };
        let mut timing_bits = [0u32; 2];
        for (index, interface) in interfaces.into_iter().flatten().enumerate() {
            self.select_interface(interface);
            timing_bits[index] = timing_flush_bit(interface.number);
            match output.command_mode {
                true => self.set_tear_check(index, &shown),
                false => self.set_interface_timing(interface, &shown),
            }
        }
        self.set_split_display(output);
        for pipe in [Some(scanout.pipe), scanout.right].into_iter().flatten() {
            self.regs
                .write32(self.pipe_base(pipe) + SOURCE_ADDRESS, address as u32);
        }
        if !bonded {
            timing_bits = [timing_bits[0], 0];
        }
        for (register, bits) in self.flushes(scanout, timing_bits) {
            if bits != 0 {
                self.regs.write32(register, bits);
            }
        }
        match output.command_mode {
            true => self.regs.write32(self.control(0) + CONTROL_START, 1),
            false => {
                for interface in interfaces.into_iter().flatten() {
                    self.regs
                        .write32(self.interface_base(interface.number) + TIMING_ENGINE, 1);
                }
            }
        }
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
        assert!(narrow.interface_free(HDMI_INTERFACE));
        let other = FakeRegs::default();
        other.script_reads(0, &[3 << 28]);
        assert!(Mdp5::new(other).is_none());
    }

    #[test]
    fn hdmi_is_free_unless_another_interface_s_timing_generator_runs() {
        let mdp = msm8996();
        mdp.regs.script_reads(INTERFACE_SELECT, &[1 << 8, 1 << 8]);
        mdp.regs.script_reads(mdp.interface_base(1), &[1, 0]);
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
                right: None,
                bonded: false,
                command_mode: false,
                beside: false,
            }
        );
        let writes = mdp.regs.writes();
        let hdmi = mdp.interface_base(3);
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
        assert!(
            mdp.set_mode(HDMI_INTERFACE, &timing(5200, 600_000), 0, 0)
                .is_none()
        );
    }

    #[test]
    fn a_second_screen_takes_the_third_pipe_mixer_and_control_path() {
        let mdp = msm8996();
        let mode = timing(1920, 148_500);
        let scanout = mdp
            .light_beside(HDMI_INTERFACE, &mode, (0x9000_0000, 7680))
            .unwrap();
        let writes = mdp.regs.writes();
        assert!(writes.contains(&(0x18014, 0x9000_0000)));
        assert!(writes.contains(&(0x1408, 1 << 15)));
        assert!(writes.contains(&(0x1414, 4 << 4)));
        assert!(writes.contains(&(0x46004, 2160 << 16 | 1920)));
        assert!(writes.contains(&(0x1418, 1 << 5 | 1 << 8 | 1 << 17 | 1 << 28)));
        assert!(!writes.iter().any(|&(at, _)| (0x1000..0x1400).contains(&at)));
        mdp.flip(scanout, 0x9100_0000);
        let flush = 1 << 5 | 1 << 8 | 1 << 17;
        assert_eq!(mdp.regs.writes().last(), Some(&(0x1418, flush)));
        assert!(
            mdp.light_beside(HDMI_INTERFACE, &timing(3840, 297_000), (0, 0))
                .is_none()
        );
    }

    #[test]
    fn the_msm8916_gives_rgb0_its_shared_memory_and_drives_dsi_without_sync_polarity() {
        let regs = FakeRegs::default();
        regs.script_reads(0, &[1 << 28 | 6 << 16]);
        let mdp = Mdp5::new(regs).unwrap();
        let mode = timing(1280, 74_250);
        mdp.set_mode(DSI_INTERFACE, &mode, 0x9000_0000, 5120)
            .unwrap();
        let writes = mdp.regs.writes();
        assert!(writes.contains(&(0x080, 7 | 7 << 8 | 7 << 16)));
        assert!(writes.contains(&(0x138, 7 | 7 << 8)));
        assert!(writes.contains(&(0x14000 + 0x58, 3072)));
        assert!(writes.contains(&(mdp.interface_base(1) + SYNC_POLARITY, 0)));
        assert!(writes.contains(&(INTERFACE_SELECT, 1 << 8)));
    }

    #[test]
    fn the_msm8974_lights_dsi_on_its_narrow_layout_from_its_shared_memory() {
        let regs = FakeRegs::default();
        regs.script_reads(0, &[1 << 28 | 2 << 16]);
        let mdp = Mdp5::new(regs).unwrap();
        mdp.set_mode(DSI_INTERFACE, &timing(1080, 148_500), 0x9000_0000, 4320)
            .unwrap();
        let writes = mdp.regs.writes();
        assert!(writes.contains(&(0x080, 16 | 16 << 8 | 16 << 16)));
        assert!(writes.contains(&(0x1d00 + 0x58, 3 * 22 * 256 / 4)));
        assert!(writes.contains(&(0x3104, 2160 << 16 | 1080)));
        assert!(writes.contains(&(0x514, 2 << 4)));
        assert_eq!(writes.last(), Some(&(0x12600 + TIMING_ENGINE, 1)));
    }

    #[test]
    fn a_bonded_command_mode_panel_runs_two_control_paths_started_together() {
        let mdp = msm8996();
        let output = Output {
            interface: DSI_INTERFACE,
            bonded: Some(SECOND_DSI_INTERFACE),
            command_mode: true,
        };
        let scanout = mdp
            .light(output, &timing(1440, 300_000), 0x9000_0000, 5760)
            .unwrap();
        assert!(scanout.bonded && scanout.command_mode);
        let writes = mdp.regs.writes();
        assert!(writes.contains(&(0x1000, 1 << 9)));
        assert!(writes.contains(&(0x1204, 1 << 12)));
        assert!(writes.contains(&(0x1014, 2 << 4 | COMMAND_MODE)));
        assert!(writes.contains(&(0x1214, 3 << 4 | COMMAND_MODE)));
        assert!(writes.contains(&(
            SPLIT_DISPLAY_UPPER,
            INTERFACE_2_SOFTWARE_TRIGGER | SMART_PANEL
        )));
        assert!(writes.contains(&(SPLIT_DISPLAY, 1)));
        assert!(writes.contains(&(0x70000 + TEAR_CHECK, 1)));
        assert!(writes.contains(&(0x70800 + TEAR_CHECK, 1)));
        assert!(writes.contains(&(0x45000, 0)));
        assert!(writes.contains(&(0x1218, 1 << 4 | 1 << 7 | 1 << 17 | 1 << 29)));
        assert_eq!(writes.last(), Some(&(0x101c, 1)));
        mdp.flip(scanout, 0x9100_0000);
        assert_eq!(mdp.regs.writes().last(), Some(&(0x101c, 1)));
        assert!(
            !mdp.regs
                .writes()
                .contains(&(mdp.interface_base(1) + TIMING_ENGINE, 1))
        );
    }
}
