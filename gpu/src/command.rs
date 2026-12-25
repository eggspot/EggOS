//! What a program tells a GPU to do. A list of these is written on any thread without a system
//! call; the driver turns it into the GPU's own words once it is finished and sees all of it.

use crate::bits::bits;
use crate::driver::{ComputePipeline, RenderPipeline};
use crate::format::Format;
use crate::image::{Aspect, Filter, Float, Image, ImageView};
use crate::pipeline::{Cull, DepthBias, Fill};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_shader_compiler::geometry::Assembly;

/// The pipelines a table or push constants are for: each has its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindPoint {
    Drawing,
    Compute,
    Rays,
}

/// Bytes in memory, by the GPU's address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Range {
    pub address: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexKind {
    Eight,
    Sixteen,
    ThirtyTwo,
}

impl IndexKind {
    pub const fn bytes(self) -> u32 {
        match self {
            IndexKind::Eight => 1,
            IndexKind::Sixteen => 2,
            IndexKind::ThirtyTwo => 4,
        }
    }
}

/// What becomes of a target's texels before drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LoadTarget {
    Keep,
    /// Red, green, blue and alpha as a shader writes them; a depth and a stencil are the first
    /// and the second.
    Clear([u32; 4]),
    /// They may be anything.
    Forget,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    pub view: ImageView,
    pub load: LoadTarget,
    /// Whether what was drawn is needed later.
    pub is_kept: bool,
    /// Where the samples go as one texel each, once drawing ends, and how.
    pub resolve: Option<(ImageView, Resolve)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resolve {
    Average,
    First,
    Least,
    Most,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rectangle {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// The targets of the draws that follow.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendering {
    pub area: Rectangle,
    pub layers: u32,
    /// The views drawn at once, a bit each, or none. A driver sees one at a time.
    pub view_mask: u32,
    pub colours: Vec<Option<Target>>,
    pub depth: Option<Target>,
    pub stencil: Option<Target>,
    /// Where an image says how large the pixels that are shaded once are, and its texels' size.
    pub shading_rate: Option<(ImageView, [u32; 2])>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    /// Less than zero where up is up.
    pub height: f32,
    pub near: f32,
    pub far: f32,
}

/// A part of a pipeline that a command says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DynamicState {
    LineWidth(f32),
    DepthBias(Option<DepthBias>),
    BlendConstant([f32; 4]),
    DepthBounds(Option<[f32; 2]>),
    /// For the front and the back.
    StencilReadMask([u8; 2]),
    StencilWriteMask([u8; 2]),
    StencilReference([u8; 2]),
    Cull(Cull),
    FrontIsClockwise(bool),
    Topology(Assembly),
    DepthStencil(crate::pipeline::DepthStencil),
    DiscardsAll(bool),
    HasRestart(bool),
    Fill(Fill),
    /// The channels written of each target, four bits each.
    WrittenChannels(u32),
    SampleMask(u32),
}

/// How many draws an indirect one has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DrawCount {
    Known(u32),
    /// A number in memory, and the most it may be.
    At {
        address: u64,
        most: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Draw {
    Vertices {
        vertices: u32,
        instances: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    Indices {
        indices: u32,
        instances: u32,
        first_index: u32,
        base_vertex: i32,
        first_instance: u32,
    },
    /// The same numbers in memory, in the same order, `stride` bytes from draw to draw.
    Indirect {
        arguments: u64,
        stride: u32,
        count: DrawCount,
        has_indices: bool,
    },
    Meshes {
        groups: [u32; 3],
    },
    IndirectMeshes {
        arguments: u64,
        stride: u32,
        count: DrawCount,
    },
}

/// A piece of an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImagePart {
    pub image: Image,
    pub aspect: Aspect,
    pub level: u32,
    pub first_layer: u32,
    pub layers: u32,
    /// In texels.
    pub origin: [u32; 3],
}

/// Texels in memory row after row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TexelRows {
    pub address: u64,
    /// The bytes from a row of blocks to the next, and from an image to the next.
    pub row_bytes: u32,
    pub image_bytes: u64,
}

bits! {
    /// Parts of the GPU that a barrier waits for or holds back.
    Stages: u32 {
        /// Reading what an indirect draw or dispatch is told by memory.
        ARGUMENTS = 0;
        INDICES = 1;
        VERTICES = 2;
        FRAGMENTS = 3;
        DEPTH = 4;
        COLOUR = 5;
        COMPUTE = 6;
        COPY = 7;
        MACHINE = 8;
        PREDICATE = 9;
        BUILD = 10;
        VIDEO = 11;
    }
}

impl Stages {
    pub const ALL: Self = Self(0xFFF);
}

bits! {
    /// Memory that a barrier makes seen.
    Caches: u32 {
        /// What shaders read of constants and tables, of images, and what they write.
        CONSTANTS = 0;
        SAMPLED = 1;
        STORAGE = 2;
        COLOUR = 3;
        DEPTH = 4;
        COPY = 5;
        ARGUMENTS = 6;
        INDICES = 7;
        MACHINE = 8;
        SHOWN = 9;
    }
}

impl Caches {
    pub const ALL: Self = Self(0x3FF);
}

/// What an image is laid out for. A driver whose GPU doesn't care needn't look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageState {
    /// Its texels may be anything.
    #[default]
    Unknown,
    General,
    ColourTarget,
    DepthTarget,
    /// A depth that is tested and sampled but not written.
    DepthRead,
    Sampled,
    CopyFrom,
    CopyTo,
    Shown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageChange {
    pub image: Image,
    pub first_level: u32,
    pub levels: u32,
    pub first_layer: u32,
    pub layers: u32,
    pub from: ImageState,
    pub to: ImageState,
}

/// What came before is done, and seen, before what follows starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Barrier {
    pub from: Stages,
    pub to: Stages,
    pub written: Caches,
    pub read: Caches,
    pub images: Vec<ImageChange>,
}

impl Barrier {
    /// Everything before, for everything after.
    pub const fn full() -> Self {
        Self {
            from: Stages::ALL,
            to: Stages::ALL,
            written: Caches::ALL,
            read: Caches::ALL,
            images: Vec::new(),
        }
    }

    /// What was drawn, for shaders that read it as images.
    pub const fn from_targets_to_shaders() -> Self {
        Self {
            from: Stages(Stages::COLOUR.0 | Stages::DEPTH.0),
            to: Stages(Stages::FRAGMENTS.0 | Stages::COMPUTE.0),
            written: Caches(Caches::COLOUR.0 | Caches::DEPTH.0),
            read: Caches::SAMPLED,
            images: Vec::new(),
        }
    }

    /// What compute shaders wrote, for shaders and arguments that follow.
    pub const fn after_compute() -> Self {
        Self {
            from: Stages::COMPUTE,
            to: Stages::ALL,
            written: Caches::STORAGE,
            read: Caches::ALL,
            images: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueryKind {
    /// How many samples passed, or only whether any did.
    Samples { is_exact: bool },
    /// The counts of [`Counted`], in their order.
    Pipeline,
}

/// What a query of the pipeline counts, by its place among the numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Counted {
    Vertices,
    Primitives,
    VertexInvocations,
    GeometryInvocations,
    GeometryPrimitives,
    ClippingInvocations,
    ClippingPrimitives,
    FragmentInvocations,
    ControlPatches,
    EvaluationInvocations,
    ComputeInvocations,
}

pub const COUNTED: usize = 11;

/// Bytes that go along with a command.
pub type Bytes = Box<[u8]>;

/// One thing to do.
#[derive(Debug, Clone)]
pub enum Command {
    BeginRendering(Box<Rendering>),
    EndRendering,
    SetRenderPipeline(Arc<RenderPipeline>),
    SetComputePipeline(Arc<ComputePipeline>),
    /// The address of a descriptor table.
    SetTable {
        point: BindPoint,
        table: u8,
        address: u64,
    },
    /// Where the descriptors of images and samplers are, for tables that only have numbers.
    SetHeaps {
        images: Range,
        samplers: Range,
    },
    PushConstants {
        point: BindPoint,
        offset: u16,
        bytes: Bytes,
    },
    /// `stride` where the pipeline doesn't say it.
    SetVertexBuffer {
        slot: u8,
        range: Range,
        stride: Option<u32>,
    },
    SetIndexBuffer {
        range: Range,
        kind: IndexKind,
    },
    SetViewports {
        first: u32,
        viewports: Vec<Viewport>,
    },
    SetScissors {
        first: u32,
        scissors: Vec<Rectangle>,
    },
    SetDynamic(DynamicState),
    Draw(Draw),
    Dispatch {
        groups: [u32; 3],
    },
    DispatchIndirect {
        arguments: u64,
    },
    CopyMemory {
        from: u64,
        to: u64,
        bytes: u64,
    },
    /// Writes the same word again and again.
    FillMemory {
        to: u64,
        bytes: u64,
        word: u32,
    },
    WriteMemory {
        to: u64,
        bytes: Bytes,
    },
    CopyToImage {
        from: TexelRows,
        to: ImagePart,
        size: [u32; 3],
    },
    CopyFromImage {
        from: ImagePart,
        to: TexelRows,
        size: [u32; 3],
    },
    CopyImage {
        from: ImagePart,
        to: ImagePart,
        size: [u32; 3],
    },
    Barrier(Barrier),
    /// Counts into the slot at `slot`, of [`crate::driver::Facts::query_bytes`].
    BeginQuery {
        kind: QueryKind,
        slot: u64,
    },
    EndQuery {
        kind: QueryKind,
        slot: u64,
    },
    /// Makes slots say that they have no result.
    ResetQueries {
        slots: Range,
    },
    /// Writes a slot's results, 64 bits each, and one more that says whether they are there.
    ReadQuery {
        kind: QueryKind,
        slot: u64,
        to: u64,
        waits: bool,
    },
    /// Writes the GPU's clock, 64 bits, once `after` is done.
    WriteTime {
        to: u64,
        after: Stages,
    },
    /// Writes a word once `after` is done, or waits until it is there.
    WriteEvent {
        to: u64,
        word: u32,
        after: Stages,
    },
    WaitEvent {
        at: u64,
        word: u32,
        before: Stages,
    },
    /// Draws and dispatches run only while the 64 bits at `address` aren't zero, or are.
    SetPredicate(Option<Predicate>),
    BeginLabel(String),
    EndLabel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Predicate {
    pub address: u64,
    pub runs_at_zero: bool,
}

/// A copy that may change size and format, which the recorder draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blit {
    pub from: ImageView,
    pub to: ImageView,
    /// Two corners each, in texels; turned round they mirror.
    pub from_corners: [[i32; 3]; 2],
    pub to_corners: [[i32; 3]; 2],
    pub filter: Filter,
}

/// A colour for a clear in the words a format wants.
pub fn clear_words(format: Format, colour: [Float; 4]) -> [u32; 4] {
    let numbers = colour.map(|channel| channel.0);
    match format.layout().numbers {
        crate::format::Numbers::Uint => numbers.map(|bits| f32::from_bits(bits) as u32),
        crate::format::Numbers::Sint => numbers.map(|bits| f32::from_bits(bits) as i32 as u32),
        _ => numbers,
    }
}
