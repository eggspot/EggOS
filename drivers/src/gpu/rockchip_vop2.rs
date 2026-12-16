//! Rockchip's VOP2 (#197), the display controller of the RK3566, RK3568 and RK3588: windows
//! (clusters, and smart or esmart windows) are mixed by an overlay into up to four video ports,
//! each with its own timing and output. A window the firmware lit is taken over at its mode,
//! flipped by its frame address and the port's configuration-done bit, which the VOP2 applies
//! at the port's next frame start. A port the driver lights itself shows esmart window 0 alone
//! on port 0 at a timing, the window above it (esmart 1) being the cursor, mixed by its own
//! alpha. On the RK3588 port 0 feeds the first HDMI transmitter, its core clock a quarter of the
//! pixel clock (#223); above 600 MHz the port's clock is itself a quarter of the pixel clock
//! and nothing further divides it (#233). Places and fields are from the RK3568 and RK3588 TRMs' VOP2 chapters,
//! read alongside Linux's `drivers/gpu/drm/rockchip/rockchip_drm_vop2.c`, `rockchip_drm_vop2.h` and
//! `rockchip_vop2_reg.c`.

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
const RK3588_HDMI_ENABLES: [u32; 2] = [RK3588_HDMI0, RK3588_HDMI1];
const RK3588_HDMI_PORT_SHIFTS: [u32; 2] = [16, 18];
const RK3588_HDMI_DIVIDER_SHIFTS: [u32; 2] = [16, 20];
const RK3588_HDMI_DIVIDERS_MASK: u32 = 0x3 | 1 << 2;
const RK3588_HDMI_DIVIDERS: u32 = 2 | 1 << 2;
const RK3588_IMMEDIATE_POLARITY: u32 = 1 << 28;
const RK3588_PORT_CLOCK_CONTROL: usize = 0x0c;
const RK3588_CORE_CLOCK_QUARTER: u32 = 2;
const RK3588_CLOCKS_UNDIVIDED: u32 = 0;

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
const PORT_POST_HACTIVE: usize = 0x34;
const PORT_POST_VACTIVE: usize = 0x38;
const PORT_HTOTAL_HSYNC_END: usize = 0x48;
const PORT_HACTIVE_START_END: usize = 0x4c;
const PORT_VTOTAL_VSYNC_END: usize = 0x50;
const PORT_VACTIVE_START_END: usize = 0x54;
const OVERLAY_CONTROL: usize = 0x0600;
const LAYER_SELECT_NOW: u32 = 1 << 28;
const OVERLAY_LAYER_SELECT: usize = 0x0604;
const OVERLAY_PORT_SELECT: usize = 0x0608;
const PORT_LAYERS_NONE: u32 = 8;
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
    Rk3568,
    Rk3588,
}

impl Chip {
    /// The chip of device-tree `compatible` string `compatible`.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"rockchip,rk3566-vop" | b"rockchip,rk3568-vop" => Some(Self::Rk3568),
            b"rockchip,rk3588-vop" => Some(Self::Rk3588),
            _ => None,
        }
    }

    fn windows(self) -> &'static [Window] {
        match self {
            Self::Rk3568 => &RK3568_WINDOWS,
            Self::Rk3588 => &RK3588_WINDOWS,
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
    cursor: bool,
}

impl<R: RegisterIo> Vop2<R> {
    pub const fn new(regs: R, chip: Chip) -> Self {
        Self {
            regs,
            chip,
            window: 0,
            port: 0,
            cursor: false,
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
        let port = 1 << self.port;
        self.regs
            .write32(CONFIG_DONE, port << 16 | port | CONFIG_DONE_GLOBAL);
    }

    /// Shows the frame at `address` (below 4 GiB) from the port's next frame start.
    pub fn flip(&self, address: u64) {
        let clear = PORT_INTERRUPT_CLEAR + self.port * PORT_INTERRUPT_STRIDE;
        self.regs.write32(clear, FRAME_START << 16 | FRAME_START);
        let window = self.chip.windows()[self.window];
        self.regs.write32(window.address(), address as u32);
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
        self.set_mode_on(timing, (address, stride), Vop2Output::Hdmi(0));
    }

    /// Lights port 0 like [`Self::set_mode`] on the RK3568's first MIPI DSI output instead of
    /// HDMI.
    pub fn set_dsi_mode(&mut self, timing: &crate::edid::Timing, address: u64, stride: u32) {
        self.set_mode_on(timing, (address, stride), Vop2Output::Mipi0);
    }

    /// Lights port 0 like [`Self::set_mode`] on the RK3588's HDMI output `hdmi` (0 or 1).
    pub fn set_hdmi_mode(
        &mut self,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        hdmi: usize,
    ) {
        self.set_mode_on(timing, (address, stride), Vop2Output::Hdmi(hdmi.min(1)));
    }

    fn set_mode_on(
        &mut self,
        timing: &crate::edid::Timing,
        (address, stride): (u64, u32),
        output: Vop2Output,
    ) {
        let mipi = output == Vop2Output::Mipi0;
        self.window = 0;
        self.port = 0;
        let pair = |high: u32, low: u32| (high & HALF_MASK) << 16 | low & HALF_MASK;
        let h_start = timing.horizontal_blank - timing.horizontal_sync_offset;
        let v_start = timing.vertical_blank - timing.vertical_sync_offset;
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let horizontal = pair(h_start, h_start + timing.width);
        let vertical = pair(v_start, v_start + timing.height);
        self.regs.write32(
            self.port_register(PORT_HTOTAL_HSYNC_END),
            pair(h_total, timing.horizontal_sync_width),
        );
        self.regs
            .write32(self.port_register(PORT_HACTIVE_START_END), horizontal);
        self.regs
            .write32(self.port_register(PORT_POST_HACTIVE), horizontal);
        self.regs.write32(
            self.port_register(PORT_VTOTAL_VSYNC_END),
            pair(v_total, timing.vertical_sync_width),
        );
        self.regs
            .write32(self.port_register(PORT_VACTIVE_START_END), vertical);
        self.regs
            .write32(self.port_register(PORT_POST_VACTIVE), vertical);
        let window = self.chip.windows()[0];
        let size = pair(timing.height - 1, timing.width - 1);
        self.regs.write32(window.address(), address as u32);
        self.regs
            .write32(window.virtual_width(), stride / BYTES_PER_PIXEL);
        self.regs.write32(window.active_size(), size);
        self.regs.write32(window.display_size(), size);
        self.regs.write32(window.display_start(), 0);
        self.regs.write32(window.control(), WINDOW_ENABLED);
        self.route_layers(1);
        if self.chip == Chip::Rk3568 {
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
            self.route_rk3588_hdmi(hdmi, timing.clock_khz > RK3588_FASTEST_DCLK_KHZ);
        }
        let control = self.regs.read32(self.port_register(PORT_DISPLAY_CONTROL))
            & !(PORT_STANDBY | PORT_OUT_MODE_MASK);
        self.regs
            .write32(self.port_register(PORT_DISPLAY_CONTROL), control);
        self.cursor = true;
        self.config_done();
    }

    fn route_layers(&self, layers: u32) {
        let windows = self.chip.windows();
        let control = self.regs.read32(OVERLAY_CONTROL);
        self.regs
            .write32(OVERLAY_CONTROL, control | LAYER_SELECT_NOW);
        let mut ports = self.regs.read32(OVERLAY_PORT_SELECT) & 0xffff_0000;
        ports |= (layers - 1) | PORT_LAYERS_NONE << 4 | PORT_LAYERS_NONE << 8;
        let mut select = self.regs.read32(OVERLAY_LAYER_SELECT);
        for (zpos, window) in windows.iter().take(layers as usize).enumerate() {
            ports &= !(0x3 << window.port_shift);
            let shift = 4 * zpos as u32;
            select = select & !(0xf << shift) | window.layer << shift;
        }
        self.regs.write32(OVERLAY_PORT_SELECT, ports);
        self.regs.write32(OVERLAY_LAYER_SELECT, select);
    }

    /// Shows the `size` by `size` ARGB image at `address` (below 4 GiB) as the cursor, its top
    /// left at (`x`, `y`): esmart window 1 over window 0 on a port this driver lit; false where
    /// the firmware's layers are kept.
    pub fn show_cursor(&self, address: u64, size: u32, x: i32, y: i32) -> bool {
        if !self.cursor {
            return false;
        }
        let window = self.chip.windows()[1];
        let extent = (size - 1) << 16 | (size - 1);
        self.regs.write32(window.address(), address as u32);
        self.regs.write32(window.virtual_width(), size);
        self.regs.write32(window.active_size(), extent);
        self.regs.write32(window.display_size(), extent);
        self.place_cursor(x, y);
        for (register, value) in [
            MIX0_SOURCE_COLOR,
            MIX0_DESTINATION_COLOR,
            MIX0_SOURCE_ALPHA,
            MIX0_DESTINATION_ALPHA,
        ]
        .into_iter()
        .zip(STRAIGHT_PER_PIXEL_OVER)
        {
            self.regs.write32(register, value);
        }
        self.regs.write32(window.control(), WINDOW_ENABLED);
        self.route_layers(2);
        self.config_done();
        true
    }

    fn place_cursor(&self, x: i32, y: i32) {
        let window = self.chip.windows()[1];
        let column = x.max(0) as u32 & HALF_MASK;
        let row = y.max(0) as u32 & HALF_MASK;
        self.regs
            .write32(window.display_start(), row << 16 | column);
    }

    /// Moves the cursor's top left to (`x`, `y`) from the next frame.
    pub fn move_cursor(&self, x: i32, y: i32) {
        if self.cursor {
            self.place_cursor(x, y);
            self.config_done();
        }
    }

    /// Hides the cursor from the next frame.
    pub fn hide_cursor(&self) {
        if self.cursor {
            self.regs.write32(self.chip.windows()[1].control(), 0);
            self.route_layers(1);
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
            Chip::Rk3568 => interfaces & RK3568_HDMI != 0,
            Chip::Rk3588 => interfaces & (RK3588_HDMI0 | RK3588_HDMI1) != 0,
        }
    }

    fn route_rk3588_hdmi(&self, hdmi: usize, quartered: bool) {
        let (core, interface) = match quartered {
            true => (RK3588_CLOCKS_UNDIVIDED, RK3588_CLOCKS_UNDIVIDED),
            false => (RK3588_CORE_CLOCK_QUARTER, RK3588_HDMI_DIVIDERS),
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
        assert!(writes.contains(&(OVERLAY_LAYER_SELECT, 2)));
        assert!(writes.contains(&(OVERLAY_PORT_SELECT, 8 << 4 | 8 << 8)));
        assert!(writes.contains(&(DISPLAY_INTERFACES, RK3568_HDMI)));
        assert!(vop.show_cursor(0x3f00_0000, 64, 5, 6));
        let writes = vop.regs.writes();
        assert!(writes.contains(&(OVERLAY_LAYER_SELECT, 2 | 6 << 4)));
        assert!(writes.contains(&(0x1a28, 6 << 16 | 5)));
    }
}
