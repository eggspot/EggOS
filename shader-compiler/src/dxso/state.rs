//! What a Direct3D 9 pipeline adds to a shader beside its own code, and where the program that
//! runs it puts what the state holds.

use crate::builder::Builder;
use crate::dxbc::operand::read_words;
use crate::formulas;
use crate::ir::{
    Access, Alu, BindingClass, Dimension, Few, Kind, Resource, Slot, Space, SystemValue, Value,
    Varying, Width, slot,
};

/// The uniform bindings: the float constants, 16 bytes each.
pub const FLOAT_CONSTANTS: u32 = 0;
/// The integer constants, 16 bytes each.
pub const INTEGER_CONSTANTS: u32 = 1;
/// The truth constants, a bit each in one 32-bit word.
pub const TRUTH_CONSTANTS: u32 = 2;
/// The state's numbers, at the offsets below.
pub const STATE_CONSTANTS: u32 = 3;

/// The alpha a fragment's own is compared with.
pub const ALPHA_REFERENCE: u32 = 0;
/// How dense the fog is.
pub const FOG_DENSITY: u32 = 4;
/// Where linear fog is full, and one over how far it grows.
pub const FOG_END: u32 = 8;
pub const FOG_SCALE: u32 = 12;
/// The fog's colour, four floats.
pub const FOG_COLOUR: u32 = 16;
/// Six clip planes of four floats.
pub const CLIP_PLANES: u32 = 32;
/// For each of eight texture stages the bump matrix by rows, its luminance scale and offset,
/// and two floats unused.
pub const BUMP_MATRICES: u32 = 128;
/// The bytes from one stage's to the next.
pub const BUMP_MATRIX_BYTES: u32 = 32;

/// The slot of a vertex shader's value of `usage` and `index`, for both stages; `None` when no
/// two shaders pass it.
pub fn semantic_slot(usage: u32, index: u32) -> Option<Slot> {
    const FIRST_COLOUR: u32 = 16;
    const FIRST_OTHER: u32 = 21;
    const OTHERS: [u32; 11] = [0, 1, 2, 3, 4, 6, 7, 8, 9, 12, 13];
    const INDICES: u32 = 3;
    let slot = match usage {
        usage::TEXTURE_COORDINATE if index < FIRST_COLOUR => index,
        usage::COLOUR if index < 4 => FIRST_COLOUR + index,
        usage::FOG if index == 0 => FOG_SLOT.into(),
        _ => {
            let place = OTHERS.iter().position(|&other| other == usage)?;
            let index = match usage {
                usage::POSITION | usage::POINT_SIZE => index.checked_sub(1)?,
                _ => index,
            };
            if index >= INDICES {
                return None;
            }
            FIRST_OTHER + INDICES * crate::ir::number(place) + index
        }
    };
    Slot::try_from(slot).ok()
}

/// The slot of the fog a vertex shader computes.
pub const FOG_SLOT: Slot = 20;

/// The usages a vertex element or an interpolated value has, as `D3DDECLUSAGE` numbers them.
pub mod usage {
    pub const POSITION: u32 = 0;
    pub const POINT_SIZE: u32 = 4;
    pub const TEXTURE_COORDINATE: u32 = 5;
    pub const COLOUR: u32 = 10;
    pub const FOG: u32 = 11;
}

/// How the alpha test compares a fragment's alpha with the reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Comparison {
    Never,
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    Always,
}

/// Where a fragment's fog comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Fog {
    #[default]
    Off,
    /// The vertex shader's.
    Vertex,
    /// From the depth, straight between two distances.
    Linear,
    Exponential,
    ExponentialSquared,
}

/// The texture bound to a sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SamplerUse {
    pub dimension: Dimension,
    /// Its texels are depths, and a read compares with them.
    pub is_shadow: bool,
    /// Pixel shaders 1.0 to 1.3 divide its coordinates by the last one.
    pub is_projected: bool,
}

impl Default for SamplerUse {
    fn default() -> Self {
        Self {
            dimension: Dimension::Two,
            is_shadow: false,
            is_projected: false,
        }
    }
}

/// The state a shader is written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct State {
    pub samplers: [SamplerUse; 16],
    pub alpha_test: Option<Comparison>,
    pub fog: Fog,
    /// Fog follows the distance in view space and not the depth in the buffer.
    pub fog_uses_w: bool,
    /// Colours aren't interpolated.
    pub is_flat: bool,
    /// Texture coordinates run over the point drawn.
    pub point_coordinates: bool,
    /// The clip planes in use, a bit each.
    pub clip_planes: u8,
}

/// The state's float at byte `offset` of its constants.
pub fn state_value(builder: &mut Builder, offset: u32) -> Value {
    state_values(builder, offset, &[0])[0]
}

fn state_values(builder: &mut Builder, offset: u32, places: &[u8]) -> alloc::vec::Vec<Value> {
    let address = builder.integer(offset);
    let access = Access {
        constant: true,
        ..Access::default()
    };
    read_words(builder, uniform(STATE_CONSTANTS), address, places, access)
}

/// The memory of one of the uniform bindings.
pub(crate) fn uniform(binding: u32) -> Space {
    Space::Buffer(Resource::Binding {
        class: BindingClass::Uniform,
        set: 0,
        binding,
        index: None,
        divergent: false,
    })
}

/// The clip planes in use, as distances of `position` from them, with their numbers.
pub fn clip_distances(
    builder: &mut Builder,
    state: &State,
    position: &[Value; 4],
) -> alloc::vec::Vec<Value> {
    (0..6)
        .filter(|plane| state.clip_planes & 1 << plane != 0)
        .map(|plane| {
            let plane = state_values(builder, CLIP_PLANES + 16 * plane, &[0, 1, 2, 3]);
            builder.dot(position, &plane)
        })
        .collect()
}

/// Writes the distances of `position` from the clip planes in use.
pub(crate) fn write_clip_distances(builder: &mut Builder, state: &State, position: &[Value; 4]) {
    let distances = clip_distances(builder, state, position);
    for (first, few) in (0..).zip(distances.chunks(4)) {
        let slot = slot::CLIP_DISTANCE + first;
        builder.effect(Kind::WriteOutput {
            slot,
            component: 0,
            index: None,
            vertex: None,
            values: Few::new(few),
        });
        let components = (1u8 << few.len()) - 1;
        let outputs = &mut builder.shader_mut().outputs;
        outputs.push(Varying::float(slot, components));
    }
}

/// Drops the fragment when its alpha fails the state's test.
pub fn test_alpha(builder: &mut Builder, state: &State, alpha: Value) {
    let Some(comparison) = state.alpha_test else {
        return;
    };
    let reference = state_value(builder, ALPHA_REFERENCE);
    let (alu, arguments, is_turned) = match comparison {
        Comparison::Always => return,
        Comparison::Never => {
            builder.effect(Kind::Demote(None));
            return;
        }
        Comparison::Less => (Alu::FLess, [alpha, reference], false),
        Comparison::Equal => (Alu::FEqual, [alpha, reference], false),
        Comparison::LessEqual => (Alu::FLessEqual, [alpha, reference], false),
        Comparison::Greater => (Alu::FLess, [reference, alpha], false),
        Comparison::NotEqual => (Alu::FEqual, [alpha, reference], true),
        Comparison::GreaterEqual => (Alu::FLessEqual, [reference, alpha], false),
    };
    let passes = builder.alu(alu, &arguments);
    let fails = match is_turned {
        true => passes,
        false => builder.not(passes),
    };
    builder.effect(Kind::Demote(Some(fails)));
}

/// Mixes the state's fog into a fragment's colour; `computed` is the vertex shader's fog.
pub fn mix_fog(
    builder: &mut Builder,
    state: &State,
    colour: &mut [Value; 4],
    computed: impl FnOnce(&mut Builder) -> Value,
) {
    let share = match state.fog {
        Fog::Off => return,
        Fog::Vertex => computed(builder),
        kind => {
            let distance = match state.fog_uses_w {
                true => {
                    let inverse = builder.system(SystemValue::FragmentCoordinate(3));
                    builder.alu(Alu::FReciprocal, &[inverse])
                }
                false => builder.system(SystemValue::FragmentCoordinate(2)),
            };
            fog_share(builder, kind, distance)
        }
    };
    let share = builder.alu(Alu::FSaturate, &[share]);
    let fog = state_values(builder, FOG_COLOUR, &[0, 1, 2]);
    for (part, fog) in colour.iter_mut().zip(fog) {
        *part = formulas::mix(builder, fog, *part, share);
    }
}

/// How much of a colour is left at `distance` in the fog.
pub fn fog_share(builder: &mut Builder, kind: Fog, distance: Value) -> Value {
    if kind == Fog::Linear {
        let [end, scale] = [FOG_END, FOG_SCALE].map(|offset| state_value(builder, offset));
        let left = builder.fsub(end, distance);
        return builder.fmul(left, scale);
    }
    let density = state_value(builder, FOG_DENSITY);
    let mut thickness = builder.fmul(density, distance);
    if kind == Fog::ExponentialSquared {
        thickness = builder.fmul(thickness, thickness);
    }
    let negated = builder.alu(Alu::FNeg, &[thickness]);
    formulas::exp(builder, negated)
}

/// The numbers of texture stage `stage`'s bump matrix, its luminance scale and offset.
pub(crate) fn bump_matrix(builder: &mut Builder, stage: u32) -> [Value; 6] {
    let first = BUMP_MATRICES + BUMP_MATRIX_BYTES * (stage & 7);
    [0, 4, 8, 12, 16, 20].map(|offset| state_value(builder, first + offset))
}

/// The word of truth constants.
pub(crate) fn truth_constants(builder: &mut Builder) -> Value {
    let address = builder.integer(0);
    builder.one(
        Kind::Read {
            space: uniform(TRUTH_CONSTANTS),
            address,
            alignment: 4,
            access: Access {
                constant: true,
                ..Access::default()
            },
        },
        Width::W32,
    )
}
