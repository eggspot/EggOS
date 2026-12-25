//! Builds acceleration structures on the GPU: the leaves are sorted by where their middles lie
//! along a curve through space, and every node of the tree finds its two halves on its own, as
//! Tero Karras showed ("Maximizing Parallelism in the Construction of BVHs, Octrees, and k-d
//! Trees", 2012). An update only moves the boxes.

use super::memory::{self, LEAF, NONE, ROOT, StructureKind, UNIT, header, instance, leaf, node};
use crate::attributes::{
    Attribute, AttributeFormat, AttributeKind, AttributeLayout, VertexBuffer, fetch,
};
use crate::builder::Builder;
use crate::ir::{Access, Alu, AtomicOperation, Kind, Ordered, Scope, Shader, Space, Value, Width};
use crate::steps::code::{self, Counter};
use crate::steps::sums::{self, Sums};
use crate::steps::{self, GROUP, for_all, once};
use alloc::vec::Vec;

/// Where in the block of a build or a copy the driver puts what it knows.
pub mod given {
    /// The block's own address, 64 bits, as all addresses here.
    pub const SELF: u32 = crate::steps::SELF;
    /// The structure to write.
    pub const DESTINATION: u32 = 8;
    /// The structure to update or to copy.
    pub const SOURCE: u32 = 16;
    /// Memory for the build alone.
    pub const SCRATCH: u32 = 24;
    /// The records of the geometries, and how many there are.
    pub const GEOMETRIES: u32 = 32;
    pub const GEOMETRY_COUNT: u32 = 40;
    /// The most leaves the memory was measured for.
    pub const MOST_LEAVES: u32 = 44;
    /// 32 bytes that name the driver, for serialised structures.
    pub const IDENTIFIER: u32 = 48;
    pub const END: u32 = 80;
}

/// The record of a geometry.
pub mod geometry {
    /// The address of its vertices, boxes or instances.
    pub const DATA: u32 = 0;
    pub const STRIDE: u32 = 8;
    /// A [`super::VertexFormat`], or one of the three below.
    pub const FORMAT: u32 = 12;
    /// The address of the indices, and the bytes each has, or zero without them.
    pub const INDICES: u32 = 16;
    pub const INDEX_BYTES: u32 = 24;
    pub const FLAGS: u32 = 28;
    /// The address of a matrix of three rows of four, or zero.
    pub const TRANSFORM: u32 = 32;
    /// How many primitives there are, the bytes before the first, the number added to every
    /// index, and the bytes before the matrix: as Vulkan's indirect builds have them.
    pub const COUNT: u32 = 40;
    pub const BYTES_BEFORE: u32 = 44;
    pub const FIRST_VERTEX: u32 = 48;
    pub const TRANSFORM_OFFSET: u32 = 52;
    pub(in super::super) const FIRST_LEAF: u32 = 60;
    pub const BYTES: u32 = 64;

    pub const IS_OPAQUE: u32 = 1;

    /// Six floats for each box.
    pub const BOXES: u32 = 0x100;
    /// Instances as Vulkan and Direct3D have them, or addresses of them.
    pub const INSTANCES: u32 = 0x101;
    pub const INSTANCE_ADDRESSES: u32 = 0x102;
}

/// Where the steps leave what is for the driver.
pub mod left {
    use super::given;

    /// The three counts of groups of each step, 16 bytes apart.
    pub const STEPS: u32 = given::END;
    pub const MOST_STEPS: u32 = 40;
    pub const END: u32 = STEPS + MOST_STEPS * 16;
}

/// The bytes of the block of a build or a copy.
pub const BUILD_BLOCK_BYTES: u32 = own::END;

/// What the steps leave for each other.
pub(super) mod own {
    use super::left;

    /// How many leaves there are, nodes to connect, and counts of digits.
    pub const LEAVES: u32 = left::END;
    pub const NODES: u32 = left::END + 4;
    pub const DIGITS: u32 = left::END + 8;
    pub const BLOCKS: u32 = left::END + 12;
    /// The box around all leaves.
    pub const BOUNDS: u32 = left::END + 16;
    /// Addresses.
    pub const FIRST_LEAF: u32 = left::END + 40;
    pub const AREAS: u32 = left::END + 48;
    pub const END: u32 = AREAS + 8 * super::AREAS.len() as u32;
}

/// How the numbers of a triangle's vertices are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum VertexFormat {
    Float32x3,
    Float32x2,
    Float16x4,
    Float16x2,
    Signed16x4,
    Signed16x2,
    Unsigned16x4,
    Unsigned16x2,
    Unsigned8x4,
    Unsigned8x2,
    Signed8x4,
    Signed8x2,
    Unsigned10x3,
    Float64x3,
}

const VERTEX_FORMATS: [VertexFormat; 14] = [
    VertexFormat::Float32x3,
    VertexFormat::Float32x2,
    VertexFormat::Float16x4,
    VertexFormat::Float16x2,
    VertexFormat::Signed16x4,
    VertexFormat::Signed16x2,
    VertexFormat::Unsigned16x4,
    VertexFormat::Unsigned16x2,
    VertexFormat::Unsigned8x4,
    VertexFormat::Unsigned8x2,
    VertexFormat::Signed8x4,
    VertexFormat::Signed8x2,
    VertexFormat::Unsigned10x3,
    VertexFormat::Float64x3,
];

impl VertexFormat {
    /// How a vertex shader would take it; `None` for the one that none does.
    const fn attribute(self) -> Option<AttributeFormat> {
        use AttributeLayout::{Eight, Sixteen, Tens, ThirtyTwo};
        const FLOAT: AttributeKind = AttributeKind::Float;
        const SIGNED: AttributeKind = AttributeKind::Normalised { is_signed: true };
        const UNSIGNED: AttributeKind = AttributeKind::Normalised { is_signed: false };
        let (kind, layout, components) = match self {
            Self::Float32x3 => (FLOAT, ThirtyTwo, 3),
            Self::Float32x2 => (FLOAT, ThirtyTwo, 2),
            Self::Float16x4 => (FLOAT, Sixteen, 3),
            Self::Float16x2 => (FLOAT, Sixteen, 2),
            Self::Signed16x4 => (SIGNED, Sixteen, 3),
            Self::Signed16x2 => (SIGNED, Sixteen, 2),
            Self::Unsigned16x4 => (UNSIGNED, Sixteen, 3),
            Self::Unsigned16x2 => (UNSIGNED, Sixteen, 2),
            Self::Unsigned8x4 => (UNSIGNED, Eight, 3),
            Self::Unsigned8x2 => (UNSIGNED, Eight, 2),
            Self::Signed8x4 => (SIGNED, Eight, 3),
            Self::Signed8x2 => (SIGNED, Eight, 2),
            Self::Unsigned10x3 => (UNSIGNED, Tens, 3),
            Self::Float64x3 => return None,
        };
        Some(AttributeFormat {
            kind,
            layout,
            components,
            is_reversed: false,
        })
    }

    /// The three floats of the vertex at `address`.
    fn position(self, builder: &mut Builder, address: Value) -> [Value; 3] {
        let zero = builder.float(0.0, Width::W32);
        let Some(format) = self.attribute() else {
            return [0, 8, 16].map(|at| {
                let place = code::after_known(builder, address, at);
                let halves = code::load(builder, place, 2);
                let double = code::join(builder, halves[0], halves[1]);
                builder.alu_to(Alu::FToF, &[double], Width::W32)
            });
        };
        let attribute = Attribute {
            slot: 0,
            format,
            buffer: 0,
            offset: 0,
            stride: 0,
            instances: None,
        };
        let bytes = builder.integer(u32::MAX);
        let buffer = VertexBuffer { address, bytes };
        let first = builder.integer(0);
        let numbers = fetch(builder, &attribute, buffer, first);
        [0, 1, 2].map(|axis: usize| numbers.get(axis).copied().unwrap_or(zero))
    }
}

/// How many leaves one invocation counts or sorts.
const BLOCK: u32 = 256;
const DIGIT_BITS: u32 = 5;
const DIGIT_VALUES: u32 = 1 << DIGIT_BITS;
const AXIS_BITS: u32 = 10;
const CODE_BITS: u32 = 3 * AXIS_BITS;
/// An even number, so that what is sorted ends up where it was at first.
const PASSES: u32 = CODE_BITS / DIGIT_BITS;

/// How much of something there is for so many leaves.
#[derive(Clone, Copy)]
enum Room {
    /// So many bytes for each leaf.
    Leaves(u32),
    /// For each block of leaves.
    Blocks(u32),
    /// For each digit's value in each block.
    Digits(u32),
    /// For each block of those.
    DigitBlocks(u32),
}

const LEAF_BOUNDS: usize = 0;
/// How many of a node's children have been there.
const VISITS: usize = 1;
/// Places along the curve, and whose they are, twice.
const KEYS: usize = 2;
const BLOCK_BOUNDS: usize = 4;
const DIGIT_COUNTS: usize = 5;
const DIGIT_SUMS: usize = 6;
const DIGIT_SUM_BLOCKS: usize = 7;

const AREAS: [Room; 8] = [
    Room::Leaves(node::BOX_BYTES),
    Room::Leaves(4),
    Room::Leaves(8),
    Room::Leaves(8),
    Room::Blocks(node::BOX_BYTES),
    Room::Digits(4),
    Room::Digits(4),
    Room::DigitBlocks(4),
];
/// The areas an update needs are the first ones.
const AREAS_OF_UPDATE: usize = 2;
const AREA_ALIGNMENT: u64 = 16;

impl Room {
    const fn bytes(self, leaves: u64) -> u64 {
        let blocks = leaves.div_ceil(BLOCK as u64);
        let digits = blocks * DIGIT_VALUES as u64;
        let bytes = match self {
            Self::Leaves(each) => leaves * each as u64,
            Self::Blocks(each) => blocks * each as u64,
            Self::Digits(each) => digits * each as u64,
            Self::DigitBlocks(each) => digits.div_ceil(BLOCK as u64) * each as u64,
        };
        bytes.next_multiple_of(AREA_ALIGNMENT)
    }

    /// The same in a shader, for the numbers of leaves, blocks and digits.
    fn count(self, builder: &mut Builder, leaves: Value) -> (Value, u32) {
        let blocks = code::groups_for(builder, leaves, BLOCK);
        let digits = builder.imul_constant(blocks, DIGIT_VALUES);
        match self {
            Self::Leaves(each) => (leaves, each),
            Self::Blocks(each) => (blocks, each),
            Self::Digits(each) => (digits, each),
            Self::DigitBlocks(each) => (sums::blocks_for(builder, digits), each),
        }
    }
}

/// How much memory a structure and its build need.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StructureSizes {
    pub structure: u64,
    pub build_scratch: u64,
    pub update_scratch: u64,
}

/// The most leaves a structure may have: the walk keeps room for a tree as deep as they make it.
pub const MOST_LEAVES: u32 = 1 << 26;

/// What a structure of at most so many leaves needs.
pub fn structure_sizes(kind: StructureKind, leaves: u32) -> StructureSizes {
    let count = u64::from(leaves);
    let nodes = count.saturating_sub(1).max(1);
    let scratch = |areas: &[Room]| areas.iter().map(|area| area.bytes(count)).sum::<u64>();
    StructureSizes {
        structure: u64::from(header::BYTES)
            + nodes * u64::from(node::BYTES)
            + count * u64::from(kind.leaf_bytes()),
        build_scratch: scratch(&AREAS).max(AREA_ALIGNMENT),
        update_scratch: scratch(&AREAS[..AREAS_OF_UPDATE]).max(AREA_ALIGNMENT),
    }
}

fn area(builder: &mut Builder, area: usize) -> Value {
    steps::address(builder, area_at(area))
}

const fn area_at(area: usize) -> u32 {
    own::AREAS + 8 * area as u32
}

const DIGIT_COUNTING: Sums = Sums {
    counts: area_at(DIGIT_COUNTS),
    sums: area_at(DIGIT_SUMS),
    blocks: area_at(DIGIT_SUM_BLOCKS),
    columns: 1,
    count: own::DIGITS,
};

/// The steps of a build of a structure of `kind`: the first runs as one group, every other with
/// the counts of groups at [`left::STEPS`] and 16 bytes further for each, all with a barrier
/// between.
pub fn build_steps(kind: StructureKind) -> Vec<Shader> {
    let mut steps = alloc::vec![
        start(kind, false),
        write_leaves(kind),
        bound_blocks(),
        bound_all(),
        place_on_curve(),
    ];
    for pass in 0..PASSES {
        steps.extend([
            count_digits(pass),
            DIGIT_COUNTING.add_blocks(),
            DIGIT_COUNTING.add_all(|_, _| {}),
            DIGIT_COUNTING.spread(),
            sort_by_digit(pass),
        ]);
    }
    steps.extend([connect(kind), spread_bounds(kind)]);
    steps
}

/// The steps of an update, which takes [`given::SOURCE`] first where that is another structure
/// than the one written.
pub fn update_steps(kind: StructureKind) -> Vec<Shader> {
    alloc::vec![
        start(kind, true),
        super::copy::copy_body(),
        write_leaves(kind),
        spread_bounds(kind),
    ]
}

/// Leaves how many groups step `step` has.
pub(super) fn leave_groups(builder: &mut Builder, step: u32, groups: Value) {
    let one = builder.integer(1);
    steps::leave(builder, left::STEPS + step * 16, &[groups, one, one]);
}

fn start(kind: StructureKind, is_update: bool) -> Shader {
    once(|builder| {
        let leaves = number_leaves(builder);
        let destination = steps::address(builder, given::DESTINATION);
        let nodes = memory::node_count(builder, leaves);
        let zero = builder.integer(0);
        let has_some = builder.is_nonzero(leaves);
        let connected = builder.select(has_some, nodes, zero);
        let blocks = code::groups_for(builder, leaves, BLOCK);
        let digits = builder.imul_constant(blocks, DIGIT_VALUES);
        steps::leave(builder, own::LEAVES, &[leaves, connected, digits, blocks]);
        let after_header = code::after_known(builder, destination, header::BYTES);
        let first_leaf = code::element(builder, after_header, nodes, node::BYTES);
        steps::leave(builder, own::FIRST_LEAF, &[first_leaf]);
        let areas = match is_update {
            true => &AREAS[..AREAS_OF_UPDATE],
            false => &AREAS[..],
        };
        let mut next = steps::address(builder, given::SCRATCH);
        for (number, room) in areas.iter().enumerate() {
            steps::leave(builder, area_at(number), &[next]);
            let (count, each) = room.count(builder, leaves);
            let end = code::element(builder, next, count, each);
            let more = builder.constant(AREA_ALIGNMENT - 1, Width::W64);
            let units = builder.constant(!(AREA_ALIGNMENT - 1), Width::W64);
            let end = builder.iadd(end, more);
            next = builder.alu(Alu::And, &[end, units]);
        }
        let end = code::element(builder, first_leaf, leaves, kind.leaf_bytes());
        let size = builder.alu(Alu::ISub, &[end, destination]);
        let of_leaves = code::groups_for(builder, leaves, GROUP);
        if is_update {
            super::copy::size_body(builder, (given::SOURCE, given::DESTINATION), size);
            for step in [2, 3] {
                leave_groups(builder, step, of_leaves);
            }
            return;
        }
        write_header(builder, kind, destination, (leaves, size));
        write_empty_root(builder, destination);
        size_build(builder, [leaves, blocks, connected, digits]);
    })
}

/// Says of each geometry which leaf is its first, and how many there are.
fn number_leaves(builder: &mut Builder) -> Value {
    let zero = builder.integer(0);
    let geometries = steps::address(builder, given::GEOMETRIES);
    let count = steps::word(builder, given::GEOMETRY_COUNT);
    let leaves = Counter::new(builder, zero);
    code::for_each(builder, count, |builder, number| {
        let record = code::element(builder, geometries, number, geometry::BYTES);
        let first = leaves.get(builder);
        let place = code::after_known(builder, record, geometry::FIRST_LEAF);
        code::store(builder, place, &[first]);
        let place = code::after_known(builder, record, geometry::COUNT);
        let own = code::load_word(builder, place);
        let all = code::total(builder, first, own);
        leaves.set(builder, all);
    });
    let leaves = leaves.get(builder);
    let most = steps::word(builder, given::MOST_LEAVES);
    builder.alu(Alu::UMin, &[leaves, most])
}

/// A box that grows to whatever is put in it.
fn no_bounds(builder: &mut Builder) -> [Value; 6] {
    let [most, least] =
        [f64::INFINITY, f64::NEG_INFINITY].map(|number| builder.float(number, Width::W32));
    [most, most, most, least, least, least]
}

fn write_header(
    builder: &mut Builder,
    kind: StructureKind,
    structure: Value,
    (leaves, size): (Value, Value),
) {
    let zero = builder.integer(0);
    let number = builder.integer(u32::from(kind == StructureKind::Top));
    let handles = match kind {
        StructureKind::Bottom => zero,
        StructureKind::Top => leaves,
    };
    let serialised = code::after_known(builder, size, memory::SERIALISED_HEADER_BYTES);
    let serialised = code::element(builder, serialised, handles, 8);
    let [size_low, size_high] = code::halves(builder, size);
    let [serialised_low, serialised_high] = code::halves(builder, serialised);
    let words = [
        number,
        leaves,
        zero,
        zero,
        size_low,
        size_high,
        serialised_low,
        serialised_high,
        handles,
        zero,
    ];
    code::store(builder, structure, &words);
    let bounds = no_bounds(builder);
    let place = code::after_known(builder, structure, header::BOUNDS);
    code::store(builder, place, &bounds);
}

/// Writes a first node with nothing below it, in case it stays the only one.
fn write_empty_root(builder: &mut Builder, structure: Value) {
    let bounds = no_bounds(builder);
    let none = builder.integer(NONE);
    let root = code::after_known(builder, structure, header::BYTES);
    code::store(builder, root, &bounds);
    let second = code::after_known(builder, root, node::BOX_BYTES);
    code::store(builder, second, &bounds);
    let children = code::after_known(builder, root, node::CHILDREN);
    code::store(builder, children, &[none; 3]);
}

fn size_build(builder: &mut Builder, [leaves, blocks, nodes, digits]: [Value; 4]) {
    let one = builder.integer(1);
    let of_leaves = code::groups_for(builder, leaves, GROUP);
    let of_blocks = code::groups_for(builder, blocks, GROUP);
    let of_nodes = code::groups_for(builder, nodes, GROUP);
    let mut groups = alloc::vec![of_leaves, of_blocks, one, of_leaves];
    let of_sums = sums::groups_for(builder, digits);
    for _ in 0..PASSES {
        groups.push(of_blocks);
        groups.extend(of_sums);
        groups.push(of_blocks);
    }
    groups.extend([of_nodes, of_leaves]);
    for (step, groups) in (1..).zip(groups) {
        leave_groups(builder, step, groups);
    }
}

/// What a leaf is made of.
struct Primitive {
    /// The geometry's record, its number and its flags.
    record: Value,
    geometry: Value,
    /// Its number in the geometry.
    number: Value,
    /// Where the geometry's data starts.
    data: Value,
}

fn load_word_at(builder: &mut Builder, address: Value, at: u32) -> Value {
    let place = code::after_known(builder, address, at);
    code::load_word(builder, place)
}

fn load_address_at(builder: &mut Builder, address: Value, at: u32) -> Value {
    let place = code::after_known(builder, address, at);
    let halves = code::load(builder, place, 2);
    code::join(builder, halves[0], halves[1])
}

impl Primitive {
    /// Looks for the last geometry whose first leaf isn't after `leaf`.
    fn find(builder: &mut Builder, leaf: Value) -> Self {
        let records = steps::address(builder, given::GEOMETRIES);
        let count = steps::word(builder, given::GEOMETRY_COUNT);
        let zero = builder.integer(0);
        let from = Counter::new(builder, zero);
        let to = Counter::new(builder, count);
        code::repeat(builder, |builder| {
            let [low, high] = [from, to].map(|end| end.get(builder));
            let sum = builder.iadd(low, high);
            let middle = code::divide(builder, sum, 2);
            let record = code::element(builder, records, middle, geometry::BYTES);
            let first = load_word_at(builder, record, geometry::FIRST_LEAF);
            let is_later = code::less(builder, leaf, first);
            let low = builder.select(is_later, low, middle);
            let high = builder.select(is_later, middle, high);
            from.set(builder, low);
            to.set(builder, high);
            let next = builder.iadd_constant(low, 1);
            code::less(builder, next, high)
        });
        let own = from.get(builder);
        let record = code::element(builder, records, own, geometry::BYTES);
        let first = load_word_at(builder, record, geometry::FIRST_LEAF);
        let data = load_address_at(builder, record, geometry::DATA);
        Self {
            record,
            geometry: own,
            number: builder.alu(Alu::ISub, &[leaf, first]),
            data,
        }
    }

    fn word(&self, builder: &mut Builder, at: u32) -> Value {
        load_word_at(builder, self.record, at)
    }

    /// The word a leaf has about its geometry.
    fn geometry_word(&self, builder: &mut Builder, kind: u32) -> Value {
        let flags = self.word(builder, geometry::FLAGS);
        let opaque = builder.integer(geometry::IS_OPAQUE);
        let opaque = builder.alu(Alu::And, &[flags, opaque]);
        let up = builder.integer(leaf::IS_OPAQUE.trailing_zeros());
        let opaque = builder.alu(Alu::ShiftLeft, &[opaque, up]);
        let kind = builder.integer(kind);
        let word = builder.alu(Alu::Or, &[self.geometry, opaque]);
        builder.alu(Alu::Or, &[word, kind])
    }

    /// Where an element of the geometry's data is, after the bytes the build leaves out.
    fn element(&self, builder: &mut Builder, number: Value) -> Value {
        let before = self.word(builder, geometry::BYTES_BEFORE);
        let start = code::after(builder, self.data, before);
        self.stride_from(builder, start, number)
    }

    fn stride_from(&self, builder: &mut Builder, start: Value, number: Value) -> Value {
        let stride = self.word(builder, geometry::STRIDE);
        let [stride, number] = [stride, number].map(|word| code::wide(builder, word));
        let far = builder.alu(Alu::IMul, &[stride, number]);
        builder.iadd(start, far)
    }

    /// The corners of a triangle, where its geometry's matrix puts them.
    fn corners(&self, builder: &mut Builder) -> [[Value; 3]; 3] {
        let first = builder.imul_constant(self.number, 3);
        let index_bytes = self.word(builder, geometry::INDEX_BYTES);
        let before = self.word(builder, geometry::BYTES_BEFORE);
        let added = self.word(builder, geometry::FIRST_VERTEX);
        let has_indices = builder.is_nonzero(index_bytes);
        let zero = builder.integer(0);
        let vertices_before = builder.select(has_indices, zero, before);
        let vertices = code::after(builder, self.data, vertices_before);
        let numbers = [0, 1, 2].map(|corner| {
            let own = builder.iadd_constant(first, corner);
            Counter::new(builder, own)
        });
        code::when(builder, has_indices, |builder| {
            let indices = load_address_at(builder, self.record, geometry::INDICES);
            let indices = code::after(builder, indices, before);
            for width in [Width::W8, Width::W16, Width::W32] {
                let is_width = code::is_equal(builder, index_bytes, width.bytes());
                code::when(builder, is_width, |builder| {
                    for number in numbers {
                        let own = number.get(builder);
                        let place = code::element(builder, indices, own, width.bytes());
                        let index = load_index(builder, place, width);
                        number.set(builder, index);
                    }
                });
            }
        });
        let places = numbers.map(|number| {
            let number = number.get(builder);
            let number = builder.iadd(number, added);
            self.stride_from(builder, vertices, number)
        });
        let positions = self.positions(builder, places);
        let matrix = load_address_at(builder, self.record, geometry::TRANSFORM);
        let has_matrix = memory::is_address(builder, matrix);
        let offset = self.word(builder, geometry::TRANSFORM_OFFSET);
        let matrix = code::after(builder, matrix, offset);
        code::when(builder, has_matrix, |builder| {
            let matrix = memory::matrix(builder, matrix);
            for corner in positions {
                let own = corner.map(|axis| axis.get(builder));
                let moved = memory::transform(builder, &matrix, own, true);
                for (axis, moved) in corner.into_iter().zip(moved) {
                    axis.set(builder, moved);
                }
            }
        });
        positions.map(|corner| corner.map(|axis| axis.get(builder)))
    }

    /// The vertices at `places`, by the geometry's own format.
    fn positions(&self, builder: &mut Builder, places: [Value; 3]) -> [[Counter; 3]; 3] {
        let own_format = self.word(builder, geometry::FORMAT);
        let zero = builder.float(0.0, Width::W32);
        let positions = places.map(|_| [0; 3].map(|_: u32| Counter::new(builder, zero)));
        for format in VERTEX_FORMATS {
            let is_format = code::is_equal(builder, own_format, format as u32);
            code::when(builder, is_format, |builder| {
                for (place, corner) in places.into_iter().zip(positions) {
                    let position = format.position(builder, place);
                    for (axis, number) in corner.into_iter().zip(position) {
                        axis.set(builder, number);
                    }
                }
            });
        }
        positions
    }
}

fn load_index(builder: &mut Builder, address: Value, width: Width) -> Value {
    let read = Kind::Read {
        space: Space::Global,
        address,
        alignment: width.bytes(),
        access: Access::default(),
    };
    let index = builder.one(read, width);
    match width {
        Width::W32 => index,
        _ => builder.alu_to(Alu::UToU, &[index], Width::W32),
    }
}

/// A leaf and the box around it.
struct LeafWriter {
    address: Value,
    bounds: [Counter; 6],
}

impl LeafWriter {
    fn write(&self, builder: &mut Builder, words: &[Value]) {
        code::store(builder, self.address, words);
    }

    /// Takes a box around `places`, or none where one of them isn't a number.
    fn bound(&self, builder: &mut Builder, places: &[[Value; 3]]) {
        let mut bounds = no_bounds(builder);
        let mut is_known = builder.truth(true);
        for place in places {
            for axis in 0..3 {
                let own = place[axis];
                bounds[axis] = builder.alu(Alu::FMin, &[bounds[axis], own]);
                bounds[3 + axis] = builder.alu(Alu::FMax, &[bounds[3 + axis], own]);
            }
            let is_number = builder.alu(Alu::FEqual, &[place[0], place[0]]);
            is_known = code::both(builder, is_known, is_number);
        }
        code::when(builder, is_known, |builder| {
            for (own, bound) in self.bounds.iter().zip(bounds) {
                own.set(builder, bound);
            }
        });
    }
}

fn write_leaves(kind: StructureKind) -> Shader {
    for_all(own::LEAVES, |builder, number| {
        let first = steps::address(builder, own::FIRST_LEAF);
        let none = no_bounds(builder);
        let writer = LeafWriter {
            address: code::element(builder, first, number, kind.leaf_bytes()),
            bounds: none.map(|bound| Counter::new(builder, bound)),
        };
        let primitive = Primitive::find(builder, number);
        match kind {
            StructureKind::Bottom => {
                let format = primitive.word(builder, geometry::FORMAT);
                let is_box = code::is_equal(builder, format, geometry::BOXES);
                builder.begin_if(is_box);
                write_box(builder, &primitive, &writer);
                builder.begin_else();
                write_triangle(builder, &primitive, &writer);
                builder.end();
            }
            StructureKind::Top => write_instance(builder, &primitive, number, &writer),
        }
        let bounds = area(builder, LEAF_BOUNDS);
        let place = code::element(builder, bounds, number, node::BOX_BYTES);
        let own = writer.bounds.map(|bound| bound.get(builder));
        code::store(builder, place, &own);
        let visits = area(builder, VISITS);
        let place = code::element(builder, visits, number, 4);
        let zero = builder.integer(0);
        code::store(builder, place, &[zero]);
    })
}

fn write_box(builder: &mut Builder, primitive: &Primitive, writer: &LeafWriter) {
    let place = primitive.element(builder, primitive.number);
    let words = code::load(builder, place, 6);
    let corners = [0, 3].map(|first| [0, 1, 2].map(|axis: usize| words[first + axis]));
    writer.bound(builder, &corners);
    let zero = builder.integer(0);
    write_corners(
        builder,
        primitive,
        writer,
        ([corners[0], corners[1], [zero; 3]], leaf::IS_BOX),
    );
}

fn write_triangle(builder: &mut Builder, primitive: &Primitive, writer: &LeafWriter) {
    let corners = primitive.corners(builder);
    writer.bound(builder, &corners);
    write_corners(builder, primitive, writer, (corners, 0));
}

/// Writes all of a leaf but whose child it is.
fn write_corners(
    builder: &mut Builder,
    primitive: &Primitive,
    writer: &LeafWriter,
    ([a, b, c], kind): ([[Value; 3]; 3], u32),
) {
    let geometry = primitive.geometry_word(builder, kind);
    let words = [
        a[0],
        a[1],
        a[2],
        primitive.number,
        b[0],
        b[1],
        b[2],
        geometry,
        c[0],
        c[1],
        c[2],
    ];
    writer.write(builder, &words);
}

fn write_instance(
    builder: &mut Builder,
    primitive: &Primitive,
    number: Value,
    writer: &LeafWriter,
) {
    const RECORD_BYTES: u32 = 64;
    let format = primitive.word(builder, geometry::FORMAT);
    let is_indirect = code::is_equal(builder, format, geometry::INSTANCE_ADDRESSES);
    let before = primitive.word(builder, geometry::BYTES_BEFORE);
    let start = code::after(builder, primitive.data, before);
    let own = code::element(builder, start, primitive.number, RECORD_BYTES);
    let record = Counter::new(builder, own);
    code::when(builder, is_indirect, |builder| {
        let place = code::element(builder, start, primitive.number, 8);
        let address = load_address_at(builder, place, 0);
        record.set(builder, address);
    });
    let record = record.get(builder);
    let words = code::load(builder, record, 16);
    let matrix = [0, 4, 8].map(|row| [0, 1, 2, 3].map(|column: usize| words[row + column]));
    let inverse = inverted(builder, &matrix);
    let mut leaf_words: Vec<Value> = inverse.into_iter().flatten().collect();
    leaf_words.extend(&words[..14]);
    leaf_words.push(number);
    writer.write(builder, &leaf_words);
    let place = code::after_known(builder, writer.address, instance::STRUCTURE);
    code::store(builder, place, &words[14..16]);
    let structure = code::join(builder, words[14], words[15]);
    let is_there = memory::is_address(builder, structure);
    code::when(builder, is_there, |builder| {
        let place = code::after_known(builder, structure, header::BOUNDS);
        let bounds = code::load(builder, place, 6);
        let has_some = builder.alu(Alu::FLessEqual, &[bounds[0], bounds[3]]);
        code::when(builder, has_some, |builder| {
            let corners: Vec<[Value; 3]> = (0..8u32)
                .map(|corner| {
                    let corner = [0, 1, 2].map(|axis: usize| {
                        let is_far = corner >> axis & 1 != 0;
                        bounds[if is_far { 3 + axis } else { axis }]
                    });
                    memory::transform(builder, &matrix, corner, true)
                })
                .collect();
            writer.bound(builder, &corners);
        });
    });
}

/// The matrix that undoes `matrix`.
fn inverted(builder: &mut Builder, matrix: &[[Value; 4]; 3]) -> [[Value; 4]; 3] {
    let minor = |builder: &mut Builder, rows: [usize; 2], columns: [usize; 2]| {
        let one = builder.fmul(matrix[rows[0]][columns[0]], matrix[rows[1]][columns[1]]);
        let other = builder.fmul(matrix[rows[0]][columns[1]], matrix[rows[1]][columns[0]]);
        builder.fsub(one, other)
    };
    const OTHERS: [[usize; 2]; 3] = [[1, 2], [2, 0], [0, 1]];
    let adjoint = [0, 1, 2].map(|row: usize| {
        [0, 1, 2].map(|column: usize| minor(builder, OTHERS[column], OTHERS[row]))
    });
    let first = [matrix[0][0], matrix[1][0], matrix[2][0]];
    let whole = builder.dot(&first, &adjoint[0]);
    let one = builder.float(1.0, Width::W32);
    let scale = builder.alu(Alu::FDiv, &[one, whole]);
    adjoint.map(|row| {
        let row = row.map(|number| builder.fmul(number, scale));
        let moved = [matrix[0][3], matrix[1][3], matrix[2][3]];
        let moved = builder.dot(&row, &moved);
        let back = builder.alu(Alu::FNeg, &[moved]);
        [row[0], row[1], row[2], back]
    })
}

/// Puts the box at `address` into `bounds`.
fn add_bounds(builder: &mut Builder, bounds: &[Counter; 6], address: Value) {
    let own = code::load(builder, address, 6);
    for (corner, (bound, own)) in bounds.iter().zip(own).enumerate() {
        let before = bound.get(builder);
        let alu = if corner < 3 { Alu::FMin } else { Alu::FMax };
        let after = builder.alu(alu, &[before, own]);
        bound.set(builder, after);
    }
}

fn growing(builder: &mut Builder) -> [Counter; 6] {
    no_bounds(builder).map(|bound| Counter::new(builder, bound))
}

/// Runs `body` with each leaf number of the invocation's block.
fn for_block(builder: &mut Builder, block: Value, body: impl FnOnce(&mut Builder, Value)) {
    let leaves = steps::word(builder, own::LEAVES);
    let first = builder.imul_constant(block, BLOCK);
    let left = builder.alu(Alu::ISub, &[leaves, first]);
    let most = builder.integer(BLOCK);
    let left = builder.alu(Alu::UMin, &[left, most]);
    code::for_each(builder, left, |builder, index| {
        let number = builder.iadd(first, index);
        body(builder, number);
    });
}

fn bound_blocks() -> Shader {
    for_all(own::BLOCKS, |builder, block| {
        let bounds = growing(builder);
        let of_leaves = area(builder, LEAF_BOUNDS);
        for_block(builder, block, |builder, number| {
            let place = code::element(builder, of_leaves, number, node::BOX_BYTES);
            add_bounds(builder, &bounds, place);
        });
        let of_blocks = area(builder, BLOCK_BOUNDS);
        let place = code::element(builder, of_blocks, block, node::BOX_BYTES);
        let bounds = bounds.map(|bound| bound.get(builder));
        code::store(builder, place, &bounds);
    })
}

fn bound_all() -> Shader {
    once(|builder| {
        let bounds = growing(builder);
        let of_blocks = area(builder, BLOCK_BOUNDS);
        let blocks = steps::word(builder, own::BLOCKS);
        code::for_each(builder, blocks, |builder, block| {
            let place = code::element(builder, of_blocks, block, node::BOX_BYTES);
            add_bounds(builder, &bounds, place);
        });
        let bounds = bounds.map(|bound| bound.get(builder));
        steps::leave(builder, own::BOUNDS, &bounds);
    })
}

/// The bits of a number of ten bits with two zeros after each.
fn spread_bits(builder: &mut Builder, number: Value) -> Value {
    const STEPS: [(u32, u32); 4] = [
        (0x0001_0001, 0xFF00_00FF),
        (0x0000_0101, 0x0F00_F00F),
        (0x0000_0011, 0xC30C_30C3),
        (0x0000_0005, 0x4924_9249),
    ];
    STEPS.iter().fold(number, |number, &(times, kept)| {
        let copies = builder.imul_constant(number, times);
        let kept = builder.integer(kept);
        builder.alu(Alu::And, &[copies, kept])
    })
}

fn place_on_curve() -> Shader {
    for_all(own::LEAVES, |builder, number| {
        let of_leaves = area(builder, LEAF_BOUNDS);
        let place = code::element(builder, of_leaves, number, node::BOX_BYTES);
        let own_bounds = code::load(builder, place, 6);
        let steps_across = builder.float(f64::from((1u32 << AXIS_BITS) - 1), Width::W32);
        let zero = builder.float(0.0, Width::W32);
        let all = [0, 1, 2, 3, 4, 5].map(|corner| steps::word(builder, own::BOUNDS + corner * 4));
        let mut on_curve = builder.integer(0);
        for axis in 0..3 {
            let twice = builder.fadd(own_bounds[axis], own_bounds[3 + axis]);
            let half = builder.float(0.5, Width::W32);
            let middle = builder.fmul(twice, half);
            let far = builder.fsub(middle, all[axis]);
            let size = builder.fsub(all[3 + axis], all[axis]);
            let part = builder.alu(Alu::FDiv, &[far, size]);
            let part = builder.fmul(part, steps_across);
            let part = builder.fclamp(part, zero, steps_across);
            let part = builder.alu_to(Alu::FToU, &[part], Width::W32);
            let bits = spread_bits(builder, part);
            let up = builder.integer(2 - axis as u32);
            let bits = builder.alu(Alu::ShiftLeft, &[bits, up]);
            on_curve = builder.alu(Alu::Or, &[on_curve, bits]);
        }
        let keys = area(builder, KEYS);
        let place = code::element(builder, keys, number, 8);
        code::store(builder, place, &[on_curve, number]);
    })
}

fn digit(builder: &mut Builder, on_curve: Value, pass: u32) -> Value {
    let down = builder.integer(pass * DIGIT_BITS);
    let bits = builder.integer(DIGIT_BITS);
    builder.alu(Alu::ExtractUnsigned, &[on_curve, down, bits])
}

/// Where the count of a digit's value in a block is.
fn digit_place(builder: &mut Builder, start: Value, value: Value, block: Value) -> Value {
    let blocks = steps::word(builder, own::BLOCKS);
    let before = code::multiply(builder, value, blocks);
    let number = builder.iadd(before, block);
    code::element(builder, start, number, 4)
}

fn count_digits(pass: u32) -> Shader {
    for_all(own::BLOCKS, |builder, block| {
        let counts = builder.local(Width::W32, DIGIT_VALUES);
        let zero = builder.integer(0);
        let values = builder.integer(DIGIT_VALUES);
        code::for_each(builder, values, |builder, value| {
            builder.write_local(counts, value, zero);
        });
        let keys = area(builder, KEYS + pass as usize % 2);
        for_block(builder, block, |builder, number| {
            let place = code::element(builder, keys, number, 8);
            let on_curve = code::load_word(builder, place);
            let value = digit(builder, on_curve, pass);
            let before = builder.read_local(counts, value);
            let after = builder.iadd_constant(before, 1);
            builder.write_local(counts, value, after);
        });
        let start = area(builder, DIGIT_COUNTS);
        code::for_each(builder, values, |builder, value| {
            let count = builder.read_local(counts, value);
            let place = digit_place(builder, start, value, block);
            code::store(builder, place, &[count]);
        });
    })
}

fn sort_by_digit(pass: u32) -> Shader {
    for_all(own::BLOCKS, |builder, block| {
        let places = builder.local(Width::W32, DIGIT_VALUES);
        let values = builder.integer(DIGIT_VALUES);
        let start = area(builder, DIGIT_SUMS);
        code::for_each(builder, values, |builder, value| {
            let place = digit_place(builder, start, value, block);
            let first = code::load_word(builder, place);
            builder.write_local(places, value, first);
        });
        let from = area(builder, KEYS + pass as usize % 2);
        let to = area(builder, KEYS + (pass as usize + 1) % 2);
        for_block(builder, block, |builder, number| {
            let place = code::element(builder, from, number, 8);
            let key = code::load(builder, place, 2);
            let value = digit(builder, key[0], pass);
            let own = builder.read_local(places, value);
            let next = builder.iadd_constant(own, 1);
            builder.write_local(places, value, next);
            let place = code::element(builder, to, own, 8);
            code::store(builder, place, &key);
        });
    })
}

/// The sorted leaves, as a node looks for its own.
struct Curve {
    keys: Value,
    leaves: Value,
}

impl Curve {
    fn key(&self, builder: &mut Builder, place: Value) -> Vec<Value> {
        let place = code::element(builder, self.keys, place, 8);
        code::load(builder, place, 2)
    }

    /// How many bits from the highest on the leaves at two places have in common, their places
    /// counted after equal codes; minus one where `b` is no place.
    fn common(&self, builder: &mut Builder, a: Value, b: Value) -> Value {
        let is_place = code::less(builder, b, self.leaves);
        let none = builder.integer(u32::MAX);
        let common = Counter::new(builder, none);
        code::when(builder, is_place, |builder| {
            let [own, other] = [a, b].map(|place| self.key(builder, place)[0]);
            let differs = builder.alu(Alu::Xor, &[own, other]);
            let is_same = code::is_equal(builder, differs, 0);
            let by_place = builder.alu(Alu::Xor, &[a, b]);
            let bits = builder.select(is_same, by_place, differs);
            let highest = builder.alu_to(Alu::FindHighest, &[bits], Width::W32);
            let last = builder.integer(31);
            let same = builder.alu(Alu::ISub, &[last, highest]);
            let more = builder.iadd_constant(same, 32);
            let same = builder.select(is_same, more, same);
            common.set(builder, same);
        });
        common.get(builder)
    }

    /// The place `far` steps from `from` on along `direction`, one or minus one.
    fn along(builder: &mut Builder, from: Value, far: Value, direction: Value) -> Value {
        let far = code::multiply(builder, far, direction);
        builder.iadd(from, far)
    }

    /// The other end of the leaves below the node at `own`, and the last before they part.
    fn find(&self, builder: &mut Builder, own: Value) -> [Value; 2] {
        let one = builder.integer(1);
        let minus_one = builder.integer(u32::MAX);
        let zero = builder.integer(0);
        let after = builder.iadd(own, one);
        let before = builder.iadd(own, minus_one);
        let [ahead, behind] = [after, before].map(|other| self.common(builder, own, other));
        let is_ahead = builder.alu(Alu::SLess, &[behind, ahead]);
        let direction = builder.select(is_ahead, one, minus_one);
        let least = builder.select(is_ahead, behind, ahead);
        let two = builder.integer(2);
        let most = Counter::new(builder, two);
        code::repeat(builder, |builder| {
            let far = most.get(builder);
            let other = Self::along(builder, own, far, direction);
            let common = self.common(builder, own, other);
            let goes_on = builder.alu(Alu::SLess, &[least, common]);
            code::when(builder, goes_on, |builder| {
                let twice = builder.imul_constant(far, 2);
                most.set(builder, twice);
            });
            goes_on
        });
        let length = Counter::new(builder, zero);
        let most = most.get(builder);
        let half = code::divide(builder, most, 2);
        let step = Counter::new(builder, half);
        code::repeat(builder, |builder| {
            let by = step.get(builder);
            self.lengthen(builder, (own, direction), length, by, least);
            let half = code::divide(builder, by, 2);
            step.set(builder, half);
            builder.is_nonzero(half)
        });
        let far = length.get(builder);
        let end = Self::along(builder, own, far, direction);
        let of_all = self.common(builder, own, end);
        let split = Counter::new(builder, zero);
        let step = Counter::new(builder, far);
        code::repeat(builder, |builder| {
            let by = step.get(builder);
            let by = code::groups_for(builder, by, 2);
            step.set(builder, by);
            self.lengthen(builder, (own, direction), split, by, of_all);
            code::less(builder, one, by)
        });
        let split = split.get(builder);
        let split = Self::along(builder, own, split, direction);
        let back = builder.select(is_ahead, zero, minus_one);
        [end, builder.iadd(split, back)]
    }

    /// Adds `by` to `length` where the leaf that far has more than `least` in common.
    fn lengthen(
        &self,
        builder: &mut Builder,
        (own, direction): (Value, Value),
        length: Counter,
        by: Value,
        least: Value,
    ) {
        let before = length.get(builder);
        let far = builder.iadd(before, by);
        let other = Self::along(builder, own, far, direction);
        let common = self.common(builder, own, other);
        let is_more = builder.alu(Alu::SLess, &[least, common]);
        let far = builder.select(is_more, far, before);
        length.set(builder, far);
    }
}

fn node_address(builder: &mut Builder, number: Value) -> Value {
    let structure = steps::address(builder, given::DESTINATION);
    let first = code::after_known(builder, structure, header::BYTES);
    code::element(builder, first, number, node::BYTES)
}

/// Every node finds its children and tells them.
fn connect(kind: StructureKind) -> Shader {
    for_all(own::NODES, |builder, own_number| {
        let leaves = steps::word(builder, own::LEAVES);
        let curve = Curve {
            keys: area(builder, KEYS),
            leaves,
        };
        let is_only = code::is_equal(builder, leaves, 1);
        let address = node_address(builder, own_number);
        builder.begin_if(is_only);
        connect_leaf(builder, kind, &curve, (own_number, address, 0), own_number);
        builder.begin_else();
        let [end, split] = curve.find(builder, own_number);
        let least = builder.alu(Alu::UMin, &[own_number, end]);
        let most = builder.alu(Alu::UMax, &[own_number, end]);
        let after = builder.iadd_constant(split, 1);
        for (side, (place, last)) in (0..).zip([(split, least), (after, most)]) {
            let is_leaf = builder.alu(Alu::IEqual, &[place, last]);
            builder.begin_if(is_leaf);
            connect_leaf(builder, kind, &curve, (own_number, address, side), place);
            builder.begin_else();
            let units = builder.imul_constant(place, node::BYTES / UNIT);
            let child = builder.iadd_constant(units, ROOT);
            let slot = code::after_known(builder, address, node::CHILDREN + side * 4);
            code::store(builder, slot, &[child]);
            let child = node_address(builder, place);
            let parent = parent_word(builder, own_number, side);
            let slot = code::after_known(builder, child, node::PARENT);
            code::store(builder, slot, &[parent]);
            builder.end();
        }
        builder.end();
    })
}

/// Which child of which node something is.
fn parent_word(builder: &mut Builder, node: Value, side: u32) -> Value {
    let twice = builder.imul_constant(node, 2);
    builder.iadd_constant(twice, side)
}

/// Makes the leaf at `place` of the curve a child of node `node`, unless there is nothing in it.
fn connect_leaf(
    builder: &mut Builder,
    kind: StructureKind,
    curve: &Curve,
    (node, address, side): (Value, Value, u32),
    place: Value,
) {
    let leaf = curve.key(builder, place)[1];
    let structure = steps::address(builder, given::DESTINATION);
    let first = steps::address(builder, own::FIRST_LEAF);
    let leaf_address = code::element(builder, first, leaf, kind.leaf_bytes());
    let parent = parent_word(builder, node, side);
    let slot = code::after_known(builder, leaf_address, kind.parent_at());
    code::store(builder, slot, &[parent]);
    let far = builder.alu(Alu::ISub, &[leaf_address, structure]);
    let down = builder.integer(UNIT.trailing_zeros());
    let units = builder.alu(Alu::ShiftRight, &[far, down]);
    let units = builder.alu_to(Alu::Low, &[units], Width::W32);
    let flag = builder.integer(LEAF);
    let child = builder.alu(Alu::Or, &[units, flag]);
    let bounds = area(builder, LEAF_BOUNDS);
    let place = code::element(builder, bounds, leaf, node::BOX_BYTES);
    let bounds = code::load(builder, place, 6);
    let has_some = builder.alu(Alu::FLessEqual, &[bounds[0], bounds[3]]);
    let none = builder.integer(NONE);
    let child = builder.select(has_some, child, none);
    let slot = code::after_known(builder, address, node::CHILDREN + side * 4);
    code::store(builder, slot, &[child]);
}

const TREE_ACCESS: Access = Access {
    coherent: true,
    volatile: false,
    constant: false,
};

fn order_tree(builder: &mut Builder) {
    builder.effect(Kind::Barrier {
        execution: None,
        memory: Scope::Device,
        ordered: Ordered {
            buffers: true,
            ..Ordered::default()
        },
    });
}

fn write_bounds(builder: &mut Builder, address: Value, bounds: &[Value; 6]) {
    for (part, values) in bounds.chunks(3).enumerate() {
        let address = code::after_known(builder, address, part as u32 * 12);
        builder.effect(Kind::Write {
            space: Space::Global,
            address,
            values: crate::ir::Few::new(values),
            alignment: 4,
            access: TREE_ACCESS,
        });
    }
}

fn read_bounds(builder: &mut Builder, address: Value) -> Vec<Value> {
    let mut bounds = Vec::new();
    for part in 0..4 {
        let address = code::after_known(builder, address, part * 12);
        let read = Kind::Read {
            space: Space::Global,
            address,
            alignment: 4,
            access: TREE_ACCESS,
        };
        bounds.extend(builder.several(read, Width::W32, 3));
    }
    bounds
}

/// Every leaf hands its box up; whichever child of a node comes last goes on with both.
fn spread_bounds(kind: StructureKind) -> Shader {
    for_all(own::LEAVES, |builder, number| {
        let of_leaves = area(builder, LEAF_BOUNDS);
        let place = code::element(builder, of_leaves, number, node::BOX_BYTES);
        let own_bounds = code::load(builder, place, 6);
        let bounds =
            [0, 1, 2, 3, 4, 5].map(|corner: usize| Counter::new(builder, own_bounds[corner]));
        let first = steps::address(builder, own::FIRST_LEAF);
        let leaf = code::element(builder, first, number, kind.leaf_bytes());
        let parent = load_word_at(builder, leaf, kind.parent_at());
        let parent = Counter::new(builder, parent);
        let leaves = steps::word(builder, own::LEAVES);
        let visits = area(builder, VISITS);
        let one = builder.integer(1);
        let zero = builder.integer(0);
        let is_only = code::is_equal(builder, leaves, 1);
        let needed = builder.select(is_only, zero, one);
        let structure = steps::address(builder, given::DESTINATION);
        code::repeat(builder, |builder| {
            let of = parent.get(builder);
            let own = code::divide(builder, of, 2);
            let side = code::remainder(builder, of, 2);
            let address = node_address(builder, own);
            let slot = code::element(builder, address, side, node::BOX_BYTES);
            let now = bounds.map(|bound| bound.get(builder));
            write_bounds(builder, slot, &now);
            order_tree(builder);
            let place = code::element(builder, visits, own, 4);
            let before = builder.one(
                Kind::Atomic {
                    space: Space::Global,
                    operation: AtomicOperation::IAdd,
                    address: place,
                    value: one,
                    compare: None,
                },
                Width::W32,
            );
            let is_first = code::less(builder, before, needed);
            let is_last = builder.not(is_first);
            let goes_on = Counter::new(builder, zero);
            code::when(builder, is_last, |builder| {
                order_tree(builder);
                let boxes = read_bounds(builder, address);
                let around = [0, 1, 2, 3, 4, 5].map(|corner: usize| {
                    let alu = if corner < 3 { Alu::FMin } else { Alu::FMax };
                    builder.alu(alu, &[boxes[corner], boxes[6 + corner]])
                });
                for (bound, around) in bounds.iter().zip(around) {
                    bound.set(builder, around);
                }
                let above = load_word_at(builder, address, node::PARENT);
                parent.set(builder, above);
                let is_root = code::is_equal(builder, above, NONE);
                code::when(builder, is_root, |builder| {
                    let place = code::after_known(builder, structure, header::BOUNDS);
                    code::store(builder, place, &around);
                });
                let more = builder.select(is_root, zero, one);
                goes_on.set(builder, more);
            });
            let goes_on = goes_on.get(builder);
            builder.is_nonzero(goes_on)
        });
    })
}
