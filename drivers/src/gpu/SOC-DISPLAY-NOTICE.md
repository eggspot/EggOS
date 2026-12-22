# Notices for the display controllers beside Arm Mali GPUs (`drivers/src/gpu/rockchip_*.rs`, `allwinner_*.rs`, `dw_hdmi.rs`, DSI panels)

The RK3399 VOP's window registers, frame-address register, configuration-done register and
frame-start interrupt (`rockchip_vop.rs`, D548) are taken from FreeBSD's `rk_vop.c`,
`rk_vop.h` and `rk_plane.c` (drm-subtree, `rockchip/`). The DE2 mixer's UI channel registers
and double-buffer register (`allwinner_de2.rs`, D548) are taken from FreeBSD's
`aw_de2_mixer.c`, `aw_de2_mixer.h`, `aw_de2_ui_plane.c` and `aw_de2_ui_plane.h` (drm-subtree,
`allwinner/`). Both are published under the BSD 2-clause licence below. EggOS's code is its
own, written from them. The notices are reproduced as the licences require.

Mode setting, the cursor window, the RK3399's video PLL and display clocks, the GRF's HDMI
routing and the DesignWare HDMI transmitter with Rockchip's gen2 PHY tables (`rockchip_vop.rs`,
`rockchip_cru.rs`, `rockchip_display.rs`, `dw_hdmi.rs`, #197) were learned from the RK3399
Technical Reference Manual and from Linux's `drivers/clk/rockchip/clk-rk3399.c` and
`clk-pll.c`, `drivers/gpu/drm/rockchip/rockchip_vop_reg.c`, `rockchip_drm_vop.c` and
`dw_hdmi-rockchip.c`, and `drivers/gpu/drm/bridge/synopsys/dw-hdmi.c` and `dw-hdmi.h`
(GPL-2.0), read as facts about the hardware; nothing from them is copied, and the PHY tables
are the hardware's register values for each pixel clock.
The VOP2 (`rockchip_vop2.rs`) and the RK3568's HDMI PLL, display clocks and GRF were learned
the same way from the RK3568 and RK3588 TRMs and from Linux's `rockchip_drm_vop2.c`,
`rockchip_drm_vop2.h`, `rockchip_vop2_reg.c` and `drivers/clk/rockchip/clk-rk3568.c` (GPL-2.0).
The DE2 mixer's mode setting, blender and video-channel cursor, the TV TCON, the video PLL and
display clocks and the H3/A64 HDMI PHY (`allwinner_de2.rs`, `allwinner_tcon.rs`,
`allwinner_ccu.rs`, `allwinner_hdmi_phy.rs`, `allwinner_display.rs`, #197) were learned the
same way from the H3 and A64 user manuals and from Linux's `drivers/gpu/drm/sun4i/`
(`sun8i_mixer.c`, `sun8i_mixer.h`, `sun8i_ui_layer.c`, `sun8i_ui_layer.h`, `sun8i_vi_layer.c`,
`sun8i_vi_layer.h`, `sun4i_tcon.c`, `sun4i_tcon.h`, `sun8i_dw_hdmi.c`, `sun8i_dw_hdmi.h`,
`sun8i_hdmi_phy.c`) and `drivers/clk/sunxi-ng/` (`ccu-sun8i-h3.c`, `ccu-sun50i-a64.c`,
`ccu-sun8i-de2.c`) (GPL-2.0); the PHY's per-band values are the hardware's register values
for each pixel clock.
The RK3399's built-in panel path (#222) was learned the same way from the RK3399 TRM and
Linux's `drivers/gpu/drm/bridge/analogix/` (`analogix_dp_core.c`, `analogix_dp_reg.c`,
`analogix_dp_reg.h`), `drivers/gpu/drm/rockchip/analogix_dp-rockchip.c`,
`drivers/gpu/drm/bridge/synopsys/dw-mipi-dsi.c`, `drivers/gpu/drm/rockchip/dw-mipi-dsi-rockchip.c`,
`drivers/i2c/busses/i2c-rk3x.c`, `drivers/pwm/pwm-rockchip.c`, `drivers/gpio/gpio-rockchip.c`,
`drivers/regulator/rk808-regulator.c`, `include/linux/mfd/rk808.h` and
`drivers/video/backlight/pwm_bl.c` (GPL-2.0): `analogix_dp.rs`, `dw_mipi_dsi.rs`,
`rockchip_panel.rs`, `rockchip_display.rs`, `../i2c/rockchip.rs` and `../gpio/rockchip.rs`. The
eDP analog settings and the D-PHY's PLL and lane switching tables are the hardware's register
values for each rate.
The RK3588's first HDMI output (#223: `dw_hdmi_qp.rs`, `rockchip_hdptx.rs`, the RK3588 parts of
`rockchip_cru.rs`, `rockchip_vop2.rs` and `rockchip_display.rs`) was learned the same way from
the RK3588 TRM and Linux v6.13's `drivers/gpu/drm/bridge/synopsys/dw-hdmi-qp.c` and
`dw-hdmi-qp.h`, `drivers/gpu/drm/rockchip/dw_hdmi_qp-rockchip.c` and `rockchip_drm_vop2.c`,
`drivers/phy/rockchip/phy-rockchip-samsung-hdptx.c` and `drivers/clk/rockchip/clk-rk3588.c`
and `rst-rk3588.c` (GPL-2.0). The HDPTX PHY's register sequences and its known rates' PLL
settings are the hardware's register values.
DSI panels that need commands (#227: command mode in `dw_mipi_dsi.rs`, `inno_dsi_dphy.rs`,
`dsi_panels.rs`, `mipi_dsi.rs`, the RK3568 DSI parts of `rockchip_cru.rs`, `rockchip_vop2.rs`
and `rockchip_display.rs`) were learned the same way from Linux's
`drivers/gpu/drm/bridge/synopsys/dw-mipi-dsi.c`, `drivers/gpu/drm/rockchip/dw-mipi-dsi-rockchip.c`
and `rockchip_drm_vop2.c`, `drivers/phy/rockchip/phy-rockchip-inno-dsidphy.c`,
`drivers/clk/rockchip/clk-rk3568.c`, `drivers/gpu/drm/drm_mipi_dsi.c` and the panel drivers
`panel-boe-th101mb31ig002-28a.c` and `panel-himax-hx8394.c` (GPL-2.0). The panels' modes and
power-on sequences are the panel controllers' register values, and the D-PHY's timing table the
hardware's.
HDMI 2.0 scrambling and the RK3588's second HDMI output (#228: `hdmi_sink.rs`, the SCDC and
scrambler parts of `dw_hdmi_qp.rs` and `dw_hdmi.rs`, the 594 MHz row of the Rockchip gen2 PHY
table, and the HDMI 1 parts of `rockchip_cru.rs`, `rockchip_vop2.rs` and `rockchip_display.rs`)
were learned the same way from Linux's `include/drm/display/drm_scdc.h`, `drm_scdc_helper.c`,
`drivers/gpu/drm/bridge/synopsys/dw-hdmi-qp.c` and `dw-hdmi.c`,
`drivers/gpu/drm/rockchip/dw_hdmi-rockchip.c`, `dw_hdmi_qp-rockchip.c` and
`rockchip_vop2_reg.c`, and `drivers/clk/rockchip/clk-rk3588.c` and `rst-rk3588.c` (GPL-2.0), and
the HDMI 2.0 specification's SCDC register map.
HDMI 2.1 FRL on the RK3588 (#233: the FRL parts of `rockchip_hdptx.rs`, `dw_hdmi_qp.rs`,
`hdmi_sink.rs`, and the V0PLL, quarter-clock and HDMI 2.1 mode parts of `rockchip_cru.rs`,
`rockchip_vop2.rs` and `rockchip_display.rs`) was learned the same way from Rockchip's own kernel
(`github.com/rockchip-linux/kernel`, branch `develop-6.1`):
`drivers/phy/rockchip/phy-rockchip-samsung-hdptx-hdmi.c`, `drivers/gpu/drm/bridge/synopsys/dw-hdmi-qp.c` and
`dw-hdmi-qp.h`, `drivers/gpu/drm/rockchip/dw_hdmi_qp-rockchip.c` and `rockchip_drm_vop2.c`; and
from Linux's `drivers/clk/rockchip/clk-rk3588.c`, `clk-pll.c`, `rockchip_vop2_reg.c` and
`drivers/gpu/drm/drm_edid.c` (all GPL-2.0), with the HDMI 2.1 specification's SCDC and HDMI
Forum block layouts and CTA-861's video format timings. The PHY's FRL register sequences and LC
PLL settings are the hardware's register values.

Further screens (#236): how VOP2 shares its windows and layers between video ports, which clocks
each port and HDMI PHY takes, and how the A64 clocks HDMI from its second video PLL were learned
from Linux's `rockchip_drm_vop2.c`, `rockchip_vop2_reg.c`, `clk-rk3568.c`, `clk-rk3588.c`,
`sun8i_hdmi_phy.c`, `sun8i_hdmi_phy_clk.c` and `ccu-sun50i-a64.c`; no code was copied.

8K, compression and HDMI 2.1 link upkeep on the RK3588 (#237; `rockchip_vop2_dsc.rs`, `hdmi_dsc.rs`,
the split lines of `rockchip_vop2.rs`, the compression packet of `dw_hdmi_qp.rs`, the link watch of
`rockchip_display.rs`): how two video ports are joined for one wide line, the registers of the
display stream compressor, the pre-scan and delay values and the packet registers were learned from
Rockchip's kernel, branch `develop-6.1` (`rockchip_drm_vop2.c`, `rockchip_vop2_reg.c`,
`rockchip_vop_reg.h`, `dw_hdmi-rockchip.c`, `dw-hdmi-qp.c`, `dw-hdmi-qp.h`; GPL-2.0). The rate
control values follow VESA DSC 1.2, the formats CTA-861 and the link training HDMI 2.1. No code was
copied.

## Rockchip VOP

Copyright (c) 2020-2021 Ruslan Bukin <br@bsdpad.com>

This work was supported by Innovate UK project 105694, "Digital Security by Design (DSbD)
Technology Platform Prototype".

Redistribution and use in source and binary forms, with or without modification, are
permitted provided that the following conditions are met:
1. Redistributions of source code must retain the above copyright notice, this list of
   conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice, this list of
   conditions and the following disclaimer in the documentation and/or other materials
   provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND ANY EXPRESS OR IMPLIED
WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND
FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS
BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY,
WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN
ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## Allwinner DE2

Copyright (c) 2019 Emmanuel Vadot <manu@FreeBSD.org>

Redistribution and use in source and binary forms, with or without modification, are
permitted provided that the following conditions are met:
1. Redistributions of source code must retain the above copyright notice, this list of
   conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice, this list of
   conditions and the following disclaimer in the documentation and/or other materials
   provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES,
INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY DIRECT,
INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF
THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
