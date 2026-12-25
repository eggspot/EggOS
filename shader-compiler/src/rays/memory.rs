//! How an acceleration structure lies in memory: a header, a binary tree whose nodes have the
//! boxes of what is below them, and the triangles, boxes or instances at its leaves. The same on
//! every GPU, because only our own shaders read it.

use crate::builder::Builder;
use crate::ir::{Alu, Value, Width};
use crate::steps::code;

/// What a structure is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StructureKind {
    /// Triangles and boxes.
    Bottom,
    /// Instances of other structures.
    Top,
}

/// Where in the header a driver finds what programs ask about a structure.
pub mod header {
    /// How many leaves there are.
    pub const COUNT: u32 = 4;
    /// The bytes the structure has, 64 bits: what a compact copy of it needs.
    pub const SIZE: u32 = 16;
    /// The bytes it has once it is serialised, 64 bits.
    pub const SERIALISED_SIZE: u32 = 24;
    /// How many structures it has instances of, 64 bits.
    pub const HANDLES: u32 = 32;
    /// The box around everything, its least corner first.
    pub const BOUNDS: u32 = 40;
    pub const BYTES: u32 = 64;
}

/// The bytes of a serialised structure before its handles: 32 that name the driver, then its size,
/// the size of the structure, and how many handles there are, 64 bits each.
pub const SERIALISED_HEADER_BYTES: u32 = 56;

pub(super) mod node {
    /// The boxes of the two children, then what they are, then whose child the node is.
    pub const BOX_BYTES: u32 = 24;
    pub const CHILDREN: u32 = 48;
    pub const PARENT: u32 = 56;
    pub const BYTES: u32 = 64;
}

pub(super) mod leaf {
    /// The words of three corners, or of a box's two, have these after them.
    pub const PRIMITIVE_WORD: usize = 3;
    pub const GEOMETRY_WORD: usize = 7;
    pub const PRIMITIVE: u32 = 12;
    pub const GEOMETRY: u32 = 28;
    pub const PARENT: u32 = 44;
    pub const BYTES: u32 = 48;
    /// Beside the geometry's number.
    pub const IS_BOX: u32 = 1 << 31;
    pub const IS_OPAQUE: u32 = 1 << 30;
    pub const NUMBER: u32 = 0xFF_FFFF;
}

pub(super) mod instance {
    pub const WORLD_TO_OBJECT: u32 = 0;
    pub const OBJECT_TO_WORLD: u32 = 48;
    /// The program's number for it, 24 bits, and its mask.
    pub const CUSTOM: u32 = 96;
    /// Its place in the shader table, 24 bits, and its flags.
    pub const TABLE: u32 = 100;
    pub const ID: u32 = 104;
    pub const PARENT: u32 = 108;
    pub const STRUCTURE: u32 = 112;
    pub const BYTES: u32 = 128;
}

/// What a node's child is: how many units of 16 bytes after the structure's start it lies, and
/// whether it is a leaf. All ones is none.
pub(super) const UNIT: u32 = 16;
pub(super) const LEAF: u32 = 1 << 31;
pub(super) const NONE: u32 = u32::MAX;
pub(super) const ROOT: u32 = header::BYTES / UNIT;

impl StructureKind {
    pub(super) const fn leaf_bytes(self) -> u32 {
        match self {
            Self::Bottom => leaf::BYTES,
            Self::Top => instance::BYTES,
        }
    }

    pub(super) const fn parent_at(self) -> u32 {
        match self {
            Self::Bottom => leaf::PARENT,
            Self::Top => instance::PARENT,
        }
    }
}

/// The address of `child` of the structure at `base`.
pub(super) fn child_address(builder: &mut Builder, base: Value, child: Value) -> Value {
    let units = builder.integer(!LEAF);
    let place = builder.alu(Alu::And, &[child, units]);
    code::element(builder, base, place, UNIT)
}

/// How many nodes a tree of so many leaves has: always one.
pub(super) fn node_count(builder: &mut Builder, leaves: Value) -> Value {
    let nodes = code::left_after(builder, leaves, 1);
    let one = builder.integer(1);
    builder.alu(Alu::UMax, &[nodes, one])
}

/// A matrix of three rows of four, from memory.
pub(super) fn matrix(builder: &mut Builder, address: Value) -> [[Value; 4]; 3] {
    let words = code::load(builder, address, 12);
    [0, 4, 8].map(|row| [0, 1, 2, 3].map(|column| words[row + column]))
}

/// `vector` turned by the matrix, and moved as well where it is a place.
pub(super) fn transform(
    builder: &mut Builder,
    matrix: &[[Value; 4]; 3],
    vector: [Value; 3],
    is_place: bool,
) -> [Value; 3] {
    matrix.map(|[x, y, z, moved]| {
        let turned = builder.dot(&[x, y, z], &vector);
        match is_place {
            true => builder.fadd(turned, moved),
            false => turned,
        }
    })
}

/// Whether an address of 64 bits is one.
pub(super) fn is_address(builder: &mut Builder, address: Value) -> Value {
    let zero = builder.constant(0, Width::W64);
    builder.alu(Alu::INotEqual, &[address, zero])
}
