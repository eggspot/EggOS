//! What a Snapdragon's device tree says of a USB port's controller (#239): the DWC3 core and
//! Qualcomm's block around it, its PHYs with their clocks, resets and power domains, and the
//! roles it may take. Both ways device trees describe it are read: the core as a child of the
//! wrapper, and one node for both.

use super::gcc::Controller;
use super::{usb2_phy, usb3_phy};
use crate::device_tree::{Tree, cell, follow, has, is_compatible};
use crate::usb::dwc3::Quirks;
use alloc::vec::Vec;

/// The `compatible` string of the wrapper node with the core as its child.
pub const WRAPPER_COMPATIBLE: &[u8] = b"qcom,dwc3";
/// The `compatible` string of the one node for the wrapper and the core.
pub const WHOLE_COMPATIBLE: &[u8] = b"qcom,snps-dwc3";
const CORE_COMPATIBLE: &[u8] = b"snps,dwc3";
const GLUE_IN_WHOLE: u64 = 0xf_8800;
const GLUE_BYTES: u64 = 0x400;

/// A clock, reset or power domain: its controller's node and its index there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub controller: usize,
    pub index: u32,
}

/// What a block needs before it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs {
    pub clocks: Vec<Line>,
    pub resets: Vec<Line>,
    pub domain: Option<Line>,
}

/// A PHY of a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhyPlace<M> {
    pub node: usize,
    pub registers: (u64, u64),
    pub model: M,
    pub needs: Needs,
}

/// Which roles a port may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Roles {
    Host,
    Device,
    /// Whichever the USB-C connector's partner asks for.
    Either,
}

/// A USB port's controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbPort {
    /// The node with the core's interrupt first in its list.
    pub core_node: usize,
    pub core: (u64, u64),
    pub glue: (u64, u64),
    pub needs: Needs,
    /// The clock the core's registers run from.
    pub master_clock: Option<Line>,
    pub usb2: Vec<PhyPlace<usb2_phy::Model>>,
    /// Empty when the port is held to USB 2.
    pub usb3: Vec<PhyPlace<usb3_phy::Model>>,
    pub roles: Roles,
    pub quirks: Quirks,
    pub is_dma_coherent: bool,
}

fn lines(tree: &dyn Tree, node: usize, list: &[u8], cells: &[u8]) -> Vec<Option<Line>> {
    let mut lines = Vec::new();
    let Some(value) = tree.property(node, list) else {
        return lines;
    };
    let mut at = 0usize;
    while let Some(controller) = cell(value, at).and_then(|phandle| tree.with_phandle(phandle)) {
        let count = tree
            .property(controller, cells)
            .and_then(|value| cell(value, 0))
            .unwrap_or(0) as usize;
        let is_known = count == 1 && Controller::of_node(tree, controller).is_some();
        lines.push(
            cell(value, at + 1)
                .filter(|_| is_known)
                .map(|index| Line { controller, index }),
        );
        at += 1 + count;
    }
    lines
}

fn needs(tree: &dyn Tree, node: usize) -> Needs {
    let known = |list: &[u8], cells: &[u8]| lines(tree, node, list, cells).into_iter().flatten();
    Needs {
        clocks: known(b"clocks", b"#clock-cells").collect(),
        resets: known(b"resets", b"#reset-cells").collect(),
        domain: known(b"power-domains", b"#power-domain-cells").next(),
    }
}

fn is_enabled(tree: &dyn Tree, node: usize) -> bool {
    tree.property(node, b"status")
        .is_none_or(|status| matches!(status, b"okay\0" | b"ok\0"))
}

fn phys<M>(tree: &dyn Tree, core: usize, model_of: fn(&[u8]) -> Option<M>) -> Vec<PhyPlace<M>> {
    let mut found = Vec::new();
    let Some(value) = tree.property(core, b"phys") else {
        return found;
    };
    let mut at = 0usize;
    while let Some(node) = cell(value, at).and_then(|phandle| tree.with_phandle(phandle)) {
        at += 1 + tree
            .property(node, b"#phy-cells")
            .and_then(|value| cell(value, 0))
            .unwrap_or(0) as usize;
        let model = tree
            .property(node, b"compatible")
            .and_then(|list| list.split(|&byte| byte == 0).find_map(model_of));
        if let (Some(model), Some(registers), true) =
            (model, tree.registers(node), is_enabled(tree, node))
        {
            found.push(PhyPlace {
                node,
                registers,
                model,
                needs: needs(tree, node),
            });
        }
    }
    found
}

/// The controller node `node` describes, when it has a core and a USB 2 PHY EggOS knows.
pub fn usb_port(tree: &dyn Tree, node: usize) -> Option<UsbPort> {
    let registers = tree.registers(node)?;
    let (core_node, core, glue) = match is_compatible(tree, node, WHOLE_COMPATIBLE) {
        true => (node, registers, (registers.0 + GLUE_IN_WHOLE, GLUE_BYTES)),
        false => {
            let core = [b"usb".as_slice(), b"dwc3"]
                .into_iter()
                .filter_map(|name| tree.child(node, name))
                .find(|&child| is_compatible(tree, child, CORE_COMPATIBLE))?;
            (core, tree.registers(core)?, registers)
        }
    };
    let usb2 = phys(tree, core_node, usb2_phy::Model::of_compatible);
    if usb2.is_empty() {
        return None;
    }
    let is_usb2_only = tree
        .property(core_node, b"maximum-speed")
        .is_some_and(|speed| matches!(speed, b"high-speed\0" | b"full-speed\0"));
    let usb3 = match is_usb2_only {
        true => Vec::new(),
        false => phys(tree, core_node, usb3_phy::Model::of_compatible),
    };
    let master_clock = tree
        .property(node, b"clock-names")
        .and_then(|names| {
            names
                .split(|&byte| byte == 0)
                .position(|name| name == b"core")
        })
        .and_then(|index| {
            lines(tree, node, b"clocks", b"#clock-cells")
                .get(index)
                .copied()
                .flatten()
        });
    let roles = match tree.property(core_node, b"dr_mode") {
        Some(b"host\0") => Roles::Host,
        Some(b"peripheral\0") => Roles::Device,
        _ => Roles::Either,
    };
    let says = |name: &[u8]| has(tree, core_node, name);
    Some(UsbPort {
        core_node,
        core,
        glue,
        needs: needs(tree, node),
        master_clock,
        usb2,
        usb3,
        roles,
        quirks: Quirks {
            keep_usb2_phy_awake: says(b"snps,dis_u2_susphy_quirk"),
            keep_usb3_phy_awake: says(b"snps,dis_u3_susphy_quirk"),
            no_usb2_phy_sleep: says(b"snps,dis_enblslpm_quirk"),
            no_free_clock: says(b"snps,dis-u2-freeclk-exists-quirk"),
            no_park_mode: says(b"snps,parkmode-disable-ss-quirk"),
        },
        is_dma_coherent: says(b"dma-coherent") || has(tree, node, b"dma-coherent"),
    })
}

/// The eUSB2 repeater PHY `phy` drives, in a PMIC: its node, the PMIC's node, and the
/// repeater's place and tuning.
pub fn repeater(tree: &dyn Tree, phy: usize) -> Option<(usize, usize, usb2_phy::Repeater)> {
    let node = follow(tree, phy, b"phys")?;
    let (_, current, pre_emphasis) = usb2_phy::REPEATER_COMPATIBLE
        .into_iter()
        .find(|(compatible, _, _)| is_compatible(tree, node, compatible))?;
    let pmic = tree.parent(node)?;
    let tuned = |name: &[u8], default: u8| {
        tree.property(node, name)
            .and_then(|value| value.first().copied())
            .unwrap_or(default)
    };
    Some((
        node,
        pmic,
        usb2_phy::Repeater {
            slave: cell(tree.property(pmic, b"reg")?, 0)? as u8,
            base: cell(tree.property(node, b"reg")?, 0)? as u16,
            current: tuned(b"qcom,tune-usb2-amplitude", current),
            pre_emphasis: tuned(b"qcom,tune-usb2-preem", pre_emphasis),
            disconnect: tuned(b"qcom,tune-usb2-disc-thres", 0),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_tree::fake::{FakeNode, FakeTree, cells};

    const GCC: u32 = 1;
    const RPMH: u32 = 2;
    const USB2: u32 = 3;
    const USB3: u32 = 4;
    const REPEATER: u32 = 5;

    fn node(
        parent: Option<usize>,
        name: &'static [u8],
        phandle: u32,
        registers: (u64, u64),
        properties: Vec<(&'static [u8], Vec<u8>)>,
    ) -> FakeNode {
        FakeNode {
            parent,
            name,
            phandle: (phandle != 0).then_some(phandle),
            registers: Some(registers),
            properties,
        }
    }

    fn laptop() -> (FakeTree, usize) {
        let mut tree = FakeTree::default();
        let one = || cells(&[1]);
        tree.add(node(
            None,
            b"clock-controller@100000",
            GCC,
            (0x10_0000, 0x20_0000),
            vec![
                (b"compatible", b"qcom,x1e80100-gcc\0".to_vec()),
                (b"#clock-cells", one()),
                (b"#reset-cells", one()),
                (b"#power-domain-cells", one()),
            ],
        ));
        tree.add(node(
            None,
            b"clock-controller",
            RPMH,
            (0, 0),
            vec![
                (b"compatible", b"qcom,x1e80100-rpmh-clk\0".to_vec()),
                (b"#clock-cells", one()),
            ],
        ));
        let pmic = tree.add(node(
            None,
            b"pmic@7",
            0,
            (0, 0),
            vec![(b"reg", cells(&[7, 0]))],
        ));
        tree.add(node(
            Some(pmic),
            b"phy@fd00",
            REPEATER,
            (0, 0),
            vec![
                (b"compatible", b"qcom,smb2360-eusb2-repeater\0".to_vec()),
                (b"reg", cells(&[0xfd00])),
                (b"qcom,tune-usb2-preem", vec![6]),
            ],
        ));
        tree.add(node(
            None,
            b"phy@fd3000",
            USB2,
            (0xfd_3000, 0x154),
            vec![
                (
                    b"compatible",
                    b"qcom,x1e80100-snps-eusb2-phy\0qcom,sm8550-snps-eusb2-phy\0".to_vec(),
                ),
                (b"#phy-cells", cells(&[0])),
                (b"resets", cells(&[GCC, 20])),
                (b"phys", cells(&[REPEATER])),
            ],
        ));
        tree.add(node(
            None,
            b"phy@fd5000",
            USB3,
            (0xfd_5000, 0x4000),
            vec![
                (b"compatible", b"qcom,x1e80100-qmp-usb3-dp-phy\0".to_vec()),
                (b"#phy-cells", one()),
                (b"clocks", cells(&[GCC, 7, RPMH, 0, GCC, 9])),
            ],
        ));
        let wrapper = tree.add(node(
            None,
            b"usb@a6f8800",
            0,
            (0xa6f_8800, 0x400),
            vec![
                (b"compatible", b"qcom,x1e80100-dwc3\0qcom,dwc3\0".to_vec()),
                (b"clocks", cells(&[RPMH, 3, GCC, 11])),
                (b"clock-names", b"xo\0core\0".to_vec()),
                (b"power-domains", cells(&[GCC, 2])),
            ],
        ));
        tree.add(node(
            Some(wrapper),
            b"usb@a600000",
            0,
            (0xa60_0000, 0xcd00),
            vec![
                (b"compatible", b"snps,dwc3\0".to_vec()),
                (b"phys", cells(&[USB2, USB3, 4])),
                (b"snps,dis_u2_susphy_quirk", vec![]),
                (b"dma-coherent", vec![]),
            ],
        ));
        (tree, wrapper)
    }

    #[test]
    fn a_wrapped_core_is_found_with_its_phys_and_only_the_clocks_eggos_drives() {
        let (tree, wrapper) = laptop();
        let port = usb_port(&tree, wrapper).unwrap();
        let line = |index: u32| Line {
            controller: 0,
            index,
        };
        assert_eq!(port.core, (0xa60_0000, 0xcd00));
        assert_eq!(port.glue, (0xa6f_8800, 0x400));
        assert_eq!(port.needs.clocks, [line(11)]);
        assert_eq!(port.master_clock, Some(line(11)));
        assert_eq!(port.needs.domain, Some(line(2)));
        assert_eq!(port.usb2[0].model, usb2_phy::Model::Eusb2);
        assert_eq!(port.usb2[0].needs.resets, [line(20)]);
        assert_eq!(port.usb3[0].needs.clocks, [line(7), line(9)]);
        assert_eq!(port.roles, Roles::Either);
        assert!(port.quirks.keep_usb2_phy_awake && port.is_dma_coherent);
    }

    #[test]
    fn a_port_held_to_high_speed_has_no_usb3_phy_and_a_disabled_phy_is_no_phy() {
        let (mut tree, wrapper) = laptop();
        let core = tree.child(wrapper, b"usb").unwrap();
        let high_speed = (b"maximum-speed".as_slice(), b"high-speed\0".to_vec());
        tree.nodes[core].properties.push(high_speed);
        assert!(usb_port(&tree, wrapper).unwrap().usb3.is_empty());
        let phy = tree.with_phandle(USB2).unwrap();
        let disabled = (b"status".as_slice(), b"disabled\0".to_vec());
        tree.nodes[phy].properties.push(disabled);
        assert_eq!(usb_port(&tree, wrapper), None);
    }

    #[test]
    fn the_repeaters_tuning_comes_from_the_tree_where_it_says() {
        let (tree, _) = laptop();
        let phy = tree.with_phandle(USB2).unwrap();
        let (_, _, repeater) = repeater(&tree, phy).unwrap();
        assert_eq!((repeater.slave, repeater.base), (7, 0xfd00));
        assert_eq!((repeater.current, repeater.pre_emphasis), (5, 6));
    }
}
