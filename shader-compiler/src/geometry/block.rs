//! The draw block: what the driver says about a draw, and what the steps of its geometry leave
//! for each other, in one piece of memory.

use crate::builder::Builder;
use crate::ir::{Access, Alu, Few, Kind, Space, Value, Width};
use crate::steps::sums::{self, Sums};
use crate::steps::{self, code};
pub(super) use crate::steps::{address, leave, word};

/// The descriptor table the driver binds the draw block as.
pub const DRAW_TABLE: u8 = steps::TABLE;

/// Where in the block the driver puts what it knows.
pub mod given {
    /// The block's own address, 64 bits.
    pub const SELF: u32 = crate::steps::SELF;
    /// Where free memory for the draw starts and ends, 64 bits each, multiples of 256. The last
    /// draw's buffer of indices starts there too.
    pub const HEAP: u32 = 8;
    pub const HEAP_END: u32 = 16;
    /// How many primitives of the same draw were in blocks before this one.
    pub const PRIMITIVES_BEFORE: u32 = 24;
    /// How many vertices, or indices, and instances are drawn: the first four words of any
    /// API's indirect draws in one order. For mesh shaders the three counts of groups.
    pub const VERTICES: u32 = 32;
    pub const INSTANCES: u32 = 36;
    /// The first vertex, or index.
    pub const FIRST: u32 = 40;
    /// What is added to each index.
    pub const BASE_VERTEX: u32 = 44;
    pub const FIRST_INSTANCE: u32 = 48;
    pub const DRAW_INDEX: u32 = 52;
    pub const VIEW_INDEX: u32 = 56;
    /// How many bytes an index has, or zero without indices.
    pub const INDEX_BYTES: u32 = 60;
    /// The address of the indices, 64 bits, and how many there are.
    pub const INDICES: u32 = 64;
    pub const INDEX_COUNT: u32 = 72;
    /// The index that starts a new strip.
    pub const RESTART: u32 = 76;
    /// The four outer and two inner levels of patches without a control shader.
    pub const LEVELS: u32 = 80;
    /// For each buffer of vertices its address, 64 bits, its bytes and a word left free.
    pub const VERTEX_BUFFERS: u32 = 112;
    pub const VERTEX_BUFFER_COUNT: u32 = 32;
    /// For each buffer that vertices are captured in: its address, 64 bits, its bytes, the byte
    /// to start at, and the address of a word that takes the byte after the last, or zero.
    pub const CAPTURE_BUFFERS: u32 = VERTEX_BUFFERS + VERTEX_BUFFER_COUNT * 16;
    pub const CAPTURE_BUFFER_BYTES: u32 = 24;
    /// For each stream the address of two numbers of 64 bits, or zero: how many primitives were
    /// written and how many there were.
    pub const COUNTED: u32 = CAPTURE_BUFFERS + 4 * CAPTURE_BUFFER_BYTES;
    /// Where what the driver gives ends.
    pub const END: u32 = COUNTED + 4 * 8;
}

/// Where the steps leave what is for the driver.
pub mod left {
    use super::given;

    /// One where the memory wasn't enough and the draw was left out.
    pub const IS_TOO_MUCH: u32 = given::END;
    /// How many bytes the draw would have taken, 64 bits.
    pub const NEEDED: u32 = given::END + 8;
    /// The arguments of the last draw: how many vertices or indices, one instance, the first
    /// index or a zero, and two zeros.
    pub const DRAW: u32 = given::END + 16;
    /// Where the memory still free starts, 64 bits.
    pub const HEAP_NEXT: u32 = DRAW + 24;
    /// The three counts of groups of each step, 16 bytes apart.
    pub const STEPS: u32 = DRAW + 32;
    pub const MOST_STEPS: u32 = 20;
    pub const END: u32 = STEPS + MOST_STEPS * 16;
}

/// Pieces of the draw's memory, by the place of their addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Area {
    /// What the vertex shader gave for each vertex.
    Vertices,
    /// Corners of primitives that are listed one by one.
    Corners,
    /// What the control shader gave for each patch.
    Patches,
    /// How many vertices and corners each patch is divided into, and the sums before each.
    PatchCounts,
    PatchSums,
    PatchBlocks,
    /// The places in patches of the vertices they are divided into.
    Places,
    /// What the evaluation shader gave for each of them.
    Evaluated,
    /// What the geometry shader gave, and in which order.
    Emitted,
    Indices,
    /// The primitives of the geometry shader one by one, how many each invocation has, and
    /// the sums before each.
    Captured,
    CaptureCounts,
    CaptureSums,
    CaptureBlocks,
    /// What task shaders hand on, how many groups each starts, and the sums before each.
    Payloads,
    TaskCounts,
    TaskSums,
    TaskBlocks,
    /// The vertices and the primitives of mesh shaders, and how many of them there are.
    MeshVertices,
    MeshPrimitives,
    MeshCounts,
}

const AREAS_AT: u32 = left::END;
const AREA_COUNT: u32 = 24;
const WORDS_AT: u32 = AREAS_AT + AREA_COUNT * 8;

/// What the boundaries of all areas may cost.
pub(super) const MOST_AREAS_BYTES: u64 = AREA_COUNT as u64 * 2 * 256;

/// Numbers the steps leave for each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Word {
    /// How many primitives an instance has.
    Primitives,
    /// How many patches there are in all.
    Patches,
    /// How many patches an instance has.
    PatchesOfInstance,
    /// How many vertices the patches are divided into.
    Evaluations,
    /// How often the geometry shader runs in all.
    Invocations,
    /// The most primitives of each stream that are captured.
    CaptureLimit(u8),
    /// How many groups of task shaders there are, and how many of mesh shaders.
    Tasks,
    MeshGroups,
}

/// How long the block is.
pub const DRAW_BLOCK_BYTES: u32 = WORDS_AT + 64;

impl Area {
    pub(super) const fn at(self) -> u32 {
        AREAS_AT + self as u32 * 8
    }
}

impl Word {
    pub(super) const fn at(self) -> u32 {
        let place = match self {
            Self::Primitives => 0,
            Self::Patches => 1,
            Self::PatchesOfInstance => 2,
            Self::Invocations => 3,
            Self::Tasks => 4,
            Self::MeshGroups => 5,
            Self::Evaluations => 6,
            Self::CaptureLimit(stream) => 8 + stream as u32,
        };
        WORDS_AT + place * 4
    }
}

pub(super) fn area(builder: &mut Builder, area: Area) -> Value {
    address(builder, area.at())
}

pub(super) fn number(builder: &mut Builder, name: Word) -> Value {
    word(builder, name.at())
}

pub(super) fn leave_number(builder: &mut Builder, name: Word, value: Value) {
    leave(builder, name.at(), &[value]);
}

/// Leaves how many groups step `step` has.
pub(super) fn leave_groups(builder: &mut Builder, step: u32, groups: [Value; 3]) {
    leave(builder, left::STEPS + step * 16, &groups);
}

/// Leaves the arguments of the last draw, whose indices start at `indices` if it has some.
pub(super) fn leave_draw(builder: &mut Builder, count: Value, indices: Option<Value>) {
    let zero = builder.integer(0);
    let one = builder.integer(1);
    let first = match indices {
        Some(indices) => {
            let start = address(builder, given::HEAP);
            let bytes = builder.alu(Alu::ISub, &[indices, start]);
            let by = builder.integer(2);
            let first = builder.alu(Alu::ShiftRight, &[bytes, by]);
            builder.alu_to(Alu::Low, &[first], Width::W32)
        }
        None => zero,
    };
    leave(builder, left::DRAW, &[count, one, first, zero, zero]);
}

/// Forgets what an earlier run of the same steps left.
pub(super) fn clear(builder: &mut Builder) {
    const AT_ONCE: u32 = 16;
    let own = address(builder, given::SELF);
    let start = code::after_known(builder, own, given::END);
    let count = builder.integer((left::END - given::END).div_ceil(AT_ONCE));
    let zero = builder.integer(0);
    code::for_each(builder, count, |builder, index| {
        let place = code::element(builder, start, index, AT_ONCE);
        code::store(builder, place, &[zero; 4]);
    });
}

/// Hands out the draw's memory. Only one step does so at a time, with one invocation.
pub(super) struct Heap {
    next: code::Counter,
}

impl Heap {
    /// Starts with all of the memory.
    pub(super) fn start(builder: &mut Builder) -> Self {
        Self::from(builder, given::HEAP)
    }

    /// Goes on where the step before stopped.
    pub(super) fn open(builder: &mut Builder) -> Self {
        Self::from(builder, left::HEAP_NEXT)
    }

    fn from(builder: &mut Builder, at: u32) -> Self {
        let next = address(builder, at);
        Self {
            next: code::Counter::new(builder, next),
        }
    }

    /// `count` elements of `bytes` bytes for `area`; where it starts.
    pub(super) fn give(
        &self,
        builder: &mut Builder,
        area: Area,
        count: Value,
        bytes: u32,
    ) -> Value {
        const UNIT: u64 = 256;
        let start = self.next.get(builder);
        leave(builder, area.at(), &[start]);
        let end = code::element(builder, start, count, bytes);
        let more = builder.constant(UNIT - 1, Width::W64);
        let units = builder.constant(!(UNIT - 1), Width::W64);
        let end = builder.iadd(end, more);
        let end = builder.alu(Alu::And, &[end, units]);
        self.next.set(builder, end);
        start
    }

    /// Notes how much was given; where it was too much, no step after this one and no draw has
    /// anything to do.
    pub(super) fn close(self, builder: &mut Builder, steps: core::ops::Range<u32>) {
        let end = self.next.get(builder);
        let limit = address(builder, given::HEAP_END);
        let start = address(builder, given::HEAP);
        let taken = builder.alu(Alu::ISub, &[end, start]);
        leave(builder, left::NEEDED, &[taken]);
        leave(builder, left::HEAP_NEXT, &[end]);
        let is_too_much = builder.alu(Alu::ULess, &[limit, end]);
        code::when(builder, is_too_much, |builder| {
            let zero = builder.integer(0);
            let one = builder.integer(1);
            leave(builder, left::IS_TOO_MUCH, &[one]);
            for step in steps {
                leave_groups(builder, step, [zero; 3]);
            }
            leave_draw(builder, zero, None);
        });
    }
}

/// Gives memory for `count` counts of `sums`, their sums and the `areas` of all three, and says
/// how large the steps from `step` on are.
pub(super) fn size_sums(
    builder: &mut Builder,
    heap: &Heap,
    (sums, areas): (&Sums, [Area; 3]),
    step: u32,
    count: Value,
) {
    let blocks = sums::blocks_for(builder, count);
    for (area, count) in areas.into_iter().zip([count, count, blocks]) {
        heap.give(builder, area, count, sums.bytes());
    }
    let one = builder.integer(1);
    let groups = sums::groups_for(builder, count);
    for (step, groups) in (step..).zip(groups) {
        leave_groups(builder, step, [groups, one, one]);
    }
}

/// The sums of counts in the first of `areas`, whose blocks are in the last.
pub(super) const fn sums_of(areas: [Area; 3], columns: u32, count: Word) -> Sums {
    Sums {
        counts: areas[0].at(),
        sums: areas[1].at(),
        blocks: areas[2].at(),
        columns,
        count: count.at(),
    }
}

/// Adds `amount`, a word, to the number of 64 bits at `address`.
pub(super) fn count_further(builder: &mut Builder, address: Value, amount: Value) {
    let [low, high] = code::load(builder, address, 2)[..] else {
        return;
    };
    let before = code::join(builder, low, high);
    let amount = code::wide(builder, amount);
    let after = builder.iadd(before, amount);
    builder.effect(Kind::Write {
        space: Space::Global,
        address,
        values: Few::new(&[after]),
        alignment: 4,
        access: Access::default(),
    });
}
