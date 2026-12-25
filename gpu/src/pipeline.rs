//! What stays the same for many draws or dispatches: the shaders and the fixed parts of the GPU
//! around them.

use crate::bits::bits;
use crate::format::Format;
use crate::image::{Compare, Float};
use alloc::vec::Vec;
use eggos_shader_compiler::attributes::Attribute;
use eggos_shader_compiler::geometry::Assembly;
use eggos_shader_compiler::ir::Shader;

/// The most colours a fragment shader writes.
pub const MOST_COLOURS: usize = 8;
/// The bytes of push constants a pipeline may have.
pub const MOST_PUSH_CONSTANTS: usize = 256;
/// The descriptor tables a program can bind.
pub const TABLES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Fill {
    #[default]
    Solid,
    Lines,
    Points,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Cull {
    #[default]
    None,
    Front,
    Back,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DepthBias {
    pub constant: Float,
    pub slope: Float,
    /// The most it adds, or zero for no limit.
    pub clamp: Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Raster {
    pub fill: Fill,
    pub cull: Cull,
    /// Whether triangles whose corners go clockwise on the screen are at the front.
    pub front_is_clockwise: bool,
    /// Depths beyond the near and far planes are clamped, not cut off.
    pub clamps_depth: bool,
    pub clips_depth: bool,
    pub bias: Option<DepthBias>,
    pub line_width: Float,
    /// Lines are rectangles, not made of single pixels.
    pub has_smooth_lines: bool,
    /// The pixels of a line that are drawn: how often each bit counts, and sixteen bits.
    pub stipple: Option<(u8, u16)>,
    /// Pixels that a primitive touches at all are drawn.
    pub is_conservative: bool,
    /// Flat values come from the last vertex of a primitive.
    pub provokes_last: bool,
    /// The depth of the near plane is minus one, as in OpenGL, not zero.
    pub has_negative_depth: bool,
    pub discards_all: bool,
}

impl Default for Raster {
    fn default() -> Self {
        Self {
            fill: Fill::Solid,
            cull: Cull::None,
            front_is_clockwise: false,
            clamps_depth: false,
            clips_depth: true,
            bias: None,
            line_width: Float::of(1.0),
            has_smooth_lines: false,
            stipple: None,
            is_conservative: false,
            provokes_last: false,
            has_negative_depth: false,
            discards_all: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StencilChange {
    #[default]
    Keep,
    Zero,
    Replace,
    /// One more or less, up to the end or round again.
    IncreaseToMost,
    DecreaseToZero,
    Invert,
    Increase,
    Decrease,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct StencilSide {
    pub compare: Compare,
    /// When the stencil fails, when only the depth does, and when both pass.
    pub on_fail: StencilChange,
    pub on_depth_fail: StencilChange,
    pub on_pass: StencilChange,
    pub read_mask: u8,
    pub write_mask: u8,
    pub reference: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DepthStencil {
    pub depth_compare: Option<Compare>,
    pub writes_depth: bool,
    /// Only what the target's depth is between passes.
    pub depth_bounds: Option<[Float; 2]>,
    /// For the front and the back.
    pub stencil: Option<[StencilSide; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Factor {
    Zero,
    One,
    SourceColour,
    OneMinusSourceColour,
    TargetColour,
    OneMinusTargetColour,
    SourceAlpha,
    OneMinusSourceAlpha,
    TargetAlpha,
    OneMinusTargetAlpha,
    Constant,
    OneMinusConstant,
    ConstantAlpha,
    OneMinusConstantAlpha,
    SourceAlphaSaturated,
    /// The fragment shader's second colour.
    SecondColour,
    OneMinusSecondColour,
    SecondAlpha,
    OneMinusSecondAlpha,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlendOperation {
    Add,
    Subtract,
    SubtractFromTarget,
    Least,
    Most,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlendPart {
    pub source: Factor,
    pub target: Factor,
    pub operation: BlendOperation,
}

/// What happens to the bits of a colour instead of blending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicOperation {
    Clear,
    And,
    AndInverted,
    Copy,
    AndReversed,
    Keep,
    Xor,
    Or,
    Nor,
    Equal,
    Invert,
    OrInverted,
    CopyInverted,
    OrReversed,
    Nand,
    Set,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColourTarget {
    pub format: Format,
    /// How colour and alpha are blended, or not at all.
    pub blend: Option<[BlendPart; 2]>,
    /// Which channels are written, red the lowest bit.
    pub written: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Multisampling {
    pub samples: u32,
    /// Which samples may be written at all.
    pub mask: u32,
    /// Each sample is shaded on its own, at least this part of them.
    pub shades_samples: Option<Float>,
    /// The alpha of the first colour decides how many samples are covered, and is one then.
    pub alpha_covers: bool,
    pub alpha_becomes_one: bool,
    /// The places of the samples, in sixteenths of a pixel, where the program chooses them.
    pub places: Option<[[u8; 2]; 16]>,
}

impl Default for Multisampling {
    fn default() -> Self {
        Self {
            samples: 1,
            mask: u32::MAX,
            shades_samples: None,
            alpha_covers: false,
            alpha_becomes_one: false,
            places: None,
        }
    }
}

bits! {
    /// Parts of a pipeline that commands say instead.
    Dynamic: u32 {
        LINE_WIDTH = 0;
        DEPTH_BIAS = 1;
        BLEND_CONSTANT = 2;
        DEPTH_BOUNDS = 3;
        STENCIL_READ_MASK = 4;
        STENCIL_WRITE_MASK = 5;
        STENCIL_REFERENCE = 6;
        CULL = 7;
        FRONT = 8;
        TOPOLOGY = 9;
        STRIDES = 10;
        DEPTH_TEST = 11;
        STENCIL_TEST = 12;
        DISCARDS_ALL = 13;
        RESTART = 14;
        FILL = 15;
        WRITTEN_CHANNELS = 16;
        SAMPLE_MASK = 17;
    }
}

/// The shaders of a pipeline that draws. Each names its resources by table and offset:
/// `eggos_shader_compiler::passes::layout` went before.
#[derive(Debug, Clone, Copy, Default)]
pub struct Shaders<'a> {
    pub vertex: Option<&'a Shader>,
    pub control: Option<&'a Shader>,
    pub evaluation: Option<&'a Shader>,
    pub geometry: Option<&'a Shader>,
    pub task: Option<&'a Shader>,
    pub mesh: Option<&'a Shader>,
    pub fragment: Option<&'a Shader>,
}

/// All that a pipeline that draws is made of.
#[derive(Debug, Clone)]
pub struct RenderPipelineDescription<'a> {
    pub shaders: Shaders<'a>,
    pub attributes: Vec<Attribute>,
    pub assembly: Assembly,
    /// An index of all ones starts a new strip.
    pub has_restart: bool,
    pub raster: Raster,
    pub depth_stencil: DepthStencil,
    pub depth_format: Option<Format>,
    pub multisampling: Multisampling,
    pub targets: Vec<Option<ColourTarget>>,
    pub logic: Option<LogicOperation>,
    pub blend_constant: [Float; 4],
    pub views: u32,
    pub dynamic: Dynamic,
}

/// All that is around the shaders of a pipeline that draws: what a driver sees of the above.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenderState {
    pub attributes: Vec<Attribute>,
    pub assembly: Assembly,
    pub has_restart: bool,
    pub raster: Raster,
    pub depth_stencil: DepthStencil,
    pub depth_format: Option<Format>,
    pub multisampling: Multisampling,
    pub targets: Vec<Option<ColourTarget>>,
    pub logic: Option<LogicOperation>,
    pub blend_constant: [Float; 4],
    pub views: u32,
    pub dynamic: Dynamic,
}

impl RenderPipelineDescription<'_> {
    pub fn state(&self) -> RenderState {
        RenderState {
            attributes: self.attributes.clone(),
            assembly: self.assembly,
            has_restart: self.has_restart,
            raster: self.raster,
            depth_stencil: self.depth_stencil,
            depth_format: self.depth_format,
            multisampling: self.multisampling,
            targets: self.targets.clone(),
            logic: self.logic,
            blend_constant: self.blend_constant,
            views: self.views,
            dynamic: self.dynamic,
        }
    }
}

impl LogicOperation {
    /// What becomes of the bits `new` and `old`.
    pub const fn apply(self, new: u32, old: u32) -> u32 {
        match self {
            LogicOperation::Clear => 0,
            LogicOperation::And => new & old,
            LogicOperation::AndInverted => !new & old,
            LogicOperation::Copy => new,
            LogicOperation::AndReversed => new & !old,
            LogicOperation::Keep => old,
            LogicOperation::Xor => new ^ old,
            LogicOperation::Or => new | old,
            LogicOperation::Nor => !(new | old),
            LogicOperation::Equal => !(new ^ old),
            LogicOperation::Invert => !old,
            LogicOperation::OrInverted => !new | old,
            LogicOperation::CopyInverted => !new,
            LogicOperation::OrReversed => new | !old,
            LogicOperation::Nand => !(new & old),
            LogicOperation::Set => u32::MAX,
        }
    }
}

impl StencilChange {
    /// What a stencil of `old` becomes.
    pub const fn apply(self, old: u8, reference: u8) -> u8 {
        match self {
            StencilChange::Keep => old,
            StencilChange::Zero => 0,
            StencilChange::Replace => reference,
            StencilChange::IncreaseToMost => old.saturating_add(1),
            StencilChange::DecreaseToZero => old.saturating_sub(1),
            StencilChange::Invert => !old,
            StencilChange::Increase => old.wrapping_add(1),
            StencilChange::Decrease => old.wrapping_sub(1),
        }
    }
}
