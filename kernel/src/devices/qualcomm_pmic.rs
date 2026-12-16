//! The Snapdragon power plumbing several drivers share (#230, #232): RPMh's command database
//! and the application processor's RSC, through which a coprocessor's rails and a panel's
//! supplies are voted on, and the SPMI PMIC arbiter with the WLED that lights a panel's
//! backlight.

use super::{Deadline, Probe};
use eggos_drivers::device_tree::{self, Tree};
use eggos_drivers::io::Mmio;
use eggos_drivers::qualcomm::rpmh::{self, CommandDatabase, Rsc};
use eggos_drivers::qualcomm::spmi::PmicArbiter;
use eggos_drivers::qualcomm::wled::{self, Wled};
use eggos_hal::{PhysicalRange, fdt};

const COMMAND_DATABASE_COMPATIBLE: &[u8] = b"qcom,cmd-db";
const RSC_COMPATIBLE: &[u8] = b"qcom,rpmh-rsc";
const ARBITER_COMPATIBLE_SUFFIX: &[u8] = b"spmi-pmic-arb";
const VOTE_TIMEOUT_MS: u64 = 100;
const SPMI_TIMEOUT_MS: u64 = 10;
const ALL_STRINGS: u8 = 0xf;
const SUPPLIES: [&[u8]; 14] = [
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
    let sink = device_tree::cell(reg, 1)? as u16;
    let pmic = tree.parent(node)?;
    let slave = device_tree::cell(tree.property(pmic, b"reg")?, 0)? as u8;
    let (top, bus) = arbiter_of(tree, pmic)?;
    let block =
        |wanted: &[u8]| named_block(tree, bus, wanted).or_else(|| named_block(tree, top, wanted));
    let (core, channels, observer, config) = (
        block(b"core")?,
        block(b"chnls")?,
        block(b"obsrvr")?,
        block(b"cnfg")?,
    );
    let environment = tree
        .property(top, b"qcom,ee")
        .and_then(|value| device_tree::cell(value, 0))
        .unwrap_or(0) as usize;
    let arbiter = PmicArbiter::new(
        map(probe, core)?,
        map(probe, channels)?,
        map(probe, observer)?,
        map(probe, config)?,
        environment,
    )?;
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

impl Backlight {
    /// Lights the backlight at its default brightness: whether the PMIC took it.
    pub fn light(&self, deadline: &Deadline) -> bool {
        let mut wait = deadline.again_after(SPMI_TIMEOUT_MS);
        self.wled
            .light(&self.arbiter, self.brightness, &mut || wait.keep_waiting())
            .is_ok()
    }
}
