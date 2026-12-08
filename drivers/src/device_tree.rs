//! Questions a driver asks of the firmware's device tree (#222), answered by the kernel's tree
//! parser: a node's properties by name, the node a phandle names, a node's children and
//! parent, and its first register range. Nodes are named by their place in the tree's order
//! (parents before children), so drivers that follow phandles from node to node (a panel to
//! its supplies, a supply to its GPIO, a backlight to its PWM) are tested on the host against a
//! tree of their own.

/// A device tree, its nodes named by their place in the tree's order.
pub trait Tree {
    /// The value of property `name` of node `node`.
    fn property(&self, node: usize, name: &[u8]) -> Option<&[u8]>;
    /// The node whose `phandle` is `phandle`.
    fn with_phandle(&self, phandle: u32) -> Option<usize>;
    /// The first child of `node` named `name` (with or without its unit address).
    fn child(&self, node: usize, name: &[u8]) -> Option<usize>;
    /// The parent of `node`.
    fn parent(&self, node: usize) -> Option<usize>;
    /// The name of `node`, its unit address included.
    fn name(&self, node: usize) -> Option<&[u8]>;
    /// The first enabled node compatible with `compatible`.
    fn compatible(&self, compatible: &[u8]) -> Option<usize>;
    /// The first register range of `node`, as the CPU addresses it: start and length.
    fn registers(&self, node: usize) -> Option<(u64, u64)>;
}

/// Cell `index` of a property's big-endian 32-bit cells.
pub fn cell(value: &[u8], index: usize) -> Option<u32> {
    let bytes = value.get(index * 4..index * 4 + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Whether `node`'s `compatible` list holds `wanted`.
pub fn is_compatible(tree: &dyn Tree, node: usize, wanted: &[u8]) -> bool {
    tree.property(node, b"compatible")
        .is_some_and(|list| list.split(|&byte| byte == 0).any(|entry| entry == wanted))
}

/// Whether `node` has property `name` at all (a boolean property).
pub fn has(tree: &dyn Tree, node: usize, name: &[u8]) -> bool {
    tree.property(node, name).is_some()
}

/// The node property `name` of `node` points to through its first phandle.
pub fn follow(tree: &dyn Tree, node: usize, name: &[u8]) -> Option<usize> {
    tree.with_phandle(cell(tree.property(node, name)?, 0)?)
}

/// A GPIO line a device tree names: its bank's node, its pin and whether it is active low.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpioLine {
    pub bank: usize,
    pub pin: u32,
    pub active_low: bool,
}

/// The first GPIO line of property `name` of `node` (`<&bank pin flags>`).
pub fn gpio(tree: &dyn Tree, node: usize, name: &[u8]) -> Option<GpioLine> {
    let value = tree.property(node, name)?;
    let bank = tree.with_phandle(cell(value, 0)?)?;
    Some(GpioLine {
        bank,
        pin: cell(value, 1)?,
        active_low: cell(value, 2).unwrap_or(0) & 1 != 0,
    })
}

#[cfg(test)]
pub mod fake {
    use super::Tree;

    /// A tree for tests: each node's parent, name, phandle, registers and properties.
    #[derive(Debug, Default)]
    pub struct FakeTree {
        pub nodes: Vec<FakeNode>,
    }

    /// One node of a [`FakeTree`].
    #[derive(Debug, Default, Clone)]
    pub struct FakeNode {
        pub parent: Option<usize>,
        pub name: &'static [u8],
        pub phandle: Option<u32>,
        pub registers: Option<(u64, u64)>,
        pub properties: Vec<(&'static [u8], Vec<u8>)>,
    }

    /// The big-endian bytes of `cells`, as a property holds them.
    pub fn cells(cells: &[u32]) -> Vec<u8> {
        cells.iter().flat_map(|cell| cell.to_be_bytes()).collect()
    }

    impl FakeTree {
        /// Adds a node and gives back its place.
        pub fn add(&mut self, node: FakeNode) -> usize {
            self.nodes.push(node);
            self.nodes.len() - 1
        }
    }

    impl Tree for FakeTree {
        fn property(&self, node: usize, name: &[u8]) -> Option<&[u8]> {
            self.nodes
                .get(node)?
                .properties
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.as_slice())
        }

        fn with_phandle(&self, phandle: u32) -> Option<usize> {
            self.nodes
                .iter()
                .position(|node| node.phandle == Some(phandle))
        }

        fn child(&self, node: usize, name: &[u8]) -> Option<usize> {
            self.nodes.iter().position(|child| {
                child.parent == Some(node)
                    && (child.name == name
                        || child.name.split(|&byte| byte == b'@').next() == Some(name))
            })
        }

        fn parent(&self, node: usize) -> Option<usize> {
            self.nodes.get(node)?.parent
        }

        fn name(&self, node: usize) -> Option<&[u8]> {
            Some(self.nodes.get(node)?.name)
        }

        fn compatible(&self, compatible: &[u8]) -> Option<usize> {
            (0..self.nodes.len()).find(|&node| super::is_compatible(self, node, compatible))
        }

        fn registers(&self, node: usize) -> Option<(u64, u64)> {
            self.nodes.get(node)?.registers
        }
    }
}
