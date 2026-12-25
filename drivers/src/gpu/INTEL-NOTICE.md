# Notices for Intel's display engine (`drivers/src/gpu/intel*.rs`)

Register places, fields and sequences for Intel's Type-C ports (`intel_type_c.rs`, D525) and
the Type-C PHYs that follow are taken from Intel's i915 driver (`drivers/gpu/drm/i915/` in the
Linux source tree: `display/intel_tc.c`, `display/intel_display_regs.h`, `i915_reg.h`,
`display/intel_display_power_well.c`, `intel_pcode.c`), whose files Intel publishes under the
MIT licence below, separately from the rest of that tree. No code from them or from the Linux
kernel is used; EggOS's code is its own, written from them. Ice Lake's MG PHY
(`intel_mg_phy.rs`, D788) and the combo PHY's DisplayPort drive table (`intel_combo_phy.rs`,
D788) take their values from i915's `display/intel_ddi_buf_trans.c` and
`display/intel_dpll_mgr.c` the same way. The Video BIOS Table reader (`intel_vbt.rs`) follows
the layouts of `display/intel_vbt_defs.h`, `display/intel_bios.c` and `display/intel_opregion.c`;
Thunderbolt alternate mode, lane reversal, legacy Type-C connectors and giving the PHY back on
unplug follow `display/intel_tc.c`, `display/intel_ddi.c`, `display/intel_dp_aux.c` and
`display/intel_dpll_mgr.c`; the C20 PHY's UHBR tables and transmitter presets come from
`display/intel_cx0_phy.c` and `display/intel_ddi_buf_trans.c`; 128b/132b link training follows
`display/intel_dp_link_training.c` and the DisplayPort 2.0 registers named in
`include/drm/display/drm_dp.h`. Further screens (`intel_outputs.rs`, `intel_pipe.rs`, #236): the
pipes' power wells, the data buffer's slices and watermarks, hot-plug sensing and sharing the port
clocks follow `display/intel_display_power_map.c`, `display/skl_watermark.c`,
`display/intel_hotplug_irq.c` and `display/intel_dpll_mgr.c`. Earlier Intel work used Intel's public graphics programmer's
reference manuals. The notice is reproduced as the licence
requires.

The GPUs' work for programs (`render/intel/`, #240) was written after reading, in Linux 6.12, i915's
`gt/intel_lrc.c`, `gt/intel_lrc_reg.h`, `gt/intel_execlists_submission.c`, `gt/gen8_ppgtt.c`,
`gt/intel_ggtt.c`, `gt/intel_gtt.c`, `gt/gen8_engine_cs.c`, `gt/intel_reset.c`, `gt/intel_rps.c`,
`gt/intel_rc6.c`, `gt/intel_mocs.c`, `gt/intel_workarounds.c`, `gt/intel_gt_irq.c`,
`gt/intel_gt_mcr.c`, `gt/intel_sseu.c`, `gt/intel_tlb.c`, `gt/intel_gt_clock_utils.c`,
`gt/intel_migrate.c`, `intel_uncore.c` and `include/drm/intel/i915_pciids.h`, and the xe driver's
`xe_execlist.c`, `xe_lrc.c`, `xe_pt.c`, `xe_vm.c`, `xe_ggtt.c`, `xe_pat.c`, `xe_mocs.c`,
`xe_ring_ops.c`, `xe_gt_mcr.c`, `xe_gt_topology.c`, `xe_vram.c`, `xe_wa.c`, `xe_tuning.c` and
`xe_migrate.c`, for the registers, the layout of contexts, the settings each chip needs and the
order of a reset; and Mesa's `src/intel/dev/intel_device_info.c` and `src/intel/isl/isl.c` for the
numbers of threads and the kinds of caching. All of them are Intel's under the MIT licence below.
The driver's structure, names and code are our own.

## Intel i915 display files

Copyright © 2019 Intel Corporation

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice (including the next
paragraph) shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
IN THE SOFTWARE.
