//! Vendors' graphics engines (M13): Intel's display engine first ([`intel`], D268).

pub mod adv7533;
pub mod allwinner_ccu;
pub mod allwinner_de2;
pub mod allwinner_display;
pub mod allwinner_hdmi_phy;
pub mod allwinner_tcon;

/// The devices the `soc-display` driver module takes (#221): Rockchip's VOP and VOP2,
/// Allwinner's DE2 mixers and Qualcomm's MDP5 and DPU.
pub const SOC_DISPLAY_MODULE_MATCHES: &[crate::module::index::ModuleMatch<'static>] = &[
    crate::module::index::ModuleMatch::Compatible(rockchip_vop::COMPATIBLE[0]),
    crate::module::index::ModuleMatch::Compatible(rockchip_vop::COMPATIBLE[1]),
    crate::module::index::ModuleMatch::Compatible(rockchip_vop2::COMPATIBLE[0]),
    crate::module::index::ModuleMatch::Compatible(rockchip_vop2::COMPATIBLE[1]),
    crate::module::index::ModuleMatch::Compatible(rockchip_vop2::COMPATIBLE[2]),
    crate::module::index::ModuleMatch::Compatible(allwinner_de2::COMPATIBLE[0]),
    crate::module::index::ModuleMatch::Compatible(allwinner_de2::COMPATIBLE[1]),
    crate::module::index::ModuleMatch::Compatible(allwinner_de2::COMPATIBLE[2]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_mdp5::COMPATIBLE),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[0]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[1]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[2]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[3]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[4]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::LATER_COMPATIBLE[0]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::LATER_COMPATIBLE[1]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::LATER_COMPATIBLE[2]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::LATER_COMPATIBLE[3]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::LATER_COMPATIBLE[4]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::LATER_COMPATIBLE[5]),
    crate::module::index::ModuleMatch::Compatible(qualcomm_dpu::LATER_COMPATIBLE[6]),
];
pub mod amd_atom;
pub mod amd_atom_interpreter;
pub mod amd_clock;
pub mod amd_dcn;
pub mod amd_discovery;
pub mod amd_dmcub;
pub mod amd_dmub_command;
pub mod amd_dp;
pub mod amd_hdmi;
pub mod amd_i2c;
pub mod amd_outputs;
pub mod amd_pipe;
pub mod analogix_dp;
pub mod dsc;
pub mod dsi_panels;
pub mod dw_hdmi;
pub mod dw_hdmi_qp;
pub mod dw_mipi_dsi;
pub mod hdmi_dsc;
pub mod hdmi_sink;
pub mod inno_dsi_dphy;
pub mod intel;
pub mod intel_aux;
pub mod intel_combo_phy;
pub mod intel_cx0;
pub mod intel_dekel;
pub mod intel_dmc;
pub mod intel_hdmi;
pub mod intel_mg_phy;
pub mod intel_modeset;
pub mod intel_outputs;
pub mod intel_pipe;
pub mod intel_type_c;
pub mod intel_vbt;
pub mod late_output;
pub mod mipi_dsi;
pub mod nvidia_bios;
pub mod nvidia_display_mode;
pub mod nvidia_falcon;
pub mod nvidia_fwsec;
pub mod nvidia_gsp;
pub mod nvidia_gsp_boot;
pub mod nvidia_gsp_display;
pub mod nvidia_gsp_queue;
pub mod panel;
pub mod qualcomm_dispcc;
pub mod qualcomm_display;
pub mod qualcomm_dp;
pub mod qualcomm_dp_output;
pub mod qualcomm_dpu;
pub mod qualcomm_dpu_routes;
pub mod qualcomm_dsi;
pub mod qualcomm_dsi_output;
pub mod qualcomm_dsi_phy;
pub mod qualcomm_dsi_phy_14nm;
pub mod qualcomm_edp_phy;
pub mod qualcomm_hdmi;
pub mod qualcomm_hdmi_phy;
pub mod qualcomm_late_dp;
pub mod qualcomm_mdp5;
pub mod qualcomm_mmcc;
pub mod qualcomm_qmp_dp;
pub mod render;
pub mod rockchip_cru;
pub mod rockchip_display;
pub mod rockchip_hdptx;
pub mod rockchip_panel;
pub mod rockchip_vop;
pub mod rockchip_vop2;
pub mod rockchip_vop2_dsc;
pub mod shared;
