//! The `soc-display` driver module (#221): the display controllers beside Arm Mali and Adreno
//! GPUs, Rockchip's VOP on the RK3399, Allwinner's DE2 mixers on the H3, H5 and A64 and
//! Qualcomm's MDP5, built as a relocatable object the kernel loads while it boots when the
//! device tree names one. Each finds the plane the firmware lit and hands the kernel a flip
//! port: the kernel adds a second framebuffer and flips the plane between the two. An RK3399
//! VOP the firmware left dark, or lit on HDMI, is lit on HDMI at the screen's own mode from two
//! framebuffers the kernel gives it, and its cursor window shows the pointer (#197); an RK3568's
//! or RK3588's VOP2 is taken over the same way, either lit on HDMI when it is dark. The
//! DE2 mixer that feeds HDMI is lit on HDMI at the screen's own mode when a screen answers, and
//! every mixer shows the pointer on its video channel. An MSM8996's MDP5 whose other interfaces
//! are idle is lit on HDMI at the screen's own mode, split across two layer mixers when one does
//! not reach. The DPU of the Snapdragon 845 and later, Snapdragon X included, is taken over
//! the same way; one the firmware left dark lights its eDP panel at the panel's own mode
//! (#199); the monitors on the DisplayPort connectors and USB-C ports of its display subsystem
//! (#225) are registered as connectors, with or without a first screen. An RK3399 VOP left dark
//! with no HDMI screen lights the board's built-in panel over eDP or DSI, powered as its device
//! tree says (#222). An MSM8916's MDP5 left dark lights its DSI-to-HDMI bridge (#224), which
//! also plays the machine's sound (#234). HDMI outputs the first screen leaves free are
//! registered as connectors the kernel lights when a screen is plugged in, beside the first
//! (#236).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use eggos_drivers::device_tree::{self, Tree};
use eggos_drivers::dma::{DmaAddr, DmaMemory};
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
use eggos_drivers::gpu::qualcomm_dp_output::{self, DpOutput, DpPhy, LinkChoice};
use eggos_drivers::gpu::qualcomm_dpu::{self, Dpu, Generation};
use eggos_drivers::gpu::qualcomm_dpu_routes::Parts;
use eggos_drivers::gpu::qualcomm_dsi::{
    self, CommandBuffer, Dsi28nmPhy, DsiHost, Msm8916DisplayClocks,
};
use eggos_drivers::gpu::qualcomm_dsi_output::{BondedLink, DsiPanelOutput, PanelLine};
use eggos_drivers::gpu::qualcomm_dsi_phy::{self, DsiPhy};
use eggos_drivers::gpu::qualcomm_dsi_phy_14nm::{self, Dsi14nmPhy};
use eggos_drivers::gpu::qualcomm_edp_phy::{self, EdpPhy, PllVersion};
use eggos_drivers::gpu::qualcomm_hdmi::{self, QualcommHdmi};
use eggos_drivers::gpu::qualcomm_hdmi_phy::{self, HdmiPhy};
use eggos_drivers::gpu::qualcomm_late_dp::{DpuConnector, DpuOutputs, EDP_CONTROLLER, PortManager};
use eggos_drivers::gpu::qualcomm_mdp5::{self, DSI_INTERFACE, HDMI_INTERFACE, Mdp5, Scanout};
use eggos_drivers::gpu::qualcomm_mmcc::{self, Mmcc};
use eggos_drivers::gpu::qualcomm_qmp_dp::{self, QmpDpPhy};
use eggos_drivers::gpu::rockchip_cru::{self, Cru, Rk3568Clocks, Rk3588Clocks};
use eggos_drivers::gpu::rockchip_display::{
    self, LateVop2Hdmi, LinkWatch, PanelLink, Rk3568Hdmi, Rk3568Panel, Rk3588Hdmi, RockchipHdmi,
    RockchipPanel, Vop2Hdmi,
};
use eggos_drivers::gpu::rockchip_hdptx::HdptxPhy;
use eggos_drivers::gpu::rockchip_panel::{self, PanelHardware};
use eggos_drivers::gpu::rockchip_vop::{self, Output, Vop};
use eggos_drivers::gpu::rockchip_vop2::{self, Chip, PortWindows, Vop2};
use eggos_drivers::i2c::qup::QupI2c;
use eggos_drivers::io::Mmio;
use eggos_drivers::module::abi::{
    self, Device, DeviceKind, Driver, FlipPort, Host, Module, Outcome, ProbeCalls, SoundPort,
};
use eggos_drivers::module::connector;
use eggos_drivers::sound::qualcomm_lpass::{self, LpassBlocks, LpassPlayer};
use eggos_hal::fdt;

static HOST: AtomicPtr<Host> = AtomicPtr::new(core::ptr::null_mut());

fn host() -> Option<&'static Host> {
    let host = HOST.load(Ordering::Acquire);
    // SAFETY: the pointer is null or the kernel's host table, which lives as long as the kernel.
    unsafe { host.as_ref() }
}

struct HostAllocator;

// SAFETY: the host's heap hands out memory of the size and alignment asked, or null.
unsafe impl GlobalAlloc for HostAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        host().map_or(core::ptr::null_mut(), |host| {
            (host.allocate)(layout.size(), layout.align())
        })
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        if let Some(host) = host() {
            (host.release)(at, layout.size(), layout.align());
        }
    }
}

#[cfg(not(test))]
#[global_allocator]
static ALLOCATOR: HostAllocator = HostAllocator;

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    if let Some(host) = host() {
        let text = "the soc-display module panicked\n";
        (host.log)(text.as_ptr(), text.len());
    }
    loop {
        core::hint::spin_loop();
    }
}

struct HdmiScreen {
    hdmi: RockchipHdmi<Mmio>,
    timing: Timing,
    little: bool,
}

struct PanelScreen {
    panel: RockchipPanel<Mmio>,
    mapped: Vec<(usize, Mmio)>,
    tree: &'static [u8],
    timing: Timing,
    link: PanelLink,
    little: bool,
}

struct Rk3568PanelScreen {
    panel: Rk3568Panel<Mmio>,
    mapped: Vec<(usize, Mmio)>,
    tree: &'static [u8],
    timing: Timing,
}

enum Vop2Screen {
    Rk3568(Rk3568Hdmi<Mmio>, Timing),
    Rk3588(Arc<Rk3588Hdmi<Mmio>>, Timing),
    Rk3568Panel(Rk3568PanelScreen),
}

impl Vop2Screen {
    fn timing(&self) -> Timing {
        match self {
            Self::Rk3568(_, timing) | Self::Rk3588(_, timing) => *timing,
            Self::Rk3568Panel(screen) => screen.timing,
        }
    }
}

fn rk3568_panel_light(screen: &Rk3568PanelScreen, vop: &mut Vop2<Mmio>, address: u64) -> bool {
    let Ok(tree) = fdt::Fdt::new(screen.tree) else {
        return false;
    };
    let mut map = |node: usize| {
        screen
            .mapped
            .iter()
            .find(|(mapped_node, _)| *mapped_node == node)
            .map(|(_, regs)| regs)
    };
    let mut hardware = PanelHardware {
        tree: &tree,
        map: &mut map,
        pause: &mut pause,
        keep_waiting: &mut waiting(PANEL_MS),
    };
    let stride = screen.timing.width * 4;
    screen
        .panel
        .light(vop, &screen.timing, (address, stride), &mut hardware)
        .is_ok()
}

fn rk3568_panel_screen(calls: &ProbeCalls) -> Option<Vop2Screen> {
    let blob = device_tree(calls)?;
    let tree = fdt::Fdt::new(blob).ok()?;
    let host_node = tree.compatible(dw_mipi_dsi::RK3568_COMPATIBLE)?;
    let panel_node = panel::panel_of(&tree, host_node)?;
    if PANEL_TAKEN.swap(true, Ordering::AcqRel) {
        return None;
    }
    let power = rockchip_panel::panel_power(&tree, panel_node);
    let mapped: Vec<(usize, Mmio)> = power
        .register_nodes(&tree)
        .into_iter()
        .filter_map(|node| Some((node, map_ordinal(calls, &tree, node)?)))
        .collect();
    let screen = (|| {
        let phy_node = device_tree::follow(&tree, host_node, b"phys")?;
        let panel = Rk3568Panel {
            host: map_ordinal(calls, &tree, host_node)?,
            phy: InnoDsiDphy {
                regs: map_ordinal(calls, &tree, phy_node)?,
            },
            clocks: Rk3568Clocks {
                cru: mapped_node(calls, blob, rockchip_cru::RK3568_COMPATIBLE)?,
                pmu_cru: mapped_node(calls, blob, rockchip_cru::RK3568_PMU_COMPATIBLE)?,
            },
            grf: mapped_node(calls, blob, rockchip_display::RK3568_GRF_COMPATIBLE)?,
            power,
            timing: panel::panel_timing(&tree, panel_node),
            dsi_lanes: panel::dsi_lanes(&tree, host_node),
            known: tree
                .property(panel_node, b"compatible")
                .and_then(|list| list.split(|&byte| byte == 0).find_map(dsi_panels::known)),
        };
        let timing = panel.timing()?;
        Some(Vop2Screen::Rk3568Panel(Rk3568PanelScreen {
            panel,
            mapped,
            tree: blob,
            timing,
        }))
    })();
    if screen.is_none() {
        PANEL_TAKEN.store(false, Ordering::Release);
    }
    screen
}

enum VopScreen {
    Hdmi(HdmiScreen),
    Panel(PanelScreen),
}

const PANEL_MS: u64 = 2000;
const LPASS_CLOCK_MS: u64 = 10;

static PANEL_TAKEN: AtomicBool = AtomicBool::new(false);
static WIDEST_LINE: AtomicU32 = AtomicU32::new(rockchip_vop2::WIDEST_SPLIT);

fn panel_hardware_light(screen: &PanelScreen, vop: &Vop<Mmio>, address: u64) -> bool {
    let Ok(tree) = fdt::Fdt::new(screen.tree) else {
        return false;
    };
    let mut map = |node: usize| {
        screen
            .mapped
            .iter()
            .find(|(mapped_node, _)| *mapped_node == node)
            .map(|(_, regs)| regs)
    };
    let mut hardware = PanelHardware {
        tree: &tree,
        map: &mut map,
        pause: &mut pause,
        keep_waiting: &mut waiting(PANEL_MS),
    };
    let stride = screen.timing.width * 4;
    screen
        .panel
        .light(
            vop,
            screen.little,
            (&screen.timing, screen.link),
            (address, stride),
            &mut hardware,
        )
        .is_ok()
}

fn panel_screen(calls: &ProbeCalls, vop: &Vop<Mmio>, little: bool) -> Option<PanelScreen> {
    if vop.lit_window().is_some() {
        return None;
    }
    let blob = device_tree(calls)?;
    let tree = fdt::Fdt::new(blob).ok()?;
    let (encoder_node, dsi) = tree
        .compatible(analogix_dp::RK3399_COMPATIBLE)
        .map(|node| (node, false))
        .or_else(|| {
            tree.compatible(dw_mipi_dsi::RK3399_COMPATIBLE)
                .map(|node| (node, true))
        })?;
    let panel_node = panel::panel_of(&tree, encoder_node)?;
    if PANEL_TAKEN.swap(true, Ordering::AcqRel) {
        return None;
    }
    let map_node = |node: usize| {
        let (start, length) = tree.registers(node)?;
        match (calls.map_window)(calls.context, start, length) {
            0 => None,
            // SAFETY: the kernel mapped the node's register block as device memory for good.
            at => Some(unsafe { Mmio::new(at, length as usize) }),
        }
    };
    let power = rockchip_panel::panel_power(&tree, panel_node);
    let mapped: Vec<(usize, Mmio)> = power
        .register_nodes(&tree)
        .into_iter()
        .filter_map(|node| Some((node, map_node(node)?)))
        .collect();
    let prepared = (|| {
        let panel = RockchipPanel {
            encoder: map_node(encoder_node)?,
            dsi,
            cru: Cru::new(mapped_node(calls, blob, rockchip_cru::COMPATIBLE)?),
            grf: mapped_node(calls, blob, rockchip_display::GRF_COMPATIBLE)?,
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
        let mut hardware = PanelHardware {
            tree: &tree,
            map: &mut map,
            pause: &mut pause,
            keep_waiting: &mut waiting(PANEL_MS),
        };
        let (timing, link) = panel.prepare(&mut hardware)?;
        Some((panel, timing, link))
    })();
    let Some((panel, timing, link)) = prepared else {
        PANEL_TAKEN.store(false, Ordering::Release);
        return None;
    };
    Some(PanelScreen {
        panel,
        mapped,
        tree: blob,
        timing,
        link,
        little,
    })
}

struct MixerScreen {
    hdmi: AllwinnerHdmi<Mmio>,
    timing: Timing,
    mixer_index: usize,
}

enum Engine {
    Vop {
        vop: Vop<Mmio>,
        cursor: Option<abi::DmaBlock>,
        screen: Option<VopScreen>,
    },
    Vop2 {
        vop: Vop2<Mmio>,
        cursor: Option<abi::DmaBlock>,
        screen: Option<Vop2Screen>,
    },
    Mixer {
        mixer: Mixer<Mmio>,
        channel: usize,
        cursor: Option<abi::DmaBlock>,
        screen: Option<MixerScreen>,
    },
    Dpu {
        dpu: Dpu<Mmio>,
        scanout: qualcomm_dpu::Scanout,
        screen: Option<DpuScreen>,
    },
    Mdp5 {
        mdp: Mdp5<Mmio>,
        scanout: Scanout,
        screen: Option<Mdp5Screen>,
    },
}

enum DpuScreen {
    DisplayPort(DpOutput<Mmio>, Timing, LinkChoice),
    Dsi(DsiPanelOutput<Mmio>, abi::DmaBlock),
}

impl DpuScreen {
    fn timing(&self) -> Timing {
        match self {
            Self::DisplayPort(_, timing, _) => *timing,
            Self::Dsi(output, _) => output.timing,
        }
    }
}

struct Mdp5DsiScreen {
    output: Mdp5Dsi<Mmio>,
    timing: Timing,
    hdmi: bool,
    has_sound: bool,
    commands: abi::DmaBlock,
}

enum Mdp5Screen {
    Hdmi(Msm8996Hdmi<Mmio>, Timing),
    Dsi(Mdp5DsiScreen),
}

impl Mdp5Screen {
    fn timing(&self) -> Timing {
        match self {
            Self::Hdmi(_, timing) => *timing,
            Self::Dsi(screen) => screen.timing,
        }
    }
}

const SINK_ANSWER_MS: u64 = 100;
const MODE_SET_MS: u64 = 500;
const FOUR_GIGABYTES: u64 = 1 << 32;
const CURSOR_PIXELS: usize = (abi::CURSOR_SIDE_PIXELS * abi::CURSOR_SIDE_PIXELS) as usize;

static HDMI_TAKEN: AtomicBool = AtomicBool::new(false);

fn engine(context: usize) -> &'static mut Engine {
    // SAFETY: `context` is this module's leaked engine; the display's lock serializes calls.
    unsafe { &mut *(context as *mut Engine) }
}

fn waiting(milliseconds: u64) -> impl FnMut() -> bool {
    let end = host().map_or(0, |host| {
        (host.ticks)().saturating_add(milliseconds * host.ticks_per_second / 1000)
    });
    move || host().is_some_and(|host| (host.ticks)() < end)
}

fn pause(microseconds: u32) {
    let mut keep_waiting = waiting(u64::from(microseconds.div_ceil(1000)));
    while keep_waiting() {
        core::hint::spin_loop();
    }
}

extern "C" fn flip(context: usize, address: u64) {
    match engine(context) {
        Engine::Vop { vop, .. } => vop.flip(address),
        Engine::Vop2 { vop, .. } => vop.flip(address),
        Engine::Mixer { mixer, channel, .. } => mixer.flip(*channel, address),
        Engine::Mdp5 { mdp, scanout, .. } => mdp.flip(*scanout, address),
        Engine::Dpu { dpu, scanout, .. } => dpu.flip(*scanout, address),
    }
}

extern "C" fn flipped(context: usize) -> bool {
    match engine(context) {
        Engine::Vop { vop, .. } => vop.flipped(),
        Engine::Vop2 { vop, .. } => vop.flipped(),
        Engine::Mixer { mixer, .. } => mixer.flipped(),
        Engine::Mdp5 { mdp, scanout, .. } => mdp.flipped(*scanout),
        Engine::Dpu { dpu, scanout, .. } => dpu.flipped(*scanout),
    }
}

extern "C" fn light(context: usize, address: u64) -> bool {
    match engine(context) {
        Engine::Vop {
            vop,
            screen: Some(VopScreen::Panel(screen)),
            ..
        } => panel_hardware_light(screen, vop, address),
        Engine::Vop {
            vop,
            screen: Some(VopScreen::Hdmi(screen)),
            ..
        } => {
            let stride = screen.timing.width * 4;
            screen
                .hdmi
                .light(
                    vop,
                    screen.little,
                    &screen.timing,
                    (address, stride),
                    &mut waiting(MODE_SET_MS),
                )
                .is_ok()
        }
        Engine::Vop2 {
            vop,
            screen: Some(Vop2Screen::Rk3568(hdmi, timing)),
            ..
        } => {
            let stride = timing.width * 4;
            hdmi.light(vop, timing, (address, stride), &mut waiting(MODE_SET_MS))
                .is_ok()
        }
        Engine::Vop2 {
            vop,
            screen: Some(Vop2Screen::Rk3568Panel(screen)),
            ..
        } => rk3568_panel_light(screen, vop, address),
        Engine::Vop2 {
            vop,
            screen: Some(Vop2Screen::Rk3588(hdmi, timing)),
            ..
        } => {
            let stride = timing.width * 4;
            let lit = hdmi.light(
                vop,
                timing,
                (address, stride),
                &mut waiting(rockchip_display::RK3588_HDMI_LIGHT_MS),
                &mut pause,
            );
            lit.is_ok()
        }
        Engine::Mixer {
            mixer,
            channel,
            screen: Some(screen),
            ..
        } => {
            let stride = screen.timing.width * 4;
            let lit = screen.hdmi.light(
                mixer,
                screen.mixer_index,
                &screen.timing,
                (address, stride),
                &mut waiting(MODE_SET_MS),
                &mut pause,
            );
            lit.map(|lit_channel| *channel = lit_channel).is_ok()
        }
        Engine::Dpu {
            dpu,
            scanout,
            screen: Some(screen),
        } => {
            let stride = screen.timing().width * 4;
            let lit = match screen {
                DpuScreen::DisplayPort(output, timing, link) => output.light(
                    dpu,
                    *scanout,
                    (timing, *link),
                    (address, stride),
                    &mut waiting(MODE_SET_MS),
                    &mut pause,
                ),
                DpuScreen::Dsi(output, commands) => {
                    // SAFETY: the block is this engine's own, `bytes` long and mapped.
                    let memory =
                        unsafe { core::slice::from_raw_parts_mut(commands.cpu, commands.bytes) };
                    let mut write_back = |written: &[u8]| {
                        if let Some(host) = host() {
                            (host.write_back)(written.as_ptr(), written.len());
                        }
                    };
                    let mut buffer = CommandBuffer {
                        bytes: memory,
                        address: commands.physical,
                        write_back: &mut write_back,
                    };
                    output.light(
                        dpu,
                        qualcomm_dpu::FIRST_ROUTE,
                        (address, stride),
                        &mut buffer,
                        &mut waiting(PANEL_MS),
                        &mut pause,
                    )
                }
            };
            lit.map(|lit_scanout| *scanout = lit_scanout).is_ok()
        }
        Engine::Mdp5 {
            mdp,
            scanout,
            screen: Some(screen),
        } => {
            let stride = screen.timing().width * 4;
            let lit = match screen {
                Mdp5Screen::Hdmi(hdmi, timing) => hdmi.light(
                    mdp,
                    timing,
                    (address, stride),
                    &mut waiting(MODE_SET_MS),
                    &mut pause,
                ),
                Mdp5Screen::Dsi(screen) => {
                    let commands = &screen.commands;
                    // SAFETY: the block is this engine's own, `bytes` long and mapped.
                    let memory =
                        unsafe { core::slice::from_raw_parts_mut(commands.cpu, commands.bytes) };
                    let mut write_back = |written: &[u8]| {
                        if let Some(host) = host() {
                            (host.write_back)(written.as_ptr(), written.len());
                        }
                    };
                    let mut buffer = CommandBuffer {
                        bytes: memory,
                        address: commands.physical,
                        write_back: &mut write_back,
                    };
                    let lit = screen.output.light(
                        mdp,
                        (&screen.timing, screen.hdmi),
                        (address, stride),
                        Some(&mut buffer),
                        &mut waiting(PANEL_MS),
                        &mut pause,
                    );
                    if lit.is_ok() && screen.hdmi {
                        screen.has_sound = screen
                            .output
                            .start_bridge_audio(
                                &screen.timing,
                                qualcomm_lpass::FORMAT.channels,
                                &mut waiting(MODE_SET_MS),
                            )
                            .is_ok();
                    }
                    lit
                }
            };
            lit.map(|lit_scanout| *scanout = lit_scanout).is_ok()
        }
        _ => false,
    }
}

extern "C" fn cursor_image(context: usize) -> *mut u32 {
    match engine(context) {
        Engine::Vop {
            cursor: Some(cursor),
            ..
        } => cursor.cpu.cast::<u32>(),
        Engine::Vop2 {
            vop,
            cursor: Some(cursor),
            ..
        } if vop.has_cursor() => cursor.cpu.cast::<u32>(),
        Engine::Mixer {
            cursor: Some(cursor),
            ..
        } => cursor.cpu.cast::<u32>(),
        _ => core::ptr::null_mut(),
    }
}

fn write_back_cursor(cursor: &abi::DmaBlock) {
    if let Some(host) = host() {
        (host.write_back)(cursor.cpu, CURSOR_PIXELS * 4);
    }
}

extern "C" fn cursor(context: usize, action: u32, x: i32, y: i32) {
    let side = abi::CURSOR_SIDE_PIXELS;
    match (engine(context), action) {
        (
            Engine::Vop {
                vop,
                cursor: Some(cursor),
                ..
            },
            abi::CURSOR_SHOW,
        ) => {
            write_back_cursor(cursor);
            vop.show_cursor(cursor.physical, side, x, y);
        }
        (Engine::Vop { vop, .. }, abi::CURSOR_MOVE) => vop.move_cursor(x, y),
        (Engine::Vop { vop, .. }, _) => vop.hide_cursor(),
        (
            Engine::Vop2 {
                vop,
                cursor: Some(cursor),
                ..
            },
            abi::CURSOR_SHOW,
        ) => {
            write_back_cursor(cursor);
            let _ = vop.show_cursor(cursor.physical, side, x, y);
        }
        (Engine::Vop2 { vop, .. }, abi::CURSOR_MOVE) => vop.move_cursor(x, y),
        (Engine::Vop2 { vop, .. }, _) => vop.hide_cursor(),
        (
            Engine::Mixer {
                mixer,
                cursor: Some(cursor),
                ..
            },
            abi::CURSOR_SHOW,
        ) => {
            write_back_cursor(cursor);
            mixer.show_cursor(cursor.physical, side, x, y);
        }
        (Engine::Mixer { mixer, .. }, abi::CURSOR_MOVE) => mixer.move_cursor(side, x, y),
        (Engine::Mixer { mixer, .. }, _) => mixer.hide_cursor(),
        _ => {}
    }
}

fn registers(calls: &ProbeCalls, device: &Device) -> Option<Mmio> {
    let region = device.regions[0];
    if device.region_count == 0 || region.bytes == 0 {
        return None;
    }
    let mapped = match region.mapped {
        0 => (calls.map_window)(calls.context, region.physical, region.bytes),
        at => at,
    };
    // SAFETY: the kernel mapped the controller's register block as device memory for good.
    (mapped != 0).then(|| unsafe { Mmio::new(mapped, region.bytes as usize) })
}

fn device_tree(calls: &ProbeCalls) -> Option<&'static [u8]> {
    let mut bytes = 0usize;
    let tree = (calls.device_tree)(calls.context, &mut bytes);
    if tree.is_null() {
        return None;
    }
    // SAFETY: the kernel hands out the firmware's device tree, `bytes` long and kept for good.
    Some(unsafe { core::slice::from_raw_parts(tree, bytes) })
}

fn mapped_node(calls: &ProbeCalls, tree: &'static [u8], compatible: &[u8]) -> Option<Mmio> {
    let node = fdt::enabled_compatible(tree, compatible)?;
    let (start, length) = node.reg_entries().next()?;
    match (calls.map_window)(calls.context, start, length) {
        0 => None,
        // SAFETY: the kernel mapped the node's register block as device memory for good.
        at => Some(unsafe { Mmio::new(at, length as usize) }),
    }
}

fn hdmi_screen(calls: &ProbeCalls, vop: &Vop<Mmio>, little: bool) -> Option<HdmiScreen> {
    if !matches!(vop.lit_output(), None | Some(Output::Hdmi)) {
        return None;
    }
    let tree = device_tree(calls)?;
    let hdmi = RockchipHdmi {
        hdmi: DwHdmi::new(
            mapped_node(calls, tree, dw_hdmi::ROCKCHIP_COMPATIBLE[0])?,
            4,
        ),
        cru: Cru::new(mapped_node(calls, tree, rockchip_cru::COMPATIBLE)?),
        grf: mapped_node(calls, tree, rockchip_display::GRF_COMPATIBLE)?,
    };
    let timing = hdmi.preferred_timing(&mut waiting(SINK_ANSWER_MS))?;
    (!HDMI_TAKEN.swap(true, Ordering::AcqRel)).then_some(HdmiScreen {
        hdmi,
        timing,
        little,
    })
}

fn rk3588_hdmi(
    calls: &ProbeCalls,
    blob: &'static [u8],
    (output, port): (usize, usize),
) -> Option<Rk3588Hdmi<Mmio>> {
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
        hdmi: DwHdmiQp::new(map_ordinal(calls, &tree, hdmi_node)?),
        phy: HdptxPhy {
            regs: map_ordinal(calls, &tree, phy_node)?,
            grf: map_ordinal(calls, &tree, phy_grf)?,
        },
        clocks: Rk3588Clocks {
            regs: mapped_node(calls, blob, rockchip_cru::RK3588_COMPATIBLE)?,
        },
        sys_grf: mapped_node(calls, blob, rockchip_display::RK3588_SYS_GRF_COMPATIBLE)?,
        vo1_grf: mapped_node(calls, blob, rockchip_display::RK3588_VO1_GRF_COMPATIBLE)?,
        vop_grf: mapped_node(calls, blob, rockchip_display::RK3588_VOP_GRF_COMPATIBLE)?,
        output,
        port,
        watch: LinkWatch::default(),
    })
}

fn rk3568_hdmi(calls: &ProbeCalls, tree: &'static [u8], port: usize) -> Option<Rk3568Hdmi<Mmio>> {
    Some(Rk3568Hdmi {
        hdmi: DwHdmi::new(
            mapped_node(calls, tree, dw_hdmi::ROCKCHIP_COMPATIBLE[1])?,
            4,
        ),
        clocks: Rk3568Clocks {
            cru: mapped_node(calls, tree, rockchip_cru::RK3568_COMPATIBLE)?,
            pmu_cru: mapped_node(calls, tree, rockchip_cru::RK3568_PMU_COMPATIBLE)?,
        },
        grf: mapped_node(calls, tree, rockchip_display::RK3568_GRF_COMPATIBLE)?,
        port,
    })
}

fn vop2_screen(
    calls: &ProbeCalls,
    vop: &Vop2<Mmio>,
    chip: Chip,
    firmware_lit: bool,
) -> Option<Vop2Screen> {
    if firmware_lit && !vop.hdmi_enabled() {
        return None;
    }
    let tree = device_tree(calls)?;
    if chip == Chip::Rk3588 {
        return (0..2).find_map(|output| {
            let hdmi = rk3588_hdmi(calls, tree, (output, vop.home_port()))?;
            let widest = vop.widest_line().min(WIDEST_LINE.load(Ordering::Acquire));
            let timing = hdmi.preferred_timing(widest, &mut waiting(SINK_ANSWER_MS))?;
            Some(Vop2Screen::Rk3588(Arc::new(hdmi), timing))
        });
    }
    let hdmi = rk3568_hdmi(calls, tree, vop.home_port())?;
    let timing = hdmi.preferred_timing(&mut waiting(SINK_ANSWER_MS))?;
    Some(Vop2Screen::Rk3568(hdmi, timing))
}

fn first_mapped(
    calls: &ProbeCalls,
    tree: &'static [u8],
    compatibles: &[&'static [u8]],
) -> Option<(Mmio, &'static [u8])> {
    compatibles
        .iter()
        .find_map(|&compatible| mapped_node(calls, tree, compatible).map(|regs| (regs, compatible)))
}

fn allwinner_hdmi(calls: &ProbeCalls) -> Option<AllwinnerHdmi<Mmio>> {
    let tree = device_tree(calls)?;
    let (ccu, ccu_compatible) = first_mapped(calls, tree, &allwinner_ccu::COMPATIBLE)?;
    let chip = allwinner_ccu::Chip::of_compatible(ccu_compatible)?;
    let engine_clocks = first_mapped(calls, tree, &allwinner_ccu::DISPLAY_ENGINE_COMPATIBLE)?.0;
    let (phy, _) = first_mapped(calls, tree, &allwinner_hdmi_phy::COMPATIBLE)?;
    Some(AllwinnerHdmi {
        hdmi: DwHdmi::new(mapped_node(calls, tree, dw_hdmi::ALLWINNER_COMPATIBLE)?, 1),
        phy: allwinner_hdmi_phy::HdmiPhy::new(phy),
        tcon: Tcon::new(mapped_node(calls, tree, allwinner_tcon::COMPATIBLE)?),
        ccu: Ccu::new(ccu, chip),
        engine_clocks: DisplayEngineClocks {
            regs: engine_clocks,
        },
    })
}

fn mixer_screen(calls: &ProbeCalls, identifier: &[u8]) -> Option<MixerScreen> {
    if !allwinner_de2::HDMI_MIXERS.contains(&identifier) {
        return None;
    }
    let mut hdmi = allwinner_hdmi(calls)?;
    let timing = hdmi.preferred_timing(&mut waiting(SINK_ANSWER_MS), &mut pause)?;
    let mixer_index = usize::from(identifier == allwinner_de2::HDMI_MIXERS[1]);
    Some(MixerScreen {
        hdmi,
        timing,
        mixer_index,
    })
}

fn mapped_entries<const N: usize>(
    calls: &ProbeCalls,
    tree: &'static [u8],
    compatible: &[u8],
) -> Option<[Mmio; N]> {
    node_entries(calls, fdt::enabled_compatible(tree, compatible)?)
}

fn powered_clocks(calls: &ProbeCalls) -> Result<Option<Mmcc<Mmio>>, &'static str> {
    let tree = device_tree(calls);
    if let Some(regs) = tree.and_then(|tree| mapped_node(calls, tree, qualcomm_mmcc::COMPATIBLE)) {
        let mmcc = Mmcc { regs };
        return match mmcc.power_up_display(&mut waiting(MODE_SET_MS)) {
            true => Ok(Some(mmcc)),
            false => Err("the display's power domain did not come up"),
        };
    }
    let Some((regs, _)) =
        tree.and_then(|tree| first_mapped(calls, tree, &qualcomm_mmcc::MSM8974_FAMILY))
    else {
        return Ok(None);
    };
    match (Mmcc { regs }).power_up_msm8974_display(&mut waiting(MODE_SET_MS)) {
        true => Ok(None),
        false => Err("the display's power domain did not come up"),
    }
}

fn msm8996_hdmi(calls: &ProbeCalls, mmcc: Mmcc<Mmio>) -> Option<Msm8996Hdmi<Mmio>> {
    let tree = device_tree(calls)?;
    let [pll, lane_0, lane_1, lane_2, lane_3, phy] =
        mapped_entries::<6>(calls, tree, qualcomm_hdmi_phy::COMPATIBLE)?;
    Some(Msm8996Hdmi {
        hdmi: QualcommHdmi::new(mapped_node(calls, tree, qualcomm_hdmi::COMPATIBLE)?),
        phy: HdmiPhy {
            pll,
            lanes: [lane_0, lane_1, lane_2, lane_3],
            phy,
        },
        mmcc,
    })
}

fn msm8996_screen(
    calls: &ProbeCalls,
    mdp: &Mdp5<Mmio>,
    mmcc: Option<Mmcc<Mmio>>,
) -> Option<(Msm8996Hdmi<Mmio>, Timing)> {
    if !mdp.interface_free(HDMI_INTERFACE) {
        return None;
    }
    let hdmi = msm8996_hdmi(calls, mmcc?)?;
    let timing = hdmi.preferred_timing(&mut waiting(SINK_ANSWER_MS))?;
    Some((hdmi, timing))
}

const DEFAULT_BRIDGE_LANES: u8 = 4;

fn mdp5_dsi_phy(
    calls: &ProbeCalls,
    blob: &'static [u8],
    phy_node: fdt::Node<'_>,
) -> Option<Mdp5DsiPhy<Mmio>> {
    if phy_node.is_compatible(qualcomm_dsi_phy_14nm::COMPATIBLE) {
        let [phy, lanes, pll] = node_entries::<3>(calls, phy_node)?;
        return Some(Mdp5DsiPhy::Fourteen {
            phy: Dsi14nmPhy { phy, lanes, pll },
            clocks: Mmcc {
                regs: mapped_node(calls, blob, qualcomm_mmcc::COMPATIBLE)?,
            },
        });
    }
    if phy_node.is_compatible(qualcomm_dsi::HPM_PHY_COMPATIBLE) {
        let [pll, phy, regulator] = node_entries::<3>(calls, phy_node)?;
        return Some(Mdp5DsiPhy::TwentyEightHighPerformance {
            phy: Dsi28nmPhy {
                phy,
                pll,
                regulator,
                high_performance: true,
            },
            clocks: Mmcc {
                regs: first_mapped(calls, blob, &qualcomm_mmcc::MSM8974_FAMILY)?.0,
            },
        });
    }
    if !phy_node.is_compatible(qualcomm_dsi::PHY_COMPATIBLE) {
        return None;
    }
    let [pll, phy, regulator] = node_entries::<3>(calls, phy_node)?;
    Some(Mdp5DsiPhy::TwentyEight {
        phy: Dsi28nmPhy {
            phy,
            pll,
            regulator,
            high_performance: false,
        },
        clocks: Msm8916DisplayClocks {
            regs: mapped_node(calls, blob, qualcomm_dsi::GCC_COMPATIBLE)?,
        },
    })
}

fn mdp5_dsi_sink(
    calls: &ProbeCalls,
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
            i2c: QupI2c::new(map_ordinal(calls, tree, tree.parent(bridge)?)?),
            address,
            power_down: panel_line(calls, tree, bridge, b"pd-gpios"),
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
        enable: panel_line(calls, tree, panel, b"enable-gpios"),
        reset: panel_line(calls, tree, panel, b"reset-gpios"),
    };
    Some((sink, lanes as u8))
}

extern "C" fn run_work(context: usize) {
    // SAFETY: `hold_type_c_phys` passes its own live `work`, and waits until this returns.
    let work = unsafe { &mut *(context as *mut &mut dyn FnMut()) };
    work();
}

fn hold_type_c_phys(work: &mut dyn FnMut()) {
    let mut work = work;
    match host() {
        Some(host) => (host.with_type_c_phys)(run_work, &raw mut work as usize),
        None => work(),
    }
}

struct HostPorts;

impl PortManager for HostPorts {
    fn plug(&self, phy_start: u64) -> Option<qualcomm_qmp_dp::TypeCPlug> {
        let mut state = abi::TypeCPlugState::default();
        let reported = (host()?.type_c_plug)(phy_start, &mut state);
        reported.then_some(qualcomm_qmp_dp::TypeCPlug {
            reversed: state.reversed,
            lanes: u32::from(state.lanes),
        })
    }

    fn screen_plugged(&self, phy_start: u64) -> Option<bool> {
        match (host()?.display_port_hot_plug)(phy_start) {
            abi::SCREEN_PLUGGED => Some(true),
            abi::SCREEN_UNPLUGGED => Some(false),
            _ => None,
        }
    }
}

const DUAL_DSI: &[u8] = b"qcom,dual-dsi-mode";

fn second_dsi(
    calls: &ProbeCalls,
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
            regs: map_entry(calls, host_node, 0)?,
        },
        phy: mdp5_dsi_phy(calls, blob, phy_node)?,
    })
}

fn mdp5_dsi_screen(host: &Host, calls: &ProbeCalls, mdp: &Mdp5<Mmio>) -> Option<Mdp5Screen> {
    if mdp.lit_pipe().is_some() || !mdp.interface_free(DSI_INTERFACE) {
        return None;
    }
    let blob = device_tree(calls)?;
    let tree = fdt::Fdt::new(blob).ok()?;
    let (host_ordinal, host_node) = tree
        .nodes()
        .map_while(Result::ok)
        .enumerate()
        .find(|(_, node)| node.enabled && node.is_compatible(qualcomm_dsi::HOST_COMPATIBLE))?;
    let phy_ordinal = device_tree::follow(&tree, host_ordinal, b"phys")?;
    let phy_node = tree.nodes().map_while(Result::ok).nth(phy_ordinal)?;
    let phy = mdp5_dsi_phy(calls, blob, phy_node)?;
    let (sink, lanes) = mdp5_dsi_sink(calls, &tree, host_ordinal)?;
    let second = match tree.property(host_ordinal, DUAL_DSI).is_some() {
        true => Some(second_dsi(calls, blob, &tree, host_ordinal)?),
        false => None,
    };
    let mut output = Mdp5Dsi {
        host: DsiHost {
            regs: map_entry(calls, host_node, 0)?,
        },
        phy,
        second,
        lanes,
        sink,
    };
    let (timing, hdmi) = output.preferred_timing(&mut waiting(SINK_ANSWER_MS))?;
    let mut commands = abi::DmaBlock {
        cpu: core::ptr::null_mut(),
        device: 0,
        bytes: 0,
        physical: 0,
    };
    let given = (host.dma_allocate)(DSI_COMMAND_BYTES, &mut commands);
    let reachable = commands.physical + DSI_COMMAND_BYTES as u64 <= FOUR_GIGABYTES;
    (given && reachable).then_some(Mdp5Screen::Dsi(Mdp5DsiScreen {
        output,
        timing,
        hdmi,
        has_sound: false,
        commands,
    }))
}

struct SoundRing(abi::DmaBlock);

// SAFETY: the host's block is mapped memory kept for good, and this player's alone.
unsafe impl DmaMemory for SoundRing {
    fn as_mut_ptr(&self) -> *mut u8 {
        self.0.cpu
    }

    fn dma_addr(&self) -> DmaAddr {
        DmaAddr::new(self.0.physical)
    }

    fn len(&self) -> usize {
        self.0.bytes
    }
}

type BridgeSound = LpassPlayer<Mmio, SoundRing>;

extern "C" fn write_sound(context: usize, samples: *const u8, bytes: usize) -> usize {
    // SAFETY: `context` is this module's leaked player; the sound output's lock serializes calls.
    let player = unsafe { &mut *(context as *mut BridgeSound) };
    // SAFETY: the kernel passes `bytes` readable bytes at `samples` for the call.
    player.write(unsafe { core::slice::from_raw_parts(samples, bytes) })
}

fn write_back_samples(samples: &[u8]) {
    if let Some(host) = host() {
        (host.write_back)(samples.as_ptr(), samples.len());
    }
}

fn install_bridge_sound(host: &Host, calls: &ProbeCalls) -> Option<()> {
    let blob = device_tree(calls)?;
    let blocks = LpassBlocks {
        interface: mapped_node(calls, blob, qualcomm_lpass::COMPATIBLE)?,
        clocks: mapped_node(calls, blob, qualcomm_dsi::GCC_COMPATIBLE)?,
        io_mux: mapped_node(calls, blob, qualcomm_lpass::SOUND_CARD_COMPATIBLE)?,
        pins: mapped_node(calls, blob, qualcomm_lpass::PINCTRL_COMPATIBLE)?,
    };
    let mut ring = abi::DmaBlock {
        cpu: core::ptr::null_mut(),
        device: 0,
        bytes: 0,
        physical: 0,
    };
    if !(host.dma_allocate)(qualcomm_lpass::RING_BYTES, &mut ring) {
        return None;
    }
    let physical = ring.physical;
    let Some(player) = LpassPlayer::start(
        blocks,
        SoundRing(ring),
        write_back_samples,
        &mut waiting(LPASS_CLOCK_MS),
    ) else {
        (host.dma_release)(physical);
        return None;
    };
    let port = SoundPort {
        context: Box::leak(Box::new(player)) as *mut BridgeSound as usize,
        id: abi::name("lpass0-out"),
        jack: abi::Jack::Hdmi,
        rate: qualcomm_lpass::FORMAT.rate,
        channels: qualcomm_lpass::FORMAT.channels,
        write: write_sound,
    };
    (host.install_sound)(&port).then_some(())
}

fn node_entries<const N: usize>(calls: &ProbeCalls, node: fdt::Node<'_>) -> Option<[Mmio; N]> {
    let mut mapped = alloc::vec::Vec::with_capacity(N);
    for (start, length) in node.reg_entries().take(N) {
        let at = (calls.map_window)(calls.context, start, length);
        if at == 0 {
            return None;
        }
        // SAFETY: the kernel mapped this register block as device memory for good.
        mapped.push(unsafe { Mmio::new(at, length as usize) });
    }
    mapped.try_into().ok()
}

fn map_range(calls: &ProbeCalls, start: u64, length: u64) -> Option<Mmio> {
    match (calls.map_window)(calls.context, start, length) {
        0 => None,
        // SAFETY: the kernel mapped this register block as device memory for good.
        at => Some(unsafe { Mmio::new(at, length as usize) }),
    }
}

fn map_ordinal(calls: &ProbeCalls, tree: &fdt::Fdt<'_>, node: usize) -> Option<Mmio> {
    let (start, length) = tree.registers(node)?;
    map_range(calls, start, length)
}

const DEFAULT_WIRED_LANES: u32 = 4;
const SUBSYSTEM_WINDOW: u64 = !0xf_ffff;

type DpController = (usize, fdt::Node<'static>, usize);

fn dp_controllers(blob: &'static [u8], dpu_start: u64) -> Vec<DpController> {
    let Ok(tree) = fdt::Fdt::new(blob) else {
        return Vec::new();
    };
    tree.nodes()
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
        .collect()
}

fn wired_lanes(tree: &fdt::Fdt<'_>, controller: usize) -> u32 {
    tree.child(controller, b"ports")
        .and_then(|ports| tree.child(ports, b"port@1"))
        .and_then(|port| tree.child(port, b"endpoint"))
        .and_then(|endpoint| tree.property(endpoint, b"data-lanes"))
        .map_or(DEFAULT_WIRED_LANES, |lanes| (lanes.len() / 4) as u32)
        .clamp(1, 4)
}

fn dp_controller(calls: &ProbeCalls, node: fdt::Node<'_>) -> Option<QualcommDp<Mmio>> {
    let [ahb, aux, link, pixel] = match node.reg_entries().count() {
        1 => {
            let (start, _) = node.reg_entries().next()?;
            let mut mapped = Vec::with_capacity(4);
            for (offset, length) in qualcomm_dp::SINGLE_RANGE_BLOCKS {
                mapped.push(map_range(calls, start + offset, length)?);
            }
            mapped.try_into().ok()?
        }
        _ => node_entries::<4>(calls, node)?,
    };
    Some(QualcommDp {
        ahb,
        aux,
        link,
        pixel,
    })
}

fn dp_phy(
    calls: &ProbeCalls,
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
        let regs = map_ordinal(calls, tree, phy_ordinal)?;
        let phy_start = phy_node.reg_entries().next().map_or(0, |(start, _)| start);
        return Some(DpPhy::Combo(QmpDpPhy {
            regs,
            version,
            plug: HostPorts.plug(phy_start),
            exclusively: hold_type_c_phys,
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
    let [phy, tx_0, tx_1, pll] = node_entries::<4>(calls, phy_node)?;
    Some(DpPhy::Edp(EdpPhy {
        phy,
        tx: [tx_0, tx_1],
        pll,
        version,
        embedded,
    }))
}

fn dp_output(
    calls: &ProbeCalls,
    blob: &'static [u8],
    (ordinal, controller, number): DpController,
) -> Option<DpOutput<Mmio>> {
    let tree = fdt::Fdt::new(blob).ok()?;
    let phy_ordinal = device_tree::follow(&tree, ordinal, b"phys")?;
    let phy = dp_phy(calls, &tree, controller, phy_ordinal)?;
    let clock_controller = device_tree::follow(&tree, ordinal, b"clocks")?;
    let places = tree
        .property(clock_controller, b"compatible")?
        .split(|&byte| byte == 0)
        .find_map(|compatible| DpClocks::of(compatible, number))?;
    Some(DpOutput {
        dp: dp_controller(calls, controller)?,
        phy,
        clocks: DisplayClocks {
            regs: map_ordinal(calls, &tree, clock_controller)?,
            places,
        },
        interface: qualcomm_dp_output::INTERFACE_OF_CONTROLLER[number],
        wired_lanes: wired_lanes(&tree, ordinal),
    })
}

fn edp_screen(
    calls: &ProbeCalls,
    parts: Parts,
    dpu_start: u64,
) -> Option<(DpOutput<Mmio>, Timing, LinkChoice)> {
    let blob = device_tree(calls)?;
    let controller = dp_controllers(blob, dpu_start)
        .into_iter()
        .find(|&(_, _, number)| number == EDP_CONTROLLER)?;
    let output = dp_output(calls, blob, controller)?;
    let (timing, link) =
        output.preferred_timing(parts.widest(), &mut waiting(SINK_ANSWER_MS), &mut pause)?;
    Some((output, timing, link))
}

const DSI_COMMAND_BYTES: usize = 4096;

fn map_entry(calls: &ProbeCalls, node: fdt::Node<'_>, index: usize) -> Option<Mmio> {
    let (start, length) = node.reg_entries().nth(index)?;
    map_range(calls, start, length)
}

fn panel_line(
    calls: &ProbeCalls,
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
        regs: map_entry(calls, node, window)?,
        offset: place.offset,
        active_low: line.active_low,
    })
}

fn dsi_panel_output(calls: &ProbeCalls, dpu_start: u64) -> Option<DsiPanelOutput<Mmio>> {
    let blob = device_tree(calls)?;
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
    let [phy, lanes, pll] = node_entries::<3>(calls, phy_node)?;
    let clock_controller = device_tree::follow(&tree, host_ordinal, b"clocks")?;
    let places = tree
        .property(clock_controller, b"compatible")?
        .split(|&byte| byte == 0)
        .find_map(DsiClockPlaces::of)?;
    Some(DsiPanelOutput {
        host: DsiHost {
            regs: map_entry(calls, host_node, 0)?,
        },
        phy: DsiPhy {
            phy,
            lanes,
            pll,
            version,
        },
        clocks: DsiClocks {
            regs: map_ordinal(calls, &tree, clock_controller)?,
            places,
        },
        timing,
        lanes: panel::dsi_lanes(&tree, host_ordinal),
        enable: panel_line(calls, &tree, panel, b"enable-gpios"),
        reset: panel_line(calls, &tree, panel, b"reset-gpios"),
        steps: known.map_or(&mipi_dsi::WAKE[..], |panel| panel.steps),
        command_mode: known.is_some_and(|panel| panel.command_mode),
        dsc: known.and_then(|panel| panel.dsc),
        dcs_brightness: known.and_then(|panel| panel.dcs_brightness),
        bonded: match device_tree::has(&tree, host_ordinal, b"qcom,dual-dsi-mode") {
            true => Some(bonded_link(calls, &tree, host_ordinal, clock_controller)?),
            false => None,
        },
    })
}

fn bonded_link(
    calls: &ProbeCalls,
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
    let [phy, lanes, pll] = node_entries::<3>(calls, phy_node)?;
    let places = tree
        .property(clock_controller, b"compatible")?
        .split(|&byte| byte == 0)
        .find_map(DsiClockPlaces::second_of)?;
    Some(BondedLink {
        host: DsiHost {
            regs: map_entry(calls, node, 0)?,
        },
        phy: DsiPhy {
            phy,
            lanes,
            pll,
            version,
        },
        clocks: DsiClocks {
            regs: map_ordinal(calls, tree, clock_controller)?,
            places,
        },
    })
}

fn dsi_screen(host: &Host, calls: &ProbeCalls, dpu_start: u64) -> Option<DpuScreen> {
    let output = dsi_panel_output(calls, dpu_start).filter(DsiPanelOutput::reachable)?;
    let mut block = abi::DmaBlock {
        cpu: core::ptr::null_mut(),
        device: 0,
        bytes: 0,
        physical: 0,
    };
    let given = (host.dma_allocate)(DSI_COMMAND_BYTES, &mut block);
    let reachable = block.physical + DSI_COMMAND_BYTES as u64 <= FOUR_GIGABYTES;
    (given && reachable).then_some(DpuScreen::Dsi(output, block))
}

fn cursor_block(host: &Host) -> Option<abi::DmaBlock> {
    let mut block = abi::DmaBlock {
        cpu: core::ptr::null_mut(),
        device: 0,
        bytes: 0,
        physical: 0,
    };
    let given = (host.dma_allocate)(CURSOR_PIXELS * 4, &mut block);
    (given && block.physical + (CURSOR_PIXELS * 4) as u64 <= FOUR_GIGABYTES).then_some(block)
}

type Plane = (u64, u32, u32, u32);

type Found = (Engine, Plane, bool, bool);

fn found(
    host: &Host,
    calls: &ProbeCalls,
    identifier: &[u8],
    (regs, start): (Mmio, u64),
) -> Result<Found, &'static str> {
    if let Some(chip) = Chip::of_compatible(identifier) {
        let mut vop = Vop2::new(regs, chip);
        let cursor = cursor_block(host);
        let lit = vop.take_lit_window();
        let screen = vop2_screen(calls, &vop, chip, lit.is_some()).or_else(|| {
            let dark_rk3568 = chip != Chip::Rk3588 && lit.is_none();
            dark_rk3568.then(|| rk3568_panel_screen(calls)).flatten()
        });
        if let Some(screen) = screen {
            let timing = screen.timing();
            let plane = (0, timing.width, timing.height, timing.width * 4);
            let screen = Some(screen);
            return Ok((
                Engine::Vop2 {
                    vop,
                    cursor,
                    screen,
                },
                plane,
                true,
                true,
            ));
        }
        let lit = lit.ok_or("the firmware lit no 32-bit window")?;
        let plane = (lit.address, lit.width, lit.height, lit.stride);
        let screen = None;
        return Ok((
            Engine::Vop2 {
                vop,
                cursor,
                screen,
            },
            plane,
            true,
            false,
        ));
    }
    if rockchip_vop::COMPATIBLE.contains(&identifier) {
        let little = identifier == rockchip_vop::COMPATIBLE[1];
        let vop = Vop::for_compatible(regs, identifier);
        let cursor = cursor_block(host);
        if let Some(screen) = hdmi_screen(calls, &vop, little) {
            let (width, height) = (screen.timing.width, screen.timing.height);
            let plane = (0, width, height, width * 4);
            let screen = Some(VopScreen::Hdmi(screen));
            return Ok((
                Engine::Vop {
                    vop,
                    cursor,
                    screen,
                },
                plane,
                true,
                true,
            ));
        }
        if let Some(screen) = panel_screen(calls, &vop, little) {
            let (width, height) = (screen.timing.width, screen.timing.height);
            let plane = (0, width, height, width * 4);
            let screen = Some(VopScreen::Panel(screen));
            return Ok((
                Engine::Vop {
                    vop,
                    cursor,
                    screen,
                },
                plane,
                true,
                true,
            ));
        }
        let lit = vop
            .lit_window()
            .ok_or("the firmware lit no 32-bit window")?;
        let plane = (lit.address, lit.width, lit.height, lit.stride);
        let screen = None;
        return Ok((
            Engine::Vop {
                vop,
                cursor,
                screen,
            },
            plane,
            true,
            false,
        ));
    }
    if allwinner_de2::COMPATIBLE.contains(&identifier) {
        let mixer = Mixer::for_compatible(regs, identifier);
        let cursor = cursor_block(host);
        if let Some(screen) = mixer_screen(calls, identifier) {
            let (width, height) = (screen.timing.width, screen.timing.height);
            let plane = (0, width, height, width * 4);
            let engine = Engine::Mixer {
                mixer,
                channel: 0,
                cursor,
                screen: Some(screen),
            };
            return Ok((engine, plane, false, true));
        }
        let lit = mixer.lit_layer().ok_or("the firmware lit no UI channel")?;
        let plane = (lit.address, lit.width, lit.height, lit.stride);
        let engine = Engine::Mixer {
            mixer,
            channel: lit.channel,
            cursor,
            screen: None,
        };
        return Ok((engine, plane, false, false));
    }
    if identifier == qualcomm_mdp5::COMPATIBLE {
        let mmcc = powered_clocks(calls)?;
        let mdp = Mdp5::new(regs).ok_or("the display processor is not an MDP5")?;
        let screen = match msm8996_screen(calls, &mdp, mmcc) {
            Some((hdmi, timing)) => Some(Mdp5Screen::Hdmi(hdmi, timing)),
            None => mdp5_dsi_screen(host, calls, &mdp),
        };
        if let Some(screen) = screen {
            let timing = screen.timing();
            let plane = (0, timing.width, timing.height, timing.width * 4);
            let engine = Engine::Mdp5 {
                mdp,
                scanout: Scanout {
                    pipe: qualcomm_mdp5::Pipe::Rgb0,
                    right: None,
                    bonded: false,
                    command_mode: false,
                    beside: false,
                },
                screen: Some(screen),
            };
            return Ok((engine, plane, true, true));
        }
        let lit = mdp.lit_pipe().ok_or("the bootloader lit no 32-bit pipe")?;
        let plane = (lit.address, lit.width, lit.height, lit.stride);
        let engine = Engine::Mdp5 {
            mdp,
            scanout: lit.scanout(),
            screen: None,
        };
        return Ok((engine, plane, true, false));
    }
    if let (Some(generation), Some(parts)) = (
        Generation::of_compatible(identifier),
        Parts::of_compatible(identifier),
    ) {
        let dpu = Dpu::new(regs, generation);
        let lit = dpu.lit_pipe();
        let screen = match lit {
            Some(_) => None,
            None => edp_screen(calls, parts, start)
                .map(|(output, timing, link)| DpuScreen::DisplayPort(output, timing, link))
                .or_else(|| dsi_screen(host, calls, start)),
        };
        if let Some(screen) = screen {
            let timing = screen.timing();
            let plane = (0, timing.width, timing.height, timing.width * 4);
            let engine = Engine::Dpu {
                dpu,
                scanout: match &screen {
                    DpuScreen::DisplayPort(..) => parts.first_route(timing.width),
                    DpuScreen::Dsi(..) => qualcomm_dpu::FIRST_ROUTE,
                },
                screen: Some(screen),
            };
            return Ok((engine, plane, true, true));
        }
        let lit = lit.ok_or("the firmware lit no 32-bit pipe")?;
        let plane = (lit.address, lit.width, lit.height, lit.stride);
        let engine = Engine::Dpu {
            dpu,
            scanout: lit.scanout,
            screen: None,
        };
        return Ok((engine, plane, true, false));
    }
    Err("not a display controller this module drives")
}

const BUILT_IN: (&str, bool) = ("Built-in", true);
const HDMI_SCREENS: [(&str, bool); 2] = [("HDMI 1", false), ("HDMI 2", false)];
const UNNAMED: (&str, bool) = ("", false);
const UNNAMED_PANEL: (&str, bool) = ("", true);

fn screen_label(engine: &Engine, identifier: &[u8]) -> (&'static str, bool) {
    match engine {
        Engine::Vop2 {
            screen: Some(Vop2Screen::Rk3588(hdmi, _)),
            ..
        } => HDMI_SCREENS[hdmi.output.min(1)],
        Engine::Vop2 {
            screen: Some(Vop2Screen::Rk3568(..)),
            ..
        } => HDMI_SCREENS[0],
        Engine::Vop2 {
            screen: Some(Vop2Screen::Rk3568Panel(_)),
            ..
        } => BUILT_IN,
        Engine::Vop2 { vop, .. } => (0..HDMI_SCREENS.len())
            .find(|&output| vop.feeds_hdmi(output))
            .map_or(BUILT_IN, |output| HDMI_SCREENS[output]),
        Engine::Mixer { .. } => match allwinner_de2::HDMI_MIXERS.contains(&identifier) {
            true => HDMI_SCREENS[0],
            false => BUILT_IN,
        },
        Engine::Dpu {
            screen: Some(DpuScreen::Dsi(..)),
            ..
        } => UNNAMED_PANEL,
        Engine::Mdp5 {
            screen: Some(Mdp5Screen::Dsi(screen)),
            ..
        } if matches!(screen.output.sink, DsiSink::Panel { .. }) => UNNAMED_PANEL,
        _ => UNNAMED,
    }
}

fn register_late(calls: &ProbeCalls, screen: (&str, bool), output: Box<dyn LateOutput>) -> bool {
    host().is_some_and(|host| connector::register(host, calls, screen, output))
}

type ShownPort = (usize, PortWindows);

fn late_vop2_outputs(
    calls: &ProbeCalls,
    device: &Device,
    chip: Chip,
    shown: Option<ShownPort>,
) -> bool {
    let (Some(tree), Some(regs)) = (device_tree(calls), registers(calls, device)) else {
        return false;
    };
    if shown.is_some_and(|(port, _)| port >= rockchip_vop2::PORTS_WITH_WINDOWS) {
        return false;
    }
    let regs = Arc::new(regs);
    let windows = shown.map_or_else(
        || Vop2::new(regs.clone(), chip).port_windows(),
        |(_, windows)| windows,
    );
    let vop = Vop2::on_port(
        regs.clone(),
        chip,
        shown.map_or(0, |(port, _)| port),
        windows,
    );
    let mut registered = false;
    for (output, port) in rockchip_display::free_hdmi_outputs(&vop, chip, shown.is_some()) {
        let hdmi = match chip {
            Chip::Rk3588 => rk3588_hdmi(calls, tree, (output, port)).map(Vop2Hdmi::Rk3588),
            Chip::Rk3566 | Chip::Rk3568 => rk3568_hdmi(calls, tree, port).map(Vop2Hdmi::Rk3568),
        };
        let Some(hdmi) = hdmi else {
            continue;
        };
        let late = LateVop2Hdmi::new(hdmi, regs.clone(), chip, windows);
        late.prepare();
        registered |= register_late(calls, HDMI_SCREENS[output], Box::new(late));
    }
    registered
}

fn late_mixer_output(calls: &ProbeCalls, device: &Device) -> bool {
    let known = allwinner_de2::HDMI_MIXERS
        .into_iter()
        .enumerate()
        .find(|(_, compatible)| *compatible == device.identifier());
    let output = known.and_then(|(mixer_index, compatible)| {
        let mut hdmi = allwinner_hdmi(calls)?;
        hdmi.prepare(&mut waiting(SINK_ANSWER_MS), &mut pause)?;
        Some(LateAllwinnerHdmi {
            hdmi,
            mixer: Arc::new(registers(calls, device)?),
            compatible,
            mixer_index,
        })
    });
    output.is_some_and(|output| register_late(calls, HDMI_SCREENS[0], Box::new(output)))
}

fn late_msm8996_output(calls: &ProbeCalls, device: &Device) -> bool {
    let output = (|| {
        let mdp = Arc::new(registers(calls, device)?);
        let free = Mdp5::new(&*mdp)
            .is_some_and(|mdp| mdp.has_route_beside() && !mdp.interface_running(HDMI_INTERFACE));
        if !free {
            return None;
        }
        let regs = mapped_node(calls, device_tree(calls)?, qualcomm_mmcc::COMPATIBLE)?;
        let hdmi = msm8996_hdmi(calls, Mmcc { regs })?;
        Some(LateMsm8996Hdmi { hdmi, mdp })
    })();
    output
        .filter(|output| output.prepare(&mut waiting(SINK_ANSWER_MS)))
        .is_some_and(|output| register_late(calls, HDMI_SCREENS[0], Box::new(output)))
}

fn late_dpu_outputs(calls: &ProbeCalls, device: &Device, first: &First) -> bool {
    let (Some(host), Some(blob), Some(regs)) =
        (host(), device_tree(calls), registers(calls, device))
    else {
        return false;
    };
    let Ok(tree) = fdt::Fdt::new(blob) else {
        return false;
    };
    let outputs = DpuOutputs::of_compatible(
        device.identifier(),
        Arc::new(regs),
        first.route,
        first.was_dark,
    );
    let Some(outputs) = outputs else {
        return false;
    };
    let mut registered = false;
    for controller in dp_controllers(blob, device.regions[0].physical) {
        let (ordinal, _, number) = controller;
        let phy_start = device_tree::follow(&tree, ordinal, b"phys")
            .and_then(|phy| tree.registers(phy))
            .map_or(0, |(start, _)| start);
        let Some(output) = dp_output(calls, blob, controller) else {
            continue;
        };
        let connector = outputs.connector(
            output,
            (number, phy_start),
            Box::new(HostPorts),
            &mut waiting(SINK_ANSWER_MS),
            &mut pause,
        );
        match connector {
            Some(DpuConnector::Free(name, late)) => {
                registered |= register_late(calls, (&name, false), Box::new(late));
            }
            Some(DpuConnector::Shown(link)) => {
                connector::look_after(host, calls, Box::new(link));
            }
            None => {}
        }
    }
    registered
}

/// What the first screen takes of its display controller: a VOP2's port or a DPU's route.
#[derive(Default)]
struct First {
    port: Option<ShownPort>,
    route: Option<qualcomm_dpu::Scanout>,
    is_lit: bool,
    was_dark: bool,
}

fn register_late_outputs(calls: &ProbeCalls, device: &Device, first: &First) -> bool {
    let identifier = device.identifier();
    if Generation::of_compatible(identifier).is_some() {
        return late_dpu_outputs(calls, device, first);
    }
    if let Some(chip) = Chip::of_compatible(identifier) {
        return late_vop2_outputs(calls, device, chip, first.port);
    }
    if identifier == qualcomm_mdp5::COMPATIBLE {
        return late_msm8996_output(calls, device);
    }
    !first.is_lit && late_mixer_output(calls, device)
}

extern "C" fn probe(host: &'static Host, calls: &ProbeCalls, device: &Device) -> Outcome {
    if device.kind != DeviceKind::DeviceTree {
        return Outcome::refused("not a device-tree device");
    }
    let Some(regs) = registers(calls, device) else {
        return Outcome::refused("the display controller's registers are not mapped");
    };
    let start = device.regions[0].physical;
    let (engine, (address, width, height, stride), below_4_gib, own_buffers) =
        match found(host, calls, device.identifier(), (regs, start)) {
            Ok(found) => found,
            Err(reason) => {
                let dark = First {
                    was_dark: true,
                    ..First::default()
                };
                return match register_late_outputs(calls, device, &dark) {
                    true => Outcome::bound(),
                    false => Outcome::refused(reason),
                };
            }
        };
    let shown = match &engine {
        Engine::Vop2 { vop, .. } if own_buffers => Some((vop.home_port(), vop.port_windows())),
        Engine::Vop2 { vop, .. } => Some((vop.output_port(), vop.port_windows())),
        _ => None,
    };
    let link = match &engine {
        Engine::Vop2 {
            screen: Some(Vop2Screen::Rk3588(hdmi, _)),
            ..
        } => Some(hdmi.clone()),
        _ => None,
    };
    let (screen_name, built_in) = screen_label(&engine, device.identifier());
    let leaked: &'static mut Engine = Box::leak(Box::new(engine));
    let port = FlipPort {
        context: leaked as *mut Engine as usize,
        flip,
        flipped,
        address,
        width,
        height,
        stride,
        below_4_gib,
        own_buffers,
        light,
        cursor_image,
        cursor,
        screen_name: abi::name(screen_name),
        built_in,
    };
    let outcome = (calls.install_flipping_display)(calls.context, &port);
    if own_buffers && outcome.status != Outcome::BOUND {
        HDMI_TAKEN.store(false, Ordering::Release);
        PANEL_TAKEN.store(false, Ordering::Release);
        if link.is_some() && width > rockchip_vop2::WIDEST_PORT {
            WIDEST_LINE.store(rockchip_vop2::WIDEST_PORT, Ordering::Release);
            return probe(host, calls, device);
        }
    }
    if outcome.status == Outcome::BOUND {
        if let Some(link) = link {
            connector::look_after(host, calls, Box::new(link));
        }
        let (route, has_sound) = match self::engine(port.context) {
            Engine::Dpu { scanout, .. } => (Some(*scanout), false),
            Engine::Mdp5 {
                screen: Some(Mdp5Screen::Dsi(screen)),
                ..
            } => (None, screen.has_sound),
            _ => (None, false),
        };
        if has_sound {
            install_bridge_sound(host, calls);
        }
        let first = First {
            port: shown,
            route,
            is_lit: true,
            was_dark: own_buffers,
        };
        register_late_outputs(calls, device, &first);
        return outcome;
    }
    let first = First {
        port: shown.filter(|_| !own_buffers),
        route: None,
        is_lit: !own_buffers,
        was_dark: own_buffers,
    };
    match register_late_outputs(calls, device, &first) {
        true => Outcome::bound(),
        false => outcome,
    }
}

static DRIVERS: [Driver; 1] = [Driver {
    name: abi::name("soc-display"),
    probe,
}];

static MODULE: Module = Module {
    version: abi::VERSION,
    name: abi::name("soc-display"),
    drivers: DRIVERS.as_ptr(),
    driver_count: DRIVERS.len(),
    shutdown: None,
};

/// The module's entry ([`abi::ENTRY`]): keeps the kernel's host table and lists the driver.
#[unsafe(no_mangle)]
pub extern "C" fn eggos_module_entry(host: &'static Host) -> &'static Module {
    HOST.store(host as *const Host as *mut Host, Ordering::Release);
    &MODULE
}
