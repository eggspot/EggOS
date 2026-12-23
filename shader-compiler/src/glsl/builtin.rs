//! The names GLSL gives every shader: what the pipeline hands it and takes from it, and the
//! limits it is told.

use super::interface::{self, Side};
use super::prelude;
use crate::ir::Stage;
use crate::source::compile::{Compiler, Symbol};
use crate::source::tree::Name;
use crate::source::types::{Marks, Numeric, Scalar, Type};
use crate::source::value::{Held, Operand, code};
use crate::source::{Place, Result, fault};
use crate::spirv::numbers::{class, decoration};
use alloc::rc::Rc;
use alloc::vec::Vec;

/// The most vertices a patch has.
pub(crate) const MOST_PATCH_VERTICES: u32 = 32;
const MOST_DISTANCES: u32 = 8;
const MOST_TEXTURE_COORDINATES: u32 = 8;
pub(crate) const MOST_COLOURS: u32 = 8;

/// The numbers SPIR-V gives the values both sides of a stage may have.
const POSITION: u32 = 0;
const POINT_SIZE: u32 = 1;
const CLIP_DISTANCE: u32 = 3;
const CULL_DISTANCE: u32 = 4;

const LIMITS: &[(&str, i32)] = &[
    ("gl_MaxVertexAttribs", 16),
    ("gl_MaxVertexUniformComponents", 4096),
    ("gl_MaxVertexUniformVectors", 1024),
    ("gl_MaxVaryingFloats", 124),
    ("gl_MaxVaryingComponents", 124),
    ("gl_MaxVaryingVectors", 31),
    ("gl_MaxVertexOutputComponents", 128),
    ("gl_MaxVertexOutputVectors", 32),
    ("gl_MaxGeometryInputComponents", 128),
    ("gl_MaxGeometryOutputComponents", 128),
    ("gl_MaxFragmentInputComponents", 128),
    ("gl_MaxFragmentInputVectors", 32),
    ("gl_MaxVertexTextureImageUnits", 32),
    ("gl_MaxCombinedTextureImageUnits", 192),
    ("gl_MaxTextureImageUnits", 32),
    ("gl_MaxTextureUnits", 8),
    ("gl_MaxTextureCoords", 8),
    ("gl_MaxClipPlanes", 8),
    ("gl_MaxLights", 8),
    ("gl_MaxImageUnits", 32),
    ("gl_MaxImageSamples", 8),
    ("gl_MaxCombinedImageUnitsAndFragmentOutputs", 40),
    ("gl_MaxCombinedShaderOutputResources", 72),
    ("gl_MaxVertexImageUniforms", 32),
    ("gl_MaxTessControlImageUniforms", 32),
    ("gl_MaxTessEvaluationImageUniforms", 32),
    ("gl_MaxGeometryImageUniforms", 32),
    ("gl_MaxFragmentImageUniforms", 32),
    ("gl_MaxComputeImageUniforms", 32),
    ("gl_MaxCombinedImageUniforms", 192),
    ("gl_MaxFragmentUniformComponents", 4096),
    ("gl_MaxFragmentUniformVectors", 1024),
    ("gl_MaxDrawBuffers", 8),
    ("gl_MaxDualSourceDrawBuffersEXT", 1),
    ("gl_MaxClipDistances", 8),
    ("gl_MaxCullDistances", 8),
    ("gl_MaxCombinedClipAndCullDistances", 8),
    ("gl_MaxGeometryTextureImageUnits", 32),
    ("gl_MaxGeometryOutputVertices", 256),
    ("gl_MaxGeometryTotalOutputComponents", 1024),
    ("gl_MaxGeometryUniformComponents", 4096),
    ("gl_MaxGeometryVaryingComponents", 128),
    ("gl_MaxTessControlInputComponents", 128),
    ("gl_MaxTessControlOutputComponents", 128),
    ("gl_MaxTessControlTextureImageUnits", 32),
    ("gl_MaxTessControlUniformComponents", 4096),
    ("gl_MaxTessControlTotalOutputComponents", 4096),
    ("gl_MaxTessEvaluationInputComponents", 128),
    ("gl_MaxTessEvaluationOutputComponents", 128),
    ("gl_MaxTessEvaluationTextureImageUnits", 32),
    ("gl_MaxTessEvaluationUniformComponents", 4096),
    ("gl_MaxTessPatchComponents", 120),
    ("gl_MaxPatchVertices", 32),
    ("gl_MaxTessGenLevel", 64),
    ("gl_MaxViewports", 16),
    ("gl_MaxSamples", 8),
    ("gl_MinProgramTexelOffset", -8),
    ("gl_MaxProgramTexelOffset", 7),
    ("gl_MaxComputeUniformComponents", 4096),
    ("gl_MaxComputeTextureImageUnits", 32),
    ("gl_MaxComputeAtomicCounters", 1024),
    ("gl_MaxComputeAtomicCounterBuffers", 8),
    ("gl_MaxVertexAtomicCounters", 1024),
    ("gl_MaxTessControlAtomicCounters", 1024),
    ("gl_MaxTessEvaluationAtomicCounters", 1024),
    ("gl_MaxGeometryAtomicCounters", 1024),
    ("gl_MaxFragmentAtomicCounters", 1024),
    ("gl_MaxCombinedAtomicCounters", 6144),
    ("gl_MaxAtomicCounterBindings", 8),
    ("gl_MaxVertexAtomicCounterBuffers", 8),
    ("gl_MaxTessControlAtomicCounterBuffers", 8),
    ("gl_MaxTessEvaluationAtomicCounterBuffers", 8),
    ("gl_MaxGeometryAtomicCounterBuffers", 8),
    ("gl_MaxFragmentAtomicCounterBuffers", 8),
    ("gl_MaxCombinedAtomicCounterBuffers", 48),
    ("gl_MaxAtomicCounterBufferSize", 4096),
    ("gl_MaxTransformFeedbackBuffers", 4),
    ("gl_MaxTransformFeedbackInterleavedComponents", 128),
    ("gl_MaxInputAttachments", 8),
    ("gl_ScopeDevice", 1),
    ("gl_ScopeWorkgroup", 2),
    ("gl_ScopeSubgroup", 3),
    ("gl_ScopeInvocation", 4),
    ("gl_ScopeQueueFamily", 5),
    ("gl_SemanticsRelaxed", 0),
    ("gl_SemanticsAcquire", 2),
    ("gl_SemanticsRelease", 4),
    ("gl_SemanticsAcquireRelease", 8),
    ("gl_SemanticsMakeAvailable", 0x2000),
    ("gl_SemanticsMakeVisible", 0x4000),
    ("gl_SemanticsVolatile", 0x8000),
    ("gl_StorageSemanticsNone", 0),
    ("gl_StorageSemanticsBuffer", 0x40),
    ("gl_StorageSemanticsShared", 0x100),
];

fn float(count: u32) -> Type {
    Type::vector(Scalar::Float, count)
}

fn word() -> Type {
    Type::scalar(Scalar::Int)
}

impl Compiler<'_> {
    /// One of the pipeline's values, as the integers GLSL says they are.
    fn system(&mut self, number: u32, of: Type) -> Operand {
        self.built_in(number, of, false, &[])
    }

    fn flat(&mut self, number: u32, of: Type) -> Operand {
        self.built_in(number, of, false, &[decoration::FLAT])
    }

    /// A uniform of the pipeline's state, by the name it is told under.
    pub(super) fn state(&mut self, name: &str) -> Result<Operand> {
        let name: Name = Rc::from(name);
        self.named(&name, Place::default())
    }

    /// The distances a stage gives or takes: as many as were declared, or up to the last used.
    fn distances(&mut self, name: &str, is_output: bool) -> Operand {
        let number = match name {
            "gl_ClipDistance" => CLIP_DISTANCE,
            _ => CULL_DISTANCE,
        };
        let length = self.glsl.declared_length(name);
        self.built_in(number, Type::array(float(1), length), is_output, &[])
    }

    /// What a stage before this one gave for each vertex, or this one gives for each.
    fn per_vertex(&mut self, is_output: bool) -> Result<Operand> {
        let count = match (self.stage, is_output) {
            (Stage::Geometry, _) => self.glsl.modes.input_vertices,
            (_, true) => self.glsl.modes.vertices,
            _ => MOST_PATCH_VERTICES,
        };
        let key = match is_output {
            true => "gl_out",
            false => "gl_in",
        };
        if let Some(operand) = self.glsl.per_vertex.get(&is_output) {
            return Ok(operand.clone());
        }
        let each = |of: Type| Type::array(of, Some(count.max(1)));
        let clip = self.glsl.declared_length("gl_ClipDistance");
        let cull = self.glsl.declared_length("gl_CullDistance");
        let distances =
            |length: Option<u32>| Type::array(float(1), Some(length.unwrap_or(MOST_DISTANCES)));
        let mut parts = alloc::vec![
            ("gl_Position", float(4), Some(POSITION)),
            ("gl_PointSize", float(1), Some(POINT_SIZE)),
            ("gl_ClipDistance", distances(clip), Some(CLIP_DISTANCE)),
            ("gl_CullDistance", distances(cull), Some(CULL_DISTANCE)),
        ];
        if self.glsl.is_compatibility {
            let coordinates = Type::array(float(4), Some(MOST_TEXTURE_COORDINATES));
            parts.extend([
                ("gl_FrontColor", float(4), None),
                ("gl_BackColor", float(4), None),
                ("gl_FrontSecondaryColor", float(4), None),
                ("gl_BackSecondaryColor", float(4), None),
                ("gl_TexCoord", coordinates, None),
                ("gl_FogFragCoord", float(1), None),
            ]);
        }
        let mut members = Vec::new();
        let mut held = Vec::new();
        for (name, of, number) in parts {
            let name: Name = Rc::from(name);
            held.push(match number {
                Some(number) => self.built_in(number, each(of.clone()), is_output, &[]),
                None => {
                    let side = Side {
                        is_output,
                        is_patch: false,
                    };
                    interface::varying(self, &name, each(of.clone()), side, &Marks::default())
                }
            });
            members.push(crate::source::types::Member {
                name,
                of,
                marks: Marks::default(),
            });
        }
        let whole = self.new_struct(Rc::from(key), members, Vec::new());
        let operand = Operand {
            of: each(whole),
            held: Held::Parts(held),
        };
        self.glsl.per_vertex.insert(is_output, operand.clone());
        Ok(operand)
    }

    /// A value the older versions pass on under a name of theirs.
    fn passed(&mut self, name: &str, of: Type, is_output: bool) -> Operand {
        let name: Name = Rc::from(name);
        let side = Side {
            is_output,
            is_patch: false,
        };
        if let Some(operand) = self.glsl.passed.get(&(name.clone(), is_output)) {
            let operand = operand.clone();
            self.use_operand(&operand);
            return operand;
        }
        let marks = match self.glsl.redeclared.get(&name) {
            Some((_, marks)) => marks.clone(),
            None => Marks::default(),
        };
        let operand = interface::varying(self, &name, of, side, &marks);
        self.use_operand(&operand);
        self.glsl.passed.insert((name, is_output), operand.clone());
        operand
    }

    fn texture_coordinates(&mut self, is_output: bool) -> Operand {
        let length = self.glsl.declared_length("gl_TexCoord");
        self.passed("gl_TexCoord", Type::array(float(4), length), is_output)
    }

    /// `front`, or `back` on a primitive that faces away while both sides are lit.
    fn sided(&mut self, front: &str, back: &str, place: Place) -> Result<Operand> {
        let front = self.passed(front, float(4), false);
        let front = self.load(&front, place)?;
        if !self.glsl.is_given(back) {
            return Ok(front);
        }
        let back = self.passed(back, float(4), false);
        let back = self.load(&back, place)?;
        let truth = Type::scalar(Scalar::Bool);
        let faces = self.system(17, truth);
        let faces = self.load(&faces, place)?;
        let two = self.state("gl_IsTwoSided")?;
        let two = self.load(&two, place)?;
        let single = Numeric::vector(Scalar::Bool, 1);
        let turned = self.operate(code::LOGICAL_NOT, single, &[&faces]);
        let is_back = self.operate(code::LOGICAL_AND, single, &[&turned, &two]);
        Ok(self.operate(
            code::SELECT,
            Numeric::vector(Scalar::Float, 4),
            &[&is_back, &back, &front],
        ))
    }

    /// Number `part` of `gl_WindowTransform`: the scale of y, what is added to it, and the
    /// window's height.
    pub(super) fn window(&mut self, part: u8, place: Place) -> Result<Operand> {
        let window = self.state("gl_WindowTransform")?;
        let part = self.picked(&window, &[part], place)?;
        self.load(&part, place)
    }

    /// The fragment's place in the window, its y counted from the side the program wants.
    fn fragment_coordinate(&mut self, place: Place) -> Result<Operand> {
        let given = self.system(15, float(4));
        let given = self.load(&given, place)?;
        let (scale, moved) = (self.window(0, place)?, self.window(1, place)?);
        let mut x = self.part(&given, 0);
        let mut y = self.part(&given, 1);
        y = self.binary("*", &y, &scale, place)?;
        y = self.binary("+", &y, &moved, place)?;
        let marks = self.glsl.redeclared.get("gl_FragCoord");
        let (is_upper, is_whole) = marks.map_or((false, false), |(_, marks)| {
            (
                marks.says("origin_upper_left"),
                marks.says("pixel_center_integer"),
            )
        });
        if is_upper {
            let height = self.window(2, place)?;
            y = self.binary("-", &height, &y, place)?;
        }
        if is_whole {
            let half = self.float(0.5);
            x = self.binary("-", &x, &half, place)?;
            y = self.binary("-", &y, &half, place)?;
        }
        let rest = self.shuffled(&given, &[2, 3]);
        Ok(self.construct(float(4), &[x, y, rest]))
    }

    /// A place in a pixel or a point, turned over when the window is.
    fn turned(&mut self, given: &Operand, place: Place) -> Result<Operand> {
        let given = self.load(given, place)?;
        let scale = self.window(0, place)?;
        let half = self.float(0.5);
        let (x, y) = (self.part(&given, 0), self.part(&given, 1));
        let from_middle = self.binary("-", &y, &half, place)?;
        let turned = self.binary("*", &from_middle, &scale, place)?;
        let y = self.binary("+", &turned, &half, place)?;
        Ok(self.construct(float(2), &[x, y]))
    }

    /// The program's own colour output at `location`.
    pub(super) fn colour_output(&mut self, of: Type, location: u32, index: u32) -> Operand {
        let id = self.module.variable(class::OUTPUT, of.clone(), None, None);
        self.module.decorate(id, decoration::LOCATION, &[location]);
        if index != 0 {
            self.module.decorate(id, decoration::INDEX, &[index]);
        }
        self.interface.push(id);
        Operand::place(of, id)
    }

    /// A variable of the stage's own that starts at zero.
    pub(super) fn private(&mut self, of: Type) -> Operand {
        let count = of.count().unwrap_or(1) as usize;
        let zero = self.module.composite(&of, &alloc::vec![0; count]);
        let id = self
            .module
            .variable(class::PRIVATE, of.clone(), None, Some(zero));
        Operand::place(of, id)
    }

    fn difference(&mut self, a: u32, b: u32, place: Place) -> Result<Operand> {
        let (a, b) = (self.system(a, word()), self.system(b, word()));
        let (a, b) = (self.load(&a, place)?, self.load(&b, place)?);
        self.binary("-", &a, &b, place)
    }
}

fn vertex(compiler: &mut Compiler<'_>, name: &str, place: Place) -> Result<Option<Operand>> {
    Ok(Some(match name {
        "gl_VertexID" => compiler.system(42, word()),
        "gl_InstanceID" => compiler.difference(43, 4425, place)?,
        "gl_VertexIndex" => compiler.system(42, word()),
        "gl_InstanceIndex" => compiler.system(43, word()),
        "gl_BaseVertex" | "gl_BaseVertexARB" => compiler.system(4424, word()),
        "gl_BaseInstance" | "gl_BaseInstanceARB" => compiler.system(4425, word()),
        "gl_DrawID" | "gl_DrawIDARB" => compiler.system(4426, word()),
        _ => return Ok(None),
    }))
}

/// What a stage before the rasteriser gives a vertex.
fn vertex_output(compiler: &mut Compiler<'_>, name: &str) -> Option<Operand> {
    Some(match name {
        "gl_Position" => compiler.built_in(POSITION, float(4), true, &[]),
        "gl_PointSize" => compiler.built_in(POINT_SIZE, float(1), true, &[]),
        "gl_ClipDistance" | "gl_CullDistance" => compiler.distances(name, true),
        "gl_Layer" => compiler.built_in(9, word(), true, &[]),
        "gl_ViewportIndex" => compiler.built_in(10, word(), true, &[]),
        "gl_ClipVertex" => match compiler.glsl.clip_vertex.clone() {
            Some(operand) => operand,
            None => {
                let operand = compiler.private(float(4));
                compiler.glsl.clip_vertex = Some(operand.clone());
                operand
            }
        },
        "gl_FrontColor" | "gl_BackColor" | "gl_FrontSecondaryColor" | "gl_BackSecondaryColor" => {
            compiler.passed(name, float(4), true)
        }
        "gl_FogFragCoord" => compiler.passed(name, float(1), true),
        "gl_TexCoord" => compiler.texture_coordinates(true),
        _ => return None,
    })
}

fn tessellation(compiler: &mut Compiler<'_>, name: &str) -> Result<Option<Operand>> {
    let is_control = compiler.stage == Stage::TessellationControl;
    Ok(Some(match name {
        "gl_in" => compiler.per_vertex(false)?,
        "gl_out" if is_control => compiler.per_vertex(true)?,
        "gl_PatchVerticesIn" => compiler.system(14, word()),
        "gl_PrimitiveID" => compiler.system(7, word()),
        "gl_InvocationID" if is_control => compiler.system(8, word()),
        "gl_TessCoord" if !is_control => compiler.system(13, float(3)),
        "gl_TessLevelOuter" | "gl_TessLevelInner" => {
            let (number, count) = match name {
                "gl_TessLevelOuter" => (11, 4),
                _ => (12, 2),
            };
            let of = Type::array(float(1), Some(count));
            compiler.built_in(number, of, is_control, &[decoration::PATCH])
        }
        _ if is_control => return Ok(None),
        _ => return Ok(vertex_output(compiler, name)),
    }))
}

fn geometry(compiler: &mut Compiler<'_>, name: &str) -> Result<Option<Operand>> {
    Ok(Some(match name {
        "gl_in" => compiler.per_vertex(false)?,
        "gl_PrimitiveIDIn" => compiler.system(7, word()),
        "gl_InvocationID" => compiler.system(8, word()),
        "gl_PrimitiveID" => compiler.built_in(7, word(), true, &[]),
        _ => return Ok(vertex_output(compiler, name)),
    }))
}

fn fragment(compiler: &mut Compiler<'_>, name: &str, place: Place) -> Result<Option<Operand>> {
    let truth = Type::scalar(Scalar::Bool);
    Ok(Some(match name {
        "gl_FragCoord" => compiler.fragment_coordinate(place)?,
        "gl_FrontFacing" => compiler.system(17, truth),
        "gl_PointCoord" => {
            let given = compiler.system(16, float(2));
            compiler.turned(&given, place)?
        }
        "gl_ClipDistance" | "gl_CullDistance" => compiler.distances(name, false),
        "gl_PrimitiveID" => compiler.flat(7, word()),
        "gl_Layer" => compiler.flat(9, word()),
        "gl_ViewportIndex" => compiler.flat(10, word()),
        "gl_SampleID" => compiler.flat(18, word()),
        "gl_SamplePosition" => {
            let given = compiler.system(19, float(2));
            compiler.turned(&given, place)?
        }
        "gl_SampleMaskIn" => compiler.flat(20, Type::array(word(), Some(1))),
        "gl_HelperInvocation" => compiler.system(23, truth),
        "gl_FragDepth" | "gl_FragDepthEXT" => compiler.built_in(22, float(1), true, &[]),
        "gl_SampleMask" => compiler.built_in(20, Type::array(word(), Some(1)), true, &[]),
        "gl_FragStencilRefARB" | "gl_FragStencilRefEXT" => {
            compiler.built_in(5014, word(), true, &[])
        }
        "gl_FragColor" => match compiler.glsl.broadcast.clone() {
            Some(operand) => operand,
            None => {
                let operand = compiler.private(float(4));
                compiler.glsl.broadcast = Some(operand.clone());
                operand
            }
        },
        "gl_FragData" => match compiler.glsl.colours.clone() {
            Some(operand) => operand,
            None => {
                let length = compiler.glsl.declared_length(name);
                let operand = compiler.colour_output(Type::array(float(4), length), 0, 0);
                compiler.glsl.colours = Some(operand.clone());
                operand
            }
        },
        "gl_SecondaryFragColorEXT" => match compiler.glsl.second_colour.clone() {
            Some(operand) => operand,
            None => {
                let operand = compiler.colour_output(float(4), 0, 1);
                compiler.glsl.second_colour = Some(operand.clone());
                operand
            }
        },
        "gl_SecondaryFragDataEXT" => match compiler.glsl.second_colour.clone() {
            Some(operand) => operand,
            None => {
                let of = Type::array(float(4), Some(1));
                let operand = compiler.colour_output(of, 0, 1);
                compiler.glsl.second_colour = Some(operand.clone());
                operand
            }
        },
        "gl_Color" => compiler.sided("gl_FrontColor", "gl_BackColor", place)?,
        "gl_SecondaryColor" => {
            compiler.sided("gl_FrontSecondaryColor", "gl_BackSecondaryColor", place)?
        }
        "gl_TexCoord" => compiler.texture_coordinates(false),
        "gl_FogFragCoord" => compiler.passed(name, float(1), false),
        "demote" => {
            compiler.effect(5380, &[]);
            compiler.truth(true)
        }
        _ => return Ok(None),
    }))
}

fn compute(compiler: &mut Compiler<'_>, name: &str) -> Option<Operand> {
    let three = Type::vector(Scalar::Uint, 3);
    Some(match name {
        "gl_NumWorkGroups" => compiler.system(24, three),
        "gl_WorkGroupSize" => {
            let size = compiler.glsl.modes.workgroup;
            compiler.constant(three, size.map(u64::from))
        }
        "gl_WorkGroupID" => compiler.system(26, three),
        "gl_LocalInvocationID" => compiler.system(27, three),
        "gl_GlobalInvocationID" => compiler.system(28, three),
        "gl_LocalInvocationIndex" => compiler.system(29, Type::scalar(Scalar::Uint)),
        _ => return None,
    })
}

/// The subgroup's own values, which every stage has.
fn subgroup(compiler: &mut Compiler<'_>, name: &str, place: Place) -> Result<Option<Operand>> {
    let one = Type::scalar(Scalar::Uint);
    let number = match name {
        "gl_SubgroupSize" | "gl_SubGroupSizeARB" => 36,
        "gl_NumSubgroups" => 38,
        "gl_SubgroupID" => 40,
        "gl_SubgroupInvocationID" | "gl_SubGroupInvocationARB" => 41,
        "gl_SubgroupEqMask" | "gl_SubGroupEqMaskARB" => 4416,
        "gl_SubgroupGeMask" | "gl_SubGroupGeMaskARB" => 4417,
        "gl_SubgroupGtMask" | "gl_SubGroupGtMaskARB" => 4418,
        "gl_SubgroupLeMask" | "gl_SubGroupLeMaskARB" => 4419,
        "gl_SubgroupLtMask" | "gl_SubGroupLtMaskARB" => 4420,
        _ => return Ok(None),
    };
    if number < 4416 {
        return Ok(Some(compiler.system(number, one)));
    }
    let mask = compiler.system(number, Type::vector(Scalar::Uint, 4));
    if !name.ends_with("ARB") {
        return Ok(Some(mask));
    }
    let mask = compiler.load(&mask, place)?;
    let half = compiler.shuffled(&mask, &[0, 1]);
    Ok(Some(compiler.bitcast(&half, Type::scalar(Scalar::Uint64))))
}

/// The operand a name of the language's own stands for.
pub(crate) fn variable(
    compiler: &mut Compiler<'_>,
    name: &Name,
    place: Place,
) -> Result<Option<Operand>> {
    if &**name != "demote" && !name.starts_with("gl_") {
        return Ok(None);
    }
    let own = match compiler.stage {
        Stage::Vertex => match vertex(compiler, name, place)? {
            Some(operand) => Some(operand),
            None => vertex_output(compiler, name),
        },
        Stage::TessellationControl | Stage::TessellationEvaluation => tessellation(compiler, name)?,
        Stage::Geometry => geometry(compiler, name)?,
        Stage::Fragment => fragment(compiler, name, place)?,
        Stage::Compute => compute(compiler, name),
        _ => None,
    };
    let own = match own {
        Some(operand) => Some(operand),
        None => subgroup(compiler, name, place)?,
    };
    if let Some(operand) = own {
        compiler.use_operand(&operand);
        return Ok(Some(operand));
    }
    if let Some((_, limit)) = LIMITS.iter().find(|(known, _)| *known == &**name) {
        return Ok(Some(compiler.integer(*limit)));
    }
    if &**name == "gl_MaxComputeWorkGroupCount" || &**name == "gl_MaxComputeWorkGroupSize" {
        let size = match &**name {
            "gl_MaxComputeWorkGroupCount" => [65535; 3],
            _ => [1024u64; 3],
        };
        return Ok(Some(compiler.constant(Type::vector(Scalar::Int, 3), size)));
    }
    if !prelude::declare(compiler, name)? {
        return Ok(None);
    }
    match compiler.symbol(name) {
        Some(Symbol::Operand(operand)) => {
            let operand = operand.clone();
            compiler.use_operand(&operand);
            Ok(Some(operand))
        }
        _ => fault(place, alloc::format!("'{name}' is no variable")),
    }
}
