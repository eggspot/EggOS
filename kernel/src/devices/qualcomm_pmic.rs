//! The Snapdragon power plumbing several drivers share (#230, #232): RPMh's command database
//! and the application processor's RSC, through which a coprocessor's rails and a panel's
//! supplies are voted on, and the SPMI PMIC arbiter with the WLED that lights a panel's
//! backlight. Older Snapdragons (the MSM8916, MSM8974 and MSM8996) vote their panels' supplies
//! through the RPM over SMD and reach older SPMI arbiters and the PM8941's WLED (#234). The
//! RPM's channel is opened once and shared, the MSM8996's audio DSP voting through it too
//! (#238).

use super::{Deadline, Probe};
use crate::sync::{SleepLock, SleepLockGuard, Sleeping, SpinLock};
use eggos_drivers::device_tree::{self, Tree};
use eggos_drivers::gpu::qualcomm_dpu::Generation;
use eggos_drivers::gpu::{panel, qualcomm_dsi, qualcomm_mdp5};
use eggos_drivers::io::Mmio;
use eggos_drivers::qualcomm::glink::{self, Mailbox};
use eggos_drivers::qualcomm::rpmh::{self, CommandDatabase, Rsc};
use eggos_drivers::qualcomm::smd::{self, SmdChannel, SmdEdge};
use eggos_drivers::qualcomm::smd_rpm::{self, SmdRpm};
use eggos_drivers::qualcomm::smem::Smem;
use eggos_drivers::qualcomm::spmi::PmicArbiter;
use eggos_drivers::qualcomm::wled::{self, Wled};
use eggos_hal::{PhysicalRange, fdt};

const COMMAND_DATABASE_COMPATIBLE: &[u8] = b"qcom,cmd-db";
const RSC_COMPATIBLE: &[u8] = b"qcom,rpmh-rsc";
const ARBITER_COMPATIBLE_SUFFIX: &[u8] = b"spmi-pmic-arb";
const VOTE_TIMEOUT_MS: u64 = 100;
const SPMI_TIMEOUT_MS: u64 = 10;
const ALL_STRINGS: u8 = 0xf;
const SMD_OPEN_TIMEOUT_MS: u64 = 1000;
const SMD_CHANNELS: &[u8] = b"qcom,smd-channels";

/// The bits of a register block's address that tell which display subsystem it is part of.
pub const SUBSYSTEM_WINDOW: u64 = !0xf_ffff;

static VOTES: SleepLock<()> = SleepLock::new((), Sleeping::once_scheduled());

/// Keeps every other driver's rail votes waiting until the guard is gone: the RPM's channel and
/// RPMh's command sets carry one driver's votes at a time.
pub fn hold_votes() -> SleepLockGuard<'static, ()> {
    VOTES.lock()
}

/// The device tree `compatible` string of the shared memory node.
pub const SMEM_COMPATIBLE: &[u8] = b"qcom,smem";
const SUPPLIES: [&[u8]; 22] = [
    b"vddio-supply",
    b"vdd-supply",
    b"vci-supply",
    b"vdda-supply",
    b"vdd3p3-supply",
    b"vddpos-supply",
    b"vddneg-supply",
    b"avdd-supply",
    b"avee-supply",
    b"power-supply",
    b"iovcc-supply",
    b"vcc-supply",
    b"vsp-supply",
    b"vsn-supply",
    b"vdda-phy-supply",
    b"vdda-pll-supply",
    b"vdda12-supply",
    b"vdda18-supply",
    b"vdda33-supply",
    b"vdda-phy-dpdm-supply",
    b"vdd18-supply",
    b"vdd3-supply",
];

/// RPMh's command database and the application processor's RSC.
pub struct Rails {
    pub database: CommandDatabase<Mmio>,
    pub rsc: Rsc<Mmio>,
}

fn node_at(tree: &fdt::Fdt<'static>, ordinal: usize) -> Option<fdt::Node<'static>> {
    tree.nodes().map_while(Result::ok).nth(ordinal)
}

fn map(probe: &mut dyn Probe, (start, bytes): (u64, u64)) -> Option<Mmio> {
    let virt = probe
        .map_window(PhysicalRange::from_start_length(start, bytes))
        .ok()?;
    // SAFETY: `map_window` mapped the block as device memory for good, for its drivers alone.
    Some(unsafe { Mmio::new(virt, bytes as usize) })
}

fn strings(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    value
        .split(|&byte| byte == 0)
        .filter(|entry| !entry.is_empty())
}

fn named_block(tree: &fdt::Fdt<'static>, node: usize, wanted: &[u8]) -> Option<(u64, u64)> {
    let index = strings(tree.property(node, b"reg-names")?).position(|name| name == wanted)?;
    node_at(tree, node)?.reg_entries().nth(index)
}

/// The doorbell of the GLINK or SMD edge `edge`: the APCS IPC register its `qcom,ipc` or
/// `mboxes` names, or an IPCC signal.
pub fn mailbox(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    edge: usize,
) -> Result<Mailbox<Mmio>, &'static str> {
    if let Some(ipc) = tree.property(edge, b"qcom,ipc") {
        let node = device_tree::cell(ipc, 0)
            .and_then(|phandle| tree.with_phandle(phandle))
            .ok_or("the edge's doorbell is not in the device tree")?;
        let regs = tree
            .registers(node)
            .and_then(|block| map(probe, block))
            .ok_or("no doorbell registers")?;
        return Ok(Mailbox::Apcs {
            regs,
            offset: device_tree::cell(ipc, 1).unwrap_or(0) as usize,
            bit: device_tree::cell(ipc, 2).unwrap_or(0),
        });
    }
    let mboxes = tree
        .property(edge, b"mboxes")
        .ok_or("the edge names no doorbell")?;
    let node = device_tree::cell(mboxes, 0)
        .and_then(|phandle| tree.with_phandle(phandle))
        .ok_or("the edge's doorbell is not in the device tree")?;
    let regs = tree
        .registers(node)
        .and_then(|block| map(probe, block))
        .ok_or("no doorbell registers")?;
    if device_tree::is_compatible(tree, node, glink::IPCC_COMPATIBLE) {
        return Ok(Mailbox::Ipcc {
            regs,
            client: device_tree::cell(mboxes, 1).unwrap_or(0),
            signal: device_tree::cell(mboxes, 2).unwrap_or(0),
        });
    }
    let offset = glink::APCS_LAYOUTS
        .iter()
        .find(|(compatible, _)| device_tree::is_compatible(tree, node, compatible))
        .map(|&(_, offset)| offset)
        .ok_or("a doorbell of a kind EggOS does not know")?;
    Ok(Mailbox::Apcs {
        regs,
        offset,
        bit: device_tree::cell(mboxes, 1).unwrap_or(0),
    })
}

/// The shared memory region the device tree's `qcom,smem` node names.
pub fn shared_memory(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
) -> Result<Smem<Mmio>, &'static str> {
    let node = tree
        .compatible(SMEM_COMPATIBLE)
        .ok_or("no SMEM in the device tree")?;
    let region = tree
        .registers(node)
        .or_else(|| {
            device_tree::follow(tree, node, b"memory-region")
                .and_then(|region| tree.registers(region))
        })
        .ok_or("SMEM has no memory")?;
    Ok(Smem {
        memory: map(probe, region).ok_or("SMEM could not be mapped")?,
        bytes: region.1 as usize,
    })
}

type SharedRpm = SmdRpm<Mmio, Mailbox<Mmio>>;

static SHARED_RPM: SpinLock<Option<SharedRpm>> = SpinLock::new(None);

/// Opens the RPM's request channel over SMD, on chips whose RPM takes requests that way, once
/// for every driver that asks: whether it is open.
pub fn open_smd_rails(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>) -> bool {
    let _votes = hold_votes();
    if SHARED_RPM.lock().is_some() {
        return true;
    }
    let opened = smd_rpm_channel(probe, tree);
    let open = opened.is_some();
    *SHARED_RPM.lock() = opened;
    open
}

fn with_shared_rpm<T>(work: impl FnOnce(&mut SharedRpm) -> T) -> Option<T> {
    let _votes = hold_votes();
    let mut rpm = SHARED_RPM.lock().take()?;
    let result = work(&mut rpm);
    *SHARED_RPM.lock() = Some(rpm);
    Some(result)
}

/// Votes the MSM8996's core rail to its highest corner, as its audio DSP needs: whether the
/// RPM took the vote.
pub fn vote_smd_core_rail(deadline: &Deadline) -> bool {
    let mut wait = deadline.again_after(VOTE_TIMEOUT_MS);
    with_shared_rpm(|rpm| {
        rpm.vote_corner(
            smd_rpm::MSM8996_CORE_RAIL,
            smd_rpm::MSM8996_HIGHEST_CORNER,
            &mut || wait.keep_waiting(),
        )
        .is_ok()
    })
    .unwrap_or(false)
}

fn smd_rpm_channel(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>) -> Option<SharedRpm> {
    let (requests, _) = tree
        .nodes()
        .map_while(Result::ok)
        .enumerate()
        .find(|(ordinal, _)| {
            tree.property(*ordinal, SMD_CHANNELS)
                .is_some_and(|names| strings(names).any(|name| name == smd_rpm::CHANNEL))
        })?;
    let edge = tree.parent(requests)?;
    let number = tree
        .property(edge, b"qcom,smd-edge")
        .and_then(|value| device_tree::cell(value, 0))
        .unwrap_or(smd::RPM_EDGE);
    let smem = shared_memory(probe, tree).ok()?;
    let doorbell = mailbox(probe, tree, edge).ok()?;
    let mut wait = probe.deadline(SMD_OPEN_TIMEOUT_MS);
    let edge = SmdEdge {
        number,
        remote: None,
    };
    let channel = SmdChannel::open(smem, doorbell, edge, smd_rpm::CHANNEL, &mut || {
        wait.keep_waiting()
    })
    .ok()?;
    Some(SmdRpm::new(channel))
}

/// Switches on the RPM regulators `node`'s supply properties name, each at its
/// `regulator-min-microvolt`: how many the RPM took.
pub fn enable_smd_supplies(tree: &fdt::Fdt<'static>, node: usize, deadline: &Deadline) -> usize {
    with_shared_rpm(|rpm| enable_supplies_through(rpm, tree, node, deadline)).unwrap_or(0)
}

fn enable_supplies_through(
    rpm: &mut SharedRpm,
    tree: &fdt::Fdt<'static>,
    node: usize,
    deadline: &Deadline,
) -> usize {
    let mut enabled = 0;
    for supply in SUPPLIES {
        let Some(regulator) = device_tree::follow(tree, node, supply) else {
            continue;
        };
        let Some(resource) = tree.parent(regulator).and_then(|parent| {
            let compatible = tree.property(parent, b"compatible")?;
            smd_rpm::regulator(tree.name(regulator)?, compatible)
        }) else {
            continue;
        };
        let microvolts = tree
            .property(regulator, b"regulator-min-microvolt")
            .and_then(|value| device_tree::cell(value, 0))
            .unwrap_or(0);
        let mut wait = deadline.again_after(VOTE_TIMEOUT_MS);
        if rpm
            .enable_regulator(resource, microvolts, &mut || wait.keep_waiting())
            .is_ok()
        {
            enabled += 1;
        }
    }
    enabled
}

/// The command database and the RSC's DRV the device tree names (`qcom,cmd-db`,
/// `qcom,rpmh-rsc` with its `qcom,drv-id`, `qcom,tcs-offset` and `qcom,tcs-config`).
pub fn rails(probe: &mut dyn Probe, tree: &fdt::Fdt<'static>) -> Option<Rails> {
    let database_node = tree.compatible(COMMAND_DATABASE_COMPATIBLE)?;
    let database = CommandDatabase {
        memory: map(probe, tree.registers(database_node)?)?,
    };
    let rsc_node = tree.compatible(RSC_COMPATIBLE)?;
    let drv = device_tree::cell(tree.property(rsc_node, b"qcom,drv-id")?, 0)?;
    let wanted = alloc::format!("drv-{drv}");
    let block = named_block(tree, rsc_node, wanted.as_bytes())?;
    let tcs_offset = device_tree::cell(tree.property(rsc_node, b"qcom,tcs-offset")?, 0)?;
    let config_cells = tree.property(rsc_node, b"qcom,tcs-config")?;
    let mut config = [(0, 0); 4];
    for (pair, entry) in config.iter_mut().enumerate() {
        *entry = (
            device_tree::cell(config_cells, pair * 2)?,
            device_tree::cell(config_cells, pair * 2 + 1)?,
        );
    }
    let rsc = Rsc::new(map(probe, block)?, tcs_offset as usize, drv, config)?;
    Some(Rails { database, rsc })
}

/// Switches on the RPMh regulators `node`'s supply properties name, each at its
/// `regulator-min-microvolt`: how many RPMh took.
pub fn enable_supplies(
    rails: &Rails,
    tree: &fdt::Fdt<'static>,
    node: usize,
    deadline: &Deadline,
) -> usize {
    let _votes = hold_votes();
    let mut enabled = 0;
    for supply in SUPPLIES {
        let Some(regulator) = device_tree::follow(tree, node, supply) else {
            continue;
        };
        let Some(resource) = tree.parent(regulator).and_then(|parent| {
            let pmic_id = tree.property(parent, b"qcom,pmic-id")?;
            rpmh::regulator_resource(tree.name(regulator)?, pmic_id)
        }) else {
            continue;
        };
        let millivolts = tree
            .property(regulator, b"regulator-min-microvolt")
            .and_then(|value| device_tree::cell(value, 0))
            .map_or(0, |microvolts| microvolts / 1000);
        let mut wait = deadline.again_after(VOTE_TIMEOUT_MS);
        if rpmh::enable_regulator(
            &rails.database,
            &rails.rsc,
            &resource,
            millivolts,
            &mut || wait.keep_waiting(),
        ) {
            enabled += 1;
        }
    }
    enabled
}

/// A panel's WLED backlight and the SPMI arbiter its PMIC hangs from.
pub struct Backlight {
    arbiter: PmicArbiter<Mmio>,
    wled: Wled,
    brightness: u16,
}

fn arbiter_of(tree: &fdt::Fdt<'static>, pmic: usize) -> Option<(usize, usize)> {
    let bus = tree.parent(pmic)?;
    let is_arbiter = |node: usize| {
        tree.property(node, b"compatible").is_some_and(|list| {
            strings(list).any(|entry| entry.ends_with(ARBITER_COMPATIBLE_SUFFIX))
        })
    };
    match is_arbiter(bus) {
        true => Some((bus, bus)),
        false => tree
            .parent(bus)
            .filter(|&top| is_arbiter(top))
            .map(|top| (top, bus)),
    }
}

/// The SPMI arbiter PMIC `pmic` hangs from, mapped.
pub fn pmic_arbiter(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    pmic: usize,
) -> Option<PmicArbiter<Mmio>> {
    let (top, bus) = arbiter_of(tree, pmic)?;
    let block =
        |wanted: &[u8]| named_block(tree, bus, wanted).or_else(|| named_block(tree, top, wanted));
    let core = block(b"core")?;
    let (channels, observer, config) = (
        block(b"chnls").unwrap_or(core),
        block(b"obsrvr").unwrap_or(core),
        block(b"cnfg")?,
    );
    let place = match block(b"chnls") {
        Some(_) => b"qcom,ee".as_slice(),
        None => b"qcom,channel".as_slice(),
    };
    let environment = tree
        .property(top, place)
        .and_then(|value| device_tree::cell(value, 0))
        .unwrap_or(0) as usize;
    PmicArbiter::new(
        map(probe, core)?,
        map(probe, channels)?,
        map(probe, observer)?,
        map(probe, config)?,
        environment,
    )
}

/// The WLED that `panel`'s `backlight` names, with its PMIC's SPMI arbiter mapped.
pub fn backlight(
    probe: &mut dyn Probe,
    tree: &fdt::Fdt<'static>,
    panel: usize,
) -> Option<Backlight> {
    let node = device_tree::follow(tree, panel, b"backlight")?;
    let generation = wled::COMPATIBLE
        .iter()
        .find(|(compatible, _)| device_tree::is_compatible(tree, node, compatible))
        .map(|&(_, generation)| generation)?;
    let reg = tree.property(node, b"reg")?;
    let control = device_tree::cell(reg, 0)? as u16;
    let sink = device_tree::cell(reg, 1).map_or(control, |sink| sink as u16);
    let pmic = tree.parent(node)?;
    let slave = device_tree::cell(tree.property(pmic, b"reg")?, 0)? as u8;
    let arbiter = pmic_arbiter(probe, tree, pmic)?;
    let strings = match tree.property(node, b"qcom,enabled-strings") {
        Some(list) => (0..list.len() / 4)
            .filter_map(|index| device_tree::cell(list, index))
            .fold(0u8, |mask, string| mask | (1 << (string & 0x3))),
        None => tree
            .property(node, b"qcom,num-strings")
            .and_then(|value| device_tree::cell(value, 0))
            .map_or(ALL_STRINGS, |count| ((1u32 << count.min(4)) - 1) as u8),
    };
    let wled = Wled {
        slave,
        control,
        sink,
        generation,
        strings,
    };
    let brightness = tree
        .property(node, b"default-brightness")
        .and_then(|value| device_tree::cell(value, 0))
        .map_or(wled.maximum() / 2, |value| value as u16);
    Some(Backlight {
        arbiter,
        wled,
        brightness,
    })
}

/// Switches on the supplies of the built-in DSI panel behind the display processor `compatible`
/// whose registers start at `start`: the panel's backlight, to light once the panel shows a
/// picture. `None` for another display processor, or without such a panel or backlight.
pub fn power_display_panel(
    probe: &mut dyn Probe,
    compatible: &[u8],
    start: u64,
) -> Option<Backlight> {
    let is_mdp5 = compatible == qualcomm_mdp5::COMPATIBLE;
    if !is_mdp5 && Generation::of_compatible(compatible).is_none() {
        return None;
    }
    let tree = fdt::Fdt::new(probe.device_tree()?).ok()?;
    let host = tree.nodes().map_while(Result::ok).position(|node| {
        let is_beside = node
            .reg_entries()
            .next()
            .is_some_and(|(host, _)| host & SUBSYSTEM_WINDOW == start & SUBSYSTEM_WINDOW);
        node.enabled && (is_mdp5 || is_beside) && node.is_compatible(qualcomm_dsi::HOST_COMPATIBLE)
    })?;
    let panel = panel::panel_of(&tree, host)?;
    if is_mdp5 {
        if open_smd_rails(probe, &tree) {
            enable_smd_supplies(&tree, panel, &probe.deadline(0));
        }
    } else if let Some(rails) = rails(probe, &tree) {
        enable_supplies(&rails, &tree, panel, &probe.deadline(0));
    }
    backlight(probe, &tree, panel)
}

impl Backlight {
    /// Lights the backlight at its default brightness: whether the PMIC took it.
    pub fn light(&self, deadline: &Deadline) -> bool {
        let mut wait = deadline.again_after(SPMI_TIMEOUT_MS);
        self.wled
            .light(&self.arbiter, self.brightness, &mut || wait.keep_waiting())
            .is_ok()
    }
}
