//! The display controllers beside Arm Mali GPUs (D548), Rockchip's VOP on the RK3399 and
//! Allwinner's DE2 mixers on the H3, H5 and A64, and Qualcomm's MDP5 beside the Adreno GPUs of
//! the Snapdragon 400 to 820 (D549). Each takes over the plane the firmware lit, at its mode,
//! and shows the desktop through two framebuffers in turn ([`crate::display::flipping`]): the
//! firmware's and one of the kernel's own. An RK3399 VOP the firmware left dark, or lit on
//! HDMI, is lit on HDMI at the screen's own mode instead, from two framebuffers of the
//! kernel's (#197); the VOP's cursor window shows the pointer. An RK3568's or RK3588's VOP2
//! is taken over the same way, and an RK3568's VOP2 left dark, or feeding HDMI, is lit on HDMI
//! at the screen's own mode, as is an RK3588's through its QP transmitter and HDPTX PHY. The
//! DE2 mixer that feeds HDMI (the H3's and H5's first, the A64's second) is lit on HDMI at the
//! screen's own mode when a screen answers; every mixer shows the pointer on its video channel.
//! An MSM8996's MDP5 whose other interfaces are idle is lit on HDMI at the screen's own mode,
//! split across two layer mixers when one does not reach, and an MSM8916's left dark lights its
//! DSI-to-HDMI bridge. The DPU of the Snapdragon 845 and later, Snapdragon X included, is taken
//! over the same way; one the firmware left dark lights its eDP panel at the panel's own mode
//! (#199), or else the first monitor that answers on a DisplayPort connector or USB-C port of
//! its display subsystem (#225). An
//! RK3399 VOP left dark with no HDMI screen lights the board's built-in panel over eDP or DSI,
//! powered as its device tree says (#222).
//!
//! Outputs the first screen leaves free become further screens (#236): the RK3568's and
//! RK3588's HDMI outputs on video ports of their own, the A64's HDMI on its second mixer beside
//! the panel on its first, and the MSM8996's HDMI on its MDP5's second route. A screen plugged
//! in after boot is lit then, on a machine that booted with none too.

use super::dma::DmaRegion;
use super::{DeviceId, DriverDescriptor, Identity, Match, Probe, ProbeError, ProbePass};
use crate::display::ScreenKind;
use crate::display::flipping::{
    Buffer, FlipEngine, install_beside, install_flipping, own_buffer, own_buffers, take_over_beside,
};
use crate::display::late::{BootLink, LateConnector};
use alloc::boxed::Box;
use alloc::sync::Arc;
use eggos_drivers::desktop::CURSOR_SIDE;
use eggos_drivers::device_tree::{self, Tree};
use eggos_drivers::dma::DmaMemory;
use eggos_drivers::edid::Timing;
use eggos_drivers::gpio::qualcomm as tlmm;
use eggos_drivers::gpu::adv7533;
use eggos_drivers::gpu::allwinner_ccu::{self, Ccu, DisplayEngineClocks};
use eggos_drivers::gpu::allwinner_de2::{self, Mixer};
use eggos_drivers::gpu::allwinner_display::{AllwinnerHdmi, LateAllwinnerHdmi};
use eggos_drivers::gpu::allwinner_hdmi_phy;
use eggos_drivers::gpu::allwinner_tcon::{self, Tcon};
use eggos_drivers::gpu::analogix_dp;
use eggos_drivers::gpu::dsi_panels;
use eggos_drivers::gpu::dw_hdmi::{self, DwHdmi};
use eggos_drivers::gpu::dw_hdmi_qp::{self, DwHdmiQp};
use eggos_drivers::gpu::dw_mipi_dsi;
use eggos_drivers::gpu::inno_dsi_dphy::InnoDsiDphy;
use eggos_drivers::gpu::late_output::LateOutput;
use eggos_drivers::gpu::mipi_dsi;
use eggos_drivers::gpu::panel;
use eggos_drivers::gpu::qualcomm_dispcc::{DisplayClocks, DpClocks, DsiClockPlaces, DsiClocks};
use eggos_drivers::gpu::qualcomm_display::{
    DsiSink, LateMsm8996Hdmi, Mdp5Dsi, Mdp5DsiPhy, Msm8996Hdmi, SecondDsi,
};
use eggos_drivers::gpu::qualcomm_dp::{self, QualcommDp};
use eggos_drivers::gpu::qualcomm_dp_output::{self, DpOutput, DpPhy};
use eggos_drivers::gpu::qualcomm_dpu::{self, Dpu, Generation};
use eggos_drivers::gpu::qualcomm_dsi::{
    self, CommandBuffer, Dsi28nmPhy, DsiHost, Msm8916DisplayClocks,
};
use eggos_drivers::gpu::qualcomm_dsi_output::{BondedLink, DsiPanelOutput, PanelLine};
use eggos_drivers::gpu::qualcomm_dsi_phy::{self, DsiPhy};
use eggos_drivers::gpu::qualcomm_dsi_phy_14nm::{self, Dsi14nmPhy};
use eggos_drivers::gpu::qualcomm_edp_phy::{self, EdpPhy, PllVersion};
use eggos_drivers::gpu::qualcomm_hdmi::{self, QualcommHdmi};
use eggos_drivers::gpu::qualcomm_hdmi_phy::{self, HdmiPhy};
use eggos_drivers::gpu::qualcomm_mdp5::{self, DSI_INTERFACE, HDMI_INTERFACE, Mdp5, Scanout};
use eggos_drivers::gpu::qualcomm_mmcc::{self, Mmcc};
use eggos_drivers::gpu::qualcomm_qmp_dp::{self, QmpDpPhy};
use eggos_drivers::gpu::rockchip_cru::{self, Cru, Rk3568Clocks, Rk3588Clocks};
use eggos_drivers::gpu::rockchip_display::{
    self, LateVop2Hdmi, LinkWatch, Rk3568Hdmi, Rk3568Panel, Rk3588Hdmi, RockchipHdmi,
    RockchipPanel, Vop2Hdmi,
};
use eggos_drivers::gpu::rockchip_hdptx::HdptxPhy;
use eggos_drivers::gpu::rockchip_panel::{self, PanelHardware};
use eggos_drivers::gpu::rockchip_vop::{self, Output, Vop};
use eggos_drivers::gpu::rockchip_vop2::{self, Chip, Vop2};
use eggos_drivers::i2c::qup::QupI2c;
use eggos_drivers::io::Mmio;
use eggos_drivers::sound::FRAME_BYTES;
use eggos_drivers::sound::qualcomm_lpass::{self, AudioClocks, Lpass, Ring};
use eggos_hal::PhysicalRange;
use eggos_hal::fdt;

const SINK_ANSWER_MS: u64 = 100;
const MODE_SET_MS: u64 = 500;
const FOUR_GIGABYTES: u64 = 1 << 32;

pub static ROCKCHIP_DISPLAY_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "rockchip-vop",
    pass: ProbePass::Device,
    matches: &[
        Match::Compatible(rockchip_vop::COMPATIBLE[0]),
        Match::Compatible(rockchip_vop::COMPATIBLE[1]),
    ],
    probe: probe_rockchip,
};

pub static ALLWINNER_DISPLAY_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "allwinner-de2",
    pass: ProbePass::Device,
    matches: &[
        Match::Compatible(allwinner_de2::COMPATIBLE[0]),
        Match::Compatible(allwinner_de2::COMPATIBLE[1]),
        Match::Compatible(allwinner_de2::COMPATIBLE[2]),
    ],
    probe: probe_allwinner,
};

pub static QUALCOMM_DISPLAY_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "qualcomm-mdp5",
    pass: ProbePass::Device,
    matches: &[Match::Compatible(qualcomm_mdp5::COMPATIBLE)],
    probe: probe_qualcomm,
};

struct VopEngine {
    vop: Vop<Mmio>,
    cursor: Option<DmaRegion>,
}

const CURSOR_BYTES: usize = (CURSOR_SIDE * CURSOR_SIDE * 4) as usize;

impl FlipEngine for VopEngine {
    fn flip(&mut self, address: u64) {
        self.vop.flip(address);
    }

    fn flipped(&mut self) -> bool {
        self.vop.flipped()
    }

    fn cursor_image(&mut self) -> Option<&mut [u32]> {
        let cursor = self.cursor.as_ref()?;
        let pixels = (CURSOR_SIDE * CURSOR_SIDE) as usize;
        // SAFETY: the region is this engine's own, `CURSOR_BYTES` long and direct-mapped.
        Some(unsafe { core::slice::from_raw_parts_mut(cursor.as_mut_ptr().cast::<u32>(), pixels) })
    }

    fn show_cursor(&mut self, at: (i32, i32)) {
        let Some(cursor) = self.cursor.as_ref() else {
            return;
        };
        // SAFETY: the region is this engine's own memory, `CURSOR_BYTES` long.
        unsafe { eggos_hal::cache::write_back_for_device(cursor.as_mut_ptr(), CURSOR_BYTES) };
        self.vop
            .show_cursor(cursor.physical(), CURSOR_SIDE, at.0, at.1);
    }

    fn move_cursor(&mut self, at: (i32, i32)) {
        self.vop.move_cursor(at.0, at.1);
    }

    fn hide_cursor(&mut self) {
        self.vop.hide_cursor();
    }
}

struct MixerEngine {
    mixer: Mixer<Mmio>,
    channel: usize,
    cursor: Option<DmaRegion>,
}

impl FlipEngine for MixerEngine {
    fn flip(&mut self, address: u64) {
        self.mixer.flip(self.channel, address);
    }

    fn flipped(&mut self) -> bool {
        self.mixer.flipped()
    }

    fn cursor_image(&mut self) -> Option<&mut [u32]> {
        let cursor = self.cursor.as_ref()?;
        let pixels = (CURSOR_SIDE * CURSOR_SIDE) as usize;
        // SAFETY: the region is this engine's own, `CURSOR_BYTES` long and direct-mapped.
        Some(unsafe { core::slice::from_raw_parts_mut(cursor.as_mut_ptr().cast::<u32>(), pixels) })
    }

    fn show_cursor(&mut self, at: (i32, i32)) {
        let Some(cursor) = self.cursor.as_ref() else {
            return;
        };
        // SAFETY: the region is this engine's own memory, `CURSOR_BYTES` long.
        unsafe { eggos_hal::cache::write_back_for_device(cursor.as_mut_ptr(), CURSOR_BYTES) };
        self.mixer
            .show_cursor(cursor.physical(), CURSOR_SIDE, at.0, at.1);
    }

    fn move_cursor(&mut self, at: (i32, i32)) {
        self.mixer.move_cursor(CURSOR_SIDE, at.0, at.1);
    }

    fn hide_cursor(&mut self) {
        self.mixer.hide_cursor();
    }
}

struct Mdp5Engine {
    mdp: Mdp5<Mmio>,
    scanout: Scanout,
}

impl FlipEngine for Mdp5Engine {
    fn flip(&mut self, address: u64) {
        self.mdp.flip(self.scanout, address);
    }

    fn flipped(&mut self) -> bool {
        self.mdp.flipped(self.scanout)
    }
}

fn registers(probe: &mut dyn Probe, id: DeviceId) -> Result<Mmio, ProbeError> {
    let node = *probe
        .table()
        .get(id)
        .ok_or(ProbeError::Refused("no such device"))?;
    let region = node.regions().next().ok_or(ProbeError::Refused(
        "the display controller has no registers",
    ))?;
    let virt = probe.map_window(region)?;
    // SAFETY: `map_window` mapped the controller's register block as device memory for good;
    // only this driver reaches it.
    Ok(unsafe { Mmio::new(virt, region.len() as usize) })
}

const BUILT_IN: (&str, ScreenKind) = ("Built-in", ScreenKind::BuiltIn);
const HDMI_SCREENS: [(&str, ScreenKind); 2] = [
    ("HDMI 1", ScreenKind::External),
    ("HDMI 2", ScreenKind::External),
];

fn register_late(probe: &dyn Probe, (name, kind): (&str, ScreenKind), output: Box<dyn LateOutput>) {
    let connector = LateConnector::new(name, kind, output, probe.deadline(0));
    crate::display::hot_plug::register(Box::new(connector), None);
}

fn first_compatible(probe: &mut dyn Probe, id: DeviceId) -> &'static [u8] {
    match probe.table().get(id).map(|node| node.identity) {
        Some(Identity::DeviceTree { compatible, .. }) => {
            compatible.split(|&byte| byte == 0).next().unwrap_or(&[])
        }
        _ => &[],
    }
}

fn mapped_node(probe: &mut dyn Probe, tree: &'static [u8], compatible: &[u8]) -> Option<Mmio> {
    let node = fdt::enabled_compatible(tree, compatible)?;
    let (start, length) = node.reg_entries().next()?;
    let virt = probe
        .map_window(PhysicalRange::from_start_length(start, length))
        .ok()?;
    // SAFETY: `map_window` mapped the node's register block as device memory for good.
    Some(unsafe { Mmio::new(virt, length as usize) })
}

fn rockchip_hdmi(probe: &mut dyn Probe) -> Option<RockchipHdmi<Mmio>> {
    let tree = probe.device_tree()?;
    let hdmi = mapped_node(probe, tree, dw_hdmi::ROCKCHIP_COMPATIBLE[0])?;
    let cru = mapped_node(probe, tree, rockchip_cru::COMPATIBLE)?;
    let grf = mapped_node(probe, tree, rockchip_display::GRF_COMPATIBLE)?;
    Some(RockchipHdmi {
        hdmi: DwHdmi::new(hdmi, 4),
        cru: Cru::new(cru),
        grf,
    })
}

static HDMI_TAKEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn light_rockchip_hdmi(
    probe: &mut dyn Probe,
    vop: &Vop<Mmio>,
    little: bool,
) -> Option<Result<(u32, u32, u32, [Buffer; 2]), ProbeError>> {
    if !matches!(vop.lit_output(), None | Some(Output::Hdmi)) {
        return None;
    }
    let hdmi = rockchip_hdmi(probe)?;
    let mut deadline = probe.deadline(SINK_ANSWER_MS);
    let timing = hdmi.preferred_timing(&mut || deadline.keep_waiting())?;
    if HDMI_TAKEN.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return None;
    }
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    let lit = (|| -> Result<(u32, u32, u32, [Buffer; 2]), ProbeError> {
        let buffers = [
            own_buffer(probe, bytes, true)?,
            own_buffer(probe, bytes, true)?,
        ];
        let mut deadline = probe.deadline(MODE_SET_MS);
        hdmi.light(
            vop,
            little,
            &timing,
            (buffers[0].address, stride),
            &mut || deadline.keep_waiting(),
        )
        .map_err(ProbeError::Refused)?;
        Ok((timing.width, timing.height, stride, buffers))
    })();
    if lit.is_err() {
        HDMI_TAKEN.store(false, core::sync::atomic::Ordering::Release);
    }
    Some(lit)
}

const PANEL_MS: u64 = 2000;

static PANEL_TAKEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn map_node(probe: &mut dyn Probe, tree: &fdt::Fdt<'_>, node: usize) -> Option<Mmio> {
    let (start, length) = tree.registers(node)?;
    let virt = probe
        .map_window(PhysicalRange::from_start_length(start, length))
        .ok()?;
    // SAFETY: `map_window` mapped the node's register block as device memory for good.
    Some(unsafe { Mmio::new(virt, length as usize) })
}

fn light_rockchip_panel(
    probe: &mut dyn Probe,
    vop: &Vop<Mmio>,
    little: bool,
) -> Option<Result<(u32, u32, u32, [Buffer; 2]), ProbeError>> {
    if vop.lit_window().is_some() {
        return None;
    }
    let blob = probe.device_tree()?;
    let tree = fdt::Fdt::new(blob).ok()?;
    let (encoder_node, dsi) = tree
        .compatible(analogix_dp::RK3399_COMPATIBLE)
        .map(|node| (node, false))
        .or_else(|| {
            tree.compatible(dw_mipi_dsi::RK3399_COMPATIBLE)
                .map(|node| (node, true))
        })?;
    let panel_node = panel::panel_of(&tree, encoder_node)?;
    if PANEL_TAKEN.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return None;
    }
    let power = rockchip_panel::panel_power(&tree, panel_node);
    let mapped: alloc::vec::Vec<(usize, Mmio)> = power
        .register_nodes(&tree)
        .into_iter()
        .filter_map(|node| Some((node, map_node(probe, &tree, node)?)))
        .collect();
    let panel = RockchipPanel {
        encoder: map_node(probe, &tree, encoder_node)?,
        dsi,
        cru: Cru::new(mapped_node(probe, blob, rockchip_cru::COMPATIBLE)?),
        grf: mapped_node(probe, blob, rockchip_display::GRF_COMPATIBLE)?,
        power,
        timing: panel::panel_timing(&tree, panel_node),
        force_hpd: device_tree::has(&tree, encoder_node, b"force-hpd"),
        dsi_lanes: panel::dsi_lanes(&tree, encoder_node),
        known: tree
            .property(panel_node, b"compatible")
            .and_then(|list| list.split(|&byte| byte == 0).find_map(dsi_panels::known)),
    };
    let mut map = |node: usize| {
        mapped
            .iter()
            .find(|(mapped_node, _)| *mapped_node == node)
            .map(|(_, regs)| regs)
    };
    let mut deadline = probe.deadline(PANEL_MS);
    let mut keep_waiting = || deadline.keep_waiting();
    let mut pause = |microseconds| pause_on(&*probe, microseconds);
    let mut hardware = PanelHardware {
        tree: &tree,
        map: &mut map,
        pause: &mut pause,
        keep_waiting: &mut keep_waiting,
    };
    let Some((timing, link)) = panel.prepare(&mut hardware) else {
        PANEL_TAKEN.store(false, core::sync::atomic::Ordering::Release);
        return None;
    };
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    let lit = (|| -> Result<(u32, u32, u32, [Buffer; 2]), ProbeError> {
        let buffers = [
            own_buffer(probe, bytes, true)?,
            own_buffer(probe, bytes, true)?,
        ];
        let mut deadline = probe.deadline(PANEL_MS);
        let mut keep_waiting = || deadline.keep_waiting();
        let mut pause = |microseconds| pause_on(&*probe, microseconds);
        let mut hardware = PanelHardware {
            tree: &tree,
            map: &mut map,
            pause: &mut pause,
            keep_waiting: &mut keep_waiting,
        };
        panel
            .light(
                vop,
                little,
                (&timing, link),
                (buffers[0].address, stride),
                &mut hardware,
            )
            .map_err(ProbeError::Refused)?;
        Ok((timing.width, timing.height, stride, buffers))
    })();
    if lit.is_err() {
        PANEL_TAKEN.store(false, core::sync::atomic::Ordering::Release);
    }
    Some(lit)
}

fn probe_rockchip(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let compatible = first_compatible(probe, id);
    let little = compatible == rockchip_vop::COMPATIBLE[1];
    let vop = Vop::for_compatible(registers(probe, id)?, compatible);
    let cursor = DmaRegion::allocate(CURSOR_BYTES)
        .ok()
        .filter(|region| region.physical() + CURSOR_BYTES as u64 <= FOUR_GIGABYTES);
    if let Some(lit) = light_rockchip_hdmi(probe, &vop, little) {
        let (width, height, stride, buffers) = lit?;
        let engine = VopEngine { vop, cursor };
        return install_flipping(engine, (width, height, stride), buffers);
    }
    if let Some(lit) = light_rockchip_panel(probe, &vop, little) {
        let (width, height, stride, buffers) = lit?;
        let engine = VopEngine { vop, cursor };
        return install_flipping(engine, (width, height, stride), buffers);
    }
    let lit = vop
        .lit_window()
        .ok_or(ProbeError::Refused("the firmware lit no 32-bit window"))?;
    let plane = (lit.address, lit.width, lit.height, lit.stride);
    crate::display::flipping::take_over(probe, VopEngine { vop, cursor }, plane, true)
}

fn first_mapped(
    probe: &mut dyn Probe,
    tree: &'static [u8],
    compatibles: &[&'static [u8]],
) -> Option<(Mmio, &'static [u8])> {
    compatibles
        .iter()
        .find_map(|&compatible| mapped_node(probe, tree, compatible).map(|regs| (regs, compatible)))
}

fn allwinner_hdmi(probe: &mut dyn Probe) -> Option<AllwinnerHdmi<Mmio>> {
    let tree = probe.device_tree()?;
    let (ccu, ccu_compatible) = first_mapped(probe, tree, &allwinner_ccu::COMPATIBLE)?;
    let chip = allwinner_ccu::Chip::of_compatible(ccu_compatible)?;
    let engine_clocks = first_mapped(probe, tree, &allwinner_ccu::DISPLAY_ENGINE_COMPATIBLE)?.0;
    let (phy, _) = first_mapped(probe, tree, &allwinner_hdmi_phy::COMPATIBLE)?;
    Some(AllwinnerHdmi {
        hdmi: DwHdmi::new(mapped_node(probe, tree, dw_hdmi::ALLWINNER_COMPATIBLE)?, 1),
        phy: allwinner_hdmi_phy::HdmiPhy::new(phy),
        tcon: Tcon::new(mapped_node(probe, tree, allwinner_tcon::COMPATIBLE)?),
        ccu: Ccu::new(ccu, chip),
        engine_clocks: DisplayEngineClocks {
            regs: engine_clocks,
        },
    })
}

fn pause_on(probe: &dyn Probe, microseconds: u32) {
    let mut deadline = probe.deadline(u64::from(microseconds.div_ceil(1000)));
    while deadline.keep_waiting() {
        core::hint::spin_loop();
    }
}

fn light_allwinner_hdmi(
    probe: &mut dyn Probe,
    mixer: &Mixer<Mmio>,
    compatible: &[u8],
) -> Option<Result<(u32, u32, u32, [Buffer; 2], usize), ProbeError>> {
    if !allwinner_de2::HDMI_MIXERS.contains(&compatible) {
        return None;
    }
    let mixer_index = usize::from(compatible == allwinner_de2::HDMI_MIXERS[1]);
    let mut hdmi = allwinner_hdmi(probe)?;
    let mut deadline = probe.deadline(SINK_ANSWER_MS);
    let timing = hdmi.preferred_timing(&mut || deadline.keep_waiting(), &mut |microseconds| {
        pause_on(&*probe, microseconds)
    })?;
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    Some(
        (|| -> Result<(u32, u32, u32, [Buffer; 2], usize), ProbeError> {
            let buffers = [
                own_buffer(probe, bytes, false)?,
                own_buffer(probe, bytes, false)?,
            ];
            let mut deadline = probe.deadline(MODE_SET_MS);
            let channel = hdmi
                .light(
                    mixer,
                    mixer_index,
                    &timing,
                    (buffers[0].address, stride),
                    &mut || deadline.keep_waiting(),
                    &mut |microseconds| pause_on(&*probe, microseconds),
                )
                .map_err(ProbeError::Refused)?;
            Ok((timing.width, timing.height, stride, buffers, channel))
        })(),
    )
}

fn late_allwinner_hdmi(
    probe: &mut dyn Probe,
    id: DeviceId,
    compatible: &'static [u8],
) -> Option<LateAllwinnerHdmi<Mmio>> {
    if !allwinner_de2::HDMI_MIXERS.contains(&compatible) {
        return None;
    }
    let mut hdmi = allwinner_hdmi(probe)?;
    let mixer = Arc::new(registers(probe, id).ok()?);
    let mut deadline = probe.deadline(SINK_ANSWER_MS);
    hdmi.prepare(&mut || deadline.keep_waiting(), &mut |microseconds| {
        pause_on(&*probe, microseconds)
    })?;
    Some(LateAllwinnerHdmi {
        hdmi,
        mixer,
        compatible,
        mixer_index: usize::from(compatible == allwinner_de2::HDMI_MIXERS[1]),
    })
}

fn probe_allwinner(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let compatible = first_compatible(probe, id);
    let mixer = Mixer::for_compatible(registers(probe, id)?, compatible);
    let cursor = DmaRegion::allocate(CURSOR_BYTES)
        .ok()
        .filter(|region| region.physical() + CURSOR_BYTES as u64 <= FOUR_GIGABYTES);
    if let Some(lit) = light_allwinner_hdmi(probe, &mixer, compatible) {
        let (width, height, stride, buffers, channel) = lit?;
        let engine = MixerEngine {
            mixer,
            channel,
            cursor,
        };
        return install_beside(engine, (width, height, stride), buffers, HDMI_SCREENS[0]);
    }
    let Some(lit) = mixer.lit_layer() else {
        let output = late_allwinner_hdmi(probe, id, compatible)
            .ok_or(ProbeError::Refused("the firmware lit no UI channel"))?;
        register_late(&*probe, HDMI_SCREENS[0], Box::new(output));
        return Ok(());
    };
    let screen = match allwinner_de2::HDMI_MIXERS.contains(&compatible) {
        true => HDMI_SCREENS[0],
        false => BUILT_IN,
    };
    let plane = (lit.address, lit.width, lit.height, lit.stride);
    let engine = MixerEngine {
        mixer,
        channel: lit.channel,
        cursor,
    };
    take_over_beside(probe, engine, plane, false, screen)
}

fn mapped_entries<const N: usize>(
    probe: &mut dyn Probe,
    tree: &'static [u8],
    compatible: &[u8],
) -> Option<[Mmio; N]> {
    node_entries(probe, fdt::enabled_compatible(tree, compatible)?)
}

fn node_entries<const N: usize>(probe: &mut dyn Probe, node: fdt::Node<'_>) -> Option<[Mmio; N]> {
    let mut mapped = alloc::vec::Vec::with_capacity(N);
    for (start, length) in node.reg_entries().take(N) {
        let virt = probe
            .map_window(PhysicalRange::from_start_length(start, length))
            .ok()?;
        // SAFETY: `map_window` mapped this register block as device memory for good.
        mapped.push(unsafe { Mmio::new(virt, length as usize) });
    }
    mapped.try_into().ok()
}

fn msm8996_hdmi(probe: &mut dyn Probe, mmcc: Mmcc<Mmio>) -> Option<Msm8996Hdmi<Mmio>> {
    let tree = probe.device_tree()?;
    let hdmi = mapped_node(probe, tree, qualcomm_hdmi::COMPATIBLE)?;
    let [pll, lane_0, lane_1, lane_2, lane_3, phy] =
        mapped_entries::<6>(probe, tree, qualcomm_hdmi_phy::COMPATIBLE)?;
    Some(Msm8996Hdmi {
        hdmi: QualcommHdmi::new(hdmi),
        phy: HdmiPhy {
            pll,
            lanes: [lane_0, lane_1, lane_2, lane_3],
            phy,
        },
        mmcc,
    })
}

fn light_qualcomm_hdmi(
    probe: &mut dyn Probe,
    mdp: &Mdp5<Mmio>,
    mmcc: Option<Mmcc<Mmio>>,
) -> Option<Result<(u32, u32, u32, [Buffer; 2], Scanout), ProbeError>> {
    if !mdp.interface_free(HDMI_INTERFACE) {
        return None;
    }
    let hdmi = msm8996_hdmi(probe, mmcc?)?;
    let mut deadline = probe.deadline(SINK_ANSWER_MS);
    let timing = hdmi.preferred_timing(&mut || deadline.keep_waiting())?;
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    Some(
        (|| -> Result<(u32, u32, u32, [Buffer; 2], Scanout), ProbeError> {
            let buffers = [
                own_buffer(probe, bytes, true)?,
                own_buffer(probe, bytes, true)?,
            ];
            let mut deadline = probe.deadline(MODE_SET_MS);
            let scanout = hdmi
                .light(
                    mdp,
                    &timing,
                    (buffers[0].address, stride),
                    &mut || deadline.keep_waiting(),
                    &mut |microseconds| pause_on(&*probe, microseconds),
                )
                .map_err(ProbeError::Refused)?;
            Ok((timing.width, timing.height, stride, buffers, scanout))
        })(),
    )
}

const DEFAULT_BRIDGE_LANES: u8 = 4;

fn mdp5_dsi_phy(
    probe: &mut dyn Probe,
    blob: &'static [u8],
    phy_node: fdt::Node<'_>,
) -> Option<Mdp5DsiPhy<Mmio>> {
    if phy_node.is_compatible(qualcomm_dsi_phy_14nm::COMPATIBLE) {
        let [phy, lanes, pll] = node_entries::<3>(probe, phy_node)?;
        return Some(Mdp5DsiPhy::Fourteen {
            phy: Dsi14nmPhy { phy, lanes, pll },
            clocks: Mmcc {
                regs: mapped_node(probe, blob, qualcomm_mmcc::COMPATIBLE)?,
            },
        });
    }
    if phy_node.is_compatible(qualcomm_dsi::HPM_PHY_COMPATIBLE) {
        let [pll, phy, regulator] = node_entries::<3>(probe, phy_node)?;
        return Some(Mdp5DsiPhy::TwentyEightHighPerformance {
            phy: Dsi28nmPhy {
                phy,
                pll,
                regulator,
                high_performance: true,
            },
            clocks: Mmcc {
                regs: first_mapped(probe, blob, &qualcomm_mmcc::MSM8974_FAMILY)?.0,
            },
        });
    }
    if !phy_node.is_compatible(qualcomm_dsi::PHY_COMPATIBLE) {
        return None;
    }
    let [pll, phy, regulator] = node_entries::<3>(probe, phy_node)?;
    Some(Mdp5DsiPhy::TwentyEight {
        phy: Dsi28nmPhy {
            phy,
            pll,
            regulator,
            high_performance: false,
        },
        clocks: Msm8916DisplayClocks {
            regs: mapped_node(probe, blob, qualcomm_dsi::GCC_COMPATIBLE)?,
        },
    })
}

fn mdp5_dsi_sink(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'_>,
    host: usize,
) -> Option<(DsiSink<Mmio>, u8)> {
    if let Some(bridge) = tree.compatible(adv7533::COMPATIBLE) {
        let address = device_tree::cell(tree.property(bridge, b"reg")?, 0)? as u8;
        let lanes = tree
            .property(bridge, b"adi,dsi-lanes")
            .and_then(|value| device_tree::cell(value, 0))
            .map_or(DEFAULT_BRIDGE_LANES, |lanes| lanes as u8);
        let sink = DsiSink::Bridge {
            i2c: QupI2c::new(map_node(probe, tree, tree.parent(bridge)?)?),
            address,
            power_down: panel_line(probe, tree, bridge, b"pd-gpios"),
        };
        return Some((sink, lanes));
    }
    let panel = panel::panel_of(tree, host)?;
    let known = tree
        .property(panel, b"compatible")
        .and_then(|list| list.split(|&byte| byte == 0).find_map(dsi_panels::known));
    let timing = panel::panel_timing(tree, panel).or(known.map(|panel| panel.timing))?;
    let lanes = known.map_or(panel::dsi_lanes(tree, host), |panel| panel.lanes);
    let sink = DsiSink::Panel {
        timing,
        command_mode: known.is_some_and(|panel| panel.command_mode),
        steps: known.map_or(&mipi_dsi::WAKE[..], |panel| panel.steps),
        enable: panel_line(probe, tree, panel, b"enable-gpios"),
        reset: panel_line(probe, tree, panel, b"reset-gpios"),
    };
    Some((sink, lanes as u8))
}

fn mdp5_dsi(probe: &mut dyn Probe) -> Option<Mdp5Dsi<Mmio>> {
    let blob = probe.device_tree()?;
    let tree = fdt::Fdt::new(blob).ok()?;
    let (host, host_node) = tree
        .nodes()
        .map_while(Result::ok)
        .enumerate()
        .find(|(_, node)| node.enabled && node.is_compatible(qualcomm_dsi::HOST_COMPATIBLE))?;
    let phy_ordinal = device_tree::follow(&tree, host, b"phys")?;
    let phy_node = tree.nodes().map_while(Result::ok).nth(phy_ordinal)?;
    let phy = mdp5_dsi_phy(probe, blob, phy_node)?;
    let (sink, lanes) = mdp5_dsi_sink(probe, &tree, host)?;
    let second = match tree.property(host, DUAL_DSI).is_some() {
        true => Some(second_dsi(probe, blob, &tree, host)?),
        false => None,
    };
    Some(Mdp5Dsi {
        host: DsiHost {
            regs: map_entry(probe, host_node, 0)?,
        },
        phy,
        second,
        lanes,
        sink,
    })
}

const DUAL_DSI: &[u8] = b"qcom,dual-dsi-mode";

fn second_dsi(
    probe: &mut dyn Probe,
    blob: &'static [u8],
    tree: &fdt::Fdt<'_>,
    first: usize,
) -> Option<SecondDsi<Mmio>> {
    let (host, host_node) =
        tree.nodes()
            .map_while(Result::ok)
            .enumerate()
            .find(|(ordinal, node)| {
                *ordinal != first
                    && node.enabled
                    && node.is_compatible(qualcomm_dsi::HOST_COMPATIBLE)
                    && tree.property(*ordinal, DUAL_DSI).is_some()
            })?;
    let phy_ordinal = device_tree::follow(tree, host, b"phys")?;
    let phy_node = tree.nodes().map_while(Result::ok).nth(phy_ordinal)?;
    Some(SecondDsi {
        host: DsiHost {
            regs: map_entry(probe, host_node, 0)?,
        },
        phy: mdp5_dsi_phy(probe, blob, phy_node)?,
    })
}

fn light_mdp5_dsi(
    probe: &mut dyn Probe,
    mdp: &Mdp5<Mmio>,
) -> Option<Result<(u32, u32, u32, [Buffer; 2], Scanout), ProbeError>> {
    if mdp.lit_pipe().is_some() || !mdp.interface_free(DSI_INTERFACE) {
        return None;
    }
    let mut output = mdp5_dsi(probe)?;
    let backlight = match output.sink {
        DsiSink::Panel { .. } => mdp5_panel_power(probe),
        DsiSink::Bridge { .. } => None,
    };
    let mut deadline = probe.deadline(SINK_ANSWER_MS);
    let (timing, hdmi) = output.preferred_timing(&mut || deadline.keep_waiting())?;
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    Some(
        (|| -> Result<(u32, u32, u32, [Buffer; 2], Scanout), ProbeError> {
            let buffers = [
                own_buffer(probe, bytes, true)?,
                own_buffer(probe, bytes, true)?,
            ];
            let commands = DmaRegion::allocate(DSI_COMMAND_BYTES)
                .ok()
                .filter(|region| region.physical() + DSI_COMMAND_BYTES as u64 <= FOUR_GIGABYTES)
                .ok_or(ProbeError::Refused(
                    "no memory below 4 GiB for DSI commands",
                ))?;
            // SAFETY: the region is this function's own, `DSI_COMMAND_BYTES` long, direct-mapped.
            let memory = unsafe {
                core::slice::from_raw_parts_mut(commands.as_mut_ptr(), DSI_COMMAND_BYTES)
            };
            let mut write_back = |written: &[u8]| {
                // SAFETY: `written` lies in the command region, which this function owns.
                unsafe { eggos_hal::cache::write_back_for_device(written.as_ptr(), written.len()) }
            };
            let mut buffer = CommandBuffer {
                bytes: memory,
                address: commands.physical(),
                write_back: &mut write_back,
            };
            let mut deadline = probe.deadline(PANEL_MS);
            let scanout = output
                .light(
                    mdp,
                    (&timing, hdmi),
                    (buffers[0].address, stride),
                    Some(&mut buffer),
                    &mut || deadline.keep_waiting(),
                    &mut |microseconds| pause_on(&*probe, microseconds),
                )
                .map_err(ProbeError::Refused)?;
            if let Some(backlight) = &backlight {
                backlight.light(&probe.deadline(0));
            }
            if hdmi
                && !crate::sound::is_present()
                && let Some(sound) = lpass_output(probe)
            {
                let mut deadline = probe.deadline(MODE_SET_MS);
                let channels = qualcomm_lpass::FORMAT.channels;
                let started =
                    output.start_bridge_audio(&timing, channels, &mut || deadline.keep_waiting());
                if started.is_ok() {
                    let _ = crate::sound::install(alloc::boxed::Box::new(sound));
                }
            }
            Ok((timing.width, timing.height, stride, buffers, scanout))
        })(),
    )
}

const LPASS_RING_BYTES: usize = 16 * 1024;
const LPASS_PERIOD_BYTES: u32 = 4 * 1024;
const LPASS_CLOCK_MS: u64 = 10;
const I2S_PIN_MILLIAMPS: u32 = 8;
const MSM8916_PINCTRL: &[u8] = b"qcom,msm8916-pinctrl";

struct LpassOutput {
    lpass: Lpass<Mmio>,
    ring: Ring,
    memory: DmaRegion,
}

impl crate::sound::SoundOutput for LpassOutput {
    fn id(&self) -> &'static str {
        "lpass0-out"
    }

    fn name(&self) -> &'static str {
        "HDMI"
    }

    fn format(&self) -> eggos_drivers::sound::PcmFormat {
        qualcomm_lpass::FORMAT
    }

    fn write(&mut self, samples: &[u8]) -> usize {
        let room = self.ring.room(self.lpass.position());
        let count = samples.len().min(room) / FRAME_BYTES * FRAME_BYTES;
        let mut taken = 0;
        for (at, length) in self.ring.pieces(count) {
            if length == 0 {
                continue;
            }
            // SAFETY: `at + length` stays inside the ring, which this output alone owns.
            let place = unsafe {
                core::slice::from_raw_parts_mut(self.memory.as_mut_ptr().add(at), length)
            };
            place.copy_from_slice(&samples[taken..taken + length]);
            // SAFETY: `place` lies in the ring, memory the LPASS's DMA reads.
            unsafe { eggos_hal::cache::write_back_for_device(place.as_ptr(), length) };
            taken += length;
        }
        self.ring.advance(count);
        count
    }
}

fn lpass_output(probe: &mut dyn Probe) -> Option<LpassOutput> {
    let blob = probe.device_tree()?;
    let lpass = Lpass {
        regs: mapped_node(probe, blob, qualcomm_lpass::COMPATIBLE)?,
    };
    let clocks = AudioClocks {
        regs: mapped_node(probe, blob, qualcomm_dsi::GCC_COMPATIBLE)?,
    };
    let mux = mapped_node(probe, blob, qualcomm_lpass::SOUND_CARD_COMPATIBLE)?;
    let pins = mapped_node(probe, blob, MSM8916_PINCTRL)?;
    let memory = DmaRegion::allocate(LPASS_RING_BYTES)
        .ok()
        .filter(|region| region.physical() + LPASS_RING_BYTES as u64 <= FOUR_GIGABYTES)?;
    for pin in qualcomm_lpass::I2S_PINS {
        let place = tlmm::pin_place(MSM8916_PINCTRL, pin)?;
        tlmm::select_function(
            &pins,
            place.offset,
            qualcomm_lpass::I2S_PIN_FUNCTION,
            I2S_PIN_MILLIAMPS,
        );
    }
    let mut deadline = probe.deadline(LPASS_CLOCK_MS);
    if !clocks.start(&mut || deadline.keep_waiting()) {
        return None;
    }
    qualcomm_lpass::route_quaternary_to_pins(&mux);
    let ring = (memory.physical(), LPASS_RING_BYTES as u32);
    lpass.start_playback(qualcomm_lpass::QUATERNARY, ring, LPASS_PERIOD_BYTES);
    Some(LpassOutput {
        lpass,
        ring: Ring {
            bytes: LPASS_RING_BYTES,
            written: 0,
        },
        memory,
    })
}

fn mdp5_panel_power(probe: &mut dyn Probe) -> Option<super::qualcomm_pmic::Backlight> {
    let blob = probe.device_tree()?;
    let tree = fdt::Fdt::new(blob).ok()?;
    let host = tree
        .nodes()
        .map_while(Result::ok)
        .position(|node| node.enabled && node.is_compatible(qualcomm_dsi::HOST_COMPATIBLE))?;
    let panel = panel::panel_of(&tree, host)?;
    if let Some(mut rails) = super::qualcomm_pmic::smd_rails(probe, &tree) {
        super::qualcomm_pmic::enable_smd_supplies(&mut rails, &tree, panel, &probe.deadline(0));
    }
    super::qualcomm_pmic::backlight(probe, &tree, panel)
}

fn register_msm8996_hdmi(probe: &mut dyn Probe, id: DeviceId, mdp: &Mdp5<Mmio>) -> bool {
    if !mdp.has_route_beside() || mdp.interface_running(HDMI_INTERFACE) {
        return false;
    }
    let output = (|| {
        let tree = probe.device_tree()?;
        let regs = mapped_node(probe, tree, qualcomm_mmcc::COMPATIBLE)?;
        Some(LateMsm8996Hdmi {
            hdmi: msm8996_hdmi(probe, Mmcc { regs })?,
            mdp: Arc::new(registers(probe, id).ok()?),
        })
    })();
    let Some(output) = output else {
        return false;
    };
    let mut deadline = probe.deadline(SINK_ANSWER_MS);
    if !output.prepare(&mut || deadline.keep_waiting()) {
        return false;
    }
    register_late(&*probe, HDMI_SCREENS[0], Box::new(output));
    true
}

fn probe_qualcomm(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let mmcc = probe
        .device_tree()
        .and_then(|tree| mapped_node(probe, tree, qualcomm_mmcc::COMPATIBLE))
        .map(|regs| Mmcc { regs });
    let msm8974_mmcc = match mmcc {
        Some(_) => None,
        None => probe
            .device_tree()
            .and_then(|tree| first_mapped(probe, tree, &qualcomm_mmcc::MSM8974_FAMILY))
            .map(|(regs, _)| Mmcc { regs }),
    };
    let mut deadline = probe.deadline(MODE_SET_MS);
    let powered = match (&mmcc, &msm8974_mmcc) {
        (Some(mmcc), _) => mmcc.power_up_display(&mut || deadline.keep_waiting()),
        (None, Some(mmcc)) => mmcc.power_up_msm8974_display(&mut || deadline.keep_waiting()),
        (None, None) => true,
    };
    if !powered {
        return Err(ProbeError::Refused(
            "the display's power domain did not come up",
        ));
    }
    let mdp = Mdp5::new(registers(probe, id)?)
        .ok_or(ProbeError::Refused("the display processor is not an MDP5"))?;
    let lighted = match light_qualcomm_hdmi(probe, &mdp, mmcc) {
        Some(lit) => Some(lit),
        None => light_mdp5_dsi(probe, &mdp),
    };
    let late = register_msm8996_hdmi(probe, id, &mdp);
    if let Some(lit) = lighted {
        let (width, height, stride, buffers, scanout) = lit?;
        return install_flipping(
            Mdp5Engine { mdp, scanout },
            (width, height, stride),
            buffers,
        );
    }
    let Some(lit) = mdp.lit_pipe() else {
        return match late {
            true => Ok(()),
            false => Err(ProbeError::Refused("the bootloader lit no 32-bit pipe")),
        };
    };
    let plane = (lit.address, lit.width, lit.height, lit.stride);
    let engine = Mdp5Engine {
        mdp,
        scanout: lit.scanout(),
    };
    crate::display::flipping::take_over(probe, engine, plane, true)
}

pub static QUALCOMM_DPU_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "qualcomm-dpu",
    pass: ProbePass::Device,
    matches: &[
        Match::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[0]),
        Match::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[1]),
        Match::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[2]),
        Match::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[3]),
        Match::Compatible(qualcomm_dpu::EARLY_COMPATIBLE[4]),
        Match::Compatible(qualcomm_dpu::LATER_COMPATIBLE[0]),
        Match::Compatible(qualcomm_dpu::LATER_COMPATIBLE[1]),
        Match::Compatible(qualcomm_dpu::LATER_COMPATIBLE[2]),
        Match::Compatible(qualcomm_dpu::LATER_COMPATIBLE[3]),
        Match::Compatible(qualcomm_dpu::LATER_COMPATIBLE[4]),
        Match::Compatible(qualcomm_dpu::LATER_COMPATIBLE[5]),
        Match::Compatible(qualcomm_dpu::LATER_COMPATIBLE[6]),
    ],
    probe: probe_qualcomm_dpu,
};

struct DpuEngine {
    dpu: Dpu<Mmio>,
    scanout: qualcomm_dpu::Scanout,
}

impl FlipEngine for DpuEngine {
    fn flip(&mut self, address: u64) {
        self.dpu.flip(self.scanout, address);
    }

    fn flipped(&mut self) -> bool {
        self.dpu.flipped(self.scanout)
    }
}

const DEFAULT_WIRED_LANES: u32 = 4;
const EDP_CONTROLLER: usize = 3;
const SUBSYSTEM_WINDOW: u64 = !0xf_ffff;

type DpController = (usize, fdt::Node<'static>, usize);

fn dp_controllers(blob: &'static [u8], dpu_start: u64) -> alloc::vec::Vec<DpController> {
    let Ok(tree) = fdt::Fdt::new(blob) else {
        return alloc::vec::Vec::new();
    };
    let mut found: alloc::vec::Vec<DpController> = tree
        .nodes()
        .map_while(Result::ok)
        .enumerate()
        .filter_map(|(ordinal, node)| {
            let known = qualcomm_dp::COMPATIBLE
                .iter()
                .any(|compatible| node.is_compatible(compatible));
            let (start, _) = node.reg_entries().next()?;
            let ours = start & SUBSYSTEM_WINDOW == dpu_start & SUBSYSTEM_WINDOW;
            if !node.enabled || !known || !ours {
                return None;
            }
            Some((
                ordinal,
                node,
                qualcomm_dp_output::controller_of_address(start)?,
            ))
        })
        .collect();
    found.sort_by_key(|&(_, _, number)| number != EDP_CONTROLLER);
    found
}

fn wired_lanes(tree: &fdt::Fdt<'_>, controller: usize) -> u32 {
    tree.child(controller, b"ports")
        .and_then(|ports| tree.child(ports, b"port@1"))
        .and_then(|port| tree.child(port, b"endpoint"))
        .and_then(|endpoint| tree.property(endpoint, b"data-lanes"))
        .map_or(DEFAULT_WIRED_LANES, |lanes| (lanes.len() / 4) as u32)
        .clamp(1, 4)
}

fn single_range_blocks(probe: &mut dyn Probe, start: u64) -> Option<[Mmio; 4]> {
    let mut mapped = alloc::vec::Vec::with_capacity(4);
    for (offset, length) in qualcomm_dp::SINGLE_RANGE_BLOCKS {
        let range = PhysicalRange::from_start_length(start + offset, length);
        let virt = probe.map_window(range).ok()?;
        // SAFETY: `map_window` mapped this block of the controller as device memory for good.
        mapped.push(unsafe { Mmio::new(virt, length as usize) });
    }
    mapped.try_into().ok()
}

fn dp_controller(probe: &mut dyn Probe, node: fdt::Node<'_>) -> Option<QualcommDp<Mmio>> {
    let [ahb, aux, link, pixel] = match node.reg_entries().count() {
        1 => single_range_blocks(probe, node.reg_entries().next()?.0)?,
        _ => node_entries::<4>(probe, node)?,
    };
    Some(QualcommDp {
        ahb,
        aux,
        link,
        pixel,
    })
}

fn dp_phy(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'_>,
    controller: fdt::Node<'_>,
    phy_ordinal: usize,
) -> Option<DpPhy<Mmio>> {
    let phy_node = tree
        .nodes()
        .map_while(Result::ok)
        .nth(phy_ordinal)
        .filter(|phy| phy.enabled)?;
    let combo = phy_node
        .compatible_strings()
        .find_map(qualcomm_qmp_dp::Version::of_compatible);
    if let Some(version) = combo {
        let plug = phy_node
            .reg_entries()
            .next()
            .and_then(|(start, _)| type_c_plug(start));
        let regs = map_node(probe, tree, phy_ordinal)?;
        return Some(DpPhy::Combo(QmpDpPhy {
            regs,
            version,
            plug,
        }));
    }
    let version = if phy_node.is_compatible(qualcomm_edp_phy::VERSION_6_COMPATIBLE) {
        PllVersion::Six
    } else if qualcomm_edp_phy::VERSION_4_COMPATIBLE
        .iter()
        .any(|compatible| phy_node.is_compatible(compatible))
    {
        PllVersion::Four
    } else {
        return None;
    };
    let embedded = version == PllVersion::Six
        || controller
            .compatible_strings()
            .any(|compatible| compatible.ends_with(b"-edp"));
    let [phy, tx_0, tx_1, pll] = node_entries::<4>(probe, phy_node)?;
    Some(DpPhy::Edp(EdpPhy {
        phy,
        tx: [tx_0, tx_1],
        pll,
        version,
        embedded,
    }))
}

#[cfg_attr(not(any(test, feature = "qualcomm-adsp")), expect(unused_variables))]
fn type_c_plug(phy_start: u64) -> Option<qualcomm_qmp_dp::TypeCPlug> {
    #[cfg(any(test, feature = "qualcomm-adsp"))]
    return super::qualcomm_adsp::type_c_plug(phy_start);
    #[cfg(not(any(test, feature = "qualcomm-adsp")))]
    return None;
}

fn dp_output(
    probe: &mut dyn Probe,
    blob: &'static [u8],
    (ordinal, controller, number): DpController,
) -> Option<DpOutput<Mmio>> {
    let tree = fdt::Fdt::new(blob).ok()?;
    let phy_ordinal = device_tree::follow(&tree, ordinal, b"phys")?;
    let phy = dp_phy(probe, &tree, controller, phy_ordinal)?;
    let clock_controller = device_tree::follow(&tree, ordinal, b"clocks")?;
    let places = tree
        .property(clock_controller, b"compatible")?
        .split(|&byte| byte == 0)
        .find_map(|compatible| DpClocks::of(compatible, number))?;
    let clocks = map_node(probe, &tree, clock_controller)?;
    Some(DpOutput {
        dp: dp_controller(probe, controller)?,
        phy,
        clocks: DisplayClocks {
            regs: clocks,
            places,
        },
        interface: qualcomm_dp_output::INTERFACE_OF_CONTROLLER[number],
        wired_lanes: wired_lanes(&tree, ordinal),
    })
}

type DpuLit = (u32, u32, u32, [Buffer; 2], qualcomm_dpu::Scanout);

fn light_dp_output(
    probe: &mut dyn Probe,
    dpu: &Dpu<Mmio>,
    output: &DpOutput<Mmio>,
) -> Option<Result<DpuLit, ProbeError>> {
    let mut deadline = probe.deadline(SINK_ANSWER_MS);
    let mut keep_waiting = || deadline.keep_waiting();
    let mut pause = |microseconds| pause_on(&*probe, microseconds);
    let (timing, link) = output.preferred_timing(&mut keep_waiting, &mut pause)?;
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    Some((|| -> Result<DpuLit, ProbeError> {
        let buffers = [
            own_buffer(probe, bytes, true)?,
            own_buffer(probe, bytes, true)?,
        ];
        let mut deadline = probe.deadline(MODE_SET_MS);
        let scanout = output
            .light(
                dpu,
                qualcomm_dpu::FIRST_ROUTE,
                (&timing, link),
                (buffers[0].address, stride),
                &mut || deadline.keep_waiting(),
                &mut |microseconds| pause_on(&*probe, microseconds),
            )
            .map_err(ProbeError::Refused)?;
        Ok((timing.width, timing.height, stride, buffers, scanout))
    })())
}

fn light_qualcomm_dp(
    probe: &mut dyn Probe,
    dpu: &Dpu<Mmio>,
    dpu_start: u64,
) -> Option<(usize, Result<DpuLit, ProbeError>)> {
    let blob = probe.device_tree()?;
    dp_controllers(blob, dpu_start)
        .into_iter()
        .find_map(|controller| {
            let number = controller.2;
            let output = dp_output(probe, blob, controller)?;
            Some((number, light_dp_output(probe, dpu, &output)?))
        })
}

const SHOWN_BY_FIRMWARE: u16 = u16::MAX;

static SPARE_ROUTE_TAKEN: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg_attr(not(any(test, feature = "qualcomm-adsp")), expect(unused_variables))]
fn usb_c_hot_plug(phy_start: u64) -> Option<bool> {
    #[cfg(any(test, feature = "qualcomm-adsp"))]
    return super::qualcomm_adsp::display_port_hot_plug(phy_start);
    #[cfg(not(any(test, feature = "qualcomm-adsp")))]
    return None;
}

fn pause_after(template: &super::Deadline, microseconds: u32) {
    let mut deadline = template.again_after(u64::from(microseconds.div_ceil(1000)));
    while deadline.keep_waiting() {
        core::hint::spin_loop();
    }
}

struct DpConnector {
    dpu_window: (usize, usize),
    generation: Generation,
    output: DpOutput<Mmio>,
    name: alloc::string::String,
    route: qualcomm_dpu::Scanout,
    phy_start: u64,
    template: super::Deadline,
    buffers: Option<(u64, [Buffer; 2])>,
}

impl DpConnector {
    fn dpu(&self) -> Dpu<Mmio> {
        // SAFETY: the DPU's register block stays mapped for good; each route has its own registers.
        let regs = unsafe { Mmio::new(self.dpu_window.0, self.dpu_window.1) };
        Dpu::new(regs, self.generation)
    }

    fn frame_buffers(&mut self, bytes: u64) -> Option<[Buffer; 2]> {
        if let Some((held, buffers)) = self.buffers
            && held >= bytes
        {
            return Some(buffers);
        }
        let buffers = crate::display::flipping::late_buffers(bytes, true)?;
        self.buffers = Some((bytes, buffers));
        Some(buffers)
    }

    fn light_route(&mut self) -> Option<alloc::boxed::Box<dyn crate::display::Scanout>> {
        if let DpPhy::Combo(phy) = &mut self.output.phy {
            phy.plug = type_c_plug(self.phy_start);
        }
        let template = self.template;
        let mut pause = |microseconds| pause_after(&template, microseconds);
        let mut deadline = template.again_after(SINK_ANSWER_MS);
        let (timing, link) = self
            .output
            .preferred_timing(&mut || deadline.keep_waiting(), &mut pause)?;
        let stride = timing.width * 4;
        let buffers = self.frame_buffers(u64::from(stride) * u64::from(timing.height))?;
        let dpu = self.dpu();
        let mut deadline = template.again_after(MODE_SET_MS);
        let scanout = self
            .output
            .light(
                &dpu,
                self.route,
                (&timing, link),
                (buffers[0].address, stride),
                &mut || deadline.keep_waiting(),
                &mut pause,
            )
            .ok()?;
        crate::display::flipping::flipping_scanout(
            DpuEngine { dpu, scanout },
            (timing.width, timing.height, stride),
            buffers,
        )
    }
}

impl crate::display::hot_plug::Connector for DpConnector {
    fn name(&self) -> alloc::string::String {
        self.name.clone()
    }

    fn sink_present(&mut self) -> bool {
        usb_c_hot_plug(self.phy_start).unwrap_or_else(|| self.output.dp.sink_connected())
    }

    fn light(&mut self) -> Option<alloc::boxed::Box<dyn crate::display::Scanout>> {
        use core::sync::atomic::Ordering;
        if SPARE_ROUTE_TAKEN.swap(true, Ordering::AcqRel) {
            return None;
        }
        let lit = self.light_route();
        if lit.is_none() {
            SPARE_ROUTE_TAKEN.store(false, Ordering::Release);
        }
        lit
    }

    fn dark(&mut self, scanout: alloc::boxed::Box<dyn crate::display::Scanout>) {
        drop(scanout);
        SPARE_ROUTE_TAKEN.store(false, core::sync::atomic::Ordering::Release);
    }
}

fn dpu_window(probe: &mut dyn Probe, id: DeviceId) -> Option<(usize, usize)> {
    let region = probe.table().get(id)?.regions().next()?;
    let virt = probe.map_window(region).ok()?;
    Some((virt, region.len() as usize))
}

struct ConnectorPlan {
    generation: Generation,
    dpu_start: u64,
    lit_controller: Option<usize>,
    route: qualcomm_dpu::Scanout,
    firmware_lit: bool,
}

fn register_dp_connectors(probe: &mut dyn Probe, id: DeviceId, plan: ConnectorPlan) {
    let Some(blob) = probe.device_tree() else {
        return;
    };
    let Ok(tree) = fdt::Fdt::new(blob) else {
        return;
    };
    let Some(window) = dpu_window(probe, id) else {
        return;
    };
    let template = probe.deadline(0);
    for controller in dp_controllers(blob, plan.dpu_start) {
        let (ordinal, _, number) = controller;
        if number == EDP_CONTROLLER || Some(number) == plan.lit_controller {
            continue;
        }
        let phy = device_tree::follow(&tree, ordinal, b"phys");
        let phy_start = phy
            .and_then(|phy| tree.registers(phy))
            .map_or(0, |(start, _)| start);
        let usb_c = phy.is_some_and(|phy| {
            tree.property(phy, b"compatible").is_some_and(|list| {
                list.split(|&byte| byte == 0)
                    .any(|compatible| qualcomm_qmp_dp::Version::of_compatible(compatible).is_some())
            })
        });
        let Some(output) = dp_output(probe, blob, controller) else {
            continue;
        };
        let mut deadline = template.again_after(SINK_ANSWER_MS);
        if !output.clocks.start_aux(&mut || deadline.keep_waiting()) {
            continue;
        }
        output.dp.enable_hot_plug();
        let name = match usb_c {
            true => alloc::format!("USB-C {}", number + 1),
            false => alloc::format!("DisplayPort {}", number + 1),
        };
        let mut connector = DpConnector {
            dpu_window: window,
            generation: plan.generation,
            output,
            name,
            route: plan.route,
            phy_start,
            template,
            buffers: None,
        };
        let shown =
            plan.firmware_lit && crate::display::hot_plug::Connector::sink_present(&mut connector);
        crate::display::hot_plug::register(
            alloc::boxed::Box::new(connector),
            shown.then_some(SHOWN_BY_FIRMWARE),
        );
    }
}

const DSI_COMMAND_BYTES: usize = 4096;

fn map_entry(probe: &mut dyn Probe, node: fdt::Node<'_>, index: usize) -> Option<Mmio> {
    let (start, length) = node.reg_entries().nth(index)?;
    let virt = probe
        .map_window(PhysicalRange::from_start_length(start, length))
        .ok()?;
    // SAFETY: `map_window` mapped this register block as device memory for good.
    Some(unsafe { Mmio::new(virt, length as usize) })
}

fn panel_line(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'_>,
    panel: usize,
    name: &[u8],
) -> Option<PanelLine<Mmio>> {
    let line = device_tree::gpio(tree, panel, name)?;
    let compatible = tree
        .property(line.bank, b"compatible")?
        .split(|&byte| byte == 0)
        .find(|compatible| tlmm::COMPATIBLE.contains(compatible))?;
    let place = tlmm::pin_place(compatible, line.pin)?;
    let window = match place.tile {
        None => 0,
        Some(tile) => tree
            .property(line.bank, b"reg-names")?
            .split(|&byte| byte == 0)
            .position(|name| name == tile.name())?,
    };
    let node = tree.nodes().map_while(Result::ok).nth(line.bank)?;
    Some(PanelLine {
        regs: map_entry(probe, node, window)?,
        offset: place.offset,
        active_low: line.active_low,
    })
}

fn dsi_panel_output(
    probe: &mut dyn Probe,
    blob: &'static [u8],
    dpu_start: u64,
) -> Option<DsiPanelOutput<Mmio>> {
    let tree = fdt::Fdt::new(blob).ok()?;
    let (host_ordinal, host_node) =
        tree.nodes()
            .map_while(Result::ok)
            .enumerate()
            .find(|(_, node)| {
                let ours = node.reg_entries().next().is_some_and(|(start, _)| {
                    start & SUBSYSTEM_WINDOW == dpu_start & SUBSYSTEM_WINDOW
                });
                node.enabled && ours && node.is_compatible(qualcomm_dsi::HOST_COMPATIBLE)
            })?;
    let panel = panel::panel_of(&tree, host_ordinal)?;
    let known = tree
        .property(panel, b"compatible")
        .and_then(|list| list.split(|&byte| byte == 0).find_map(dsi_panels::known));
    let timing = panel::panel_timing(&tree, panel).or(known.map(|panel| panel.timing))?;
    let phy_ordinal = device_tree::follow(&tree, host_ordinal, b"phys")?;
    let phy_node = tree.nodes().map_while(Result::ok).nth(phy_ordinal)?;
    let version = phy_node
        .compatible_strings()
        .find_map(qualcomm_dsi_phy::Version::of_compatible)?;
    let [phy, lanes, pll] = node_entries::<3>(probe, phy_node)?;
    let clock_controller = device_tree::follow(&tree, host_ordinal, b"clocks")?;
    let places = tree
        .property(clock_controller, b"compatible")?
        .split(|&byte| byte == 0)
        .find_map(DsiClockPlaces::of)?;
    Some(DsiPanelOutput {
        host: DsiHost {
            regs: map_entry(probe, host_node, 0)?,
        },
        phy: DsiPhy {
            phy,
            lanes,
            pll,
            version,
        },
        clocks: DsiClocks {
            regs: map_node(probe, &tree, clock_controller)?,
            places,
        },
        timing,
        lanes: panel::dsi_lanes(&tree, host_ordinal),
        enable: panel_line(probe, &tree, panel, b"enable-gpios"),
        reset: panel_line(probe, &tree, panel, b"reset-gpios"),
        steps: known.map_or(&mipi_dsi::WAKE[..], |panel| panel.steps),
        command_mode: known.is_some_and(|panel| panel.command_mode),
        dsc: known.and_then(|panel| panel.dsc),
        dcs_brightness: known.and_then(|panel| panel.dcs_brightness),
        bonded: match device_tree::has(&tree, host_ordinal, b"qcom,dual-dsi-mode") {
            true => Some(bonded_link(probe, &tree, host_ordinal, clock_controller)?),
            false => None,
        },
    })
}

fn bonded_link(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'_>,
    first: usize,
    clock_controller: usize,
) -> Option<BondedLink<Mmio>> {
    let mut nodes = tree.nodes().map_while(Result::ok).enumerate();
    let (ordinal, node) = nodes.find(|(ordinal, node)| {
        *ordinal != first
            && node.enabled
            && node.is_compatible(qualcomm_dsi::HOST_COMPATIBLE)
            && device_tree::has(tree, *ordinal, b"qcom,dual-dsi-mode")
    })?;
    let phy_ordinal = device_tree::follow(tree, ordinal, b"phys")?;
    let phy_node = tree.nodes().map_while(Result::ok).nth(phy_ordinal)?;
    let version = phy_node
        .compatible_strings()
        .find_map(qualcomm_dsi_phy::Version::of_compatible)?;
    let [phy, lanes, pll] = node_entries::<3>(probe, phy_node)?;
    let places = tree
        .property(clock_controller, b"compatible")?
        .split(|&byte| byte == 0)
        .find_map(DsiClockPlaces::second_of)?;
    Some(BondedLink {
        host: DsiHost {
            regs: map_entry(probe, node, 0)?,
        },
        phy: DsiPhy {
            phy,
            lanes,
            pll,
            version,
        },
        clocks: DsiClocks {
            regs: map_node(probe, tree, clock_controller)?,
            places,
        },
    })
}

fn light_dsi_panel(
    probe: &mut dyn Probe,
    dpu: &Dpu<Mmio>,
    dpu_start: u64,
) -> Option<Result<DpuLit, ProbeError>> {
    let blob = probe.device_tree()?;
    let output = dsi_panel_output(probe, blob, dpu_start).filter(DsiPanelOutput::reachable)?;
    let backlight = panel_power(probe, blob, dpu_start);
    let commands = DmaRegion::allocate(DSI_COMMAND_BYTES)
        .ok()
        .filter(|region| region.physical() + DSI_COMMAND_BYTES as u64 <= FOUR_GIGABYTES)?;
    let timing = output.timing;
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    Some((|| -> Result<DpuLit, ProbeError> {
        let buffers = [
            own_buffer(probe, bytes, true)?,
            own_buffer(probe, bytes, true)?,
        ];
        // SAFETY: the region is this function's own, `DSI_COMMAND_BYTES` long and direct-mapped.
        let memory =
            unsafe { core::slice::from_raw_parts_mut(commands.as_mut_ptr(), DSI_COMMAND_BYTES) };
        let mut write_back = |written: &[u8]| {
            // SAFETY: `written` lies in the command region, which this function owns.
            unsafe { eggos_hal::cache::write_back_for_device(written.as_ptr(), written.len()) }
        };
        let mut buffer = CommandBuffer {
            bytes: memory,
            address: commands.physical(),
            write_back: &mut write_back,
        };
        let mut deadline = probe.deadline(PANEL_MS);
        let scanout = output
            .light(
                dpu,
                qualcomm_dpu::FIRST_ROUTE,
                (buffers[0].address, stride),
                &mut buffer,
                &mut || deadline.keep_waiting(),
                &mut |microseconds| pause_on(&*probe, microseconds),
            )
            .map_err(ProbeError::Refused)?;
        if let Some(backlight) = &backlight {
            backlight.light(&probe.deadline(0));
        }
        Ok((timing.width, timing.height, stride, buffers, scanout))
    })())
}

fn panel_power(
    probe: &mut dyn Probe,
    blob: &'static [u8],
    dpu_start: u64,
) -> Option<super::qualcomm_pmic::Backlight> {
    let tree = fdt::Fdt::new(blob).ok()?;
    let host = tree.nodes().map_while(Result::ok).position(|node| {
        let ours = node
            .reg_entries()
            .next()
            .is_some_and(|(start, _)| start & SUBSYSTEM_WINDOW == dpu_start & SUBSYSTEM_WINDOW);
        node.enabled && ours && node.is_compatible(qualcomm_dsi::HOST_COMPATIBLE)
    })?;
    let panel = panel::panel_of(&tree, host)?;
    if let Some(rails) = super::qualcomm_pmic::rails(probe, &tree) {
        super::qualcomm_pmic::enable_supplies(&rails, &tree, panel, &probe.deadline(0));
    }
    super::qualcomm_pmic::backlight(probe, &tree, panel)
}

fn probe_qualcomm_dpu(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let generation = Generation::of_compatible(first_compatible(probe, id))
        .ok_or(ProbeError::Refused("not a DPU this driver knows"))?;
    let dpu_start = probe
        .table()
        .get(id)
        .and_then(|node| node.regions().next())
        .map_or(0, |region| region.start);
    let dpu = Dpu::new(registers(probe, id)?, generation);
    let (lit_controller, lighted) = match dpu.lit_pipe() {
        Some(_) => (None, None),
        None => match light_qualcomm_dp(probe, &dpu, dpu_start) {
            Some((number, lit)) => (Some(number), Some(lit)),
            None => (None, light_dsi_panel(probe, &dpu, dpu_start)),
        },
    };
    let firmware_route = dpu.lit_pipe().map(|lit| lit.scanout);
    let bonded_panel = matches!(&lighted, Some(Ok(lit)) if lit.4.bonded);
    let route = match firmware_route {
        _ if bonded_panel => qualcomm_dpu::THIRD_ROUTE,
        Some(lit) if lit == qualcomm_dpu::SECOND_ROUTE => qualcomm_dpu::FIRST_ROUTE,
        _ => qualcomm_dpu::SECOND_ROUTE,
    };
    let plan = ConnectorPlan {
        generation,
        dpu_start,
        lit_controller,
        route,
        firmware_lit: firmware_route.is_some() && lighted.is_none(),
    };
    register_dp_connectors(probe, id, plan);
    if let Some(lit) = lighted {
        let (width, height, stride, buffers, scanout) = lit?;
        return install_flipping(DpuEngine { dpu, scanout }, (width, height, stride), buffers);
    }
    let lit = dpu
        .lit_pipe()
        .ok_or(ProbeError::Refused("the firmware lit no 32-bit pipe"))?;
    let plane = (lit.address, lit.width, lit.height, lit.stride);
    let engine = DpuEngine {
        dpu,
        scanout: lit.scanout,
    };
    crate::display::flipping::take_over(probe, engine, plane, true)
}

pub static ROCKCHIP_VOP2_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "rockchip-vop2",
    pass: ProbePass::Device,
    matches: &[
        Match::Compatible(rockchip_vop2::COMPATIBLE[0]),
        Match::Compatible(rockchip_vop2::COMPATIBLE[1]),
        Match::Compatible(rockchip_vop2::COMPATIBLE[2]),
    ],
    probe: probe_rockchip_vop2,
};

struct Vop2Engine {
    vop: Vop2<Mmio>,
    cursor: Option<DmaRegion>,
}

impl FlipEngine for Vop2Engine {
    fn flip(&mut self, address: u64) {
        self.vop.flip(address);
    }

    fn flipped(&mut self) -> bool {
        self.vop.flipped()
    }

    fn cursor_image(&mut self) -> Option<&mut [u32]> {
        let cursor = self.cursor.as_ref().filter(|_| self.vop.has_cursor())?;
        let pixels = (CURSOR_SIDE * CURSOR_SIDE) as usize;
        // SAFETY: the region is this engine's own, `CURSOR_BYTES` long and direct-mapped.
        Some(unsafe { core::slice::from_raw_parts_mut(cursor.as_mut_ptr().cast::<u32>(), pixels) })
    }

    fn show_cursor(&mut self, at: (i32, i32)) {
        let Some(cursor) = self.cursor.as_ref() else {
            return;
        };
        // SAFETY: the region is this engine's own memory, `CURSOR_BYTES` long.
        unsafe { eggos_hal::cache::write_back_for_device(cursor.as_mut_ptr(), CURSOR_BYTES) };
        self.vop
            .show_cursor(cursor.physical(), CURSOR_SIDE, at.0, at.1);
    }

    fn move_cursor(&mut self, at: (i32, i32)) {
        self.vop.move_cursor(at.0, at.1);
    }

    fn hide_cursor(&mut self) {
        self.vop.hide_cursor();
    }
}

fn rk3568_hdmi(probe: &mut dyn Probe, port: usize) -> Option<Rk3568Hdmi<Mmio>> {
    let tree = probe.device_tree()?;
    let hdmi = mapped_node(probe, tree, dw_hdmi::ROCKCHIP_COMPATIBLE[1])?;
    let cru = mapped_node(probe, tree, rockchip_cru::RK3568_COMPATIBLE)?;
    let pmu_cru = mapped_node(probe, tree, rockchip_cru::RK3568_PMU_COMPATIBLE)?;
    let grf = mapped_node(probe, tree, rockchip_display::RK3568_GRF_COMPATIBLE)?;
    Some(Rk3568Hdmi {
        hdmi: DwHdmi::new(hdmi, 4),
        clocks: Rk3568Clocks { cru, pmu_cru },
        grf,
        port,
    })
}

fn light_rk3568_hdmi(
    probe: &mut dyn Probe,
    vop: &mut Vop2<Mmio>,
    firmware_lit: bool,
) -> Option<Result<(u32, u32, u32, [Buffer; 2]), ProbeError>> {
    if firmware_lit && !vop.hdmi_enabled() {
        return None;
    }
    let hdmi = rk3568_hdmi(probe, vop.home_port())?;
    let mut deadline = probe.deadline(SINK_ANSWER_MS);
    let timing = hdmi.preferred_timing(&mut || deadline.keep_waiting())?;
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    Some((|| -> Result<(u32, u32, u32, [Buffer; 2]), ProbeError> {
        let buffers = [
            own_buffer(probe, bytes, true)?,
            own_buffer(probe, bytes, true)?,
        ];
        let mut deadline = probe.deadline(MODE_SET_MS);
        hdmi.light(vop, &timing, (buffers[0].address, stride), &mut || {
            deadline.keep_waiting()
        })
        .map_err(ProbeError::Refused)?;
        Ok((timing.width, timing.height, stride, buffers))
    })())
}

fn light_rk3568_panel(
    probe: &mut dyn Probe,
    vop: &mut Vop2<Mmio>,
    firmware_lit: bool,
) -> Option<Result<(u32, u32, u32, [Buffer; 2]), ProbeError>> {
    if firmware_lit {
        return None;
    }
    let blob = probe.device_tree()?;
    let tree = fdt::Fdt::new(blob).ok()?;
    let host_node = tree.compatible(dw_mipi_dsi::RK3568_COMPATIBLE)?;
    let panel_node = panel::panel_of(&tree, host_node)?;
    if PANEL_TAKEN.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return None;
    }
    let power = rockchip_panel::panel_power(&tree, panel_node);
    let mapped: alloc::vec::Vec<(usize, Mmio)> = power
        .register_nodes(&tree)
        .into_iter()
        .filter_map(|node| Some((node, map_node(probe, &tree, node)?)))
        .collect();
    let phy_node = device_tree::follow(&tree, host_node, b"phys")?;
    let panel = Rk3568Panel {
        host: map_node(probe, &tree, host_node)?,
        phy: InnoDsiDphy {
            regs: map_node(probe, &tree, phy_node)?,
        },
        clocks: Rk3568Clocks {
            cru: mapped_node(probe, blob, rockchip_cru::RK3568_COMPATIBLE)?,
            pmu_cru: mapped_node(probe, blob, rockchip_cru::RK3568_PMU_COMPATIBLE)?,
        },
        grf: mapped_node(probe, blob, rockchip_display::RK3568_GRF_COMPATIBLE)?,
        power,
        timing: panel::panel_timing(&tree, panel_node),
        dsi_lanes: panel::dsi_lanes(&tree, host_node),
        known: tree
            .property(panel_node, b"compatible")
            .and_then(|list| list.split(|&byte| byte == 0).find_map(dsi_panels::known)),
    };
    let Some(timing) = panel.timing() else {
        PANEL_TAKEN.store(false, core::sync::atomic::Ordering::Release);
        return None;
    };
    let mut map = |node: usize| {
        mapped
            .iter()
            .find(|(mapped_node, _)| *mapped_node == node)
            .map(|(_, regs)| regs)
    };
    let stride = timing.width * 4;
    let bytes = u64::from(stride) * u64::from(timing.height);
    let lit = (|| -> Result<(u32, u32, u32, [Buffer; 2]), ProbeError> {
        let buffers = [
            own_buffer(probe, bytes, true)?,
            own_buffer(probe, bytes, true)?,
        ];
        let mut deadline = probe.deadline(PANEL_MS);
        let mut keep_waiting = || deadline.keep_waiting();
        let mut pause = |microseconds| pause_on(&*probe, microseconds);
        let mut hardware = PanelHardware {
            tree: &tree,
            map: &mut map,
            pause: &mut pause,
            keep_waiting: &mut keep_waiting,
        };
        panel
            .light(vop, &timing, (buffers[0].address, stride), &mut hardware)
            .map_err(ProbeError::Refused)?;
        Ok((timing.width, timing.height, stride, buffers))
    })();
    if lit.is_err() {
        PANEL_TAKEN.store(false, core::sync::atomic::Ordering::Release);
    }
    Some(lit)
}

fn rk3588_hdmi(probe: &mut dyn Probe, (output, port): (usize, usize)) -> Option<Rk3588Hdmi<Mmio>> {
    let blob = probe.device_tree()?;
    let tree = fdt::Fdt::new(blob).ok()?;
    let (hdmi_node, _) = tree
        .nodes()
        .map_while(Result::ok)
        .enumerate()
        .find(|(_, node)| {
            let here = node
                .reg_entries()
                .next()
                .and_then(|(start, _)| rockchip_display::rk3588_hdmi_output_of(start));
            node.enabled && node.is_compatible(dw_hdmi_qp::COMPATIBLE) && here == Some(output)
        })?;
    let phy_node = device_tree::follow(&tree, hdmi_node, b"phys")?;
    let phy_grf = device_tree::follow(&tree, phy_node, b"rockchip,grf")?;
    Some(Rk3588Hdmi {
        hdmi: DwHdmiQp::new(map_node(probe, &tree, hdmi_node)?),
        phy: HdptxPhy {
            regs: map_node(probe, &tree, phy_node)?,
            grf: map_node(probe, &tree, phy_grf)?,
        },
        clocks: Rk3588Clocks {
            regs: mapped_node(probe, blob, rockchip_cru::RK3588_COMPATIBLE)?,
        },
        sys_grf: mapped_node(probe, blob, rockchip_display::RK3588_SYS_GRF_COMPATIBLE)?,
        vo1_grf: mapped_node(probe, blob, rockchip_display::RK3588_VO1_GRF_COMPATIBLE)?,
        vop_grf: mapped_node(probe, blob, rockchip_display::RK3588_VOP_GRF_COMPATIBLE)?,
        output,
        port,
        watch: LinkWatch::default(),
    })
}

fn light_rk3588_hdmi(
    probe: &mut dyn Probe,
    vop: &mut Vop2<Mmio>,
    firmware_lit: bool,
) -> Option<Result<(u32, u32, u32, [Buffer; 2]), ProbeError>> {
    if firmware_lit && !vop.hdmi_enabled() {
        return None;
    }
    let widest = vop.widest_line();
    let (hdmi, mut timing) = (0..2).find_map(|output| {
        let hdmi = rk3588_hdmi(probe, (output, vop.home_port()))?;
        let mut deadline = probe.deadline(SINK_ANSWER_MS);
        let timing = hdmi.preferred_timing(widest, &mut || deadline.keep_waiting())?;
        Some((hdmi, timing))
    })?;
    let mut buffers = own_buffers(probe, frame_bytes(&timing), true);
    if buffers.is_err() && timing.width > rockchip_vop2::WIDEST_PORT {
        let mut deadline = probe.deadline(SINK_ANSWER_MS);
        timing =
            hdmi.preferred_timing(rockchip_vop2::WIDEST_PORT, &mut || deadline.keep_waiting())?;
        buffers = own_buffers(probe, frame_bytes(&timing), true);
    }
    let stride = timing.width * 4;
    Some((|| -> Result<(u32, u32, u32, [Buffer; 2]), ProbeError> {
        let buffers = buffers?;
        let mut deadline = probe.deadline(rockchip_display::RK3588_HDMI_LIGHT_MS);
        hdmi.light(
            vop,
            &timing,
            (buffers[0].address, stride),
            &mut || deadline.keep_waiting(),
            &mut |microseconds| pause_on(&*probe, microseconds),
        )
        .map_err(ProbeError::Refused)?;
        let link = BootLink::new(Box::new(Arc::new(hdmi)), probe.deadline(0));
        crate::display::hot_plug::look_after(Box::new(link));
        Ok((timing.width, timing.height, stride, buffers))
    })())
}

fn frame_bytes(timing: &Timing) -> u64 {
    u64::from(timing.width) * 4 * u64::from(timing.height)
}

fn register_vop2_outputs(
    probe: &mut dyn Probe,
    id: DeviceId,
    chip: Chip,
    vop: &Vop2<Mmio>,
    lit: bool,
) -> bool {
    let mut registered = false;
    for (output, port) in rockchip_display::free_hdmi_outputs(vop, chip, lit) {
        let hdmi = match chip {
            Chip::Rk3588 => rk3588_hdmi(probe, (output, port)).map(Vop2Hdmi::Rk3588),
            Chip::Rk3566 | Chip::Rk3568 => rk3568_hdmi(probe, port).map(Vop2Hdmi::Rk3568),
        };
        let (Some(hdmi), Ok(regs)) = (hdmi, registers(probe, id)) else {
            continue;
        };
        let late = LateVop2Hdmi::new(hdmi, Arc::new(regs), chip, vop.port_windows());
        late.prepare();
        register_late(&*probe, HDMI_SCREENS[output], Box::new(late));
        registered = true;
    }
    registered
}

fn probe_rockchip_vop2(probe: &mut dyn Probe, id: DeviceId) -> Result<(), ProbeError> {
    let chip = Chip::of_compatible(first_compatible(probe, id))
        .ok_or(ProbeError::Refused("not a VOP2 this driver knows"))?;
    let mut vop = Vop2::new(registers(probe, id)?, chip);
    let cursor = DmaRegion::allocate(CURSOR_BYTES)
        .ok()
        .filter(|region| region.physical() + CURSOR_BYTES as u64 <= FOUR_GIGABYTES);
    let lit = vop.take_lit_window();
    let lighted = match chip {
        Chip::Rk3566 | Chip::Rk3568 => light_rk3568_hdmi(probe, &mut vop, lit.is_some())
            .or_else(|| light_rk3568_panel(probe, &mut vop, lit.is_some())),
        Chip::Rk3588 => light_rk3588_hdmi(probe, &mut vop, lit.is_some()),
    };
    let screen = (0..HDMI_SCREENS.len())
        .find(|&output| vop.feeds_hdmi(output))
        .map_or(BUILT_IN, |output| HDMI_SCREENS[output]);
    let shown = lit.is_some() || matches!(lighted, Some(Ok(_)));
    let late = register_vop2_outputs(probe, id, chip, &vop, shown);
    if let Some(lighted) = lighted {
        let (width, height, stride, buffers) = lighted?;
        let engine = Vop2Engine { vop, cursor };
        return install_beside(engine, (width, height, stride), buffers, screen);
    }
    let Some(lit) = lit else {
        return match late {
            true => Ok(()),
            false => Err(ProbeError::Refused("the firmware lit no 32-bit window")),
        };
    };
    let plane = (lit.address, lit.width, lit.height, lit.stride);
    take_over_beside(probe, Vop2Engine { vop, cursor }, plane, true, screen)
}
