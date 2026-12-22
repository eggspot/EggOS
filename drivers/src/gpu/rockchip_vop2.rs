//! Rockchip's VOP2 (#197), the display controller of the RK3566, RK3568 and RK3588: windows
//! (clusters, and smart or esmart windows) are mixed by an overlay into up to four video ports,
//! each with its own timing and output. A window the firmware lit is taken over at its mode,
//! flipped by its frame address and the port's configuration-done bit, which the VOP2 applies
//! at the port's next frame start. A port the driver lights itself shows esmart window 0 alone
//! on port 0 at a timing, the window above it (esmart 1) being the cursor, mixed by its own
//! alpha. On the RK3588 port 0 feeds the first HDMI transmitter, its core clock a quarter of the
//! pixel clock (#223); above 600 MHz the port's clock is itself a quarter of the pixel clock
//! and nothing further divides it (#233). Every port has windows and overlay layers of its own,
//! so a second instance on another port shows a second screen without touching the first's
//! (#236): ports 0 and 1 a window and a cursor window each, port 2 a cluster window. A line wider
//! than one window reads takes ports 0 and 1 of the RK3588 together (#237): port 0 scans it out
//! at its full width, a window on each port reading half of it. Places and fields are from the
//! RK3568 and RK3588 TRMs' VOP2 chapters, read alongside `rockchip_drm_vop2.c`,
//! `rockchip_drm_vop2.h` and `rockchip_vop2_reg.c` in Linux's `drivers/gpu/drm/rockchip`.

use super::dsc::Dsc;
use super::rockchip_vop2_dsc as compressor;
use crate::io::RegisterIo;

/// The device tree `compatible` strings of the VOP2s this driver knows.
pub const COMPATIBLE: [&[u8]; 3] = [
    b"rockchip,rk3566-vop",
    b"rockchip,rk3568-vop",
    b"rockchip,rk3588-vop",
];

const CONFIG_DONE: usize = 0x0000;
const CONFIG_DONE_GLOBAL: u32 = 1 << 15;
const DISPLAY_INTERFACES: usize = 0x0028;
const DISPLAY_INTERFACE_POLARITY: usize = 0x0030;
const RK3568_HDMI: u32 = 1 << 1;
const RK3568_HDMI_MUX_SHIFT: u32 = 10;
const RK3568_HDMI_POLARITY_SHIFT: u32 = 4;
const RK3568_MIPI_0: u32 = 1 << 4;
const RK3568_MIPI_0_MUX_SHIFT: u32 = 16;
const RK3568_MIPI_POLARITY_SHIFT: u32 = 16;
const DISPLAY_INTERFACE_CONTROL: usize = 0x002c;
const RK3588_HDMI0: u32 = 1 << 3;
const RK3588_HDMI1: u32 = 1 << 5;
const CLUSTER_CONTROL: usize = 0x100;
const CLUSTER_ENABLED: u32 = 1 << 0;
const RK3588_HDMI_ENABLES: [u32; 2] = [RK3588_HDMI0, RK3588_HDMI1];
const RK3588_HDMI_PORT_SHIFTS: [u32; 2] = [16, 18];
const RK3588_HDMI_DIVIDER_SHIFTS: [u32; 2] = [16, 20];
const RK3588_HDMI_DIVIDERS_MASK: u32 = 0x3 | 1 << 2;
const RK3588_HDMI_DIVIDERS: u32 = 2 | 1 << 2;
const RK3588_IMMEDIATE_POLARITY: u32 = 1 << 28;
const RK3588_PORT_CLOCK_CONTROL: usize = 0x0c;
const RK3588_CORE_CLOCK_QUARTER: u32 = 2;
const RK3588_CLOCKS_UNDIVIDED: u32 = 0;
const RK3588_HDMI_CLOCK_HALVED: u32 = 1;
const POWERED_DOWN: usize = 0x0034;
const POWER_STATUS: usize = 0x0060;
const POWER_STATUS_SHIFT: u32 = 8;
const POWER_COMPRESSOR: u32 = 5;
const POWER_ESMART: u32 = 7;
const POWER_POLLS: u32 = 10_000;
const SPLIT_LINE: usize = 0x0058;
const SPLIT_LINE_ON: u32 = 1 << 16;
const RIGHT_HALF_PORT: usize = 1;

/// The widest line one window and one video port read, in pixels.
pub const WIDEST_PORT: u32 = 4096;
/// The widest line two of the RK3588's video ports scan out together, in pixels.
pub const WIDEST_SPLIT: u32 = 7680;

/// The fastest display clock an RK3588 video port takes, in kHz: a faster picture runs it at a
/// quarter of its pixel clock, four pixels a clock.
pub const RK3588_FASTEST_DCLK_KHZ: u32 = 600_000;

/// The display clock an RK3588 video port runs at for a picture of `pixel_khz`.
pub fn rk3588_display_clock_khz(pixel_khz: u32) -> u32 {
    match pixel_khz > RK3588_FASTEST_DCLK_KHZ {
        true => pixel_khz / 4,
        false => pixel_khz,
    }
}
const PORT_INTERRUPT_CLEAR: usize = 0x00a4;
const PORT_INTERRUPT_RAW: usize = 0x00ac;
const PORT_INTERRUPT_STRIDE: usize = 0x10;
const FRAME_START: u32 = 1 << 0;
const PORTS: usize = 0x0c00;
const PORT_STRIDE: usize = 0x0100;
const PORT_DISPLAY_CONTROL: usize = 0x00;
const PORT_STANDBY: u32 = 1 << 31;
const PORT_OUT_MODE_MASK: u32 = 0xf;
const PORT_BACKGROUND: usize = 0x2c;
const PORT_BACKGROUND_BLACK: u32 = 1 << 31;
const PORT_PRE_SCAN: usize = 0x30;
const PRE_SCAN_LEAST_SYNC: u32 = 8;
const PORT_POST_HACTIVE: usize = 0x34;
const PORT_POST_VACTIVE: usize = 0x38;
const PORT_POST_SCALE: usize = 0x3c;
const POST_SCALE_ONE: u32 = 0x1000 << 16 | 0x1000;
const PORT_POST_SCALE_CONTROL: usize = 0x40;
const PORT_HTOTAL_HSYNC_END: usize = 0x48;
const PORT_HACTIVE_START_END: usize = 0x4c;
const PORT_VTOTAL_VSYNC_END: usize = 0x50;
const PORT_VACTIVE_START_END: usize = 0x54;
const OVERLAY_CONTROL: usize = 0x0600;
const LAYER_SELECT_NOW: u32 = 1 << 28;
const OVERLAY_LAYER_SELECT: usize = 0x0604;
const OVERLAY_PORT_SELECT: usize = 0x0608;
const PORT_LAYERS_NONE: u32 = 8;
const PORT_LAYERS_SHIFT: u32 = 4;
const PORT_FIELDS: u32 = 0xffff_0000;
const MOST_WINDOWS: usize = 8;
/// The video ports the driver has windows for; the RK3588's fourth has none.
pub const PORTS_WITH_WINDOWS: usize = 3;
const MIXER_STRIDE: usize = 0x10;
const BACKGROUND_MIX: usize = 0x06e0;
const BACKGROUND_DELAY_SHIFT: u32 = 24;
const CLUSTER_DELAYS: usize = 0x06f0;
const ESMART_DELAYS: usize = 0x06f8;
const FIRST_CLUSTER: usize = 4;
const MIX0_SOURCE_COLOR: usize = 0x0650;
const MIX0_DESTINATION_COLOR: usize = 0x0654;
const MIX0_SOURCE_ALPHA: usize = 0x0658;
const MIX0_DESTINATION_ALPHA: usize = 0x065c;
const STRAIGHT_PER_PIXEL_OVER: [u32; 4] = [0x00ff_0125, 0x00ff_0060, 0x0000_0024, 0x0000_0074];
const WINDOW_ENABLED: u32 = 1 << 0;
const FORMAT_SHIFT: u32 = 1;
const FORMAT_MASK: u32 = 0x1f;
const FORMAT_ARGB8888: u32 = 0;
const HALF_MASK: u32 = 0x1fff;
const BYTES_PER_PIXEL: u32 = 4;

/// Which VOP2 it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    /// The RK3568's, whose second window of each kind only mirrors the first: no cursor.
    Rk3566,
    Rk3568,
    Rk3588,
}

impl Chip {
    /// The chip of device-tree `compatible` string `compatible`.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"rockchip,rk3566-vop" => Some(Self::Rk3566),
            b"rockchip,rk3568-vop" => Some(Self::Rk3568),
            b"rockchip,rk3588-vop" => Some(Self::Rk3588),
            _ => None,
        }
    }

    fn windows(self) -> &'static [Window] {
        match self {
            Self::Rk3566 | Self::Rk3568 => &RK3568_WINDOWS,
            Self::Rk3588 => &RK3588_WINDOWS,
        }
    }

    fn mixers(self) -> u32 {
        match self {
            Self::Rk3566 | Self::Rk3568 => 5,
            Self::Rk3588 => 7,
        }
    }

    fn background_delay(self, port: usize) -> u32 {
        match (self, port) {
            (Self::Rk3566 | Self::Rk3568, 0) => 42,
            (Self::Rk3566 | Self::Rk3568, _) => 40,
            (Self::Rk3588, 0 | 1) => 54,
            (Self::Rk3588, _) => 52,
        }
    }

    fn window_delay(self, cluster: bool) -> u32 {
        match (self, cluster) {
            (Self::Rk3566 | Self::Rk3568, true) => 0,
            (Self::Rk3566 | Self::Rk3568, false) => 20,
            (Self::Rk3588, true) => 4 << 8 | 4,
            (Self::Rk3588, false) => 23,
        }
    }
}

/// A window: where its registers start, its id in the overlay's layer selection, the bits of
/// the overlay's port selection naming its port, and whether it is a cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    base: usize,
    layer: u32,
    port_shift: u32,
    cluster: bool,
}

const fn window(base: usize, layer: u32, port_shift: u32, cluster: bool) -> Window {
    Window {
        base,
        layer,
        port_shift,
        cluster,
    }
}

const RK3568_WINDOWS: [Window; 6] = [
    window(0x1800, 2, 24, false),
    window(0x1a00, 6, 26, false),
    window(0x1c00, 3, 28, false),
    window(0x1e00, 7, 30, false),
    window(0x1000, 0, 16, true),
    window(0x1200, 1, 18, true),
];

const RK3588_WINDOWS: [Window; 8] = [
    window(0x1800, 2, 24, false),
    window(0x1a00, 3, 26, false),
    window(0x1c00, 6, 28, false),
    window(0x1e00, 7, 30, false),
    window(0x1000, 0, 16, true),
    window(0x1200, 1, 18, true),
    window(0x1400, 4, 20, true),
    window(0x1600, 5, 22, true),
];

impl Window {
    fn control(&self) -> usize {
        self.base + if self.cluster { 0x00 } else { 0x10 }
    }

    fn address(&self) -> usize {
        self.base + if self.cluster { 0x10 } else { 0x14 }
    }

    fn virtual_width(&self) -> usize {
        self.base + if self.cluster { 0x18 } else { 0x1c }
    }

    fn active_size(&self) -> usize {
        self.base + 0x20
    }

    fn display_size(&self) -> usize {
        self.base + 0x24
    }

    fn display_start(&self) -> usize {
        self.base + 0x28
    }
}

/// What the firmware left a window showing, and on which port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitWindow {
    pub window: usize,
    pub port: usize,
    pub address: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

/// The window each video port shows its frame through, and its cursor window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortWindows([(usize, Option<usize>); PORTS_WITH_WINDOWS]);

impl PortWindows {
    const HOME: Self = Self([(0, Some(1)), (2, Some(3)), (4, None)]);

    fn give(&mut self, window: usize, port: usize) {
        let Some(&(previous, _)) = self.0.get(port) else {
            return;
        };
        for (frame, cursor) in &mut self.0 {
            if *frame == window {
                *frame = previous;
            }
            if *cursor == Some(window) {
                *cursor = Some(previous);
            }
        }
        self.0[port].0 = window;
    }

    fn with_split_line(&self) -> Self {
        let (third, _) = self.0[2];
        let left = [0, 2, 4]
            .into_iter()
            .find(|&left| third != left && third != left + 1)
            .unwrap_or(0);
        Self([(left, None), (left + 1, None), (third, None)])
    }

    fn first_layer(&self, port: usize) -> usize {
        self.0
            .iter()
            .take(port)
            .map(|(_, cursor)| 1 + usize::from(cursor.is_some()))
            .sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vop2Output {
    Hdmi(usize),
    Mipi0,
}

/// One VOP2, through its registers in `regs`, flipping window `window` on port `port`.
#[derive(Debug)]
pub struct Vop2<R: RegisterIo> {
    regs: R,
    chip: Chip,
    window: usize,
    port: usize,
    home_port: usize,
    windows: PortWindows,
    cursor: bool,
    right_half: Option<(usize, u32)>,
}

impl<R: RegisterIo> Vop2<R> {
    /// The VOP2 behind `regs`, lighting its outputs on video port 0.
    pub const fn new(regs: R, chip: Chip) -> Self {
        Self::on_port(regs, chip, 0, PortWindows::HOME)
    }

    /// The same VOP2 showing a further screen: its outputs lit on video port `port` (0 to 2)
    /// through that port's window of `windows`, which the first instance gives.
    pub const fn on_port(regs: R, chip: Chip, port: usize, windows: PortWindows) -> Self {
        let port = if port < PORTS_WITH_WINDOWS { port } else { 0 };
        Self {
            regs,
            chip,
            window: windows.0[port].0,
            port,
            home_port: port,
            windows,
            cursor: false,
            right_half: None,
        }
    }

    /// Which window each port shows, the one the firmware lit on its own port.
    pub fn port_windows(&self) -> PortWindows {
        self.windows
    }

    /// The video port this instance lights its outputs on.
    pub fn home_port(&self) -> usize {
        self.home_port
    }

    /// The video port shown.
    pub fn output_port(&self) -> usize {
        self.port
    }

    /// The widest line this instance lights: two ports' together when it has the RK3588's first
    /// and nothing shows on the second, none when its port reads the first one's right half.
    pub fn widest_line(&self) -> u32 {
        if self.home_port == RIGHT_HALF_PORT && self.line_split() {
            return 0;
        }
        let free = self.line_split() || !self.shows_window(RIGHT_HALF_PORT);
        match self.chip == Chip::Rk3588 && self.home_port == 0 && free {
            true => WIDEST_SPLIT,
            false => WIDEST_PORT,
        }
    }

    fn shows_window(&self, port: usize) -> bool {
        let ports = self.regs.read32(OVERLAY_PORT_SELECT);
        self.chip.windows().iter().any(|window| {
            (ports >> window.port_shift & 0x3) as usize == port
                && self.regs.read32(window.control()) & WINDOW_ENABLED != 0
        })
    }

    fn line_split(&self) -> bool {
        self.chip == Chip::Rk3588 && self.regs.read32(SPLIT_LINE) & SPLIT_LINE_ON != 0
    }

    fn split_line(&self, on: bool) {
        let others = self.regs.read32(SPLIT_LINE) & !SPLIT_LINE_ON;
        let split = if on { SPLIT_LINE_ON } else { 0 };
        self.regs.write32(SPLIT_LINE, others | split);
    }

    fn arrangement(&self) -> PortWindows {
        match self.line_split() {
            true => self.windows.with_split_line(),
            false => self.windows,
        }
    }

    fn powered(&self, part: u32) -> bool {
        self.regs.read32(POWER_STATUS) >> (POWER_STATUS_SHIFT + part) & 1 != 0
    }

    fn power_up(&self, part: u32) {
        if self.powered(part) {
            return;
        }
        let down = self.regs.read32(POWERED_DOWN);
        self.regs.write32(POWERED_DOWN, down & !(1 << part));
        let _ = (0..POWER_POLLS).any(|_| self.powered(part));
    }

    fn power_window(&self, window: usize) {
        if self.chip != Chip::Rk3588 {
            return;
        }
        match window.checked_sub(FIRST_CLUSTER) {
            Some(cluster) => {
                self.power_up(0);
                self.power_up(cluster as u32);
            }
            None if window > 0 => self.power_up(POWER_ESMART),
            None => {}
        }
    }

    fn stop_compressor(&self) {
        if self.powered(POWER_COMPRESSOR) {
            compressor::stop(&self.regs);
            let down = self.regs.read32(POWERED_DOWN);
            self.regs
                .write32(POWERED_DOWN, down | 1 << POWER_COMPRESSOR);
        }
    }

    /// Stops the port: its window off and the port in standby from the next frame.
    pub fn stop(&self) {
        let split = self.home_port == 0 && self.line_split();
        let window = match split {
            true => self.windows.with_split_line().0[0].0,
            false => self.window,
        };
        self.regs.write32(self.chip.windows()[window].control(), 0);
        if split {
            self.regs
                .write32(self.chip.windows()[window + 1].control(), 0);
        }
        if self.chip == Chip::Rk3588 && self.home_port == 0 {
            self.stop_compressor();
        }
        let control = self.regs.read32(self.port_register(PORT_DISPLAY_CONTROL));
        self.regs.write32(
            self.port_register(PORT_DISPLAY_CONTROL),
            control | PORT_STANDBY,
        );
        self.config_done_with(split);
        if split {
            self.split_line(false);
        }
    }

    fn port_register(&self, register: usize) -> usize {
        PORTS + self.port * PORT_STRIDE + register
    }

    /// The first window the firmware lit, enabled at 32 bits a pixel; the VOP2 then flips it.
    pub fn take_lit_window(&mut self) -> Option<LitWindow> {
        let ports = self.regs.read32(OVERLAY_PORT_SELECT);
        let windows = self.chip.windows();
        let (index, window) = windows.iter().enumerate().find(|(_, window)| {
            let control = self.regs.read32(window.control());
            control & WINDOW_ENABLED != 0
                && control >> FORMAT_SHIFT & FORMAT_MASK == FORMAT_ARGB8888
        })?;
        let size = self.regs.read32(window.active_size());
        let words = self.regs.read32(window.virtual_width()) & 0xffff;
        let address = u64::from(self.regs.read32(window.address()));
        let port = (ports >> window.port_shift & 0x3) as usize;
        self.window = index;
        self.port = port;
        self.windows.give(index, port);
        (address != 0).then_some(LitWindow {
            window: index,
            port,
            address,
            width: (size & HALF_MASK) + 1,
            height: (size >> 16 & HALF_MASK) + 1,
            stride: words * BYTES_PER_PIXEL,
        })
    }

    fn config_done(&self) {
        self.config_done_with(self.right_half.is_some());
    }

    fn config_done_with(&self, split: bool) {
        let ports = 1 << self.port | u32::from(split) << RIGHT_HALF_PORT;
        self.regs
            .write32(CONFIG_DONE, ports << 16 | ports | CONFIG_DONE_GLOBAL);
    }

    /// Shows the frame at `address` (below 4 GiB) from the port's next frame start.
    pub fn flip(&self, address: u64) {
        let clear = PORT_INTERRUPT_CLEAR + self.port * PORT_INTERRUPT_STRIDE;
        self.regs.write32(clear, FRAME_START << 16 | FRAME_START);
        let window = self.chip.windows()[self.window];
        self.regs.write32(window.address(), address as u32);
        if let Some((right, offset)) = self.right_half {
            let window = self.chip.windows()[right];
            self.regs.write32(window.address(), address as u32 + offset);
        }
        self.config_done();
    }

    /// Whether a frame started since the last flip, so the port shows what it named.
    pub fn flipped(&self) -> bool {
        let raw = PORT_INTERRUPT_RAW + self.port * PORT_INTERRUPT_STRIDE;
        self.regs.read32(raw) & FRAME_START != 0
    }

    /// Lights port 0 on HDMI (the RK3568's) at `timing`, showing esmart window 0 alone with
    /// the frame at `address` (below 4 GiB), rows `stride` bytes apart; the display clock is
    /// the caller's to set.
    pub fn set_mode(&mut self, timing: &crate::edid::Timing, address: u64, stride: u32) {
        self.set_mode_on(timing, (address, stride), Vop2Output::Hdmi(0), None);
    }

    /// Lights port 0 like [`Self::set_mode`] on the RK3568's first MIPI DSI output instead of
    /// HDMI.
    pub fn set_dsi_mode(&mut self, timing: &crate::edid::Timing, address: u64, stride: u32) {
        self.set_mode_on(timing, (address, stride), Vop2Output::Mipi0, None);
    }

    /// Lights the port like [`Self::set_mode`] on the RK3588's HDMI output `hdmi` (0 or 1), a
    /// line wider than [`WIDEST_PORT`] over ports 0 and 1 together ([`Self::widest_line`]), and
    /// compressed as `dsc` says, which only output 0 is above 600 MHz.
    pub fn set_hdmi_mode(
        &mut self,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        hdmi: usize,
        dsc: Option<&Dsc>,
    ) {
        let output = Vop2Output::Hdmi(hdmi.min(1));
        self.set_mode_on(timing, (address, stride), output, dsc);
    }

    fn set_mode_on(
        &mut self,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        output: Vop2Output,
        dsc: Option<&Dsc>,
    ) {
        let mipi = output == Vop2Output::Mipi0;
        self.port = self.home_port;
        let split = timing.width > WIDEST_PORT && self.widest_line() > WIDEST_PORT;
        if self.chip == Chip::Rk3588 && self.port == 0 {
            self.split_line(split);
            if dsc.is_none() {
                self.stop_compressor();
            }
        }
        let windows = match split {
            true => self.windows.with_split_line(),
            false => self.arrangement(),
        };
        self.window = windows.0[self.port].0;
        let shown_width = timing.width >> u32::from(split);
        self.right_half = split.then_some((self.window + 1, shown_width * BYTES_PER_PIXEL));
        let pair = |high: u32, low: u32| (high & HALF_MASK) << 16 | low & HALF_MASK;
        let along_line = |high: u32, low: u32| high << 16 | low;
        let h_start = timing.horizontal_blank - timing.horizontal_sync_offset;
        let v_start = timing.vertical_blank - timing.vertical_sync_offset;
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let horizontal = along_line(h_start, h_start + timing.width);
        let vertical = pair(v_start, v_start + timing.height);
        self.regs.write32(
            self.port_register(PORT_HTOTAL_HSYNC_END),
            along_line(h_total, timing.horizontal_sync_width),
        );
        self.regs
            .write32(self.port_register(PORT_HACTIVE_START_END), horizontal);
        self.regs.write32(
            self.port_register(PORT_VTOTAL_VSYNC_END),
            pair(v_total, timing.vertical_sync_width),
        );
        self.regs
            .write32(self.port_register(PORT_VACTIVE_START_END), vertical);
        match self.chip {
            Chip::Rk3588 => self
                .regs
                .write32(self.port_register(PORT_BACKGROUND), PORT_BACKGROUND_BLACK),
            Chip::Rk3566 | Chip::Rk3568 => {
                for (register, value) in [
                    (PORT_POST_HACTIVE, horizontal),
                    (PORT_POST_VACTIVE, vertical),
                    (PORT_POST_SCALE, POST_SCALE_ONE),
                    (PORT_POST_SCALE_CONTROL, 0),
                ] {
                    self.regs.write32(self.port_register(register), value);
                }
            }
        }
        let size = pair(timing.height - 1, shown_width - 1);
        self.show_frame(self.window, (address as u32, stride), size);
        if let Some((right, offset)) = self.right_half {
            self.show_frame(right, (address as u32 + offset, stride), size);
        }
        self.route_layers(&windows);
        self.set_delays(&windows, timing);
        if self.chip != Chip::Rk3588 {
            let (enable, mux_shift, polarity_shift) = match mipi {
                true => (
                    RK3568_MIPI_0,
                    RK3568_MIPI_0_MUX_SHIFT,
                    RK3568_MIPI_POLARITY_SHIFT,
                ),
                false => (
                    RK3568_HDMI,
                    RK3568_HDMI_MUX_SHIFT,
                    RK3568_HDMI_POLARITY_SHIFT,
                ),
            };
            let interfaces = self.regs.read32(DISPLAY_INTERFACES) & !(0x3 << mux_shift);
            self.regs.write32(
                DISPLAY_INTERFACES,
                interfaces | enable | (self.port as u32) << mux_shift,
            );
            let polarity = u32::from(timing.horizontal_sync_positive)
                | u32::from(timing.vertical_sync_positive) << 1;
            let pins = self.regs.read32(DISPLAY_INTERFACE_POLARITY) & !(0xf << polarity_shift);
            self.regs.write32(
                DISPLAY_INTERFACE_POLARITY,
                pins | polarity << polarity_shift,
            );
        }
        if let (Chip::Rk3588, Vop2Output::Hdmi(hdmi)) = (self.chip, output) {
            self.route_rk3588_hdmi(
                hdmi,
                timing.clock_khz > RK3588_FASTEST_DCLK_KHZ,
                dsc.is_some(),
            );
        }
        if let Some(dsc) = dsc {
            self.power_up(POWER_COMPRESSOR);
            compressor::configure(&self.regs, self.port, timing, dsc);
        }
        let control = self.regs.read32(self.port_register(PORT_DISPLAY_CONTROL))
            & !(PORT_STANDBY | PORT_OUT_MODE_MASK);
        self.regs
            .write32(self.port_register(PORT_DISPLAY_CONTROL), control);
        self.cursor = !split && self.chip != Chip::Rk3566 && self.cursor_window().is_some();
        self.config_done();
        if dsc.is_some() {
            compressor::start(&self.regs);
        }
    }

    fn show_frame(&self, index: usize, (address, stride): (u32, u32), size: u32) {
        self.power_window(index);
        let window = self.chip.windows()[index];
        self.regs.write32(window.address(), address);
        self.regs
            .write32(window.virtual_width(), stride / BYTES_PER_PIXEL);
        self.regs.write32(window.active_size(), size);
        self.regs.write32(window.display_size(), size);
        self.regs.write32(window.display_start(), 0);
        self.regs.write32(window.control(), WINDOW_ENABLED);
        if window.cluster {
            self.regs
                .write32(window.base + CLUSTER_CONTROL, CLUSTER_ENABLED);
        }
    }

    fn set_delays(&self, arrangement: &PortWindows, timing: &crate::edid::Timing) {
        let split = self.right_half.is_some();
        let clocks = match split {
            true => timing.width.div_ceil(4),
            false => timing.width.div_ceil(2),
        };
        let sync = timing.horizontal_sync_width.max(PRE_SCAN_LEAST_SYNC);
        let mut layers = 0;
        for (port, &(frame, cursor)) in arrangement.0.iter().enumerate() {
            for index in [Some(frame), cursor].into_iter().flatten() {
                self.set_window_delay(index);
                layers += 1;
            }
            let bypassed = 2 * self.chip.mixers().saturating_sub(layers - 1);
            let delay = self.chip.background_delay(port) - bypassed;
            let mix = BACKGROUND_MIX + 4 * port;
            let mixed = self.regs.read32(mix);
            let before = mixed >> BACKGROUND_DELAY_SHIFT;
            let pre_scan = PORTS + port * PORT_STRIDE + PORT_PRE_SCAN;
            if port == self.port || split && port == RIGHT_HALF_PORT {
                self.regs
                    .write32(pre_scan, (delay + clocks - 1) << 16 | sync);
            } else if before != 0 && before != delay {
                let moved = delay.wrapping_sub(before) << 16;
                let current = self.regs.read32(pre_scan);
                self.regs.write32(pre_scan, current.wrapping_add(moved));
            } else {
                continue;
            }
            let kept = mixed & ((1 << BACKGROUND_DELAY_SHIFT) - 1);
            self.regs
                .write32(mix, kept | delay << BACKGROUND_DELAY_SHIFT);
        }
    }

    fn set_window_delay(&self, index: usize) {
        let cluster = index.checked_sub(FIRST_CLUSTER);
        let (register, shift, mask) = match cluster {
            Some(cluster) => (
                CLUSTER_DELAYS + 4 * (cluster / 2),
                16 * (cluster % 2) as u32,
                0xffff,
            ),
            None => (ESMART_DELAYS, 8 * index as u32, 0xff),
        };
        let others = self.regs.read32(register) & !(mask << shift);
        let delay = self.chip.window_delay(cluster.is_some());
        self.regs.write32(register, others | delay << shift);
    }

    fn route_layers(&self, arrangement: &PortWindows) {
        let windows = self.chip.windows();
        let control = self.regs.read32(OVERLAY_CONTROL);
        self.regs
            .write32(OVERLAY_CONTROL, control | LAYER_SELECT_NOW);
        let mut ports = self.regs.read32(OVERLAY_PORT_SELECT) & PORT_FIELDS;
        let mut order = [0usize; MOST_WINDOWS];
        let mut placed = 0;
        for (port, &(frame, cursor)) in arrangement.0.iter().enumerate() {
            for index in [Some(frame), cursor].into_iter().flatten() {
                let shift = windows[index].port_shift;
                ports = ports & !(0x3 << shift) | (port as u32) << shift;
                order[placed] = index;
                placed += 1;
            }
            ports |= (placed as u32 - 1) << (PORT_LAYERS_SHIFT * port as u32);
        }
        if self.chip == Chip::Rk3588 {
            ports |= PORT_LAYERS_NONE << (PORT_LAYERS_SHIFT * PORTS_WITH_WINDOWS as u32);
        }
        for index in 0..windows.len() {
            if !order[..placed].contains(&index) {
                order[placed] = index;
                placed += 1;
            }
        }
        let mut select = self.regs.read32(OVERLAY_LAYER_SELECT);
        for (layer, &index) in order[..placed].iter().enumerate() {
            let shift = 4 * layer as u32;
            select = select & !(0xf << shift) | windows[index].layer << shift;
        }
        self.regs.write32(OVERLAY_PORT_SELECT, ports);
        self.regs.write32(OVERLAY_LAYER_SELECT, select);
    }

    fn cursor_window(&self) -> Option<Window> {
        let (_, cursor) = self.windows.0.get(self.port)?;
        let window = self.chip.windows()[(*cursor)?];
        (!window.cluster).then_some(window)
    }

    /// Shows the `size` by `size` ARGB image at `address` (below 4 GiB) as the cursor, its top
    /// left at (`x`, `y`): the port's cursor window over its frame's on a port this driver lit;
    /// false where the firmware's layers are kept or the port has no cursor window.
    pub fn show_cursor(&self, address: u64, size: u32, x: i32, y: i32) -> bool {
        let Some(window) = self.cursor_window().filter(|_| self.cursor) else {
            return false;
        };
        let extent = (size - 1) << 16 | (size - 1);
        self.power_window(self.windows.0[self.port].1.unwrap_or(0));
        self.regs.write32(window.address(), address as u32);
        self.regs.write32(window.virtual_width(), size);
        self.regs.write32(window.active_size(), extent);
        self.regs.write32(window.display_size(), extent);
        self.place_cursor(window, x, y);
        let mixer = MIXER_STRIDE * self.windows.first_layer(self.port);
        for (register, value) in [
            MIX0_SOURCE_COLOR,
            MIX0_DESTINATION_COLOR,
            MIX0_SOURCE_ALPHA,
            MIX0_DESTINATION_ALPHA,
        ]
        .into_iter()
        .zip(STRAIGHT_PER_PIXEL_OVER)
        {
            self.regs.write32(mixer + register, value);
        }
        self.regs.write32(window.control(), WINDOW_ENABLED);
        self.config_done();
        true
    }

    fn place_cursor(&self, window: Window, x: i32, y: i32) {
        let column = x.max(0) as u32 & HALF_MASK;
        let row = y.max(0) as u32 & HALF_MASK;
        self.regs
            .write32(window.display_start(), row << 16 | column);
    }

    /// Moves the cursor's top left to (`x`, `y`) from the next frame.
    pub fn move_cursor(&self, x: i32, y: i32) {
        if let Some(window) = self.cursor_window().filter(|_| self.cursor) {
            self.place_cursor(window, x, y);
            self.config_done();
        }
    }

    /// Hides the cursor from the next frame.
    pub fn hide_cursor(&self) {
        if let Some(window) = self.cursor_window().filter(|_| self.cursor) {
            self.regs.write32(window.control(), 0);
            self.config_done();
        }
    }

    /// Whether this driver set the port up, so the cursor window is free.
    pub fn has_cursor(&self) -> bool {
        self.cursor
    }

    /// Whether the firmware feeds the RK3568's HDMI transmitter from a port.
    pub fn hdmi_enabled(&self) -> bool {
        let interfaces = self.regs.read32(DISPLAY_INTERFACES);
        match self.chip {
            Chip::Rk3566 | Chip::Rk3568 => interfaces & RK3568_HDMI != 0,
            Chip::Rk3588 => interfaces & (RK3588_HDMI0 | RK3588_HDMI1) != 0,
        }
    }

    /// Whether HDMI output `output` (0, or 1 on the RK3588) is fed from a port.
    pub fn feeds_hdmi(&self, output: usize) -> bool {
        let interfaces = self.regs.read32(DISPLAY_INTERFACES);
        match self.chip {
            Chip::Rk3566 | Chip::Rk3568 => interfaces & RK3568_HDMI != 0,
            Chip::Rk3588 => interfaces & RK3588_HDMI_ENABLES[output.min(1)] != 0,
        }
    }

    fn route_rk3588_hdmi(&self, hdmi: usize, quartered: bool, compressed: bool) {
        let (core, interface) = match (quartered, compressed) {
            (true, true) => (RK3588_CLOCKS_UNDIVIDED, RK3588_HDMI_CLOCK_HALVED),
            (true, false) => (RK3588_CLOCKS_UNDIVIDED, RK3588_CLOCKS_UNDIVIDED),
            (false, _) => (RK3588_CORE_CLOCK_QUARTER, RK3588_HDMI_DIVIDERS),
        };
        self.regs
            .write32(self.port_register(RK3588_PORT_CLOCK_CONTROL), core);
        let port_shift = RK3588_HDMI_PORT_SHIFTS[hdmi];
        let interfaces = self.regs.read32(DISPLAY_INTERFACES) & !(0x3 << port_shift);
        self.regs.write32(
            DISPLAY_INTERFACES,
            interfaces | RK3588_HDMI_ENABLES[hdmi] | (self.port as u32) << port_shift,
        );
        let divider_shift = RK3588_HDMI_DIVIDER_SHIFTS[hdmi];
        let dividers = self.regs.read32(DISPLAY_INTERFACE_CONTROL)
            & !(RK3588_HDMI_DIVIDERS_MASK << divider_shift);
        self.regs.write32(
            DISPLAY_INTERFACE_CONTROL,
            dividers | interface << divider_shift,
        );
        let polarity = self.regs.read32(DISPLAY_INTERFACE_POLARITY);
        self.regs.write32(
            DISPLAY_INTERFACE_POLARITY,
            polarity | RK3588_IMMEDIATE_POLARITY,
        );
    }
}

impl<R: RegisterIo + Send> super::late_output::LateEngine for Vop2<R> {
    fn flip(&mut self, address: u64) {
        Self::flip(self, address);
    }

    fn flipped(&mut self) -> bool {
        Self::flipped(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn the_lit_window_and_its_port_are_found_and_flipped() {
        let regs = FakeRegs::default();
        regs.script_reads(OVERLAY_PORT_SELECT, &[1 << 26]);
        regs.script_reads(0x1810, &[0]);
        regs.script_reads(0x1a10, &[WINDOW_ENABLED]);
        regs.script_reads(0x1a20, &[1079 << 16 | 1919]);
        regs.script_reads(0x1a1c, &[1920]);
        regs.script_reads(0x1a14, &[0x3e00_0000]);
        let mut vop = Vop2::new(regs, Chip::Rk3568);
        let lit = vop.take_lit_window().unwrap();
        assert_eq!((lit.window, lit.port), (1, 1));
        assert_eq!((lit.width, lit.height, lit.stride), (1920, 1080, 7680));
        vop.flip(0x3f00_0000);
        let writes = vop.regs.writes();
        assert!(writes.contains(&(0x1a14, 0x3f00_0000)));
        assert_eq!(
            writes.last(),
            Some(&(CONFIG_DONE, 2 << 16 | 2 | CONFIG_DONE_GLOBAL))
        );
    }

    #[test]
    fn a_lit_port_shows_esmart_0_alone_and_then_the_cursor_above_it() {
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
        let mut vop = Vop2::new(FakeRegs::default(), Chip::Rk3568);
        vop.set_mode(&timing, 0x3e00_0000, 7680);
        let writes = vop.regs.writes();
        assert!(writes.contains(&(PORTS + PORT_HACTIVE_START_END, 192 << 16 | 2112)));
        let layers = 2 | 6 << 4 | 3 << 8 | 7 << 12 | 1 << 20;
        assert!(writes.contains(&(OVERLAY_LAYER_SELECT, layers)));
        let ports = 1 | 3 << 4 | 4 << 8 | 2 << 16 | 1 << 28 | 1 << 30;
        assert!(writes.contains(&(OVERLAY_PORT_SELECT, ports)));
        assert!(writes.contains(&(DISPLAY_INTERFACES, RK3568_HDMI)));
        assert!(vop.show_cursor(0x3f00_0000, 64, 5, 6));
        let writes = vop.regs.writes();
        assert!(writes.contains(&(0x1a10, WINDOW_ENABLED)));
        assert!(writes.contains(&(0x1a28, 6 << 16 | 5)));
        assert!(writes.contains(&(MIX0_SOURCE_COLOR, STRAIGHT_PER_PIXEL_OVER[0])));
    }

    #[test]
    fn a_second_port_shows_its_own_window_and_leaves_the_first_ports_alone() {
        let timing = crate::edid::Timing {
            clock_khz: 74_250,
            width: 1280,
            height: 720,
            horizontal_blank: 370,
            vertical_blank: 30,
            horizontal_sync_offset: 110,
            horizontal_sync_width: 40,
            vertical_sync_offset: 5,
            vertical_sync_width: 5,
            horizontal_sync_positive: true,
            vertical_sync_positive: true,
        };
        let mut second = Vop2::on_port(FakeRegs::default(), Chip::Rk3588, 1, PortWindows::HOME);
        second.set_hdmi_mode(&timing, (0x3e00_0000, 5120), 1, None);
        let writes = second.regs.writes();
        assert!(writes.contains(&(0x1c14, 0x3e00_0000)));
        assert!(writes.contains(&(DISPLAY_INTERFACES, RK3588_HDMI1 | 1 << 18)));
        assert!(writes.contains(&(PORTS + PORT_STRIDE + PORT_PRE_SCAN, (46 + 639) << 16 | 40)));
        assert!(writes.contains(&(BACKGROUND_MIX + 4, 46 << 24)));
        assert!(!writes.iter().any(|&(at, _)| (0x1800..0x1c00).contains(&at)));
        assert!(
            !writes
                .iter()
                .any(|&(at, _)| (PORTS..PORTS + PORT_STRIDE).contains(&at))
        );
        assert_eq!(
            writes.last(),
            Some(&(CONFIG_DONE, 2 << 16 | 2 | CONFIG_DONE_GLOBAL))
        );
        second.stop();
        let writes = second.regs.writes();
        assert!(writes.contains(&(PORTS + PORT_STRIDE, PORT_STANDBY)));
    }

    #[test]
    fn an_8k_line_is_read_in_halves_by_the_first_two_ports_together() {
        let timing = super::super::hdmi_sink::vic_timing(196).unwrap();
        let mut vop = Vop2::new(FakeRegs::default(), Chip::Rk3588);
        assert_eq!(vop.widest_line(), WIDEST_SPLIT);
        vop.set_hdmi_mode(&timing, (0x4000_0000, 30_720), 0, None);
        assert!(!vop.has_cursor());
        let writes = vop.regs.writes();
        assert!(writes.contains(&(SPLIT_LINE, SPLIT_LINE_ON)));
        assert!(writes.contains(&(PORTS + PORT_HTOTAL_HSYNC_END, 9000 << 16 | 176)));
        assert!(writes.contains(&(PORTS + PORT_HACTIVE_START_END, 768 << 16 | 8448)));
        assert!(writes.contains(&(0x1814, 0x4000_0000)));
        assert!(writes.contains(&(0x1a14, 0x4000_3c00)));
        assert!(writes.contains(&(0x1a20, 4319 << 16 | 3839)));
        let ports = 1 << 4 | 2 << 8 | 8 << 12 | 2 << 16 | 1 << 26;
        assert!(writes.contains(&(OVERLAY_PORT_SELECT, ports)));
        assert!(writes.contains(&(PORTS + PORT_PRE_SCAN, (40 + 1919) << 16 | 176)));
        assert!(writes.contains(&(PORTS + 0x130, (42 + 1919) << 16 | 176)));
        assert!(writes.contains(&(CONFIG_DONE, 3 << 16 | 3 | CONFIG_DONE_GLOBAL)));
        vop.flip(0x5000_0000);
        let writes = vop.regs.writes();
        assert!(writes.contains(&(0x1a14, 0x5000_3c00)));
        let second = Vop2::on_port(FakeRegs::default(), Chip::Rk3588, 2, PortWindows::HOME);
        assert_eq!(second.widest_line(), WIDEST_PORT);
        let regs = FakeRegs::default();
        regs.script_reads(SPLIT_LINE, &[SPLIT_LINE_ON]);
        let right_half = Vop2::on_port(regs, Chip::Rk3588, RIGHT_HALF_PORT, PortWindows::HOME);
        assert_eq!(right_half.widest_line(), 0);
    }

    #[test]
    fn a_split_line_never_takes_the_window_of_the_third_port() {
        let mut windows = PortWindows::HOME;
        assert_eq!(
            windows.with_split_line().0,
            [(0, None), (1, None), (4, None)]
        );
        windows.give(1, 2);
        assert_eq!(
            windows.with_split_line().0,
            [(2, None), (3, None), (1, None)]
        );
    }

    #[test]
    fn the_window_the_firmware_lit_trades_places_with_its_ports_own() {
        let mut windows = PortWindows::HOME;
        windows.give(1, 1);
        assert_eq!(windows.0, [(0, Some(2)), (1, Some(3)), (4, None)]);
        windows.give(5, 0);
        assert_eq!(windows.0[0], (5, Some(2)));
        assert_eq!((windows.first_layer(1), windows.first_layer(2)), (2, 4));
    }
}
