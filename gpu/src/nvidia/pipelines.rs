//! Pipelines: shaders compiled for the GPU and placed in memory, and the words that set up what
//! no command changes.

use super::NvidiaDriver;
use super::code::{load, store};
use super::formats::{fetched_bits, texel_format};
use super::layout::sample_code;
use super::words::{Engine, Words, draw, halves};
use crate::cache::key_of;
use crate::driver::{CodeCache, GpuError, RenderParts};
use crate::near::Piece;
use crate::pipeline::{
    BlendOperation, BlendPart, ColourTarget, Factor, LogicOperation, MOST_COLOURS, RenderState,
};
use crate::samples::{for_samples, usual_place};
use alloc::vec::Vec;
use eggos_shader_compiler::ir::{DepthPromise, Shader, Slot};
use eggos_shader_compiler::nvidia::{
    Compiled, ComputeFacts, FragmentFacts, Generation, LANES, NvidiaOptions, StageFacts,
    USER_DATA_AT, UserData, VertexFacts, compile,
};

const CODE_ALIGNMENT: u64 = 128;
/// Bytes after the code that the GPU may read ahead.
const READ_AHEAD: usize = 256;
pub(super) const MOST_ATTRIBUTES: usize = 32;

/// The groups of constants that stages read.
pub(super) const VERTEX_GROUP: u32 = 0;
pub(super) const FRAGMENT_GROUP: u32 = 4;

/// A shader that the GPU can run.
#[derive(Debug)]
pub(super) struct Loaded {
    pub piece: Piece,
    pub compiled: Compiled,
    /// The bytes of the header before the code.
    header_bytes: u64,
    code_bytes: u32,
}

impl Loaded {
    fn new(
        driver: &NvidiaDriver,
        shader: &Shader,
        options: &NvidiaOptions<'_>,
        cache: &dyn CodeCache,
    ) -> Result<Self, GpuError> {
        let mut compiled = compiled(shader, options, cache)?;
        let header = compiled.header.as_ref().map_or(&[][..], |own| &own[..]);
        let header_bytes = header.len() as u64 * 4;
        let code_bytes = compiled.code.len() * 4;
        let bytes = header_bytes + (code_bytes + READ_AHEAD) as u64;
        let piece = driver.code.piece(bytes, CODE_ALIGNMENT)?;
        piece.write_words(0, header);
        piece.write_words(header_bytes, &compiled.code);
        let end = header_bytes + code_bytes as u64;
        piece.write_words(end, &[0; READ_AHEAD / 4]);
        compiled.code = Vec::new();
        Ok(Self {
            piece,
            compiled,
            header_bytes,
            code_bytes: code_bytes as u32,
        })
    }

    /// Where the constants after the code are.
    pub(super) fn constants(&self) -> u64 {
        self.piece.address + self.header_bytes + u64::from(self.compiled.first_constant) * 4
    }

    /// Where in the constants a word of the driver's is, or the one after all of them where
    /// the shader doesn't ask for it.
    pub(super) fn place_of(&self, data: UserData) -> u32 {
        let all = &self.compiled.user_data;
        let place = all.iter().position(|one| *one == data);
        USER_DATA_AT + place.unwrap_or(all.len()) as u32 * 4
    }
}

fn compiled(
    shader: &Shader,
    options: &NvidiaOptions<'_>,
    cache: &dyn CodeCache,
) -> Result<Compiled, GpuError> {
    let around = (
        options.generation,
        options.attributes,
        options.targets,
        options.samples,
    );
    let key = key_of(&(shader, around));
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

/// A pipeline that computes.
#[derive(Debug)]
pub(super) struct ComputeNative {
    pub shader: Loaded,
    pub facts: ComputeFacts,
}

/// What describes a dispatch to the engine.
pub(super) const DISPATCH_WORDS: usize = 64;
/// Where in it the counts of groups are, a word for each axis.
pub(super) const GROUPS_AT: u64 = 48;

struct Fields([u32; DISPATCH_WORDS]);

impl Fields {
    /// Puts a number of up to 32 bits that lie in one word.
    fn put(&mut self, at: usize, value: u32) {
        self.0[at / 32] |= value << (at % 32);
    }
}

/// The sizes, in KB, that a shader module can set aside for memory that workgroups share.
fn shared_sizes(generation: Generation) -> &'static [u32] {
    match generation {
        Generation::Turing => &[32, 64],
        _ => &[0, 8, 16, 32, 64, 100],
    }
}

/// The least size that is enough for so many bytes.
fn shared_size(sizes: &[u32], bytes: u32) -> u32 {
    let enough = sizes.iter().copied().find(|size| size << 10 >= bytes);
    enough.or(sizes.last().copied()).unwrap_or(0)
}

impl ComputeNative {
    pub(super) fn new(
        driver: &NvidiaDriver,
        shader: &Shader,
        cache: &dyn CodeCache,
    ) -> Result<Self, GpuError> {
        let options = NvidiaOptions::new(driver.generation);
        let shader = Loaded::new(driver, shader, &options, cache)?;
        let StageFacts::Compute(facts) = shader.compiled.stage else {
            return Err(GpuError::Invalid("a shader of another stage"));
        };
        Ok(Self { shader, facts })
    }

    pub(super) fn invocations(&self) -> u32 {
        self.facts.workgroup.iter().product()
    }

    /// The words that describe a dispatch, with constants of so many bytes at an address.
    pub(super) fn dispatch_words(
        &self,
        driver: &NvidiaDriver,
        groups: [u32; 3],
        (constants, constant_bytes): (u64, u32),
    ) -> [u32; DISPATCH_WORDS] {
        const KEEPS_CACHES: usize = 134;
        const NO_CALL_LIMIT: usize = 378;
        const GROUPS: usize = GROUPS_AT as usize * 8;
        const SHARED: usize = 544;
        const LEAST_SHARED: usize = 562;
        const MOST_SHARED: usize = 569;
        const VERSION: usize = 576;
        const SIDES: usize = 592;
        const HAS_CONSTANTS: usize = 640;
        const REGISTERS: usize = 648;
        const WANTED_SHARED: usize = 657;
        const CONSTANTS: usize = 1024;
        const CODE: usize = 1536;
        const SHARED_UNIT: u32 = 256;
        let is_turing = driver.generation == Generation::Turing;
        let (version, scratch_at, barriers_at) = match is_turing {
            true => (0x22, 928, 955),
            false => (0x30, 736, 763),
        };
        let compiled = &self.shader.compiled;
        let mut own = Fields([0; DISPATCH_WORDS]);
        own.put(KEEPS_CACHES, 1);
        own.put(NO_CALL_LIMIT, 1);
        for (axis, (count, side)) in groups.into_iter().zip(self.facts.workgroup).enumerate() {
            own.put(GROUPS + 32 * axis, count);
            own.put(SIDES + 16 * axis, side);
        }
        let shared = compiled.shared_bytes.next_multiple_of(SHARED_UNIT);
        let sizes = shared_sizes(driver.generation);
        let largest = sizes.last().copied().unwrap_or(0);
        let warps = self.invocations().div_ceil(LANES.into()).max(1);
        let fitting = (largest << 10) / shared.max(1);
        let at_once = (driver.warps / warps).clamp(1, fitting.max(1));
        let code = |size: u32| size / 4 + 1;
        own.put(SHARED, shared);
        own.put(LEAST_SHARED, code(shared_size(sizes, shared)));
        own.put(MOST_SHARED, code(largest));
        own.put(WANTED_SHARED, code(shared_size(sizes, shared * at_once)));
        own.put(VERSION, version);
        own.put(HAS_CONSTANTS, 1);
        own.put(REGISTERS, compiled.registers.into());
        own.put(scratch_at, compiled.scratch_bytes);
        own.put(barriers_at, compiled.barriers.into());
        let [low, high] = halves(constants);
        own.put(CONSTANTS, low);
        own.put(CONSTANTS + 32, high | constant_bytes >> 4 << 19);
        let [low, high] = halves(self.shader.piece.address);
        own.put(CODE, low);
        own.put(CODE + 32, high);
        own.0
    }
}

/// A pipeline that draws.
#[derive(Debug)]
pub(super) struct RenderNative {
    pub vertex: Loaded,
    pub vertex_facts: VertexFacts,
    pub fragment: Option<(Loaded, FragmentFacts)>,
    /// What stays the same for every list.
    pub words: Vec<u32>,
    pub state: RenderState,
    /// Which channels of each target may be written, four bits each.
    pub written: u32,
    /// The buffers of vertices that attributes come from, a bit each.
    pub buffers: u32,
}

impl RenderNative {
    pub(super) fn new(
        driver: &NvidiaDriver,
        parts: &RenderParts<'_>,
        cache: &dyn CodeCache,
    ) -> Result<Self, GpuError> {
        let state = parts.state;
        let samples = state.multisampling.samples.max(1);
        let mut targets = [false; MOST_COLOURS];
        let mut written = 0;
        for (place, target) in state.targets.iter().enumerate().take(MOST_COLOURS) {
            let Some(target) = target else { continue };
            let format = texel_format(target.format, false);
            if format.is_none_or(|format| format.target.is_none()) {
                return Err(GpuError::Unsupported("a colour's format"));
            }
            targets[place] = true;
            written |= u32::from(target.written & 0xF) << (4 * place);
        }
        let attributes: Vec<Slot> = state.attributes.iter().map(|own| own.slot).collect();
        let options = NvidiaOptions {
            attributes: &attributes,
            targets,
            samples,
            ..NvidiaOptions::new(driver.generation)
        };
        let fragment = match parts.fragment {
            Some(shader) if !state.raster.discards_all => {
                let shader = for_samples(shader, state, samples);
                let own = Loaded::new(driver, &shader, &options, cache)?;
                let StageFacts::Fragment(facts) = own.compiled.stage else {
                    return Err(GpuError::Invalid("a shader of another stage"));
                };
                Some((own, facts))
            }
            _ => None,
        };
        let vertex = Loaded::new(driver, parts.vertex, &options, cache)?;
        let StageFacts::Vertex(vertex_facts) = vertex.compiled.stage else {
            return Err(GpuError::Invalid("a shader of another stage"));
        };
        let mut words = Words::default();
        let generation = driver.generation;
        write_vertex(&mut words, &vertex, &vertex_facts, generation);
        write_fragment(&mut words, fragment.as_ref(), generation);
        write_attributes(&mut words, state)?;
        write_samples(&mut words, state, fragment.as_ref().map(|(_, facts)| facts));
        write_blending(&mut words, state);
        let buffers = state.attributes.iter().fold(0, |all, own| {
            all | 1u32.checked_shl(own.buffer.into()).unwrap_or(0)
        });
        Ok(Self {
            vertex,
            vertex_facts,
            fragment,
            words: words.list,
            state: state.clone(),
            written,
            buffers,
        })
    }
}

/// The stages by the numbers that the engine has for them.
const VERTICES: u32 = 1;
const FRAGMENTS: u32 = 5;

fn write_shader(
    words: &mut Words,
    stage: u32,
    group: u32,
    shader: &Loaded,
    generation: Generation,
) {
    const RUNS: u32 = 1;
    const BLOCK: u32 = 256;
    const MOST_AHEAD: u32 = 127;
    let at = draw::SHADERS + stage * 64;
    words.one(Engine::Drawing, at, RUNS | stage << 4);
    let [low, high] = halves(shader.piece.address);
    let registers = shader.compiled.registers.into();
    let values = [registers, group, high, low];
    words.run(Engine::Drawing, at + 0x0C, &values);
    if generation >= Generation::Ampere {
        let blocks = shader.code_bytes.div_ceil(BLOCK).min(MOST_AHEAD);
        words.one(Engine::Drawing, at + 0x1C, blocks);
    }
}

fn write_vertex(words: &mut Words, shader: &Loaded, facts: &VertexFacts, generation: Generation) {
    write_shader(words, VERTICES, VERTEX_GROUP, shader, generation);
    let culls = u32::from(facts.cull_distances);
    let tested = u32::from(facts.clip_distances) | culls;
    words.one(Engine::Drawing, draw::CLIPPED_DISTANCES, tested);
    let ways = (0..8).fold(0, |all, place| all | (culls >> place & 1) << (4 * place));
    words.one(Engine::Drawing, draw::CULLED_DISTANCES, ways);
    let has_size = facts.has_point_size.into();
    words.one(Engine::Drawing, draw::HAS_POINT_SIZE, has_size);
}

fn write_fragment(
    words: &mut Words,
    fragment: Option<&(Loaded, FragmentFacts)>,
    generation: Generation,
) {
    let Some((shader, facts)) = fragment else {
        words.one(
            Engine::Drawing,
            draw::SHADERS + FRAGMENTS * 64,
            FRAGMENTS << 4,
        );
        words.one(Engine::Drawing, draw::EARLY_TESTS, 0);
        words.one(Engine::Drawing, draw::HIDDEN_BOUNDS, 0);
        return;
    };
    write_shader(words, FRAGMENTS, FRAGMENT_GROUP, shader, generation);
    words.one(Engine::Drawing, draw::EARLY_TESTS, facts.early_tests.into());
    let writes = |bounded: DepthPromise| {
        let is_bounded = facts.depth == bounded || facts.depth == DepthPromise::Unchanged;
        u32::from(facts.has_depth && !is_bounded)
    };
    let open = writes(DepthPromise::Greater) | writes(DepthPromise::Less) << 4;
    words.one(Engine::Drawing, draw::HIDDEN_BOUNDS, open);
}

fn write_attributes(words: &mut Words, state: &RenderState) -> Result<(), GpuError> {
    const NOTHING: u32 = 1 << 6 | 1 << 21 | 7 << 27;
    const MOST_OFFSET: u32 = (1 << 14) - 1;
    const MOST_BUFFERS: u8 = 32;
    let mut values = [NOTHING; MOST_ATTRIBUTES];
    if state.attributes.len() > MOST_ATTRIBUTES {
        return Err(GpuError::Unsupported("so many attributes"));
    }
    for (value, own) in values.iter_mut().zip(&state.attributes) {
        let is_near = own.offset <= MOST_OFFSET && own.buffer < MOST_BUFFERS;
        let format = fetched_bits(&own.format).filter(|_| is_near);
        let format = format.ok_or(GpuError::Unsupported("an attribute's format"))?;
        *value = u32::from(own.buffer) | own.offset << 7 | format;
        let buffer = u32::from(own.buffer);
        let is_shared = own.instances.is_some().into();
        words.one(Engine::Drawing, draw::IS_INSTANCED + buffer * 4, is_shared);
        let steps = own.instances.unwrap_or(0);
        let frequency = draw::VERTICES + buffer * 16 + 12;
        words.one(Engine::Drawing, frequency, steps);
    }
    words.run(Engine::Drawing, draw::ATTRIBUTES, &values);
    Ok(())
}

fn write_samples(words: &mut Words, state: &RenderState, facts: Option<&FragmentFacts>) {
    const ENDS_EACH_PASS: u32 = 1 << 4;
    let own = &state.multisampling;
    let samples = own.samples.max(1);
    words.one(Engine::Drawing, draw::SAMPLES, sample_code(samples));
    let passes = match facts.is_some_and(|facts| facts.is_by_sample) && samples > 1 {
        true => samples | ENDS_EACH_PASS,
        false => 1,
    };
    words.one(Engine::Drawing, draw::PASSES, passes);
    let place = |number: usize| {
        let sample = number % samples as usize;
        match &own.places {
            Some(places) => places[sample].map(|side| side.min(15)),
            None => usual_place(samples, sample),
        }
    };
    let places: [u32; 4] = core::array::from_fn(|word| {
        (0..4).fold(0, |all, within| {
            let [across, down] = place(word * 4 + within);
            all | u32::from(across | down << 4) << (8 * within)
        })
    });
    words.run(Engine::Drawing, draw::SAMPLE_PLACES, &places);
    let alpha = u32::from(own.alpha_covers) | u32::from(own.alpha_becomes_one) << 4;
    words.one(Engine::Drawing, draw::ALPHA_USES, alpha);
}

const fn factor_code(factor: Factor) -> u32 {
    match factor {
        Factor::Zero => 0x4000,
        Factor::One => 0x4001,
        Factor::SourceColour => 0x4300,
        Factor::OneMinusSourceColour => 0x4301,
        Factor::SourceAlpha => 0x4302,
        Factor::OneMinusSourceAlpha => 0x4303,
        Factor::TargetAlpha => 0x4304,
        Factor::OneMinusTargetAlpha => 0x4305,
        Factor::TargetColour => 0x4306,
        Factor::OneMinusTargetColour => 0x4307,
        Factor::SourceAlphaSaturated => 0x4308,
        Factor::Constant => 0xC001,
        Factor::OneMinusConstant => 0xC002,
        Factor::ConstantAlpha => 0xC003,
        Factor::OneMinusConstantAlpha => 0xC004,
        Factor::SecondColour => 0xC900,
        Factor::OneMinusSecondColour => 0xC901,
        Factor::SecondAlpha => 0xC902,
        Factor::OneMinusSecondAlpha => 0xC903,
    }
}

const fn operation_code(operation: BlendOperation) -> u32 {
    match operation {
        BlendOperation::Add => 0x8006,
        BlendOperation::Least => 0x8007,
        BlendOperation::Most => 0x8008,
        BlendOperation::Subtract => 0x800A,
        BlendOperation::SubtractFromTarget => 0x800B,
    }
}

const fn logic_code(operation: LogicOperation) -> u32 {
    match operation {
        LogicOperation::Clear => 0x1500,
        LogicOperation::And => 0x1501,
        LogicOperation::AndReversed => 0x1502,
        LogicOperation::Copy => 0x1503,
        LogicOperation::AndInverted => 0x1504,
        LogicOperation::Keep => 0x1505,
        LogicOperation::Xor => 0x1506,
        LogicOperation::Or => 0x1507,
        LogicOperation::Nor => 0x1508,
        LogicOperation::Equal => 0x1509,
        LogicOperation::Invert => 0x150A,
        LogicOperation::OrReversed => 0x150B,
        LogicOperation::CopyInverted => 0x150C,
        LogicOperation::OrInverted => 0x150D,
        LogicOperation::Nand => 0x150E,
        LogicOperation::Set => 0x150F,
    }
}

fn write_blending(words: &mut Words, state: &RenderState) {
    const ALPHA_ALONE: u32 = 1;
    let part = |own: &BlendPart| {
        [
            operation_code(own.operation),
            factor_code(own.source),
            factor_code(own.target),
        ]
    };
    let blend = |target: &ColourTarget| {
        let is_blended = texel_format(target.format, false).is_some_and(|own| own.is_blended());
        target.blend.as_ref().filter(|_| is_blended).copied()
    };
    for place in 0..MOST_COLOURS {
        let target = state.targets.get(place).and_then(Option::as_ref);
        let own = target.and_then(blend).filter(|_| state.logic.is_none());
        let place = place as u32;
        let at = draw::BLENDS + place * 4;
        words.one(Engine::Drawing, at, own.is_some().into());
        if let Some([colour, alpha]) = own {
            let mut values = [ALPHA_ALONE; 7];
            values[1..4].copy_from_slice(&part(&colour));
            values[4..].copy_from_slice(&part(&alpha));
            let at = draw::BLENDING + place * 32;
            words.run(Engine::Drawing, at, &values);
        }
    }
    let logic = state
        .logic
        .map_or([0, logic_code(LogicOperation::Copy)], |logic| {
            [1, logic_code(logic)]
        });
    words.run(Engine::Drawing, draw::LOGIC, &logic);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_memory_has_a_few_sizes() {
        let sizes = shared_sizes(Generation::Ampere);
        assert_eq!(shared_size(sizes, 0), 0);
        assert_eq!(shared_size(sizes, 9 << 10), 16);
        assert_eq!(shared_size(sizes, 1 << 20), 100);
        assert_eq!(shared_size(shared_sizes(Generation::Turing), 0), 32);
    }

    #[test]
    fn logic_is_numbered_by_what_it_does() {
        assert_eq!(logic_code(LogicOperation::AndReversed), 0x1502);
        assert_eq!(LogicOperation::AndReversed.apply(0b1100, 0b1010), 0b0100);
        assert_eq!(logic_code(LogicOperation::OrInverted), 0x150D);
    }
}
