//! Pipelines: shaders compiled for the GPU and placed in memory, and the words that set up what
//! no command changes.

use super::AmdDriver;
use super::code::{load, store};
use super::formats::{FetchedFormat, careful_export, fetched_format, written_format};
use super::heap::Piece;
use super::words::{Drawing, Words, halves};
use crate::cache::key_of;
use crate::driver::{CodeCache, GpuError, RenderParts};
use crate::pipeline::{Factor, RenderState};
use alloc::vec::Vec;
use eggos_shader_compiler::amd::{
    AmdOptions, Attribute, ColourExport, Compiled, ComputeFacts, FragmentFacts, Generation,
    POINT_COORDINATE, Rate, StageFacts, VertexFacts, compile,
};
use eggos_shader_compiler::ir::{DepthPromise, Shader, Slot};

const CODE_ALIGNMENT: u64 = 256;
/// Bytes after the code that the GPU may read ahead.
const READ_AHEAD: usize = 256;

/// A shader that the GPU can run.
#[derive(Debug)]
pub(super) struct Loaded {
    pub piece: Piece,
    pub compiled: Compiled,
}

impl Loaded {
    fn place(driver: &AmdDriver, mut compiled: Compiled) -> Result<Self, GpuError> {
        let bytes = compiled.code.len() * 4 + READ_AHEAD;
        let piece = driver.code.piece(bytes as u64, CODE_ALIGNMENT)?;
        piece.write_words(0, &compiled.code);
        piece.write_words(compiled.code.len() as u64 * 4, &[0; READ_AHEAD / 4]);
        compiled.code = Vec::new();
        Ok(Self { piece, compiled })
    }

    /// The scratch memory that a wave needs.
    pub(super) fn wave_scratch(&self, generation: Generation) -> u32 {
        self.compiled.scratch_bytes * generation.lanes()
    }

    /// How much of the code to have ready, in the units of the registers.
    fn ahead(&self, most: u32) -> u32 {
        (self.compiled.run_words * 4).div_ceil(128).min(most)
    }
}

fn compiled(
    shader: &Shader,
    options: &AmdOptions<'_>,
    cache: &dyn CodeCache,
) -> Result<Compiled, GpuError> {
    let attributes: Vec<(Slot, Option<u32>)> = options
        .attributes
        .iter()
        .map(|own| {
            let rate = match own.rate {
                Rate::Vertex => None,
                Rate::Instance(count) => Some(count),
            };
            (own.slot, rate)
        })
        .collect();
    let around = (
        options.generation,
        options.address_high,
        options.passed,
        options.provokes_last,
        options.primitive_vertices,
        options.colours.map(|colour| colour as u8),
        options.samples,
    );
    let key = key_of(&(shader, attributes, around));
    let mut make = || {
        compile(shader, options)
            .map(|own| store(&own))
            .map_err(|_| GpuError::Unsupported("a shader that doesn't fit the GPU"))
    };
    let bytes = cache.find(&key, &mut make)?;
    match load(&bytes) {
        Some(own) => Ok(own),
        None => load(&make()?).ok_or(GpuError::Unsupported("a shader that was damaged")),
    }
}

/// The first words of a shader's setup: how many registers it has, and its modes.
pub(super) fn first_resources(compiled: &Compiled, generation: Generation) -> u32 {
    const CLAMPS_NAN: u32 = 1 << 21;
    let vectors = u32::from(compiled.vectors.max(1));
    let unit = if generation == Generation::Gfx9 { 4 } else { 8 };
    let scalars = match generation {
        Generation::Gfx9 => {
            const WITH_NAMES: u32 = 6;
            (u32::from(compiled.scalars) + WITH_NAMES).div_ceil(16) * 2 - 1
        }
        _ => 0,
    };
    let clamps = match generation {
        Generation::Gfx12 => 0,
        _ => CLAMPS_NAN,
    };
    vectors.div_ceil(unit) - 1 | scalars << 6 | u32::from(compiled.float_mode) << 12 | clamps
}

/// The count of the driver's words, and whether there is scratch memory.
fn user_bits(compiled: &Compiled, generation: Generation) -> u32 {
    let count = compiled.user_data.len() as u32;
    let high = if generation == Generation::Gfx9 {
        28
    } else {
        27
    };
    u32::from(compiled.scratch_bytes > 0) | (count & 0x1F) << 1 | (count >> 5) << high
}

/// A pipeline that computes.
#[derive(Debug)]
pub(super) struct ComputeNative {
    pub shader: Loaded,
    pub words: Vec<u32>,
}

/// Places in the shaders' bank that never moved.
pub(super) mod compute {
    pub(crate) const START: u32 = 0x204;
    pub(crate) const COUNTS_WORK: u32 = 0x20A;
    pub(crate) const PROGRAM: u32 = 0x20C;
    pub(crate) const SCRATCH: u32 = 0x210;
    pub(crate) const RESOURCES: u32 = 0x212;
    pub(crate) const LIMITS: u32 = 0x215;
    pub(crate) const UNITS: u32 = 0x216;
    pub(crate) const SCRATCH_SIZE: u32 = 0x218;
    pub(crate) const MORE_UNITS: u32 = 0x219;
    pub(crate) const MORE_RESOURCES: u32 = 0x228;
    pub(crate) const LAST_UNITS: u32 = 0x22B;
    pub(crate) const USER_DATA: u32 = 0x240;
}

impl ComputeNative {
    pub(super) fn new(
        driver: &AmdDriver,
        shader: &Shader,
        cache: &dyn CodeCache,
    ) -> Result<Self, GpuError> {
        let generation = driver.generation;
        let options = AmdOptions {
            address_high: driver.near.high(),
            ..AmdOptions::new(generation)
        };
        let compiled = compiled(shader, &options, cache)?;
        let shader = Loaded::place(driver, compiled)?;
        let own = &shader.compiled;
        let StageFacts::Compute(ComputeFacts {
            workgroup,
            workgroup_place,
            has_subgroup,
        }) = own.stage
        else {
            return Err(GpuError::Invalid("a shader of another stage"));
        };
        const IN_ORDER: u32 = 1 << 30;
        const GOES_FORWARD: u32 = 1 << 31;
        const EVERY_LOCAL_PLACE: u32 = 2 << 11;
        const SHARED_UNIT: u32 = 512;
        let mut first = first_resources(own, generation);
        if generation != Generation::Gfx9 {
            first |= IN_ORDER | GOES_FORWARD;
        }
        let places = workgroup_place
            .into_iter()
            .enumerate()
            .fold(0, |all, (axis, is_wanted)| {
                all | u32::from(is_wanted) << (7 + axis)
            });
        let shared = match generation >= Generation::Gfx10_3 {
            true => own.shared_bytes.div_ceil(2 * SHARED_UNIT) * 2,
            false => own.shared_bytes.div_ceil(SHARED_UNIT),
        };
        let second = user_bits(own, generation)
            | places
            | u32::from(has_subgroup) << 10
            | EVERY_LOCAL_PLACE
            | shared << 15;
        let mut words = Words::new(generation, true);
        let program = halves(shader.piece.address >> 8);
        words.shader(compute::PROGRAM, &program);
        words.shader(compute::RESOURCES, &[first, second]);
        match generation {
            Generation::Gfx9 => {}
            Generation::Gfx12 => {
                words.shader(compute::MORE_RESOURCES, &[shader.ahead(255) << 4]);
            }
            Generation::Gfx11 | Generation::Gfx11_5 => {
                words.shader(compute::MORE_RESOURCES, &[shader.ahead(63) << 4]);
            }
            _ => words.shader(compute::MORE_RESOURCES, &[0]),
        }
        words.shader(compute::START, &[0, 0, 0]);
        words.shader(compute::START + 3, &workgroup);
        Ok(Self {
            words: words.list,
            shader,
        })
    }
}

/// An attribute as the driver describes it to the shader for each draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fetched {
    pub format: FetchedFormat,
    pub buffer: u8,
    pub offset: u32,
    pub stride: u32,
}

/// A pipeline that draws.
#[derive(Debug)]
pub(super) struct RenderNative {
    pub vertex: Loaded,
    pub fragment: Option<Loaded>,
    pub words: Vec<u32>,
    pub state: RenderState,
    pub attributes: Vec<Fetched>,
    /// Which targets the fragment shader writes, four bits for each.
    pub written: u32,
    pub vertex_facts: VertexFacts,
}

/// Where the drivers' words for each stage start in the shaders' bank.
pub(super) const FRAGMENT_USER_DATA: u32 = 0x0C;

pub(super) const fn vertex_user_data(generation: Generation) -> u32 {
    match generation {
        Generation::Gfx9 | Generation::Gfx10 | Generation::Gfx10_3 => 0x4C,
        _ => 0x8C,
    }
}

mod place {
    use super::Drawing;
    pub(super) const EXPORTS: Drawing = Drawing::same(0x1B1);
    pub(super) const INPUTS: Drawing = Drawing(0x1B3, 0x197);
    pub(super) const PASSED: Drawing = Drawing(0x1B6, 0x190);
    pub(super) const PASSED_LIST: Drawing = Drawing(0x191, 0x199);
    pub(super) const WEIGHTS: Drawing = Drawing(0x1B8, 0x196);
    pub(super) const POINTS: Drawing = Drawing(0x1B5, 0x191);
    pub(super) const INDEX_FORMAT: Drawing = Drawing(0x1C2, 0x192);
    pub(super) const POSITION_FORMAT: Drawing = Drawing(0x1C3, 0x193);
    pub(super) const DEPTH_FORMAT: Drawing = Drawing(0x1C4, 0x194);
    pub(super) const STAGES: Drawing = Drawing(0x2D5, 0x2A6);
    pub(super) const GROUPS: Drawing = Drawing::same(0x2D3);
    pub(super) const GROUP_VERTICES: Drawing = Drawing::same(0x1FF);
    pub(super) const PRIMITIVE_NUMBER: Drawing = Drawing::same(0x2A1);
    pub(super) const VERTEX_OUTPUTS: Drawing = Drawing(0x207, 0x206);
    pub(super) const DEPTH_SHADER: Drawing = Drawing(0x203, 0x1B);
    pub(super) const COLOUR_MASK: Drawing = Drawing(0x8F, 0x215);
    pub(super) const BLEND: Drawing = Drawing::same(0x1E0);
    pub(super) const COLOUR_CONTROL: Drawing = Drawing(0x202, 0x216);
    pub(super) const BLEND_SHORTCUTS: Drawing = Drawing::same(0x1D7);
}

const fn factor_code(factor: Factor) -> u32 {
    match factor {
        Factor::Zero => 0,
        Factor::One => 1,
        Factor::SourceColour => 2,
        Factor::OneMinusSourceColour => 3,
        Factor::SourceAlpha => 4,
        Factor::OneMinusSourceAlpha => 5,
        Factor::TargetAlpha => 6,
        Factor::OneMinusTargetAlpha => 7,
        Factor::TargetColour => 8,
        Factor::OneMinusTargetColour => 9,
        Factor::SourceAlphaSaturated => 10,
        Factor::Constant => 11,
        Factor::OneMinusConstant => 12,
        Factor::SecondColour => 13,
        Factor::OneMinusSecondColour => 14,
        Factor::SecondAlpha => 15,
        Factor::OneMinusSecondAlpha => 16,
        Factor::ConstantAlpha => 17,
        Factor::OneMinusConstantAlpha => 18,
    }
}

/// Before RDNA 3 two more factors were in the list.
const fn early_factor_code(factor: Factor) -> u32 {
    match factor_code(factor) {
        code @ 0..=10 => code,
        code => code + 2,
    }
}

const fn second_colour(factor: Factor) -> bool {
    matches!(
        factor,
        Factor::SecondColour
            | Factor::OneMinusSecondColour
            | Factor::SecondAlpha
            | Factor::OneMinusSecondAlpha
    )
}

fn blend_word(target: &crate::pipeline::ColourTarget, generation: Generation) -> u32 {
    use crate::pipeline::BlendOperation;
    const ON: u32 = 1 << 30;
    const ALPHA_APART: u32 = 1 << 29;
    let Some([colour, alpha]) = target.blend else {
        return 0;
    };
    let operation = |own: BlendOperation| match own {
        BlendOperation::Add => 0,
        BlendOperation::Subtract => 1,
        BlendOperation::Least => 2,
        BlendOperation::Most => 3,
        BlendOperation::SubtractFromTarget => 4,
    };
    let is_late = generation >= Generation::Gfx11;
    let part = |own: crate::pipeline::BlendPart| {
        let is_simple = matches!(own.operation, BlendOperation::Least | BlendOperation::Most);
        let code = |factor| match (is_simple, is_late) {
            (true, _) => factor_code(Factor::One),
            (false, true) => factor_code(factor),
            (false, false) => early_factor_code(factor),
        };
        code(own.source) | operation(own.operation) << 5 | code(own.target) << 8
    };
    ON | ALPHA_APART | part(colour) | part(alpha) << 16
}

const fn export_code(export: ColourExport) -> u32 {
    match export {
        ColourExport::None => 0,
        ColourExport::Red32 => 1,
        ColourExport::RedGreen32 => 2,
        ColourExport::RedAlpha32 => 3,
        ColourExport::Half => 4,
        ColourExport::Unorm16 => 5,
        ColourExport::Snorm16 => 6,
        ColourExport::Uint16 => 7,
        ColourExport::Sint16 => 8,
        ColourExport::All32 => 9,
    }
}

/// Which channels a way of leaving the shader has.
const fn export_channels(export: ColourExport) -> u32 {
    match export {
        ColourExport::None => 0,
        ColourExport::Red32 => 1,
        ColourExport::RedGreen32 => 3,
        ColourExport::RedAlpha32 => 9,
        _ => 0xF,
    }
}

impl RenderNative {
    pub(super) fn new(
        driver: &AmdDriver,
        parts: &RenderParts<'_>,
        cache: &dyn CodeCache,
    ) -> Result<Self, GpuError> {
        let generation = driver.generation;
        let state = parts.state;
        let samples = state.multisampling.samples.max(1);
        let mut colours = [ColourExport::None; 8];
        let alpha_counts = state.multisampling.alpha_covers;
        for (place, target) in state.targets.iter().enumerate().take(colours.len()) {
            let Some(target) = target else { continue };
            let format = written_format(target.format, generation)
                .ok_or(GpuError::Unsupported("a colour's format"))?;
            let is_blended = target.blend.is_some();
            let needs_alpha = is_blended || alpha_counts && place == 0;
            colours[place] = careful_export(format.export, needs_alpha, is_blended);
        }
        if alpha_counts && colours[0] == ColourExport::None {
            colours[0] = ColourExport::RedAlpha32;
        }
        let has_second = state.targets.iter().flatten().any(|target| {
            target.blend.is_some_and(|parts| {
                parts
                    .iter()
                    .any(|part| second_colour(part.source) || second_colour(part.target))
            })
        });
        let mut options = AmdOptions {
            address_high: driver.near.high(),
            provokes_last: state.raster.provokes_last,
            primitive_vertices: state.assembly.corners().min(3) as u8,
            colours,
            samples,
            ..AmdOptions::new(generation)
        };
        let fragment = match parts.fragment {
            Some(shader) if !state.raster.discards_all => {
                let own = compiled(shader, &options, cache)?;
                Some(Loaded::place(driver, own)?)
            }
            _ => None,
        };
        let facts = fragment.as_ref().and_then(|own| match &own.compiled.stage {
            StageFacts::Fragment(facts) => Some(facts.clone()),
            _ => None,
        });
        let passed: Vec<Slot> = facts
            .iter()
            .flat_map(|facts| &facts.passed)
            .map(|one| one.slot)
            .filter(|slot| *slot != POINT_COORDINATE)
            .collect();
        let attributes: Vec<Attribute> = state
            .attributes
            .iter()
            .map(|own| Attribute {
                slot: own.slot,
                rate: own.instances.map_or(Rate::Vertex, Rate::Instance),
            })
            .collect();
        let fetched: Option<Vec<Fetched>> = state
            .attributes
            .iter()
            .map(|own| {
                Some(Fetched {
                    format: fetched_format(&own.format, generation)?,
                    buffer: own.buffer,
                    offset: own.offset,
                    stride: own.stride,
                })
            })
            .collect();
        let fetched = fetched.ok_or(GpuError::Unsupported("an attribute's format"))?;
        options.passed = &passed;
        options.attributes = &attributes;
        let vertex = compiled(parts.vertex, &options, cache)?;
        let vertex = Loaded::place(driver, vertex)?;
        let StageFacts::Vertex(vertex_facts) = vertex.compiled.stage else {
            return Err(GpuError::Invalid("a shader of another stage"));
        };
        let mut words = Words::new(generation, false);
        let count = passed.len() as u32;
        write_vertex(&mut words, driver, &vertex, &vertex_facts, count, state);
        write_fragment(&mut words, fragment.as_ref(), facts.as_ref(), state);
        let written = write_colours(&mut words, &colours, state, has_second);
        Ok(Self {
            vertex,
            fragment,
            words: words.list,
            state: state.clone(),
            attributes: fetched,
            written,
            vertex_facts,
        })
    }
}

fn write_vertex(
    words: &mut Words,
    driver: &AmdDriver,
    vertex: &Loaded,
    facts: &VertexFacts,
    passed: u32,
    state: &RenderState,
) {
    let generation = words.generation;
    let own = &vertex.compiled;
    let program = halves(vertex.piece.address >> 8);
    let mut first = first_resources(own, generation);
    let mut second = user_bits(own, generation);
    let few = passed.max(1) - 1;
    let has_nothing = u32::from(passed == 0);
    if generation < Generation::Gfx11 {
        const PROGRAM: u32 = 0x48;
        const UNITS: u32 = 0x46;
        const EVERY_INDEX: u32 = 3 << 24;
        const IN_ORDER: u32 = 1 << 27;
        const HAS_EVERY_UNIT: u32 = 0xFFFF;
        const WAVES: u32 = 0x3F << 16;
        first |= EVERY_INDEX;
        if generation != Generation::Gfx9 {
            first |= IN_ORDER;
        }
        words.shader(UNITS, &[HAS_EVERY_UNIT | WAVES, driver.late_waves()]);
        words.shader(PROGRAM, &program);
        words.shader(PROGRAM + 2, &[first, second]);
        let no_exports = match generation {
            Generation::Gfx9 => 0,
            _ => has_nothing << 7,
        };
        words.drawing(place::EXPORTS, &[few << 1 | no_exports]);
        const SMALL_WAVES: u32 = 1 << 23;
        const PRIMITIVE_GROUPS: u32 = 2 << 15;
        let stages = match generation {
            Generation::Gfx9 => PRIMITIVE_GROUPS,
            _ => PRIMITIVE_GROUPS | SMALL_WAVES,
        };
        words.drawing(place::STAGES, &[stages]);
        let number = u32::from(facts.has_primitive_number);
        words.drawing(place::PRIMITIVE_NUMBER, &[number]);
    } else {
        const RESOURCES: u32 = 0x8A;
        const MOST_VERTICES: u32 = 256;
        const MOST_PRIMITIVES: u32 = 256;
        const SMALL_GROUPS: u32 = 252;
        const SHARED_UNIT: u32 = 512;
        const EVERY_VERTEX_INDEX: u32 = 3 << 16;
        let is_twelve = generation == Generation::Gfx12;
        first |= if is_twelve {
            1 << 29
        } else {
            3 << 29 | 1 << 25
        };
        second |= EVERY_VERTEX_INDEX | own.shared_bytes.div_ceil(SHARED_UNIT) << 19;
        if is_twelve {
            words.shader(0x89, &program[..1]);
            words.shader(0x86, &program[1..]);
            words.shader(0x87, &[u32::MAX, vertex.ahead(255) << 23 | 0x3FF]);
        } else {
            words.shader(0xC8, &program);
            words.shader(0x87, &[0xFFFF | 0x3F << 16]);
            words.shader(
                0x81,
                &[1 | driver.late_waves() << 16 | vertex.ahead(63) << 23],
            );
        }
        words.shader(RESOURCES, &[first, second]);
        match is_twelve {
            true => {
                const GROUP_EXPORTS: u32 = 0x31;
                let inputs = passed;
                let own = few | has_nothing << 10 | inputs << 11;
                words.shader(GROUP_EXPORTS, &[own]);
            }
            false => words.drawing(place::EXPORTS, &[few << 1 | has_nothing << 7]),
        }
        const SMALL_WAVES: u32 = 1 << 22;
        const FROM_ELEVEN: u32 = 2 << 3 | 1 << 13 | 2 << 15 | 1 << 25;
        let stages = match is_twelve {
            true => SMALL_WAVES,
            false => SMALL_WAVES | FROM_ELEVEN,
        };
        words.drawing(place::STAGES, &[stages]);
        const ONE_FOR_ONE: u32 = 1;
        words.drawing(place::GROUPS, &[ONE_FOR_ONE]);
        words.drawing(place::GROUP_VERTICES, &[MOST_VERTICES]);
        const ENDS_AT_INSTANCES: u32 = 1 << 20;
        const GROUP_CONTROL: u32 = 0x25B;
        let vertices = MOST_VERTICES - 1;
        let own = MOST_PRIMITIVES | vertices << 9 | SMALL_GROUPS << 21;
        let number = u32::from(facts.has_primitive_number);
        words.shared(GROUP_CONTROL, &[own | number * ENDS_AT_INSTANCES]);
        const PRIMITIVE_KIND: u32 = 0x266;
        let corners = state.assembly.corners().min(3) - 1;
        words.shared(PRIMITIVE_KIND, &[corners]);
        const NEEDS_OWN_VERTICES: u32 = 1 << 2;
        match is_twelve {
            true => words.shared(0x262, &[number * NEEDS_OWN_VERTICES]),
            false => words.drawing(place::PRIMITIVE_NUMBER, &[number * NEEDS_OWN_VERTICES]),
        }
        const ONE_WORD: u32 = 1;
        words.drawing(place::INDEX_FORMAT, &[ONE_WORD]);
    }
    let positions = u32::from(facts.positions);
    const FOUR_WORDS: u32 = 4;
    let formats = (0..positions).fold(0, |all, place| all | FOUR_WORDS << (4 * place));
    words.drawing(place::POSITION_FORMAT, &[formats]);
    let clips = u32::from(facts.clip_distances);
    let culls = u32::from(facts.cull_distances);
    let distances = clips + culls;
    let has_others =
        facts.has_point_size || facts.has_layer || facts.has_viewport || facts.has_shading_rate;
    let mut outputs = (1 << clips) - 1 | ((1 << culls) - 1) << (clips + 8);
    for (is_there, place) in [
        (facts.has_point_size, 16),
        (facts.has_layer, 18),
        (facts.has_viewport, 19),
        (has_others, 21),
        (distances > 0, 22),
        (distances > 4, 23),
        (has_others || distances > 0, 24),
        (facts.has_shading_rate, 28),
    ] {
        outputs |= u32::from(is_there) << place;
    }
    const RATE_OF_PRIMITIVES_IGNORED: u32 = 1 << 30;
    const RATE_OF_VERTICES_IGNORED: u32 = 1 << 29;
    if generation >= Generation::Gfx10_3 {
        outputs |= RATE_OF_PRIMITIVES_IGNORED;
        if !facts.has_shading_rate {
            outputs |= RATE_OF_VERTICES_IGNORED;
        }
    }
    words.drawing(place::VERTEX_OUTPUTS, &[outputs]);
}

fn write_fragment(
    words: &mut Words,
    fragment: Option<&Loaded>,
    facts: Option<&FragmentFacts>,
    state: &RenderState,
) {
    const PROGRAM: u32 = 0x08;
    let generation = words.generation;
    const FACES_ARE_WHOLE_WORDS: u32 = 1 << 24;
    const AT_SAMPLES: u32 = 2 << 16;
    let (Some(fragment), Some(facts)) = (fragment, facts) else {
        words.shader(PROGRAM, &[0, 0, 0, 0]);
        words.drawing(place::DEPTH_FORMAT, &[0]);
        const NO_SHADER_EARLY: u32 = 1 << 4;
        words.drawing(place::DEPTH_SHADER, &[NO_SHADER_EARLY]);
        const CENTRE_WEIGHTS: u32 = 2;
        words.drawing(place::INPUTS, &[CENTRE_WEIGHTS, CENTRE_WEIGHTS]);
        words.drawing(place::WEIGHTS, &[FACES_ARE_WHOLE_WORDS]);
        words.drawing(place::PASSED, &[0]);
        return;
    };
    let own = &fragment.compiled;
    let program = halves(fragment.piece.address >> 8);
    let mut first = first_resources(own, generation);
    const IN_ORDER: u32 = 1 << 25;
    if matches!(
        generation,
        Generation::Gfx10 | Generation::Gfx10_3 | Generation::Gfx11 | Generation::Gfx11_5
    ) {
        first |= IN_ORDER;
    }
    let second = user_bits(own, generation);
    words.shader(PROGRAM, &[program[0], program[1], first, second]);
    match generation {
        Generation::Gfx12 => words.shader(0x06, &[u32::MAX, 0x3FF | fragment.ahead(255) << 16]),
        Generation::Gfx11 | Generation::Gfx11_5 => {
            words.shader(0x01, &[0xFFFF | fragment.ahead(63) << 16]);
            words.shader(0x07, &[0xFFFF | 0x3F << 16]);
        }
        _ => words.shader(0x07, &[0xFFFF | 0x3F << 16]),
    }
    words.drawing(place::INPUTS, &[facts.inputs, facts.inputs]);
    let sampled = if facts.is_by_sample { AT_SAMPLES } else { 0 };
    words.drawing(place::WEIGHTS, &[FACES_ARE_WHOLE_WORDS | sampled]);
    const SMALL_WAVES: u32 = 1 << 15;
    let count = facts.passed.len() as u32;
    let passed = match generation {
        Generation::Gfx9 => count,
        Generation::Gfx12 => SMALL_WAVES,
        _ => count | SMALL_WAVES,
    };
    words.drawing(place::PASSED, &[passed]);
    let mut next = 0;
    let list: Vec<u32> = facts
        .passed
        .iter()
        .map(|one| {
            const FROM_POINT: u32 = 1 << 17;
            const NO_OFFSET: u32 = 0x20;
            if one.slot == POINT_COORDINATE {
                return FROM_POINT | NO_OFFSET;
            }
            next += 1;
            next - 1 | u32::from(one.is_flat) << 10
        })
        .collect();
    if !list.is_empty() {
        words.drawing(place::PASSED_LIST, &list);
    }
    const HAS_FLAT: u32 = 1;
    const POINTS_HAVE_PLACES: u32 = 1 << 1 | 2 << 2 | 3 << 5 | 1 << 11;
    words.drawing(place::POINTS, &[HAS_FLAT | POINTS_HAVE_PLACES]);
    let depth_format = match (facts.has_sample_mask, facts.has_stencil, facts.has_depth) {
        (true, ..) => 9,
        (false, true, _) => 2,
        (false, false, true) => 1,
        _ => 0,
    };
    words.drawing(place::DEPTH_FORMAT, &[depth_format]);
    let writes_depth = facts.has_depth && facts.depth != DepthPromise::Unchanged;
    const LATE: u32 = 0;
    const EARLY_THEN_LATE: u32 = 1;
    let is_early = facts.early_tests || !facts.has_effects;
    let order = if is_early { EARLY_THEN_LATE } else { LATE };
    let promise = match facts.depth {
        DepthPromise::Less => 1,
        DepthPromise::Greater => 2,
        _ => 0,
    };
    let runs_anyway = facts.has_effects && !facts.early_tests;
    let control = u32::from(writes_depth)
        | u32::from(facts.has_stencil) << 1
        | order << 4
        | u32::from(facts.gives_up || state.multisampling.alpha_covers) << 6
        | u32::from(facts.has_sample_mask) << 8
        | u32::from(runs_anyway) << 9
        | u32::from(facts.has_effects) << 10
        | u32::from(facts.has_sample_mask) << 11
        | u32::from(facts.early_tests) << 12
        | promise << 13
        | u32::from(facts.is_ordered) << 16;
    words.drawing(place::DEPTH_SHADER, &[control]);
}

/// Sets up how colours leave the shader and are blended; the channels that are written, four bits
/// for each target.
fn write_colours(
    words: &mut Words,
    colours: &[ColourExport; 8],
    state: &RenderState,
    has_second: bool,
) -> u32 {
    let generation = words.generation;
    let (mut formats, mut mask, mut count) = (0, 0, 0);
    for (place, &export) in colours.iter().enumerate() {
        if export != ColourExport::None {
            formats |= export_code(export) << (4 * count);
            mask |= export_channels(export) << (4 * place);
            count += 1;
        }
    }
    if has_second {
        formats |= (formats & 0xF) << 4;
        mask |= (mask & 0xF) << 4;
    }
    if formats == 0 && generation < Generation::Gfx10 {
        formats = export_code(ColourExport::Red32);
    }
    words.drawing(place::DEPTH_FORMAT.after(1), &[formats]);
    words.drawing(place::COLOUR_MASK, &[mask]);
    let mut blends = [0; 8];
    let mut written = 0;
    for (place, target) in state.targets.iter().enumerate().take(blends.len()) {
        if let Some(target) = target {
            blends[place] = blend_word(target, generation);
            written |= u32::from(target.written & 0xF) << (4 * place);
        }
    }
    words.drawing(place::BLEND, &blends);
    const NO_SHORTCUTS: u32 = 0x3333_3333;
    words.drawing(place::BLEND_SHORTCUTS, &[NO_SHORTCUTS]);
    const NORMAL: u32 = 1 << 4;
    const COPIES: u32 = 0xCC;
    let logic = state.logic.map_or(COPIES, |logic| {
        let own = [(0, 0), (0, 1), (1, 0), (1, 1)];
        own.iter().enumerate().fold(0, |all, (place, &(new, old))| {
            all | (logic.apply(new, old) & 1) << place
        }) * 0x11
    });
    let single = u32::from(has_second || state.logic.is_some());
    let mode = if state.targets.iter().any(Option::is_some) {
        NORMAL
    } else {
        0
    };
    words.drawing(place::COLOUR_CONTROL, &[mode | logic << 16 | single]);
    written
}

impl RenderNative {
    /// How many slots go from the vertices to the fragments through memory.
    pub(super) fn passed_count(&self) -> usize {
        let stage = self.fragment.as_ref().map(|own| &own.compiled.stage);
        match stage {
            Some(StageFacts::Fragment(facts)) => facts
                .passed
                .iter()
                .filter(|one| one.slot != POINT_COORDINATE)
                .count(),
            _ => 0,
        }
    }
}
