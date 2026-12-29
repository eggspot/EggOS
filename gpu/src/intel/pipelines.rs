//! Pipelines: shaders compiled for the GPU and placed in memory, and the words that set up what
//! no command changes.

use super::IntelDriver;
use super::code::{load, store};
use super::formats::{fetched_code, surface_format};
use super::words::{Words, code};
use crate::cache::key_of;
use crate::driver::{CodeCache, GpuError, RenderParts};
use crate::near::Piece;
use crate::pipeline::{BlendOperation, BlendPart, ColourTarget, Factor, Raster, RenderState};
use alloc::borrow::Cow;
use alloc::vec::Vec;
use eggos_shader_compiler::intel::{
    Compiled, ComputeFacts, FragmentFacts, Generation, IntelOptions, POINT_COORDINATE, StageFacts,
    VertexFacts, compile,
};
use eggos_shader_compiler::ir::{DepthPromise, Shader, Slot};

const CODE_ALIGNMENT: u64 = 64;
/// Bytes after the code that the GPU may read ahead.
const READ_AHEAD: usize = 256;
/// What Panther Lake calls all 128 registers of a thread.
const EVERY_REGISTER: u32 = 3;

/// A shader that the GPU can run.
#[derive(Debug)]
pub(super) struct Loaded {
    pub piece: Piece,
    pub compiled: Compiled,
}

impl Loaded {
    fn new(
        driver: &IntelDriver,
        shader: &Shader,
        options: &IntelOptions<'_>,
        cache: &dyn CodeCache,
    ) -> Result<Self, GpuError> {
        let mut compiled = compiled(shader, options, cache)?;
        let bytes = compiled.code.len() * 4 + READ_AHEAD;
        let piece = driver.code.piece(bytes as u64, CODE_ALIGNMENT)?;
        piece.write_words(0, &compiled.code);
        piece.write_words(compiled.code.len() as u64 * 4, &[0; READ_AHEAD / 4]);
        compiled.code = Vec::new();
        Ok(Self { piece, compiled })
    }

    /// Where it starts, from the start of the range of 4 GB.
    pub(super) const fn start(&self) -> u32 {
        self.piece.address as u32
    }

    /// The low half of the address of the constants after the code.
    pub(super) const fn constants(&self) -> u32 {
        self.start() + self.compiled.first_constant * 4
    }

    /// The registers of 32 bytes that the driver's words fill.
    pub(super) fn word_registers(&self, generation: Generation) -> u32 {
        let words = self.compiled.user_data.len() as u32;
        match generation >= Generation::Xe2 {
            true => words.div_ceil(16) * 2,
            false => words.div_ceil(8),
        }
    }
}

fn compiled(
    shader: &Shader,
    options: &IntelOptions<'_>,
    cache: &dyn CodeCache,
) -> Result<Compiled, GpuError> {
    let around = (
        options.generation,
        options.address_high,
        options.attributes,
        options.passed,
        options.targets,
        options.is_alpha_coverage,
        options.is_coarse,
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
    /// How many threads a workgroup has, and which lanes of the last run.
    pub threads: u32,
    pub last_lanes: u32,
}

impl ComputeNative {
    pub(super) fn new(
        driver: &IntelDriver,
        shader: &Shader,
        cache: &dyn CodeCache,
    ) -> Result<Self, GpuError> {
        let options = IntelOptions {
            address_high: driver.near.high(),
            ..IntelOptions::new(driver.generation)
        };
        let shader = Loaded::new(driver, shader, &options, cache)?;
        let StageFacts::Compute(facts) = shader.compiled.stage else {
            return Err(GpuError::Invalid("a shader of another stage"));
        };
        let lanes = u32::from(shader.compiled.lanes);
        let invocations: u32 = facts.workgroup.iter().product();
        let threads = invocations.div_ceil(lanes);
        if threads > driver.threads_in_group {
            return Err(GpuError::Unsupported("a workgroup of so many invocations"));
        }
        let left = invocations % lanes;
        let last = if left == 0 { lanes } else { left };
        Ok(Self {
            shader,
            facts,
            threads,
            last_lanes: u32::MAX >> (u32::BITS - last),
        })
    }

    /// The words that describe the program to the unit that starts threads.
    pub(super) fn descriptor(&self, driver: &IntelDriver) -> [u32; 8] {
        const NO_PREEMPTION: u32 = 1 << 20;
        let generation = driver.generation;
        let shared = shared_code(self.shader.compiled.shared_bytes);
        let barrier = u32::from(self.facts.has_barrier);
        let mut words = [0; 8];
        words[0] = self.shader.start();
        if generation >= Generation::Gfx12Half {
            let wanted = self.wanted_shared(driver);
            if generation >= Generation::Xe3 {
                words[2] = EVERY_REGISTER << 26;
            }
            words[5] = self.threads | shared << 16 | barrier << 28;
            match generation >= Generation::Xe2 {
                true => words[7] = roomy_shared_code(wanted),
                false => words[6] = 8 + arc_shared_code(wanted),
            }
            return words;
        }
        if generation == Generation::Gfx12 {
            words[2] = NO_PREEMPTION;
        }
        const ONE_FOR_EACH_THREAD: u32 = 1 << 16;
        words[5] = ONE_FOR_EACH_THREAD;
        words[6] = self.threads | shared << 16 | barrier << 21;
        words[7] = self.shader.word_registers(generation);
        words
    }

    /// The shared memory of all workgroups that run in a part of the GPU at once.
    fn wanted_shared(&self, driver: &IntelDriver) -> u32 {
        let own = self.shader.compiled.shared_bytes;
        let groups = (driver.threads_in_part / self.threads).max(1);
        own.saturating_mul(groups)
    }
}

/// The code of the shared memory of a workgroup.
const fn shared_code(bytes: u32) -> u32 {
    match bytes {
        0 => 0,
        1..=1024 => 1,
        _ => bytes.next_power_of_two().ilog2() - 9,
    }
}

/// Codes of the sizes that parts of the GPU keep for all workgroups.
fn size_code(bytes: u32, sizes: &[u32]) -> u32 {
    let place = sizes.iter().position(|size| bytes <= size << 10);
    place.unwrap_or(sizes.len() - 1) as u32
}

fn arc_shared_code(bytes: u32) -> u32 {
    size_code(bytes, &[0, 16, 32, 64, 96, 128])
}

fn roomy_shared_code(bytes: u32) -> u32 {
    size_code(bytes, &[0, 16, 32, 64, 96, 128, 160, 192, 224, 256, 384])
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
    /// The room for a vertex, in units of 64 bytes.
    pub vertex_units: u32,
    /// Which channels of each target may be written, four bits each.
    pub written: u32,
}

impl RenderNative {
    pub(super) fn new(
        driver: &IntelDriver,
        parts: &RenderParts<'_>,
        cache: &dyn CodeCache,
    ) -> Result<Self, GpuError> {
        let generation = driver.generation;
        let state = parts.state;
        let samples = state.multisampling.samples.max(1);
        let mut targets = [false; 8];
        let mut written = 0;
        for (place, target) in state.targets.iter().enumerate().take(targets.len()) {
            let Some(target) = target else { continue };
            let format = surface_format(target.format, false, generation);
            if !format.is_some_and(|format| format.is_target) {
                return Err(GpuError::Unsupported("a colour's format"));
            }
            targets[place] = true;
            written |= u32::from(target.written & 0xF) << (4 * place);
        }
        let mut options = IntelOptions {
            address_high: driver.near.high(),
            targets,
            is_alpha_coverage: state.multisampling.alpha_covers,
            samples,
            ..IntelOptions::new(generation)
        };
        let fragment = match parts.fragment {
            Some(shader) if !state.raster.discards_all => {
                let shader = for_samples(shader, state, samples);
                let own = Loaded::new(driver, &shader, &options, cache)?;
                let StageFacts::Fragment(facts) = own.compiled.stage.clone() else {
                    return Err(GpuError::Invalid("a shader of another stage"));
                };
                Some((own, facts))
            }
            _ => None,
        };
        let facts = fragment.as_ref().map(|(_, facts)| facts);
        let passed: Vec<Slot> = facts
            .iter()
            .flat_map(|facts| &facts.passed)
            .map(|one| one.slot)
            .collect();
        let attributes: Vec<Slot> = state.attributes.iter().map(|own| own.slot).collect();
        options.passed = &passed;
        options.attributes = &attributes;
        let vertex = Loaded::new(driver, parts.vertex, &options, cache)?;
        let StageFacts::Vertex(vertex_facts) = vertex.compiled.stage.clone() else {
            return Err(GpuError::Invalid("a shader of another stage"));
        };
        let mut words = Words::new(generation);
        let elements = write_elements(&mut words, state, &vertex_facts)?;
        write_fragment(&mut words, facts, state, &vertex_facts);
        let slots = u32::from(vertex_facts.slots).max(elements);
        Ok(Self {
            vertex,
            vertex_facts,
            fragment,
            words: words.list,
            state: state.clone(),
            vertex_units: slots.div_ceil(4),
            written,
        })
    }

    pub(super) fn fragment_facts(&self) -> Option<&FragmentFacts> {
        self.fragment.as_ref().map(|(_, facts)| facts)
    }

    /// The body of the command that names the vertex shader. `scratch` is what goes in the two
    /// words for it.
    pub(super) fn vertex_words(&self, driver: &IntelDriver, scratch: [u32; 2]) -> [u32; 8] {
        const COUNTS: u32 = 1 << 10;
        const EIGHT_LANES: u32 = 1 << 2;
        const RUNS: u32 = 1;
        let generation = driver.generation;
        let facts = &self.vertex_facts;
        let read = input_rows(facts, self.state.attributes.len() as u32);
        let threads = driver.vertex_threads - 1;
        let threads = match generation >= Generation::Gfx11 {
            true => threads << 22,
            false => threads << 23,
        };
        let lanes = match generation >= Generation::Xe2 {
            true => 0,
            false => EIGHT_LANES,
        };
        let first = u32::from(self.vertex.compiled.first_words);
        let (clips, culls) = (facts.clip_distances, facts.cull_distances);
        let clipped = (1u32 << clips) - 1;
        let culled = ((1u32 << culls) - 1) << clips;
        [
            self.vertex.start(),
            0,
            registers(generation),
            scratch[0],
            scratch[1],
            read.first << 4 | read.count << 11 | first << 20,
            threads | COUNTS | lanes | RUNS,
            culled | clipped << 8,
        ]
    }

    /// The same for the fragment shader.
    pub(super) fn fragment_words(&self, driver: &IntelDriver, scratch: [u32; 2]) -> [u32; 11] {
        const WHOLE_QUADS: u32 = 1 << 30;
        const HAS_WORDS: u32 = 1 << 11;
        let mut words = [0; 11];
        let threads = (driver.fragment_threads - 1) << 23;
        let Some((shader, _)) = &self.fragment else {
            words[5] = threads;
            return words;
        };
        let generation = driver.generation;
        let first = u32::from(shader.compiled.first_words) << 16;
        words[0] = shader.start();
        words[2] = WHOLE_QUADS | registers(generation);
        words[3] = scratch[0];
        words[4] = scratch[1];
        words[5] = threads;
        words[6] = first;
        if generation >= Generation::Xe2 {
            const RUNS: u32 = 1;
            const SIXTEEN_FROM_ONE: u32 = 3 << 24;
            words[0] |= RUNS;
            words[6] |= SIXTEEN_FROM_ONE;
        } else {
            let lanes = if shader.compiled.lanes == 16 { 2 } else { 1 };
            let has_words = !shader.compiled.user_data.is_empty();
            words[5] |= lanes | if has_words { HAS_WORDS } else { 0 };
        }
        words
    }

    /// The word with what else the GPU has to know of the fragment shader.
    pub(super) fn fragment_extras(&self, generation: Generation, counts_samples: bool) -> u32 {
        const RUNS: u32 = 1 << 31;
        let Some(facts) = self.fragment_facts() else {
            return 0;
        };
        let covers = self.state.multisampling.alpha_covers;
        let gives_up = facts.gives_up || facts.has_sample_mask || covers;
        let depth = match (facts.has_depth, facts.depth) {
            (false, _) | (_, DepthPromise::Unchanged) => 0,
            (_, DepthPromise::Any) => 1,
            (_, DepthPromise::Greater) => 2,
            (_, DepthPromise::Less) => 3,
        };
        let has_inputs = !facts.passed.is_empty() && generation < Generation::Xe2;
        u32::from(facts.starts_with_coverage)
            | u32::from(facts.has_effects || counts_samples) << 2
            | u32::from(facts.has_stencil) << 5
            | u32::from(facts.is_by_sample) << 6
            | u32::from(has_inputs) << 8
            | u32::from(facts.starts_with_w) << 23
            | u32::from(facts.starts_with_depth) << 24
            | depth << 26
            | u32::from(gives_up) << 28
            | u32::from(facts.has_sample_mask) << 29
            | RUNS
    }
}

const fn registers(generation: Generation) -> u32 {
    match generation {
        Generation::Xe3 => EVERY_REGISTER,
        _ => 0,
    }
}

/// The shader as it is run for each sample, where the program wants that and it doesn't say so.
fn for_samples<'a>(shader: &'a Shader, state: &RenderState, samples: u32) -> Cow<'a, Shader> {
    let wanted = state.multisampling.shades_samples;
    let is_wanted = wanted.is_some_and(|part| part.get() * samples as f32 > 1.0);
    if !is_wanted || shader.execution.per_sample {
        return Cow::Borrowed(shader);
    }
    let mut own = shader.clone();
    own.execution.per_sample = true;
    Cow::Owned(own)
}

/// The rows of eight numbers that a vertex shader starts with.
struct Rows {
    first: u32,
    count: u32,
}

/// How many elements there are before the one with the numbers of the vertex and instance.
fn elements_before(facts: &VertexFacts, attributes: u32) -> u32 {
    match facts.is_pulled {
        true => attributes.next_multiple_of(2),
        false => attributes,
    }
}

fn input_rows(facts: &VertexFacts, attributes: u32) -> Rows {
    let numbers = u32::from(facts.has_vertex_number) + u32::from(facts.has_instance_number);
    if facts.is_pulled {
        return Rows {
            first: elements_before(facts, attributes) / 2,
            count: numbers.div_ceil(8).max(1),
        };
    }
    let given: u32 = facts.components.iter().map(|own| own.count_ones()).sum();
    Rows {
        first: 0,
        count: (given + numbers).div_ceil(8).max(1),
    }
}

/// Where each component of an element comes from.
mod component {
    pub(super) const FETCHED: u32 = 1;
    pub(super) const ZERO: u32 = 2;
    pub(super) const ONE: u32 = 3;
    pub(super) const WHOLE_ONE: u32 = 4;
}

fn element_word(components: [u32; 4]) -> u32 {
    let [x, y, z, w] = components;
    x << 28 | y << 24 | z << 20 | w << 16
}

/// Says what is fetched for each vertex; how many elements that are.
fn write_elements(
    words: &mut Words,
    state: &RenderState,
    facts: &VertexFacts,
) -> Result<u32, GpuError> {
    use eggos_shader_compiler::attributes::{AttributeKind, AttributeLayout};
    const IS_THERE: u32 = 1 << 25;
    const MOST_OFFSET: u32 = 2047;
    const TWO_WORDS: u32 = 135;
    let nothing = [
        IS_THERE | TWO_WORDS << 16,
        element_word([component::ZERO; 4]),
    ];
    let mut elements = Vec::new();
    let mut wanted = Vec::new();
    for (place, own) in state.attributes.iter().enumerate() {
        let format = fetched_code(&own.format).filter(|_| own.offset <= MOST_OFFSET);
        let format = format.ok_or(GpuError::Unsupported("an attribute's format"))?;
        let count = match own.format.layout {
            AttributeLayout::Tens => 4,
            AttributeLayout::Elevens => 3,
            _ => usize::from(own.format.components),
        };
        let last = match own.format.kind {
            AttributeKind::Whole { .. } => component::WHOLE_ONE,
            _ => component::ONE,
        };
        let missing = [component::ZERO, component::ZERO, component::ZERO, last];
        let from = |place: usize| match place < count {
            true => component::FETCHED,
            false => missing[place],
        };
        let buffer = u32::from(own.buffer);
        elements.push([
            own.offset | format << 16 | IS_THERE | buffer << 26,
            element_word([0, 1, 2, 3].map(from)),
        ]);
        wanted.push(match facts.is_pulled {
            true => 0xF,
            false => facts.components.get(place).copied().unwrap_or(0).into(),
        });
        let (is_shared, steps) = match own.instances {
            Some(instances) => (1u32 << 8, instances),
            None => (0, 0),
        };
        words.command(code::VERTEX_INSTANCING, &[place as u32 | is_shared, steps]);
    }
    let before = elements_before(facts, elements.len() as u32);
    if before as usize > elements.len() {
        words.command(code::VERTEX_INSTANCING, &[elements.len() as u32, 0]);
        elements.push(nothing);
        wanted.push(0xF);
    }
    let second = u32::from(facts.has_vertex_number);
    let numbers = second | u32::from(facts.has_instance_number) << second;
    let mut places = 0;
    if numbers != 0 || elements.is_empty() {
        let own = elements.len() as u32;
        words.command(code::VERTEX_INSTANCING, &[own, 0]);
        elements.push(nothing);
        wanted.push(if numbers == 0 { 0xF } else { numbers });
        const FOR_VERTICES: u32 = 1 << 15;
        const FOR_INSTANCES: u32 = 1 << 31;
        if facts.has_vertex_number {
            places |= own | FOR_VERTICES;
        }
        if facts.has_instance_number {
            places |= own << 16 | second << 29 | FOR_INSTANCES;
        }
    }
    let count = elements.len() as u32;
    words.command(code::VERTEX_ELEMENTS, elements.as_flattened());
    words.command(code::VERTEX_NUMBERS, &[places]);
    if words.generation >= Generation::Gfx11 {
        words.command(code::MORE_VERTEX_NUMBERS, &[0, 0]);
    }
    let mut packing = [0u32; 4];
    for (place, own) in wanted.iter().enumerate().take(32) {
        packing[place / 8] |= own << (place % 8 * 4);
    }
    words.command(code::VERTEX_PACKING, &packing);
    Ok(count)
}

/// Sets up the fragment shader's inputs and when it runs.
fn write_fragment(
    words: &mut Words,
    facts: Option<&FragmentFacts>,
    state: &RenderState,
    vertex: &VertexFacts,
) {
    const COUNTS: u32 = 1 << 31;
    const LINES_OF_A_PIXEL: u32 = 1 << 6;
    const WALKS_IN_LARGE_TILES: u32 = 1 << 23 | 2 << 24;
    const BEFORE_THE_SHADER: u32 = 2 << 21;
    const RUNS_ANYWAY: u32 = 1 << 21;
    let is_half = words.generation >= Generation::Gfx12Half;
    let mut own = COUNTS | LINES_OF_A_PIXEL | u32::from(state.raster.stipple.is_some()) << 3;
    if is_half {
        own |= WALKS_IN_LARGE_TILES;
    }
    let (mut inputs, mut flat, mut points, mut has_values) = (0, 0u32, 0u32, false);
    if let Some(facts) = facts {
        own |= u32::from(facts.ways) << 11;
        own |= match (facts.early_tests, facts.has_effects) {
            (true, _) => BEFORE_THE_SHADER,
            (false, true) => RUNS_ANYWAY,
            (false, false) => 0,
        };
        inputs = facts.passed.len() as u32;
        for (place, one) in facts.passed.iter().enumerate() {
            flat |= u32::from(one.is_flat) << place;
            points |= u32::from(one.slot == POINT_COORDINATE) << place;
        }
        has_values = facts.has_vertex_values;
    }
    words.command(code::FRAGMENTS, &[own]);
    const SAYS_WHERE: u32 = 0b11 << 28;
    const EVERY_COMPONENT: u32 = u32::MAX;
    let first = u32::from(vertex.first_passed) / 2;
    let count = inputs.div_ceil(2).max(1);
    let read = first << 5 | count << 11 | inputs << 22 | SAYS_WHERE | u32::from(has_values) << 31;
    let inputs = [read, points, flat, EVERY_COMPONENT, EVERY_COMPONENT];
    words.command(code::FRAGMENT_INPUTS, &inputs);
    words.command(code::INPUT_ORDER, &[0; 10]);
    if let Some((times, pattern)) = state.raster.stipple {
        let times = u32::from(times.max(1));
        let body = [u32::from(pattern), times | (1 << 16) / times << 15];
        words.command(code::LINE_STIPPLE, &body);
    }
}

const fn factor_code(factor: Factor) -> u32 {
    match factor {
        Factor::One => 1,
        Factor::SourceColour => 2,
        Factor::SourceAlpha => 3,
        Factor::TargetAlpha => 4,
        Factor::TargetColour => 5,
        Factor::SourceAlphaSaturated => 6,
        Factor::Constant => 7,
        Factor::ConstantAlpha => 8,
        Factor::SecondColour => 9,
        Factor::SecondAlpha => 10,
        Factor::Zero => 17,
        Factor::OneMinusSourceColour => 18,
        Factor::OneMinusSourceAlpha => 19,
        Factor::OneMinusTargetAlpha => 20,
        Factor::OneMinusTargetColour => 21,
        Factor::OneMinusConstant => 23,
        Factor::OneMinusConstantAlpha => 24,
        Factor::OneMinusSecondColour => 25,
        Factor::OneMinusSecondAlpha => 26,
    }
}

/// The codes of a part's operation and factors.
fn blend_codes(part: BlendPart) -> [u32; 3] {
    let operation = match part.operation {
        BlendOperation::Add => 0,
        BlendOperation::Subtract => 1,
        BlendOperation::SubtractFromTarget => 2,
        BlendOperation::Least => 3,
        BlendOperation::Most => 4,
    };
    let ignores_factors = matches!(part.operation, BlendOperation::Least | BlendOperation::Most);
    let code = |factor| match ignores_factors {
        true => factor_code(Factor::One),
        false => factor_code(factor),
    };
    [operation, code(part.source), code(part.target)]
}

const fn logic_code(logic: crate::pipeline::LogicOperation) -> u32 {
    use crate::pipeline::LogicOperation as L;
    match logic {
        L::Clear => 0,
        L::Nor => 1,
        L::AndInverted => 2,
        L::CopyInverted => 3,
        L::AndReversed => 4,
        L::Invert => 5,
        L::Xor => 6,
        L::Nand => 7,
        L::And => 8,
        L::Equal => 9,
        L::Keep => 10,
        L::OrInverted => 11,
        L::Copy => 12,
        L::OrReversed => 13,
        L::Or => 14,
        L::Set => 15,
    }
}

/// How the first target is blended, and all of them: the word of the command, and the state.
pub(super) fn blend_words(state: &RenderState, written: u32) -> (u32, [u32; 17]) {
    const COVERS: u32 = 1 << 31;
    const APART: u32 = 1 << 30;
    const BECOMES_ONE: u32 = 1 << 29;
    const DITHERS_COVERAGE: u32 = 1 << 28;
    const CLAMPS: u32 = 0b11 | 2 << 2;
    let samples = &state.multisampling;
    let covers = samples.alpha_covers;
    let is_apart = |target: &ColourTarget| {
        target
            .blend
            .is_some_and(|[colour, alpha]| blend_codes(colour) != blend_codes(alpha))
    };
    let has_apart = state.targets.iter().flatten().any(is_apart);
    let mut all = [0; 17];
    all[0] = if has_apart { APART } else { 0 }
        | if covers { COVERS | DITHERS_COVERAGE } else { 0 }
        | if samples.alpha_becomes_one {
            BECOMES_ONE
        } else {
            0
        };
    let mut command = if covers { COVERS } else { 0 } | u32::from(has_apart) << 7;
    for (place, target) in state.targets.iter().enumerate().take(8) {
        let channels = match target {
            Some(_) => written >> (4 * place) & 0xF,
            None => 0,
        };
        let [red, green, blue, alpha] = [0, 1, 2, 3].map(|channel| !channels >> channel & 1);
        let mut first = blue | green << 1 | red << 2 | alpha << 3;
        let mut second = CLAMPS;
        if let Some(logic) = state.logic {
            second |= 1 << 31 | logic_code(logic) << 27;
        } else if let Some([colour, alpha]) = target.and_then(|target| target.blend) {
            let [operation, source, own] = blend_codes(colour);
            let [alpha_operation, alpha_source, alpha_own] = blend_codes(alpha);
            first |= 1 << 31
                | source << 26
                | own << 21
                | operation << 18
                | alpha_source << 13
                | alpha_own << 8
                | alpha_operation << 5;
            if place == 0 {
                command |= 1 << 29 | alpha_source << 24 | alpha_own << 19 | source << 14 | own << 9;
            }
        }
        if channels != 0 {
            command |= 1 << 30;
        }
        all[1 + 2 * place] = first;
        all[2 + 2 * place] = second;
    }
    (command, all)
}

/// Which vertex gives a primitive its flat values, for the units that clip and set up: the
/// codes for lists and strips of triangles, for lines, for fans, and since Battlemage for the
/// odd triangles of a strip.
pub(super) fn provoking(raster: &Raster, generation: Generation) -> [u32; 4] {
    match (raster.provokes_last, generation >= Generation::Xe2) {
        (false, _) => [0, 0, 1, 0],
        (true, false) => [2, 1, 2, 0],
        (true, true) => [2, 1, 2, 2],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::Format;

    #[test]
    fn shared_memory_has_codes_by_size() {
        assert_eq!([0, 1, 1025, 32768].map(shared_code), [0, 1, 2, 6]);
        assert_eq!(arc_shared_code(100 << 10), 5);
        assert_eq!(roomy_shared_code(1 << 20), 10);
    }

    #[test]
    fn channels_that_aren_t_written_are_shut() {
        let part = BlendPart {
            source: Factor::SourceAlpha,
            target: Factor::OneMinusSourceAlpha,
            operation: BlendOperation::Add,
        };
        let mut state = crate::clears::ClearKey::default().state();
        state.targets = alloc::vec![
            None,
            Some(ColourTarget {
                format: Format::Rgba8Unorm,
                blend: Some([part; 2]),
                written: 0b0111,
            }),
        ];
        let (command, all) = blend_words(&state, 0b0111_0000);
        assert_eq!(command, 1 << 30);
        assert_eq!(all[1] & 0xF, 0xF);
        assert_eq!(all[3] & 0xF, 1 << 3);
        assert_eq!(all[3] >> 26, 1 << 5 | 3);
        assert_eq!(all[3] >> 21 & 0x1F, 19);
    }
}
