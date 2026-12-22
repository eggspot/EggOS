# Notices for Qualcomm's MDP5, DPU, HDMI and DSI (`drivers/src/gpu/qualcomm_*.rs`, `adv7533.rs`)

The MDP5 source pipes' registers, the flush bits of control path 0 and the two block layouts
(`qualcomm_mdp5.rs`, D549) are taken from Qualcomm's Little Kernel bootloader as kept in
lk2nd: `platform/msm_shared/mdp5.c`, `platform/msm_shared/include/mdp5.h` and the
`platform/<chip>/include/platform/iomap.h` headers of the MSM8226, MSM8974, MSM8916, MSM8953,
MSM8994 and MSM8996. They are published under the BSD 3-clause licence below. EggOS's code is
its own, written from them. The notice is reproduced as the licence requires.

The MDP5's mode setting and split display (`qualcomm_mdp5.rs`), the HDMI transmitter
(`qualcomm_hdmi.rs`), the MSM8996 HDMI PHY and PLL (`qualcomm_hdmi_phy.rs`), the display's
multimedia clocks (`qualcomm_mmcc.rs`) and their glue (`qualcomm_display.rs`, #198) were
learned from Linux's `drivers/gpu/drm/msm/` (`disp/mdp5/mdp5_cfg.c`, `mdp5_ctl.c`,
`mdp5_crtc.c`, `mdp5_plane.c`, `mdp5_mixer.c`, `mdp5_encoder.c`, `disp/mdp_format.c`,
`hdmi/hdmi.c`, `hdmi_bridge.c`, `hdmi_i2c.c`, `hdmi_phy_8996.c`, and the register descriptions
`registers/display/mdp5.xml`, `mdp_common.xml` and `hdmi.xml`) and
`drivers/clk/qcom/mmcc-msm8996.c` (GPL-2.0, read as facts about the hardware; nothing is copied).
The PHY's drive levels and fixed PLL values are the hardware's register values.
The DPU's pipe, control-path and layer-mixer layout and blend-stage fields (`qualcomm_dpu.rs`,
#199) were learned the same way from Linux's `disp/dpu1/` (`dpu_hw_ctl.c`, `dpu_hw_sspp.c` and
the catalogs `dpu_4_0_sdm845.h` to `dpu_9_2_x1e80100.h`).
The DPU's mode setting, the DisplayPort controller (`qualcomm_dp.rs`), the eDP/DP PHY
(`qualcomm_edp_phy.rs`), the display clocks (`qualcomm_dispcc.rs`) and their glue
(`qualcomm_dp_output.rs`) were learned the same way from Linux's `disp/dpu1/dpu_hw_intf.c`,
`dpu_hw_lm.c`, `dpu_encoder_phys_vid.c`, `dp/dp_aux.c`, `dp_catalog.c`, `dp_ctrl.c`,
`dp_panel.c`, `dp_display.c` and `dp_reg.h`, `drivers/phy/qualcomm/phy-qcom-edp.c` and its
QSERDES headers, and `drivers/clk/qcom/dispcc-sc8280xp.c`, `dispcc-x1e80100.c` and
`clk-rcg2.c`. The PHY's per-rate PLL values and drive tables are the hardware's register values.
External DisplayPort (#225): the QMP USB3/DP combo PHY's DisplayPort half
(`qualcomm_qmp_dp.rs`), the controllers' hot-plug detection, the display clocks of DisplayPort
controllers 0 to 2 and the DPU's mode setting on DPU 4 to 6 were learned the same way from
Linux's `drivers/phy/qualcomm/phy-qcom-qmp-combo.c` and its `phy-qcom-qmp-qserdes-com-v3.h`,
`-v4.h`, `-v5.h`, `-v6.h`, `phy-qcom-qmp-qserdes-txrx-v3.h` to `-v6_n4.h`,
`phy-qcom-qmp-dp-phy*.h` and `phy-qcom-qmp-dp-com-v3.h`, `dp/dp_reg.h` and `dp_catalog.c`,
`drivers/clk/qcom/dispcc-sdm845.c`, `dispcc-sc7180.c`, `dispcc-sm8250.c` and `dispcc-sc7280.c`,
and `disp/dpu1/dpu_hw_ctl.c` and the catalogs `dpu_4_0_sdm845.h`, `dpu_5_0_sm8150.h`,
`dpu_5_1_sc8180x.h`, `dpu_6_0_sm8250.h` and `dpu_6_2_sc7180.h`. The PHY's per-rate PLL values,
TX settings and drive tables are the hardware's register values.
DSI panels on the DPU (#226): the 10 nm and 7 nm (to 4 nm) DSI PHYs and their PLLs
(`qualcomm_dsi_phy.rs`), the DSI host's command DMA, the DSI clocks of the display clock
controllers, the DPU's DSI interface timing, the panel output (`qualcomm_dsi_output.rs`) and the
TLMM pin controller (`../gpio/qualcomm.rs`) were learned the same way from Linux's
`dsi/phy/dsi_phy_10nm.c`, `dsi_phy_7nm.c` and `dsi_phy.c` with the register descriptions
`dsi_phy_10nm.xml`, `dsi_phy_7nm.xml` and `dsi.xml`, `dsi/dsi_host.c`, `disp/dpu1/dpu_hw_intf.c`,
`drivers/clk/qcom/dispcc-sdm845.c`, `dispcc-sc7180.c`, `dispcc-sm8250.c` and `dispcc-sc7280.c`, and
`drivers/pinctrl/qcom/pinctrl-msm.c`, `pinctrl-sdm845.c`, `pinctrl-sc7180.c`, `pinctrl-sm8150.c`
and `pinctrl-sc7280.c`; the DCS packets from the MIPI DSI and DCS specifications as Linux's
`drm_mipi_dsi.c` builds them. The PHYs' tuning values and the pins' tiles are the hardware's.
The MDP5's DSI output on the MSM8996 and its panels (#229: `qualcomm_dsi_phy_14nm.rs`, the
28 nm HPM variant and the MSM8996 MMCC's DSI clocks, `Mdp5Dsi` in `qualcomm_display.rs`, the
ADV7533's HDMI mode) were learned the same way from Linux's `dsi/phy/dsi_phy_14nm.c`,
`dsi_phy_28nm.c` and `dsi_phy.c` with `dsi_phy_14nm.xml`, `drivers/clk/qcom/mmcc-msm8996.c`,
and `drivers/gpu/drm/bridge/adv7511/adv7511_drv.c`, `adv7511.h` and `adv7533.c`. The PLL's
loop values and the lanes' strengths are the hardware's register values.
The MDP5's narrow layout, its command mode and bonded DSI (#234: `qualcomm_mdp5.rs`, the
MSM8974 and DSI 1 clocks in `qualcomm_mmcc.rs`, the vsync clocks and the 28 nm PHY's partner
clock in `qualcomm_dsi.rs`, `Mdp5Dsi` in `qualcomm_display.rs`) were learned the same way from
Linux's `disp/mdp5/mdp5_cfg.c`, `mdp5_ctl.c`, `mdp5_cmd_encoder.c` and `mdp5_smp.c` (v6.12),
`mdp5_encoder.c`, `mdp5_cmd_encoder.c` and `mdp5_ctl.c` as of v5.4 (split display and control
path pairing), the register description `registers/display/mdp5.xml`, `dsi/phy/dsi_phy_28nm.c`,
and `drivers/clk/qcom/mmcc-msm8974.c`, `mmcc-apq8084.c`, `mmcc-msm8996.c` and `gcc-msm8916.c`.
The ADV7533's I2S audio input, N and CTS and audio InfoFrame (`adv7533.rs`, #234) were learned
the same way from Linux's `drivers/gpu/drm/bridge/adv7511/adv7511_audio.c` and `adv7511.h`.
The MSM8916's DSI path (#224): the DSI host and 28 nm PHY (`qualcomm_dsi.rs`), the MDP5's
shared-memory allocation, the QUP I2C controller (`../i2c/qup.rs`) and the ADV7533 bridge
(`adv7533.rs`) were learned the same way from Linux's `disp/mdp5/mdp5_smp.c`, `dsi/dsi_host.c`,
`dsi/phy/dsi_phy.c`, `dsi_phy_28nm.c` and the register descriptions `dsi.xml` and
`dsi_phy_28nm.xml`, `drivers/clk/qcom/gcc-msm8916.c`, `drivers/i2c/busses/i2c-qup.c` and
`drivers/gpu/drm/bridge/adv7511/adv7511_drv.c`, `adv7533.c` and `adv7511.h`. The bridge's fixed
register values and the PHY's regulator and lane settings are the hardware's register values.

Command mode, the tear check and the frame start (`qualcomm_dsi.rs`, `qualcomm_dpu.rs`), DSC's
encoders and the DSI hosts' compression registers, and the known Snapdragon panels' modes, DSC
settings and power-on sequences (`dsi_panels.rs`, #232) were learned from Linux's
`drivers/gpu/drm/msm/` (`dsi/dsi_host.c`, `registers/display/dsi.xml`,
`disp/dpu1/dpu_hw_pingpong.c`, `dpu_hw_intf.c`, `dpu_hw_ctl.c`, `dpu_hw_dsc.c`,
`dpu_hw_dsc_1_2.c`, the DPU catalogs) and `drivers/gpu/drm/panel/` (`panel-visionox-rm69299.c`,
`panel-visionox-vtdr6130.c`), read as facts about the hardware; the panels' register values are
the panel controllers' own. DSC's rate control (`dsc.rs`) follows the VESA DSC 1.1 standard's
pre-SCR parameters and `drivers/gpu/drm/display/drm_dsc_helper.c`. SM8250's pin tiles
(`gpio/qualcomm.rs`) are from `drivers/pinctrl/qcom/pinctrl-sm8250.c`. Bonded dual-DSI (the
slave PHY's external bit clock in `qualcomm_dsi_phy.rs`, DSI 1's clocks in `qualcomm_dispcc.rs`
and the split picture in `qualcomm_dpu.rs`) follows `dsi/phy/dsi_phy_7nm.c`, `dsi_host.c` and
`drivers/clk/qcom/dispcc-sdm845.c` and `dispcc-sm8250.c`. Linux is GPL-2.0; nothing was copied.

Further screens (#236): the MDP5's second route (mixers, control paths and the HDMI interface) and
the HDMI block's hot-plug sensing were learned from Linux's `mdp5_cfg.c`, `mdp5_ctl.c` and
`hdmi_hpd.c`; no code was copied.

## Qualcomm Little Kernel

Copyright (c) 2012-2016, The Linux Foundation. All rights reserved.

Redistribution and use in source and binary forms, with or without modification, are
permitted provided that the following conditions are met:
  * Redistributions of source code must retain the above copyright notice, this list of
    conditions and the following disclaimer.
  * Redistributions in binary form must reproduce the above copyright notice, this list of
    conditions and the following disclaimer in the documentation and/or other materials
    provided with the distribution.
  * Neither the name of The Linux Foundation nor the names of its contributors may be used to
    endorse or promote products derived from this software without specific prior written
    permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR
IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NON-INFRINGEMENT ARE DISCLAIMED. IN NO EVENT SHALL THE
COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE
GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND
ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED
OF THE POSSIBILITY OF SUCH DAMAGE.

HDMI 2.0 scrambling on the MSM8996 (#237): the transmitter's scrambler and data path bits and the
order of the SCDC writes were learned from the MSM 3.18 kernel's `mdss_hdmi_panel.c`,
`mdss_hdmi_tx.c` and `mdss_hdmi_util.c` (GPL-2.0); no code was copied.

The transmitter's HDMI mode with infoframes and audio packets (`qualcomm_hdmi.rs`, #238): the packet,
clock regeneration and infoframe registers and how the infoframes are laid out in them were learned from
Linux 6.6's `drivers/gpu/drm/msm/hdmi/hdmi_audio.c`, `hdmi_bridge.c` and `hdmi.xml.h` (GPL-2.0 and MIT); no
code was copied.

The DPU's 3D merge, the interface and link stop order, and which layer mixers, pipes and control
paths each chip has (`qualcomm_dpu.rs`, `qualcomm_dpu_routes.rs`, `qualcomm_late_dp.rs`, #236) were
learned from Linux's `drivers/gpu/drm/msm/disp/dpu1/` (`dpu_hw_ctl.c`, `dpu_hw_merge3d.c`,
`dpu_encoder.c` and the `catalog/` headers) and `drivers/gpu/drm/msm/dp/` (GPL-2.0), read as facts
about the hardware; nothing from them is copied.
