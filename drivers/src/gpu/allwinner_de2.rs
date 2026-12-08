//! Allwinner's Display Engine 2 (D548), beside the Arm Mali-400 and 450 of the H3, H5 and A64:
//! the mixer's UI channel the firmware lit, taken over at its mode. A flip writes the channel's
//! top-field address and asks the mixer to apply its double-buffered registers
//! (`GLB_DBUFFER`), which it does at the next frame and then clears. The mixer that feeds HDMI
//! is set to the screen's own mode instead (#197): its size, its blender's background and first
//! pipe, and the first UI channel showing the frame. The pointer is the video channel, routed
//! to the blender's second pipe so it is drawn over the frame, every mixer having one.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the mixers.
pub const COMPATIBLE: [&[u8]; 3] = [
    b"allwinner,sun50i-a64-de2-mixer-0",
    b"allwinner,sun50i-a64-de2-mixer-1",
    b"allwinner,sun8i-h3-de2-mixer-0",
];

/// The mixers that feed the TV TCON, and through it HDMI: the H3's and H5's first, the A64's
/// second.
pub const HDMI_MIXERS: [&[u8]; 2] = [
    b"allwinner,sun8i-h3-de2-mixer-0",
    b"allwinner,sun50i-a64-de2-mixer-1",
];

const GLOBAL_CONTROL: usize = 0x00;
const RUNNING: u32 = 1 << 0;
const DOUBLE_BUFFER: usize = 0x08;
const APPLY: u32 = 1;
const GLOBAL_SIZE: usize = 0x0c;

const BLENDER: usize = 0x1000;
const PIPES: usize = BLENDER;
const FILL_PIPE_0: u32 = 1 << 0;
const FRAME_PIPE: usize = 0;
const CURSOR_PIPE: usize = 1;
const ROUTE: usize = BLENDER + 0x80;
const PREMULTIPLIED: usize = BLENDER + 0x84;
const BACKGROUND: usize = BLENDER + 0x88;
const OUTPUT_SIZE: usize = BLENDER + 0x8c;
const OUTPUT_CONTROL: usize = BLENDER + 0xfc;
const OPAQUE_BLACK: u32 = 0xff00_0000;
const SOURCE_OVER: u32 = 0x0301_0301;

const VIDEO_CHANNEL: usize = 0;
const VIDEO_BASE: usize = 0x2000;
const VIDEO_PITCH: usize = 0x0c;
const VIDEO_TOP_ADDRESS: usize = 0x18;
const VIDEO_OVERLAY_SIZE: usize = 0xe8;
const RGB_INPUT: u32 = 1 << 15;
const VIDEO_GLOBAL_ALPHA: usize = 0xa_a090;
const OPAQUE_LAYER: u32 = 0xff << 24;

const UI_BASE: usize = 0x3000;
const UI_CHANNEL_BYTES: usize = 0x1000;
const CHANNELS_LOOKED_AT: usize = 4;
const ATTRIBUTES: usize = 0x00;
const ENABLED: u32 = 1 << 0;
const LAYER_ALPHA: u32 = 1 << 1;
const ARGB8888: u32 = 0;
const XRGB8888: u32 = 4 << 8;
const LAYER_SIZE: usize = 0x04;
const LAYER_POSITION: usize = 0x08;
const PITCH: usize = 0x0c;
const TOP_LOW_ADDRESS: usize = 0x10;
const TOP_HIGH_ADDRESS: usize = 0x80;
const HIGH_ADDRESS_MASK: u32 = 0xff;
const SIZE: usize = 0x88;
const SIZE_MASK: u32 = 0x1fff;

/// What the firmware left a UI channel showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitLayer {
    pub channel: usize,
    pub address: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

/// One mixer, through its registers in `regs`, with this many UI channels.
#[derive(Debug)]
pub struct Mixer<R: RegisterIo> {
    regs: R,
    ui_channels: usize,
}

fn packed_size(width: u32, height: u32) -> u32 {
    ((height - 1) & SIZE_MASK) << 16 | ((width - 1) & SIZE_MASK)
}

fn blender_input(pipe: usize, register: usize) -> usize {
    BLENDER + 0x04 + 0x10 * pipe + register
}

const PIPE_COLOR: usize = 0x00;
const PIPE_SIZE: usize = 0x04;
const PIPE_POSITION: usize = 0x08;

fn blend_mode(pipe: usize) -> usize {
    BLENDER + 0x90 + 4 * pipe
}

fn pipe_enabled(pipe: usize) -> u32 {
    1 << (8 + pipe)
}

fn route_shift(pipe: usize) -> u32 {
    (pipe as u32) * 4
}

impl<R: RegisterIo> Mixer<R> {
    pub const fn new(regs: R) -> Self {
        Self {
            regs,
            ui_channels: CHANNELS_LOOKED_AT,
        }
    }

    /// The mixer of `compatible`: the A64's second has one UI channel, the others three.
    pub fn for_compatible(regs: R, compatible: &[u8]) -> Self {
        let ui_channels = match compatible {
            b"allwinner,sun50i-a64-de2-mixer-1" => 1,
            _ => 3,
        };
        Self { regs, ui_channels }
    }

    fn channel(channel: usize, register: usize) -> usize {
        UI_BASE + channel * UI_CHANNEL_BYTES + register
    }

    /// The first enabled UI channel with a frame address, as the firmware lit it.
    pub fn lit_layer(&self) -> Option<LitLayer> {
        (0..self.ui_channels).find_map(|channel| {
            let attributes = self.regs.read32(Self::channel(channel, ATTRIBUTES));
            let low = self.regs.read32(Self::channel(channel, TOP_LOW_ADDRESS));
            if attributes & ENABLED == 0 || low == 0 {
                return None;
            }
            let high_place = Self::channel(channel, TOP_HIGH_ADDRESS);
            let high = self.regs.read32(high_place) & HIGH_ADDRESS_MASK;
            let size = self.regs.read32(Self::channel(channel, SIZE));
            Some(LitLayer {
                channel,
                address: u64::from(high) << 32 | u64::from(low),
                width: (size & SIZE_MASK) + 1,
                height: (size >> 16 & SIZE_MASK) + 1,
                stride: self.regs.read32(Self::channel(channel, PITCH)),
            })
        })
    }

    /// Shows the frame at `address` on `channel` from the next frame.
    pub fn flip(&self, channel: usize, address: u64) {
        self.regs
            .write32(Self::channel(channel, TOP_LOW_ADDRESS), address as u32);
        let high = (address >> 32) as u32 & HIGH_ADDRESS_MASK;
        self.regs
            .write32(Self::channel(channel, TOP_HIGH_ADDRESS), high);
        self.regs.write32(DOUBLE_BUFFER, APPLY);
    }

    /// Whether the mixer applied the last flip.
    pub fn flipped(&self) -> bool {
        self.regs.read32(DOUBLE_BUFFER) & APPLY == 0
    }

    /// Sets the mixer to `width` by `height`, showing the frame at `address` (rows `stride`
    /// bytes apart) on its first UI channel over opaque black, every other channel off: the
    /// channel to flip from then on.
    pub fn set_mode(&self, width: u32, height: u32, address: u64, stride: u32) -> usize {
        let size = packed_size(width, height);
        self.regs.write32(GLOBAL_CONTROL, RUNNING);
        self.regs.write32(GLOBAL_SIZE, size);
        self.regs.write32(VIDEO_BASE + ATTRIBUTES, 0);
        for channel in 0..self.ui_channels {
            self.regs.write32(Self::channel(channel, ATTRIBUTES), 0);
        }
        self.regs.write32(BACKGROUND, OPAQUE_BLACK);
        self.regs.write32(OUTPUT_SIZE, size);
        self.regs.write32(OUTPUT_CONTROL, 0);
        self.regs.write32(PREMULTIPLIED, 0);
        for pipe in [FRAME_PIPE, CURSOR_PIPE] {
            self.regs.write32(blend_mode(pipe), SOURCE_OVER);
        }
        self.regs
            .write32(blender_input(FRAME_PIPE, PIPE_COLOR), OPAQUE_BLACK);
        self.regs
            .write32(blender_input(FRAME_PIPE, PIPE_SIZE), size);
        self.regs
            .write32(blender_input(FRAME_PIPE, PIPE_POSITION), 0);
        let frame = 0;
        let layer = |register: usize| Self::channel(frame, register);
        self.regs.write32(layer(LAYER_SIZE), size);
        self.regs.write32(layer(LAYER_POSITION), 0);
        self.regs.write32(layer(PITCH), stride);
        self.regs.write32(layer(SIZE), size);
        self.regs.write32(
            layer(ATTRIBUTES),
            ENABLED | LAYER_ALPHA | XRGB8888 | OPAQUE_LAYER,
        );
        let ui_route = (frame + 1) as u32;
        self.regs
            .write32(ROUTE, ui_route << route_shift(FRAME_PIPE));
        self.regs
            .write32(PIPES, pipe_enabled(FRAME_PIPE) | FILL_PIPE_0);
        self.flip(frame, address);
        frame
    }

    fn output_size(&self) -> (u32, u32) {
        let size = self.regs.read32(GLOBAL_SIZE);
        ((size & SIZE_MASK) + 1, (size >> 16 & SIZE_MASK) + 1)
    }

    /// Shows the `side`-pixel square straight-alpha cursor image at `address` with its top
    /// left at (`x`, `y`) from the next frame: on the video channel, drawn over the frame.
    pub fn show_cursor(&self, address: u64, side: u32, x: i32, y: i32) {
        let video = |register: usize| VIDEO_BASE + register;
        self.regs.write32(video(VIDEO_PITCH), side * 4);
        self.regs
            .write32(video(VIDEO_TOP_ADDRESS), address as u32);
        let alpha = self.regs.read32(VIDEO_GLOBAL_ALPHA) & !OPAQUE_LAYER;
        self.regs
            .write32(VIDEO_GLOBAL_ALPHA, alpha | OPAQUE_LAYER);
        self.regs
            .write32(video(ATTRIBUTES), ENABLED | RGB_INPUT | ARGB8888);
        self.place_cursor(side, x, y);
        let shift = route_shift(CURSOR_PIPE);
        let route = self.regs.read32(ROUTE) & !(0xf << shift);
        self.regs
            .write32(ROUTE, route | (VIDEO_CHANNEL as u32) << shift);
        self.regs
            .write32(blend_mode(CURSOR_PIPE), SOURCE_OVER);
        let pipes = self.regs.read32(PIPES);
        self.regs
            .write32(PIPES, pipes | pipe_enabled(CURSOR_PIPE));
        self.regs.write32(DOUBLE_BUFFER, APPLY);
    }

    fn place_cursor(&self, side: u32, x: i32, y: i32) {
        let (width, height) = self.output_size();
        let column = (x.max(0) as u32).min(width - 1);
        let row = (y.max(0) as u32).min(height - 1);
        let size = packed_size(side.min(width - column), side.min(height - row));
        for register in [VIDEO_BASE + LAYER_SIZE, VIDEO_BASE + VIDEO_OVERLAY_SIZE] {
            self.regs.write32(register, size);
        }
        self.regs
            .write32(blender_input(CURSOR_PIPE, PIPE_SIZE), size);
        self.regs.write32(
            blender_input(CURSOR_PIPE, PIPE_POSITION),
            row << 16 | column,
        );
    }

    /// Moves the cursor's top left to (`x`, `y`) from the next frame.
    pub fn move_cursor(&self, side: u32, x: i32, y: i32) {
        self.place_cursor(side, x, y);
        self.regs.write32(DOUBLE_BUFFER, APPLY);
    }

    /// Hides the cursor from the next frame.
    pub fn hide_cursor(&self) {
        let pipes = self.regs.read32(PIPES) & !pipe_enabled(CURSOR_PIPE);
        self.regs.write32(PIPES, pipes);
        self.regs.write32(VIDEO_BASE + ATTRIBUTES, 0);
        self.regs.write32(DOUBLE_BUFFER, APPLY);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn the_lit_channel_is_found_and_a_flip_applies_at_the_next_frame() {
        let regs = FakeRegs::default();
        regs.script_reads(0x4000, &[1]);
        regs.script_reads(0x4010, &[0x4800_0000]);
        regs.script_reads(0x4088, &[719 << 16 | 1279]);
        regs.script_reads(0x400c, &[5120]);
        let mixer = Mixer::new(regs);
        let lit = mixer.lit_layer().unwrap();
        assert_eq!(
            lit,
            LitLayer {
                channel: 1,
                address: 0x4800_0000,
                width: 1280,
                height: 720,
                stride: 5120,
            }
        );
        mixer.flip(1, 0x4900_0000);
        assert_eq!(
            mixer.regs.writes(),
            vec![(0x4010, 0x4900_0000), (0x4080, 0), (0x08, 1)]
        );
    }

    #[test]
    fn a_mode_lights_the_first_ui_channel_on_the_blenders_first_pipe() {
        let mixer = Mixer::for_compatible(FakeRegs::default(), HDMI_MIXERS[1]);
        assert_eq!(mixer.ui_channels, 1);
        let channel = mixer.set_mode(1920, 1080, 0x4a00_0000, 7680);
        assert_eq!(channel, 0);
        let writes = mixer.regs.writes();
        let size = 1079 << 16 | 1919;
        assert!(writes.contains(&(GLOBAL_SIZE, size)));
        assert!(writes.contains(&(OUTPUT_SIZE, size)));
        assert!(writes.contains(&(0x3000, ENABLED | LAYER_ALPHA | XRGB8888 | OPAQUE_LAYER)));
        assert!(writes.contains(&(0x300c, 7680)));
        assert!(writes.contains(&(ROUTE, 1)));
        assert!(writes.contains(&(PIPES, 1 << 8 | 1)));
        assert_eq!(writes.last(), Some(&(DOUBLE_BUFFER, APPLY)));
    }

    #[test]
    fn the_cursor_rides_the_video_channel_on_the_second_pipe_cut_at_the_screen_edge() {
        let regs = FakeRegs::default();
        regs.script_reads(GLOBAL_SIZE, &[1079 << 16 | 1919]);
        regs.script_reads(ROUTE, &[1]);
        regs.script_reads(PIPES, &[1 << 8 | 1]);
        let mixer = Mixer::new(regs);
        mixer.show_cursor(0x4f00_0000, 64, 1900, -5);
        let writes = mixer.regs.writes();
        assert!(writes.contains(&(VIDEO_BASE + VIDEO_PITCH, 256)));
        assert!(writes.contains(&(VIDEO_BASE + VIDEO_TOP_ADDRESS, 0x4f00_0000)));
        assert!(writes.contains(&(blender_input(1, PIPE_SIZE), 63 << 16 | 19)));
        assert!(writes.contains(&(blender_input(1, PIPE_POSITION), 1900)));
        assert!(writes.contains(&(ROUTE, 1)));
        assert!(writes.contains(&(PIPES, 1 << 9 | 1 << 8 | 1)));
        mixer.hide_cursor();
        assert!(mixer.regs.writes().contains(&(PIPES, 0)));
    }
}
