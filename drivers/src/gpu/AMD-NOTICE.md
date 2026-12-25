# Notices for AMD's display engine (`drivers/src/gpu/amd_dcn.rs`)

The register places and fields `amd_dcn.rs` uses (D496) are taken from AMD's published register
headers for the display core, `dcn_3_0_0` to `dcn_3_5_1` `_offset.h` and `_sh_mask.h`
(`drivers/gpu/drm/amd/include/asic_reg/dcn/` in the Linux source tree), which AMD publishes under
the MIT licence below, separately from the rest of that tree. No other code from them or from the
Linux kernel is used. The notice is reproduced as the licence requires.

## AMD register headers

Copyright (C) 2020  Advanced Micro Devices, Inc.

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included
in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
THE COPYRIGHT HOLDER(S) BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN
AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

## AMD's DMUB service

`amd_dmcub.rs` (D514) loads the display microcontroller as AMD's DMUB service does
(`drivers/gpu/drm/amd/display/dmub/src/dmub_srv.c` and `dmub_dcn31.c` in the Linux source tree,
which AMD publishes under the MIT licence above, copyright 2019 and 2020 Advanced Micro Devices,
Inc.): the same windows, regions and order of register writes, written in EggOS's own code.

`amd_dmcub.rs`'s mailbox rings and `amd_dmub_command.rs` (D790) use the command layouts and
values of AMD's `dmub_cmd.h` (`drivers/gpu/drm/amd/display/dmub/inc/`) and the transmitter
control's parameters and actions of AMD's `atomfirmware.h` (`drivers/gpu/drm/amd/include/`),
both published by AMD under the MIT licence above; `amd_dp.rs` and `amd_dcn.rs`'s DIG back-end
places come from the register headers above. They are written in EggOS's own code.

## AMD's display core (DC)

`amd_dcn.rs`'s mode setting (D521) follows the order and the field meanings of AMD's display
core (`drivers/gpu/drm/amd/display/dc/` in the Linux source tree, which AMD publishes under the
MIT licence above): the timing generator's totals, blanks and syncs (`optc1_program_timing`),
the DisplayPort stream attributes (`enc1_stream_encoder_dp_set_stream_attribute`), the DTO's
phase and modulo, the scaler's blank positions and the hub's request timing fields as the
display mode library defines them. They are written in EggOS's own code.

`amd_pipe.rs` (#236) brings a further pipe up in the display core's order: the power domains
(`dcn20_hwseq.c`, `dcn31_hwseq.c`), the return buffer's shares (`dcn31_hubbub.c`), the blender
(`dcn10_mpc.c`), the DisplayPort DTO's source (`dce_clock_source.c`), the pixel rate dividers
(`dcn32_dccg.c`) and the stream's M over N, steering and clock FIFOs (`dcn10_stream_encoder.c`,
`dcn32_dio_stream_encoder.c`). `amd_atom.rs` reads the connector records and the GPIO table as
`atomfirmware.h` lays them out. All of it is EggOS's own code.

`amd_i2c.rs`, `amd_hdmi.rs` and `amd_clock.rs` (#236) drive HDMI and DVI outputs and raise the
display's clocks as the display core does: the I2C engine's arbitration, transactions and pads
(`dce_i2c_hw.c`, `hw_ddc.c`), the HDMI control, general control and generic packets
(`dcn30_dio_stream_encoder.c`, `dcn30_vpg.c`), the video BIOS's pixel clock and stream set-up
tables (`command_table2.c`), and the SMU's messages and the clock dividers of each generation's
clock manager (`dcn30_clk_mgr.c`, `dcn31_smu.c`, `dcn314_smu.c`, `dcn315_smu.c`, `dcn32_clk_mgr.c`,
`dcn35_smu.c`, `dcn20_clk_mgr.c`). All of it is EggOS's own code.

## AMD's GPUs at work for programs

`render/amd/` (#240) follows what AMD's `amdgpu` driver (`drivers/gpu/drm/amd/` in the Linux source
tree, under the MIT licence above) shows of the hardware: the register places and fields of the
headers in `include/asic_reg/` (`gc_*`, `mmhub_*`, `osssys_*`, `mp_*`, `nbio_*`, `hdp_*`, `sdma0_*`),
the discovery table (`include/discovery.h`), the security processor's commands and the headers of
firmware files (`amdgpu/psp_gfx_if.h`, `amdgpu/amdgpu_ucode.h`, `psp_v3_1.c` to `psp_v14_0.c`), the
order in which hubs, rings, interrupts and the copy engine are started (`gfx_v9_0.c` to
`gfx_v12_0.c`, `gfxhub_*`, `mmhub_*`, `gmc_v9_0.c` to `gmc_v12_0.c`, `sdma_v4_0.c` to `sdma_v7_0.c`,
`vega10_ih.c` to `ih_v7_0.c`), the packets (`soc15d.h`, `nvd.h`), and the power processor's messages
and tables (`pm/swsmu/`). It has no scheduler of AMD's: the design, the names and all of the code are
EggOS's own.
