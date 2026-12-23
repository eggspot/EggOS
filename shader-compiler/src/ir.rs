//! The one form every shader language is turned into (#240): scalar values in SSA, control flow
//! as a tree of regions, resources named by table. A value has a width and no type; the
//! operation says whether its bits are a float or an integer, as on the hardware.
//!
//! A value is used only in the region that defines it, after its definition, and in the regions
//! nested there. What leaves a region goes through the results of its [`Kind::If`],
//! [`Kind::Block`] or [`Kind::Loop`], what a loop carries through its parameters. Every region
//! ends with one terminator: [`Kind::Yield`], [`Kind::Branch`], [`Kind::Return`] or
//! [`Kind::Unreachable`].

use alloc::boxed::Box;
use alloc::vec::Vec;

/// A scalar computed once, by its place in [`Shader::widths`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Value(pub u32);

impl Value {
    /// Its place in [`Shader::widths`].
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// How many bits a value has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Width {
    /// True (1) or false (0).
    Bool,
    /// Eight bits.
    W8,
    /// Sixteen bits: a half float or a short integer.
    W16,
    /// Thirty-two bits.
    W32,
    /// Sixty-four bits: a double, a long integer or an address.
    W64,
}

impl Width {
    /// The bits a value of this width has.
    pub const fn bits(self) -> u32 {
        match self {
            Width::Bool => 1,
            Width::W8 => 8,
            Width::W16 => 16,
            Width::W32 => 32,
            Width::W64 => 64,
        }
    }

    /// The bytes it takes in memory; a truth value takes four, as every graphics API stores it.
    pub const fn bytes(self) -> u32 {
        match self {
            Width::Bool => 4,
            _ => self.bits() / 8,
        }
    }

    /// The bits of a value of this width, all set.
    pub const fn mask(self) -> u64 {
        u64::MAX >> (64 - self.bits())
    }

    /// The width of `bits` bits.
    pub const fn from_bits(bits: u32) -> Option<Self> {
        match bits {
            1 => Some(Width::Bool),
            8 => Some(Width::W8),
            16 => Some(Width::W16),
            32 => Some(Width::W32),
            64 => Some(Width::W64),
            _ => None,
        }
    }
}

/// Up to four values, such as a texture's coordinates or what one store writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Few {
    items: [Value; 4],
    count: u8,
}

impl Few {
    /// No value.
    pub const EMPTY: Self = Self {
        items: [Value(0); 4],
        count: 0,
    };

    /// The first four of `values`.
    pub fn new(values: &[Value]) -> Self {
        let mut few = Self::EMPTY;
        for &value in values.iter().take(4) {
            few.push(value);
        }
        few
    }

    /// Adds `value`.
    ///
    /// # Panics
    /// With four values already.
    pub fn push(&mut self, value: Value) {
        self.items[usize::from(self.count)] = value;
        self.count += 1;
    }

    /// The values.
    pub fn as_slice(&self) -> &[Value] {
        &self.items[..usize::from(self.count)]
    }

    /// The values, to change them.
    pub fn as_mut_slice(&mut self) -> &mut [Value] {
        &mut self.items[..usize::from(self.count)]
    }
}

/// Values numbered one after another: what one operation defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Results {
    pub first: Value,
    pub count: u32,
}

impl Results {
    /// Nothing.
    pub const NONE: Self = Self {
        first: Value(0),
        count: 0,
    };

    /// The values, in order.
    pub fn iter(self) -> impl DoubleEndedIterator<Item = Value> + ExactSizeIterator + Clone {
        (0..self.count).map(move |index| Value(self.first.0 + index))
    }

    /// The value at `index`.
    pub fn get(self, index: u32) -> Option<Value> {
        (index < self.count).then(|| Value(self.first.0 + index))
    }
}

/// The part of the pipeline a shader is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Stage {
    Vertex,
    TessellationControl,
    TessellationEvaluation,
    Geometry,
    Fragment,
    Compute,
    Task,
    Mesh,
    RayGeneration,
    Intersection,
    AnyHit,
    ClosestHit,
    Miss,
    Callable,
}

/// Where a value passed between stages, or to the fixed-function hardware, goes. Slots below
/// [`slot::FIRST_BUILT_IN`] are the program's own, numbered as its language numbers them.
pub type Slot = u16;

/// The slots with a fixed meaning.
pub mod slot {
    use super::Slot;

    /// The first slot that isn't the program's own.
    pub const FIRST_BUILT_IN: Slot = 64;
    /// The clip-space position, four components.
    pub const POSITION: Slot = 64;
    /// The size of a point.
    pub const POINT_SIZE: Slot = 65;
    /// Clip distances 0 to 3; the next slot has 4 to 7.
    pub const CLIP_DISTANCE: Slot = 66;
    /// Cull distances 0 to 3; the next slot has 4 to 7.
    pub const CULL_DISTANCE: Slot = 68;
    /// The layer drawn to.
    pub const LAYER: Slot = 70;
    /// The viewport used.
    pub const VIEWPORT: Slot = 71;
    /// The primitive's number.
    pub const PRIMITIVE_ID: Slot = 72;
    /// The variable shading rate asked for.
    pub const SHADING_RATE: Slot = 73;
    /// The outer tessellation levels, four components.
    pub const TESS_LEVEL_OUTER: Slot = 74;
    /// The inner tessellation levels, two components.
    pub const TESS_LEVEL_INNER: Slot = 75;
    /// A fragment's depth.
    pub const FRAGMENT_DEPTH: Slot = 76;
    /// The samples a fragment covers, as it says itself.
    pub const SAMPLE_MASK: Slot = 77;
    /// A fragment's stencil value.
    pub const FRAGMENT_STENCIL: Slot = 78;
    /// A mesh shader's vertex numbers of one primitive.
    pub const PRIMITIVE_INDICES: Slot = 79;
    /// Whether a mesh shader's primitive is dropped.
    pub const CULL_PRIMITIVE: Slot = 80;
    /// The colour blended with a fragment's first colour as its second source.
    pub const SECOND_COLOUR: Slot = 81;
    /// The first slot of values that belong to a whole patch.
    pub const FIRST_PATCH: Slot = 128;
}

/// How a fragment's input is computed from its primitive's vertices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Interpolation {
    /// Corrected for perspective.
    #[default]
    Smooth,
    /// Straight across the screen.
    Linear,
    /// The provoking vertex's value.
    Flat,
    /// Each vertex's value, read by number.
    PerVertex,
}

/// Where in the pixel a fragment's input is taken, unless the read says so itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Sampling {
    #[default]
    Centre,
    Centroid,
    Sample,
}

/// One slot a shader reads or writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Varying {
    pub slot: Slot,
    /// The components used, a bit each.
    pub components: u8,
    /// How many slots from this one on an index reaches.
    pub slots: u16,
    pub width: Width,
    pub interpolation: Interpolation,
    pub sampling: Sampling,
    /// Whether its integers are signed, for the formats the hardware converts.
    pub signed: bool,
    /// Whether its bits are a float.
    pub float: bool,
    /// Whether it belongs to a mesh shader's primitive and not to its vertices.
    pub per_primitive: bool,
}

impl Varying {
    /// `components` of `slot`, 32-bit floats interpolated the usual way.
    pub const fn float(slot: Slot, components: u8) -> Self {
        Self {
            slot,
            components,
            slots: 1,
            width: Width::W32,
            interpolation: Interpolation::Smooth,
            sampling: Sampling::Centre,
            signed: false,
            float: true,
            per_primitive: false,
        }
    }
}

/// A value the pipeline gives a shader, a scalar at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SystemValue {
    /// The vertex's number, with the draw's first vertex or base vertex added.
    VertexIndex,
    /// The instance's number, with the draw's first instance added.
    InstanceIndex,
    /// The draw's first vertex or base vertex.
    BaseVertex,
    /// The draw's first instance.
    BaseInstance,
    /// The draw's number in an indirect call.
    DrawIndex,
    /// The view drawn, with several at once.
    ViewIndex,
    /// The layer of the attachments a fragment is drawn to, whatever chose it.
    AttachmentLayer,
    /// The primitive's number.
    PrimitiveId,
    /// The invocation's number in a tessellation control or geometry shader.
    InvocationId,
    /// How many vertices the patch has.
    PatchVertices,
    /// The place in the patch, components 0 to 2.
    TessCoordinate(u8),
    /// The fragment's place in the window: x, y, depth and 1/w.
    FragmentCoordinate(u8),
    /// The place in the point drawn, components 0 and 1.
    PointCoordinate(u8),
    /// Whether the primitive faces the viewer.
    FrontFacing,
    /// The number of the sample shaded.
    SampleId,
    /// The sample's place in the pixel, components 0 and 1.
    SamplePosition(u8),
    /// The samples covered on entry.
    SampleMaskIn,
    /// Whether the invocation only helps with derivatives.
    HelperInvocation,
    /// The weights of the primitive's vertices, corrected for perspective.
    Barycentric(u8),
    /// The weights of the primitive's vertices, straight across the screen.
    BarycentricLinear(u8),
    /// The shading rate in force.
    ShadingRate,
    /// The invocation's place in its workgroup, components 0 to 2.
    LocalInvocationId(u8),
    /// The same as one number.
    LocalInvocationIndex,
    /// The workgroup's place, components 0 to 2.
    WorkgroupId(u8),
    /// How many workgroups the dispatch has, components 0 to 2.
    WorkgroupCount(u8),
    /// The invocation's number in its subgroup.
    SubgroupInvocation,
    /// How many invocations a subgroup has.
    SubgroupSize,
    /// The subgroup's number in the workgroup.
    SubgroupId,
    /// How many subgroups the workgroup has.
    SubgroupCount,
    /// Ray tracing: the ray's launch place, components 0 to 2.
    LaunchId(u8),
    /// Ray tracing: the size of the launch, components 0 to 2.
    LaunchSize(u8),
    /// Ray tracing: a component of what is known about the shader's ray and its hit.
    Ray(HitProperty, u8),
    /// Ray tracing: the address of the shader's own data after its handle, two 32-bit halves.
    ShaderRecord(u8),
}

/// A resource an operation reads or writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resource {
    /// As the program names it: a set (or register space), a binding and a place in its array.
    Binding {
        class: BindingClass,
        set: u32,
        binding: u32,
        index: Option<Value>,
        /// Whether the place may differ between invocations run together.
        divergent: bool,
    },
    /// After [`crate::passes::layout`]: a byte offset into a bound descriptor table.
    Table {
        class: BindingClass,
        table: u8,
        offset: Value,
        divergent: bool,
    },
    /// An acceleration structure by its 64-bit address.
    At(Value),
}

/// What a binding holds, because Direct3D numbers each kind on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BindingClass {
    /// Constants the shader only reads: a uniform or constant buffer.
    Uniform,
    /// What the shader only reads: a sampled image or a read-only buffer.
    Sampled,
    /// What the shader reads and writes: a storage image or buffer.
    Storage,
    /// The hidden counter of the storage buffer with the same number: four bytes.
    Counter,
    Sampler,
    AccelerationStructure,
}

/// The memory an address is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Space {
    /// The GPU's whole address space, with 64-bit addresses.
    Global,
    /// A buffer resource, with a 32-bit byte offset; reads past its end give zero.
    Buffer(Resource),
    /// A bound descriptor table, by byte offset.
    Table(u8),
    /// The workgroup's memory.
    Shared,
    /// The invocation's own memory.
    Scratch,
    /// The constants set with a command, by byte offset.
    PushConstant,
    /// The bytes the shader brings itself, by offset; reads past their end give zero.
    Constants,
    /// What a task shader hands to its mesh shaders.
    TaskPayload,
    /// What the shader that sent a ray, or called this one, handed on.
    RayPayload,
    /// What an intersection shader says about its hit.
    HitAttribute,
}

/// How a memory access behaves beside others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Access {
    /// Seen by other invocations at once.
    pub coherent: bool,
    /// Neither merged, moved nor dropped.
    pub volatile: bool,
    /// The memory doesn't change while the shader runs, so equal reads give equal values.
    pub constant: bool,
}

/// What an arithmetic operation computes; `a`, `b` and `c` are its arguments in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Alu {
    /// `b` when `a` is true, else `c`.
    Select,

    FAdd,
    FMul,
    /// `a * b`, but zero when either is zero, whatever the other is.
    FMulZero,
    /// `a / b`; a backend may be off in the last places.
    FDiv,
    /// `a * b + c`, rounded once.
    Fma,
    FNeg,
    FAbs,
    /// `a` kept between 0 and 1; not a number gives 0.
    FSaturate,
    /// The smaller; the number when one is not a number.
    FMin,
    FMax,
    FFloor,
    FCeil,
    FTruncate,
    FRoundEven,
    FFraction,
    FSqrt,
    FInverseSqrt,
    FReciprocal,
    FExp2,
    FLog2,
    /// `a` in radians.
    FSin,
    FCos,
    /// `a * 2^b`, `b` a 32-bit integer.
    FLoadExponent,
    /// `a`'s significand, between 0.5 and 1.
    FSignificand,
    /// `a`'s exponent for [`Alu::FSignificand`], a 32-bit integer.
    FExponent,
    FLess,
    FLessEqual,
    FEqual,
    /// True too when one is not a number.
    FNotEqual,

    IAdd,
    ISub,
    IMul,
    /// The upper half of the product of two unsigned integers.
    UMulHigh,
    /// The upper half of the product of two signed integers.
    SMulHigh,
    /// Division by zero gives all ones.
    UDiv,
    SDiv,
    /// The remainder of a division by zero is all ones.
    URem,
    /// With the sign of `a`.
    SRem,
    INeg,
    And,
    Or,
    Xor,
    Not,
    /// The shift is taken modulo the width.
    ShiftLeft,
    ShiftRight,
    ShiftRightSigned,
    UMin,
    UMax,
    SMin,
    SMax,
    ULess,
    SLess,
    IEqual,
    INotEqual,
    /// How many bits are set, as 32 bits.
    BitCount,
    BitReverse,
    /// The lowest set bit's place, or all ones, as 32 bits.
    FindLowest,
    /// The highest set bit's place, or all ones, as 32 bits.
    FindHighest,
    /// The highest bit that differs from the sign, or all ones, as 32 bits.
    FindHighestSigned,
    /// `c` bits of `a` from bit `b` on, the rest zero.
    ExtractUnsigned,
    /// The same with the sign kept.
    ExtractSigned,

    /// A float of another width.
    FToF,
    /// Towards zero, kept in range; not a number gives 0.
    FToS,
    FToU,
    SToF,
    UToF,
    /// An integer of another width: cut, or filled with zeros.
    UToU,
    /// An integer of another width: cut, or filled with its sign.
    SToS,
    /// A value of twice the width, `a` its lower half and `b` its upper.
    Join,
    /// The lower half of `a`.
    Low,
    /// The upper half of `a`.
    High,
}

impl Alu {
    /// How many arguments it takes.
    pub const fn arity(self) -> usize {
        match self {
            Alu::Select | Alu::Fma | Alu::ExtractUnsigned | Alu::ExtractSigned => 3,
            Alu::FNeg
            | Alu::FAbs
            | Alu::FSaturate
            | Alu::FFloor
            | Alu::FCeil
            | Alu::FTruncate
            | Alu::FRoundEven
            | Alu::FFraction
            | Alu::FSqrt
            | Alu::FInverseSqrt
            | Alu::FReciprocal
            | Alu::FExp2
            | Alu::FLog2
            | Alu::FSin
            | Alu::FCos
            | Alu::FSignificand
            | Alu::FExponent
            | Alu::INeg
            | Alu::Not
            | Alu::BitCount
            | Alu::BitReverse
            | Alu::FindLowest
            | Alu::FindHighest
            | Alu::FindHighestSigned
            | Alu::FToF
            | Alu::FToS
            | Alu::FToU
            | Alu::SToF
            | Alu::UToF
            | Alu::UToU
            | Alu::SToS
            | Alu::Low
            | Alu::High => 1,
            _ => 2,
        }
    }

    /// Whether `a` and `b` may change places.
    pub const fn is_commutative(self) -> bool {
        matches!(
            self,
            Alu::FAdd
                | Alu::FMul
                | Alu::FMulZero
                | Alu::FMin
                | Alu::FMax
                | Alu::FEqual
                | Alu::FNotEqual
                | Alu::IAdd
                | Alu::IMul
                | Alu::UMulHigh
                | Alu::SMulHigh
                | Alu::And
                | Alu::Or
                | Alu::Xor
                | Alu::UMin
                | Alu::UMax
                | Alu::SMin
                | Alu::SMax
                | Alu::IEqual
                | Alu::INotEqual
        )
    }

    /// Whether it works on floats, conversions aside.
    pub const fn is_float(self) -> bool {
        matches!(
            self,
            Alu::FAdd
                | Alu::FMul
                | Alu::FMulZero
                | Alu::FDiv
                | Alu::Fma
                | Alu::FNeg
                | Alu::FAbs
                | Alu::FSaturate
                | Alu::FMin
                | Alu::FMax
                | Alu::FFloor
                | Alu::FCeil
                | Alu::FTruncate
                | Alu::FRoundEven
                | Alu::FFraction
                | Alu::FSqrt
                | Alu::FInverseSqrt
                | Alu::FReciprocal
                | Alu::FExp2
                | Alu::FLog2
                | Alu::FSin
                | Alu::FCos
                | Alu::FLoadExponent
                | Alu::FSignificand
                | Alu::FExponent
                | Alu::FLess
                | Alu::FLessEqual
                | Alu::FEqual
                | Alu::FNotEqual
        )
    }

    /// Whether its result is a truth value whatever it compares.
    pub const fn is_comparison(self) -> bool {
        matches!(
            self,
            Alu::FLess
                | Alu::FLessEqual
                | Alu::FEqual
                | Alu::FNotEqual
                | Alu::ULess
                | Alu::SLess
                | Alu::IEqual
                | Alu::INotEqual
        )
    }
}

/// The shape of an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Dimension {
    One,
    Two,
    Three,
    Cube,
    /// Texels in a buffer, read by number.
    Buffer,
}

/// What an image's texels are in a shader, whatever their format is in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Number {
    #[default]
    Float,
    Signed,
    Unsigned,
}

impl Number {
    /// The number a type with these properties holds.
    pub const fn new(is_float: bool, is_signed: bool) -> Self {
        match (is_float, is_signed) {
            (true, _) => Number::Float,
            (false, true) => Number::Signed,
            (false, false) => Number::Unsigned,
        }
    }
}

/// An image as an operation sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageShape {
    pub dimension: Dimension,
    pub arrayed: bool,
    pub multisampled: bool,
}

impl ImageShape {
    /// How many coordinates name a texel, the layer included.
    pub const fn coordinates(self) -> usize {
        let place = match self.dimension {
            Dimension::One | Dimension::Buffer => 1,
            Dimension::Two => 2,
            Dimension::Three | Dimension::Cube => 3,
        };
        place + self.arrayed as usize
    }

    /// How many coordinates name a texel of a storage image, where a cube's faces and layers are
    /// counted together.
    pub const fn texel_coordinates(self) -> usize {
        match self.dimension {
            Dimension::Cube => 3,
            _ => self.coordinates(),
        }
    }

    /// How many coordinates an offset or a derivative has.
    pub const fn offsets(self) -> usize {
        match self.dimension {
            Dimension::One | Dimension::Buffer => 1,
            Dimension::Two => 2,
            Dimension::Three | Dimension::Cube => 3,
        }
    }
}

/// How a sample chooses its mipmap level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    /// From the coordinates of the neighbouring invocations.
    Implicit,
    /// The same, with this much added.
    Bias(Value),
    /// This one.
    Explicit(Value),
    /// From these derivatives, across x and then y.
    Gradient(Few, Few),
    /// The first level.
    Base,
}

/// What a sampled image is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SampleKind {
    /// Filtered texels.
    Filter,
    /// One component of the four texels a filter would use.
    Gather(u8),
    /// One texel by its place, unfiltered; [`Level::Explicit`] is an integer then.
    Fetch,
    /// The level a filter would use: as chosen, then before clamping. The place has no layer.
    QueryLevel,
}

/// A read of a sampled image.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Sample {
    pub kind: SampleKind,
    pub image: Resource,
    pub sampler: Option<Resource>,
    pub shape: ImageShape,
    pub number: Number,
    /// The place, then the layer; floats, but integers for [`SampleKind::Fetch`].
    pub coordinates: Few,
    pub level: Level,
    /// What to compare each texel with, for a shadow map.
    pub compare: Option<Value>,
    /// Whole texels added to the place.
    pub offset: Few,
    /// The sample of a multisampled image.
    pub sample: Option<Value>,
    /// The finest level allowed.
    pub least_level: Option<Value>,
    /// Whether a last result says that every texel was there.
    pub residency: bool,
}

/// What an atomic operation leaves in memory; it returns what was there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AtomicOperation {
    IAdd,
    UMin,
    UMax,
    SMin,
    SMax,
    And,
    Or,
    Xor,
    Exchange,
    /// The new value when the old one equals the compared one.
    CompareExchange,
    FAdd,
    FMin,
    FMax,
    /// Read only.
    Load,
    /// Written only.
    Store,
}

impl AtomicOperation {
    /// The arithmetic on the old value and the given one that makes the new value.
    pub const fn alu(self) -> Option<Alu> {
        Some(match self {
            AtomicOperation::IAdd => Alu::IAdd,
            AtomicOperation::UMin => Alu::UMin,
            AtomicOperation::UMax => Alu::UMax,
            AtomicOperation::SMin => Alu::SMin,
            AtomicOperation::SMax => Alu::SMax,
            AtomicOperation::And => Alu::And,
            AtomicOperation::Or => Alu::Or,
            AtomicOperation::Xor => Alu::Xor,
            AtomicOperation::FAdd => Alu::FAdd,
            AtomicOperation::FMin => Alu::FMin,
            AtomicOperation::FMax => Alu::FMax,
            AtomicOperation::Exchange
            | AtomicOperation::CompareExchange
            | AtomicOperation::Load
            | AtomicOperation::Store => return None,
        })
    }
}

/// The format a storage image is read and written in, when the shader says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TexelFormat {
    pub components: u8,
    /// Bits of each component; 10, 11 and 2 name the packed formats by their first.
    pub bits: u8,
    pub kind: TexelKind,
}

/// How a texel's bits are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TexelKind {
    Float,
    UnsignedNormalised,
    SignedNormalised,
    Unsigned,
    Signed,
}

/// An access to a storage image or a texel buffer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageAccess {
    pub image: Resource,
    pub shape: ImageShape,
    pub number: Number,
    pub format: Option<TexelFormat>,
    pub coordinates: Few,
    pub sample: Option<Value>,
    pub access: Access,
}

/// What an image is asked about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageQuery {
    /// The size of a level, then the layers.
    Size,
    Levels,
    Samples,
}

/// How far a barrier or a subgroup's partner may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    Invocation,
    Subgroup,
    Workgroup,
    QueueFamily,
    Device,
}

/// Which memory a barrier orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Ordered {
    pub buffers: bool,
    pub images: bool,
    pub shared: bool,
    pub outputs: bool,
}

/// What invocations run together compute from each other's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubgroupOperation {
    /// One chosen invocation, true for it alone; takes nothing.
    Elect,
    /// Whether the argument is true for all.
    All,
    /// Whether the argument is true for any.
    Any,
    /// Whether the argument is the same for all.
    AllEqual,
    /// The first active invocation's argument.
    BroadcastFirst,
    /// The argument of the invocation the index names.
    Read,
    /// A bit for each invocation whose argument is true, 32 to a result.
    Ballot,
    /// The arguments of all, combined.
    Reduce(Combine),
    /// The arguments up to this one, combined.
    InclusiveScan(Combine),
    /// The arguments before this one, combined.
    ExclusiveScan(Combine),
    /// The arguments of the quad's other pixels: across, down and both.
    QuadSwapHorizontal,
    QuadSwapVertical,
    QuadSwapDiagonal,
    /// The argument of the quad's pixel the index names.
    QuadRead,
}

/// How a subgroup combines values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Combine {
    IAdd,
    FAdd,
    IMul,
    FMul,
    UMin,
    SMin,
    FMin,
    UMax,
    SMax,
    FMax,
    And,
    Or,
    Xor,
}

/// Across which way of the screen a derivative is, and from which pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Derivative {
    pub vertical: bool,
    /// From this pixel's own row or column, not one for the whole quad.
    pub fine: bool,
}

/// Where a fragment's input is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputPlace {
    /// As its [`Varying`] says.
    Declared,
    Centroid,
    Sample(Value),
    /// This far from the pixel's centre, across and down.
    Offset(Value, Value),
}

/// A traversal of an acceleration structure asked for from any stage.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RayQuery {
    /// Starts query `query`: the origin, least distance, direction and greatest distance.
    Start {
        query: Value,
        structure: Resource,
        flags: Value,
        mask: Value,
        ray: Box<[Value; 8]>,
    },
    /// Goes on to the next candidate; true while there is one.
    Proceed {
        query: Value,
    },
    /// Takes the triangle candidate as the closest hit.
    ConfirmTriangle {
        query: Value,
    },
    /// Reports a hit at a distance on the candidate box.
    GenerateIntersection {
        query: Value,
        distance: Value,
    },
    Terminate {
        query: Value,
    },
    /// A property of the candidate or the committed hit, a component a result.
    Property {
        query: Value,
        committed: bool,
        property: HitProperty,
    },
}

/// A ray sent into an acceleration structure from a ray tracing pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TraceRay {
    pub structure: Resource,
    pub flags: Value,
    pub mask: Value,
    /// Added to the place of a hit's shaders in their table, and what each geometry adds.
    pub table_offset: Value,
    pub table_stride: Value,
    /// The place of the shader run when nothing is hit.
    pub miss: Value,
    /// The origin, least distance, direction and greatest distance.
    pub ray: [Value; 8],
    /// Where in [`Space::Scratch`] the payload is, and its size.
    pub payload: Value,
    pub payload_bytes: u32,
}

/// What is known about a ray's hit. In a ray query [`HitProperty::Kind`] is 0 for a triangle
/// candidate and 1 for a box, and for the committed hit 0 for none, 1 for a triangle and 2 for
/// one a shader reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HitProperty {
    Kind,
    Distance,
    InstanceCustomIndex,
    InstanceId,
    ShaderTableOffset,
    GeometryIndex,
    PrimitiveIndex,
    Barycentrics,
    FrontFace,
    CandidateOpaque,
    ObjectRayDirection,
    ObjectRayOrigin,
    ObjectToWorld,
    WorldToObject,
    WorldRayDirection,
    WorldRayOrigin,
    LeastDistance,
    Flags,
}

/// Names a [`Kind::Block`] or a [`Kind::Loop`] for the branches inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Label(pub u32);

/// Names one of the shader's [`Shader::locals`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Local(pub u32);

/// An operation of one GPU that the form has no word for, which its back end writes and reads.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Own {
    /// The back end's number for it, and one for the back end to use.
    pub number: u16,
    pub detail: u32,
    pub arguments: Vec<Value>,
    /// Whether it does more than give its results.
    pub is_effect: bool,
    /// Whether its results may differ between invocations whatever it is given.
    pub differs: bool,
    /// Whether its results are the same for all that run together whatever it is given.
    pub is_shared: bool,
}

/// What an operation does.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Kind {
    /// These bits, cut to the result's width.
    Constant(u64),
    /// Any bits at all.
    Undefined,
    /// Arithmetic; an exact one may not be reordered, contracted or approximated.
    Alu {
        alu: Alu,
        arguments: Few,
        exact: bool,
    },
    /// Consecutive components of an input slot, one a result.
    ReadInput {
        slot: Slot,
        component: u8,
        /// Slots added to `slot`.
        index: Option<Value>,
        /// The vertex, for the inputs of a patch or a primitive.
        vertex: Option<Value>,
        place: InputPlace,
    },
    /// Consecutive components of an output slot read back, one a result.
    ReadOutput {
        slot: Slot,
        component: u8,
        index: Option<Value>,
        vertex: Option<Value>,
    },
    WriteOutput {
        slot: Slot,
        component: u8,
        index: Option<Value>,
        vertex: Option<Value>,
        values: Few,
    },
    System(SystemValue),
    /// The element at an index of a local array.
    ReadLocal {
        local: Local,
        index: Value,
    },
    WriteLocal {
        local: Local,
        index: Value,
        value: Value,
    },
    /// Consecutive values from memory, one a result.
    Read {
        space: Space,
        address: Value,
        /// The address is a multiple of this many bytes.
        alignment: u32,
        access: Access,
    },
    Write {
        space: Space,
        address: Value,
        values: Few,
        alignment: u32,
        access: Access,
    },
    Atomic {
        space: Space,
        operation: AtomicOperation,
        address: Value,
        value: Value,
        /// For [`AtomicOperation::CompareExchange`].
        compare: Option<Value>,
    },
    /// The size of a buffer resource in bytes.
    BufferSize(Resource),
    Sample(Box<Sample>),
    /// A texel's components.
    ReadImage(Box<ImageAccess>),
    WriteImage(Box<ImageAccess>, Few),
    AtomicImage {
        image: Box<ImageAccess>,
        operation: AtomicOperation,
        value: Value,
        compare: Option<Value>,
    },
    QueryImage {
        image: Resource,
        shape: ImageShape,
        query: ImageQuery,
        level: Option<Value>,
    },
    Derivative(Derivative, Value),
    /// The fragment writes nothing from here on, but goes on for its neighbours' derivatives.
    Demote(Option<Value>),
    /// Waits for the others in `execution` when there is one, and orders memory for `memory`.
    Barrier {
        execution: Option<Scope>,
        memory: Scope,
        ordered: Ordered,
    },
    Subgroup {
        operation: SubgroupOperation,
        value: Option<Value>,
        index: Option<Value>,
        /// Combine in groups of this many, not the whole subgroup.
        cluster: u32,
    },
    /// Starts, or ends, the part fragments at the same place run one after another in the order
    /// of their primitives.
    OrderedPart {
        is_start: bool,
    },
    /// A geometry shader's vertex is complete.
    EmitVertex {
        stream: u8,
    },
    EndPrimitive {
        stream: u8,
    },
    /// How many vertices and primitives a mesh shader makes.
    SetMeshOutputs {
        vertices: Value,
        primitives: Value,
    },
    /// Starts this many mesh shader workgroups from a task shader and ends it.
    EmitMeshTasks(Few),
    /// The number of the tick the GPU is at, two 32-bit halves.
    ShaderClock,
    RayQuery(Box<RayQuery>),
    TraceRay(Box<TraceRay>),
    /// Runs the callable shader at `shader` of its table with the data at `data` in
    /// [`Space::Scratch`].
    CallShader {
        shader: Value,
        data: Value,
        bytes: u32,
    },
    /// Reports a hit from an intersection shader; whether it was taken.
    ReportHit {
        distance: Value,
        kind: Value,
    },
    /// The candidate isn't a hit, or it is and the ray goes no further; a return follows.
    EndAnyHit {
        is_hit: bool,
    },

    /// What only one GPU has, written by its own back end.
    Own(Box<Own>),

    /// Runs one region or the other; its results are what that one yields.
    If {
        condition: Value,
        then: Region,
        otherwise: Region,
    },
    /// Runs its region once; a branch to it leaves it with its results.
    Block {
        label: Label,
        body: Region,
    },
    /// Runs its region again for each branch to it; yielding leaves it.
    Loop {
        label: Label,
        initial: Vec<Value>,
        parameters: Results,
        body: Region,
    },

    /// Ends the region with the results of the operation around it.
    Yield(Vec<Value>),
    /// Ends the region by leaving a block or going round a loop, with its values.
    Branch {
        label: Label,
        values: Vec<Value>,
    },
    /// Ends the shader's invocation.
    Return,
    /// Never reached.
    Unreachable,
}

macro_rules! resource_operands {
    ($name:ident $(, $exclusive:tt)?) => {
        fn $name(&$($exclusive)? self, visit: &mut impl FnMut(&$($exclusive)? Value)) {
            match self {
                Resource::Binding { index: Some(index), .. } => visit(index),
                Resource::Binding { index: None, .. } => {}
                Resource::Table { offset, .. } => visit(offset),
                Resource::At(address) => visit(address),
            }
        }
    };
}

impl Resource {
    resource_operands!(operands);
    resource_operands!(operands_mut, mut);
}

macro_rules! kind_operands {
    ($name:ident, $few:ident, $resource:ident $(, $exclusive:tt)?) => {
        /// Calls `visit` with each value the operation itself uses, in order; the operations of
        /// the regions inside it are not visited.
        pub fn $name(&$($exclusive)? self, visit: &mut impl FnMut(&$($exclusive)? Value)) {
            match self {
                Kind::Constant(_)
                | Kind::Undefined
                | Kind::System(_)
                | Kind::Barrier { .. }
                | Kind::OrderedPart { .. }
                | Kind::EmitVertex { .. }
                | Kind::EndPrimitive { .. }
                | Kind::ShaderClock
                | Kind::EndAnyHit { .. }
                | Kind::Block { .. }
                | Kind::Return
                | Kind::Unreachable => {}
                Kind::Alu { arguments, .. } => {
                    for value in arguments.$few() {
                        visit(value);
                    }
                }
                Kind::ReadInput { index, vertex, place, .. } => {
                    for value in [index, vertex].into_iter().flatten() {
                        visit(value);
                    }
                    match place {
                        InputPlace::Declared | InputPlace::Centroid => {}
                        InputPlace::Sample(sample) => visit(sample),
                        InputPlace::Offset(x, y) => {
                            visit(x);
                            visit(y);
                        }
                    }
                }
                Kind::ReadOutput { index, vertex, .. } => {
                    for value in [index, vertex].into_iter().flatten() {
                        visit(value);
                    }
                }
                Kind::WriteOutput { index, vertex, values, .. } => {
                    for value in [index, vertex].into_iter().flatten() {
                        visit(value);
                    }
                    for value in values.$few() {
                        visit(value);
                    }
                }
                Kind::ReadLocal { index, .. } => visit(index),
                Kind::WriteLocal { index, value, .. } => {
                    visit(index);
                    visit(value);
                }
                Kind::Read { space, address, .. } => {
                    if let Space::Buffer(resource) = space {
                        resource.$resource(visit);
                    }
                    visit(address);
                }
                Kind::Write { space, address, values, .. } => {
                    if let Space::Buffer(resource) = space {
                        resource.$resource(visit);
                    }
                    visit(address);
                    for value in values.$few() {
                        visit(value);
                    }
                }
                Kind::Atomic { space, address, value, compare, .. } => {
                    if let Space::Buffer(resource) = space {
                        resource.$resource(visit);
                    }
                    visit(address);
                    visit(value);
                    if let Some(compare) = compare {
                        visit(compare);
                    }
                }
                Kind::BufferSize(resource) => resource.$resource(visit),
                Kind::Sample(sample) => {
                    let Sample {
                        image,
                        sampler,
                        coordinates,
                        level,
                        compare,
                        offset,
                        sample,
                        least_level,
                        ..
                    } = &$($exclusive)? **sample;
                    image.$resource(visit);
                    if let Some(sampler) = sampler {
                        sampler.$resource(visit);
                    }
                    for value in coordinates.$few() {
                        visit(value);
                    }
                    match level {
                        Level::Implicit | Level::Base => {}
                        Level::Bias(level) | Level::Explicit(level) => visit(level),
                        Level::Gradient(across, down) => {
                            for value in across.$few() {
                                visit(value);
                            }
                            for value in down.$few() {
                                visit(value);
                            }
                        }
                    }
                    for value in offset.$few() {
                        visit(value);
                    }
                    for value in [compare, sample, least_level].into_iter().flatten() {
                        visit(value);
                    }
                }
                Kind::ReadImage(access) => access.$name(visit),
                Kind::WriteImage(access, values) => {
                    access.$name(visit);
                    for value in values.$few() {
                        visit(value);
                    }
                }
                Kind::AtomicImage { image, value, compare, .. } => {
                    image.$name(visit);
                    visit(value);
                    if let Some(compare) = compare {
                        visit(compare);
                    }
                }
                Kind::QueryImage { image, level, .. } => {
                    image.$resource(visit);
                    if let Some(level) = level {
                        visit(level);
                    }
                }
                Kind::Derivative(_, value) => visit(value),
                Kind::Demote(condition) => {
                    if let Some(condition) = condition {
                        visit(condition);
                    }
                }
                Kind::Subgroup { value, index, .. } => {
                    for value in [value, index].into_iter().flatten() {
                        visit(value);
                    }
                }
                Kind::SetMeshOutputs { vertices, primitives } => {
                    visit(vertices);
                    visit(primitives);
                }
                Kind::EmitMeshTasks(counts) => {
                    for value in counts.$few() {
                        visit(value);
                    }
                }
                Kind::RayQuery(query) => match &$($exclusive)? **query {
                    RayQuery::Start { query, structure, flags, mask, ray } => {
                        structure.$resource(visit);
                        visit(query);
                        visit(flags);
                        visit(mask);
                        for value in &$($exclusive)? **ray {
                            visit(value);
                        }
                    }
                    RayQuery::GenerateIntersection { query, distance } => {
                        visit(query);
                        visit(distance);
                    }
                    RayQuery::Proceed { query }
                    | RayQuery::ConfirmTriangle { query }
                    | RayQuery::Terminate { query }
                    | RayQuery::Property { query, .. } => visit(query),
                },
                Kind::TraceRay(trace) => {
                    let TraceRay {
                        structure,
                        flags,
                        mask,
                        table_offset,
                        table_stride,
                        miss,
                        ray,
                        payload,
                        ..
                    } = &$($exclusive)? **trace;
                    structure.$resource(visit);
                    for value in [flags, mask, table_offset, table_stride, miss, payload] {
                        visit(value);
                    }
                    for value in ray {
                        visit(value);
                    }
                }
                Kind::CallShader { shader, data, .. } => {
                    visit(shader);
                    visit(data);
                }
                Kind::ReportHit { distance, kind } => {
                    visit(distance);
                    visit(kind);
                }
                Kind::Own(own) => {
                    for value in &$($exclusive)? own.arguments {
                        visit(value);
                    }
                }
                Kind::If { condition, .. } => visit(condition),
                Kind::Loop { initial, .. } => {
                    for value in initial {
                        visit(value);
                    }
                }
                Kind::Yield(values) | Kind::Branch { values, .. } => {
                    for value in values {
                        visit(value);
                    }
                }
            }
        }
    };
}

macro_rules! image_operands {
    ($name:ident, $few:ident, $resource:ident $(, $exclusive:tt)?) => {
        fn $name(&$($exclusive)? self, visit: &mut impl FnMut(&$($exclusive)? Value)) {
            self.image.$resource(visit);
            for value in self.coordinates.$few() {
                visit(value);
            }
            if let Some(sample) = &$($exclusive)? self.sample {
                visit(sample);
            }
        }
    };
}

impl ImageAccess {
    image_operands!(operands, as_slice, operands);
    image_operands!(operands_mut, as_mut_slice, operands_mut, mut);
}

impl Kind {
    kind_operands!(operands, as_slice, operands);
    kind_operands!(operands_mut, as_mut_slice, operands_mut, mut);

    /// Calls `visit` with each resource the operation names.
    pub fn resources(&self, visit: &mut impl FnMut(&Resource)) {
        match self {
            Kind::Read { space, .. } | Kind::Write { space, .. } | Kind::Atomic { space, .. } => {
                if let Space::Buffer(resource) = space {
                    visit(resource);
                }
            }
            Kind::BufferSize(resource)
            | Kind::QueryImage {
                image: resource, ..
            } => visit(resource),
            Kind::Sample(sample) => {
                visit(&sample.image);
                if let Some(sampler) = &sample.sampler {
                    visit(sampler);
                }
            }
            Kind::ReadImage(access)
            | Kind::WriteImage(access, _)
            | Kind::AtomicImage { image: access, .. } => visit(&access.image),
            Kind::RayQuery(query) => {
                if let RayQuery::Start { structure, .. } = &**query {
                    visit(structure);
                }
            }
            Kind::TraceRay(trace) => visit(&trace.structure),
            _ => {}
        }
    }

    /// Arithmetic that may be approximated.
    pub fn alu(alu: Alu, arguments: &[Value]) -> Self {
        Kind::Alu {
            alu,
            arguments: Few::new(arguments),
            exact: false,
        }
    }

    /// Whether it ends a region.
    pub const fn is_terminator(&self) -> bool {
        matches!(
            self,
            Kind::Yield(_) | Kind::Branch { .. } | Kind::Return | Kind::Unreachable
        )
    }

    /// Whether equal arguments always give equal results and nothing else happens.
    pub const fn is_pure(&self) -> bool {
        match self {
            Kind::Constant(_)
            | Kind::Undefined
            | Kind::Alu { .. }
            | Kind::ReadInput { .. }
            | Kind::BufferSize(_)
            | Kind::QueryImage { .. }
            | Kind::Derivative(..)
            | Kind::Sample(_) => true,
            Kind::System(value) => !matches!(value, SystemValue::HelperInvocation),
            Kind::Read { space, access, .. } => {
                matches!(
                    space,
                    Space::PushConstant | Space::Constants | Space::Table(_)
                ) || access.constant && !access.volatile
            }
            _ => false,
        }
    }

    /// Whether it may be dropped when nobody uses its results.
    pub const fn is_removable(&self) -> bool {
        match self {
            Kind::Read { access, .. } => !access.volatile,
            Kind::ReadImage(image) => !image.access.volatile,
            Kind::ReadOutput { .. }
            | Kind::ReadLocal { .. }
            | Kind::System(_)
            | Kind::Subgroup { .. }
            | Kind::ShaderClock => true,
            Kind::Own(own) => !own.is_effect,
            _ => self.is_pure(),
        }
    }

    /// Whether the neighbouring invocations' values reach it, so it can't move under a
    /// condition of its own.
    pub fn is_convergent(&self) -> bool {
        match self {
            Kind::Derivative(..) | Kind::Subgroup { .. } | Kind::Barrier { .. } | Kind::Own(_) => {
                true
            }
            Kind::Sample(sample) => {
                matches!(sample.level, Level::Implicit | Level::Bias(_))
                    && sample.kind != SampleKind::Fetch
            }
            _ => false,
        }
    }

    /// The regions inside it, in order.
    pub fn regions(&self) -> impl Iterator<Item = &Region> {
        let (first, second) = match self {
            Kind::If {
                then, otherwise, ..
            } => (Some(then), Some(otherwise)),
            Kind::Block { body, .. } | Kind::Loop { body, .. } => (Some(body), None),
            _ => (None, None),
        };
        first.into_iter().chain(second)
    }

    /// The regions inside it, in order, to change them.
    pub fn regions_mut(&mut self) -> impl Iterator<Item = &mut Region> {
        let (first, second) = match self {
            Kind::If {
                then, otherwise, ..
            } => (Some(then), Some(otherwise)),
            Kind::Block { body, .. } | Kind::Loop { body, .. } => (Some(body), None),
            _ => (None, None),
        };
        first.into_iter().chain(second)
    }
}

/// One step of a shader and the values it defines.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Operation {
    pub results: Results,
    pub kind: Kind,
}

impl Operation {
    /// An operation that defines nothing.
    pub const fn effect(kind: Kind) -> Self {
        Self {
            results: Results::NONE,
            kind,
        }
    }
}

/// Operations run one after another, the last one a terminator.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Region {
    pub operations: Vec<Operation>,
}

impl Region {
    /// Calls `visit` with every operation of the region and of the regions inside it, outer ones
    /// first.
    pub fn for_each(&self, visit: &mut impl FnMut(&Operation)) {
        for operation in &self.operations {
            visit(operation);
            for region in operation.kind.regions() {
                region.for_each(visit);
            }
        }
    }

    /// The same, to change them.
    pub fn for_each_mut(&mut self, visit: &mut impl FnMut(&mut Operation)) {
        for operation in &mut self.operations {
            visit(operation);
            for region in operation.kind.regions_mut() {
                region.for_each_mut(visit);
            }
        }
    }

    /// Its terminator.
    pub fn end(&self) -> Option<&Kind> {
        self.operations
            .last()
            .map(|operation| &operation.kind)
            .filter(|kind| kind.is_terminator())
    }

    /// Whether running it to its end goes on after the operation around it.
    pub fn falls_through(&self) -> bool {
        matches!(self.end(), Some(Kind::Yield(_)))
    }
}

/// An array each invocation has for itself, indexed while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalArray {
    pub width: Width,
    pub length: u32,
}

/// The primitives a stage takes or makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Topology {
    Points,
    Lines,
    LineStrip,
    LinesAdjacency,
    Triangles,
    TriangleStrip,
    TrianglesAdjacency,
    Quads,
    Isolines,
}

/// How a tessellated edge is divided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Spacing {
    #[default]
    Equal,
    FractionalOdd,
    FractionalEven,
}

/// What a fragment shader promises about the depth it writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DepthPromise {
    #[default]
    Any,
    Greater,
    Less,
    Unchanged,
}

/// Components of an output that also go to a buffer, for every vertex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Capture {
    pub slot: Slot,
    pub component: u8,
    pub components: u8,
    /// Which of the four capture buffers, and where in each vertex's bytes.
    pub buffer: u8,
    pub offset: u32,
    /// The geometry shader's stream it is taken from.
    pub stream: u8,
}

/// Which invocations of a workgroup are a quad, for derivatives in a compute shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Quads {
    /// The language doesn't say, so [`Execution::quads`] goes by the workgroup's size.
    #[default]
    Unsaid,
    /// Two by two in the first two axes.
    Square,
    /// Four in a row of the invocations' numbers.
    Row,
}

/// How a shader is run, as far as its own code says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Execution {
    pub workgroup: [u32; 3],
    /// The primitives a geometry shader, a tessellator or a mesh shader works on.
    pub input: Topology,
    pub output: Topology,
    /// The vertices of an output patch, or the most a geometry or mesh shader makes.
    pub vertices: u32,
    /// The most primitives a mesh shader makes.
    pub primitives: u32,
    /// How often a geometry shader runs for a primitive.
    pub invocations: u32,
    pub spacing: Spacing,
    pub clockwise: bool,
    pub point_mode: bool,
    /// Depth and stencil are tested before the shader runs.
    pub early_tests: bool,
    pub depth: DepthPromise,
    /// Each sample is shaded on its own.
    pub per_sample: bool,
    /// The subgroup size asked for, 0 for any.
    pub subgroup_size: u32,
    /// Fragments of overlapping primitives run their ordered part in order.
    pub ordered_fragments: bool,
    pub quads: Quads,
}

impl Execution {
    /// Which invocations of a workgroup are a quad: by Direct3D's rule when nothing said it.
    pub const fn quads(&self) -> Quads {
        match (self.quads, self.workgroup) {
            (Quads::Unsaid, [across, down, _]) if across % 2 == 0 && down % 2 == 0 => Quads::Square,
            (Quads::Unsaid, _) => Quads::Row,
            (said, _) => said,
        }
    }
}

impl Default for Execution {
    fn default() -> Self {
        Self {
            workgroup: [1; 3],
            input: Topology::Triangles,
            output: Topology::Triangles,
            vertices: 0,
            primitives: 0,
            invocations: 1,
            spacing: Spacing::Equal,
            clockwise: false,
            point_mode: false,
            early_tests: false,
            depth: DepthPromise::Any,
            per_sample: false,
            subgroup_size: 0,
            ordered_fragments: false,
            quads: Quads::Unsaid,
        }
    }
}

/// How tiny floats are treated and whether not-a-number survives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FloatRules {
    /// 32-bit floats too small for a normal one stay as they are; otherwise either way.
    pub keep_small_32: bool,
    /// 16- and 64-bit ones stay as they are.
    pub keep_small_others: bool,
    /// 32-bit floats too small for a normal one become zero.
    pub flush_small_32: bool,
    /// Signed zeros, infinities and not-a-number are kept as computed.
    pub keep_special: bool,
}

/// A shader.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Shader {
    pub stage: Stage,
    pub execution: Execution,
    pub floats: FloatRules,
    /// The width of each value.
    pub widths: Vec<Width>,
    pub locals: Vec<LocalArray>,
    pub inputs: Vec<Varying>,
    pub outputs: Vec<Varying>,
    pub captures: Vec<Capture>,
    /// The bytes a vertex takes in each capture buffer.
    pub capture_strides: [u32; 4],
    /// Bytes of workgroup memory.
    pub shared_bytes: u32,
    /// Bytes of an invocation's scratch memory.
    pub scratch_bytes: u32,
    /// Bytes a task shader hands on, or a ray's payload.
    pub payload_bytes: u32,
    /// How many ray queries an invocation has.
    pub ray_queries: u32,
    /// The bytes of [`Space::Constants`].
    pub constant_data: Vec<u8>,
    /// The next [`Label`] not used yet.
    pub next_label: u32,
    pub body: Region,
}

impl Shader {
    /// A shader of `stage` that does nothing yet.
    pub fn new(stage: Stage) -> Self {
        Self {
            stage,
            execution: Execution::default(),
            floats: FloatRules::default(),
            widths: Vec::new(),
            locals: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            captures: Vec::new(),
            capture_strides: [0; 4],
            shared_bytes: 0,
            scratch_bytes: 0,
            payload_bytes: 0,
            ray_queries: 0,
            constant_data: Vec::new(),
            next_label: 0,
            body: Region::default(),
        }
    }

    /// The width of `value`.
    pub fn width(&self, value: Value) -> Width {
        self.widths[value.index()]
    }

    /// New values of these widths, numbered one after another.
    pub fn define(&mut self, widths: impl IntoIterator<Item = Width>) -> Results {
        let first = self.widths.len();
        self.widths.extend(widths);
        Results {
            first: Value(number(first)),
            count: number(self.widths.len() - first),
        }
    }

    /// A label no block has yet.
    pub fn label(&mut self) -> Label {
        let label = Label(self.next_label);
        self.next_label += 1;
        label
    }

    /// Which values are constants, and their bits.
    pub fn constants(&self) -> Vec<Option<u64>> {
        let mut constants = alloc::vec![None; self.widths.len()];
        self.body.for_each(&mut |operation| {
            if let Kind::Constant(bits) = operation.kind {
                let value = operation.results.first;
                constants[value.index()] = Some(bits & self.width(value).mask());
            }
        });
        constants
    }
}

/// `count` as a value's number.
///
/// # Panics
/// Past four billion values, which no shader the front ends accept reaches.
pub(crate) fn number(count: usize) -> u32 {
    u32::try_from(count).expect("a shader has fewer than four billion values")
}
