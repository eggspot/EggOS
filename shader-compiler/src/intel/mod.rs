//! The compiler's back end for Intel's GPUs, from Skylake to Xe3.
//!
//! It takes vertex, fragment and compute shaders; the other stages have been written as compute
//! before. A driver gives [`compile`] the shader with its resources in tables and gets the
//! code, what to put in the registers the shader starts with, and how to set up the stage.
//! Everything the driver names by the low half of an address is in one range of 4 GiB, whose
//! high half is [`IntelOptions::address_high`]. The word of a table that stands for an image or
//! a sampler is what the hardware's message takes: the offset of its state in the driver's heap
//! of surfaces or samplers.

mod abilities;
mod alu;
mod arguments;
mod encode;
mod expand;
mod flow;
mod glue;
mod images;
mod instruction;
mod lanes;
mod memory;
mod opcodes;
mod placement;
mod prepare;
mod scoreboard;
mod select;
mod stages;
#[cfg(test)]
mod tests;
mod texels;

pub use crate::passes::hardware::POINT_COORDINATE;
pub use prepare::Passed;
use prepare::{Prepared, own, prepare};
pub use texels::{SurfaceTexel, surface_texel};

use crate::ir::{DepthPromise, Kind, Shader, Slot, Stage, SystemValue, slot};
use crate::machine::allocate::allocate;
use crate::machine::schedule::schedule;
use crate::machine::{Program, Register, clean};
use crate::passes::{
    Divergence, carry_truths_as_words, gather_outputs, lower, optimise, order_quads, place_arrays,
    place_samples, remove_dead, write_out_scans,
};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use arguments::{Argument, Layout, Stated, lay_out};
use glue::{IntelMover, IntelTiming};
use instruction::{ADDRESS, FLAG, IntelInstruction, SCALAR, VECTOR};
use select::{Held, Selector};

/// A family of GPUs with the same instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Generation {
    /// Broxton and Gemini Lake, which multiply whole numbers in halves.
    Gfx9Small,
    /// Skylake to Comet Lake.
    Gfx9,
    /// Ice Lake and Elkhart Lake.
    Gfx11,
    /// Tiger Lake to Raptor Lake.
    Gfx12,
    /// Arc Alchemist, Meteor Lake and Arrow Lake.
    Gfx12Half,
    /// Battlemage and Lunar Lake.
    Xe2,
    /// Panther Lake.
    Xe3,
}

/// How many registers a thread has.
const REGISTERS: u16 = 128;

impl Generation {
    const fn is_xe(self) -> bool {
        !matches!(self, Self::Gfx9Small | Self::Gfx9 | Self::Gfx11)
    }

    const fn is_nine(self) -> bool {
        matches!(self, Self::Gfx9Small | Self::Gfx9)
    }

    /// Whether memory is reached through one unit for loads and stores of every kind.
    const fn has_lsc(self) -> bool {
        matches!(self, Self::Gfx12Half | Self::Xe2 | Self::Xe3)
    }

    const fn is_xe2(self) -> bool {
        matches!(self, Self::Xe2 | Self::Xe3)
    }

    /// The size of one register.
    const fn register_bytes(self) -> u8 {
        match self {
            Self::Xe2 | Self::Xe3 => 64,
            _ => 32,
        }
    }
}

/// How a thread's registers are divided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    generation: Generation,
    lanes: u8,
    /// How many of the first registers hold what all lanes share.
    shared: u16,
}

impl Shape {
    /// How many registers a word for each lane takes.
    const fn row(self) -> u8 {
        self.lanes * 4 / self.generation.register_bytes()
    }

    /// The registers for each lane's own words.
    const fn rows(self) -> u16 {
        REGISTERS - self.shared
    }

    /// The words in the registers all lanes share.
    const fn words(self) -> u16 {
        self.shared * (self.generation.register_bytes() / 4) as u16
    }

    /// The flags, of 16 bits each.
    const fn flags(self) -> u16 {
        if self.generation.is_xe2() { 8 } else { 4 }
    }

    const fn unit_bytes(self, file: u8) -> u32 {
        match file {
            SCALAR => 4,
            VECTOR => self.generation.register_bytes() as u32,
            FLAG | ADDRESS => 2,
            _ => 1,
        }
    }

    /// Where a register starts, with all of its kind laid out one after another.
    fn byte_of(self, register: Register) -> u32 {
        let first = match register.file {
            VECTOR => self.shared,
            _ => 0,
        };
        u32::from(first + register.at()) * self.unit_bytes(register.file)
    }

    fn bytes(self, register: Register) -> u32 {
        u32::from(register.size) * self.unit_bytes(register.file)
    }

    /// How many of the hardware's registers it fills.
    fn registers(self, register: Register) -> u32 {
        self.bytes(register)
            .div_ceil(self.generation.register_bytes().into())
    }
}

/// What the driver knows of the pipeline around a shader.
#[derive(Debug, Clone, Copy)]
pub struct IntelOptions<'a> {
    pub generation: Generation,
    /// The high half of every address the driver gives the low half of.
    pub address_high: u32,
    /// A vertex shader's attributes, in the order of the vertex elements that fetch them.
    pub attributes: &'a [Slot],
    /// The slots a vertex shader hands on, in the order they are written after
    /// [`VertexFacts::first_passed`].
    pub passed: &'a [Slot],
    /// Whether there is a target for each of a fragment shader's colours.
    pub targets: [bool; 8],
    /// Whether the first colour's alpha decides which samples are covered.
    pub is_alpha_coverage: bool,
    /// Whether an invocation may shade more than one pixel.
    pub is_coarse: bool,
    /// The samples of a pixel.
    pub samples: u32,
}

impl IntelOptions<'_> {
    /// The options of a shader with nothing around it.
    pub const fn new(generation: Generation) -> Self {
        Self {
            generation,
            address_high: 0,
            attributes: &[],
            passed: &[],
            targets: [false; 8],
            is_alpha_coverage: false,
            is_coarse: false,
            samples: 1,
        }
    }
}

/// A word the driver gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserData {
    /// The low half of a descriptor table's address.
    Table(u8),
    /// The low half of the push constants' address.
    PushConstants,
    /// One word of the push constants themselves.
    PushConstant(u32),
    /// The low half of the address of the constants after the code.
    Constants,
    BaseVertex,
    BaseInstance,
    DrawIndex,
    ViewIndex,
    WorkgroupCount(u8),
}

/// Why a shader can't be compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileError {
    /// It asks for more words than there are registers.
    TooManyArguments,
    /// More values are needed at once than fit, and they can't be stored.
    OutOfRegisters,
    /// A resource has not been given a place in a table by [`crate::passes::layout`].
    NoLayout,
    Unsupported(&'static str),
}

/// What only a compute shader's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeFacts {
    pub workgroup: [u32; 3],
    /// Whether the words are in memory, and only their address is given, in two words.
    pub is_in_memory: bool,
    /// Whether each thread is given its number in a register after the words.
    pub has_thread_number: bool,
    pub has_barrier: bool,
}

/// What only a vertex shader's setup needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VertexFacts {
    /// The components of each attribute the registers have, a bit each.
    pub components: Vec<u8>,
    /// Whether the shader fetches the attributes itself, each as four components, and starts
    /// only with what comes after them.
    pub is_pulled: bool,
    pub has_vertex_number: bool,
    pub has_instance_number: bool,
    /// How many clip distances there are, and cull distances after them.
    pub clip_distances: u8,
    pub cull_distances: u8,
    pub has_point_size: bool,
    pub has_layer: bool,
    pub has_viewport: bool,
    pub has_shading_rate: bool,
    /// The place, counted in four words, of the first of [`IntelOptions::passed`].
    pub first_passed: u8,
    /// How many groups of four words a vertex has.
    pub slots: u8,
}

/// What only a fragment shader's setup needs. The hardware must run whole quads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentFacts {
    /// The ways of interpolating it is given weights for, a bit each: with perspective at the
    /// pixel, at the centroid and at the sample, then the same without.
    pub ways: u8,
    /// Whether it starts with the depth, with w and with the samples covered.
    pub starts_with_depth: bool,
    pub starts_with_w: bool,
    pub starts_with_coverage: bool,
    /// The slots it reads, in the order of the hardware's attributes.
    pub passed: Vec<Passed>,
    /// Whether its inputs are given as they are at each vertex.
    pub has_vertex_values: bool,
    /// The first register its inputs are in.
    pub first_inputs: u16,
    pub has_depth: bool,
    pub has_stencil: bool,
    pub has_sample_mask: bool,
    pub has_second_colour: bool,
    /// Whether it may give fragments up.
    pub gives_up: bool,
    /// Whether it writes memory.
    pub has_effects: bool,
    pub early_tests: bool,
    pub depth: DepthPromise,
    pub is_by_sample: bool,
    pub is_ordered: bool,
}

/// What only one stage's setup needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageFacts {
    Compute(ComputeFacts),
    Vertex(VertexFacts),
    Fragment(FragmentFacts),
}

/// A shader the GPU can run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// The code and the constants after it, to be placed at a multiple of 64 bytes.
    pub code: Vec<u32>,
    /// The word the constants start at.
    pub first_constant: u32,
    /// How many invocations run together.
    pub lanes: u8,
    /// The register the driver's words start at.
    pub first_words: u16,
    /// The scratch memory of each thread.
    pub scratch_bytes: u32,
    pub shared_bytes: u32,
    /// The words the driver gives.
    pub user_data: Vec<UserData>,
    pub stage: StageFacts,
}

/// A shader's instructions with their registers, before they are written out as code.
struct Chosen {
    program: Program<IntelInstruction>,
    shape: Shape,
    constants: Vec<u8>,
    /// Everything but the code.
    compiled: Compiled,
}

/// What an attempt found to be needed.
enum Attempt {
    Done(Chosen),
    NeedsScratch,
    NeedsShared,
}

/// How an attempt goes about it.
#[derive(Clone, Copy)]
struct Choices {
    has_inline_constants: bool,
    has_scratch: bool,
    shape: Shape,
}

/// The code of `shader` for a GPU of [`IntelOptions::generation`].
///
/// # Errors
/// When the shader is of a stage or uses something the GPU is not given here, or doesn't fit.
pub fn compile(shader: &Shader, options: &IntelOptions<'_>) -> Result<Compiled, CompileError> {
    if !matches!(
        shader.stage,
        Stage::Vertex | Stage::Fragment | Stage::Compute
    ) {
        return Err(CompileError::Unsupported("a stage written out before"));
    }
    let Chosen {
        mut program,
        shape,
        constants,
        mut compiled,
    } = choose(shader, options)?;
    expand::expand(&mut program, shape);
    scoreboard::put_waits(&mut program, shape);
    (compiled.code, compiled.first_constant) = encode::encode(&program, &constants, shape)
        .map_err(|_| CompileError::Unsupported("an instruction the generation lacks"))?;
    Ok(compiled)
}

fn writes(shader: &Shader, slot: Slot) -> bool {
    shader.outputs.iter().any(|varying| varying.slot == slot)
}

/// How many invocations to run together, and whether half as many may be tried.
fn lanes_for(shader: &Shader, generation: Generation) -> (u8, bool) {
    if generation.is_xe2() || shader.stage == Stage::Compute {
        return (16, false);
    }
    let is_narrow = shader.stage == Stage::Vertex
        || writes(shader, slot::FRAGMENT_STENCIL)
        || writes(shader, slot::SECOND_COLOUR);
    if is_narrow {
        return (8, false);
    }
    let mut sees_lanes = false;
    shader.body.for_each(&mut |operation| {
        sees_lanes |= matches!(
            operation.kind,
            Kind::Subgroup { .. }
                | Kind::System(SystemValue::SubgroupSize | SystemValue::SubgroupInvocation)
        );
    });
    (16, !sees_lanes)
}

fn choose(shader: &Shader, options: &IntelOptions<'_>) -> Result<Chosen, CompileError> {
    const LEAST_SHARED_BYTES: u16 = 512;
    const MOST_SHARED_BYTES: u16 = 2048;
    let generation = options.generation;
    let size = u16::from(generation.register_bytes());
    let (lanes, mut may_narrow) = lanes_for(shader, generation);
    let least = LEAST_SHARED_BYTES / size;
    let mut choices = Choices {
        has_inline_constants: true,
        has_scratch: shader.scratch_bytes > 0,
        shape: Shape {
            generation,
            lanes,
            shared: least,
        },
    };
    loop {
        let has_room = choices.shape.shared < MOST_SHARED_BYTES / size;
        match attempt(shader, options, choices) {
            Ok(Attempt::Done(chosen)) => return Ok(chosen),
            Ok(Attempt::NeedsShared) | Err(CompileError::OutOfRegisters) if has_room => {
                choices.shape.shared *= 2;
            }
            Err(CompileError::TooManyArguments) if choices.has_inline_constants => {
                choices.has_inline_constants = false;
            }
            Ok(Attempt::NeedsScratch | Attempt::NeedsShared)
            | Err(CompileError::TooManyArguments | CompileError::OutOfRegisters)
                if may_narrow =>
            {
                may_narrow = false;
                choices.shape.lanes = lanes / 2;
                choices.shape.shared = least;
                choices.has_inline_constants = true;
            }
            Ok(Attempt::NeedsScratch) if !choices.has_scratch => choices.has_scratch = true,
            Ok(_) => return Err(CompileError::OutOfRegisters),
            Err(error) => return Err(error),
        }
    }
}

/// Brings `shader` down to what the hardware does and starts with.
fn simplified(
    shader: &Shader,
    options: &IntelOptions<'_>,
    choices: Choices,
) -> Result<(Shader, Prepared), CompileError> {
    let generation = options.generation;
    let machine = abilities::IntelMachine { generation };
    let mut shader = shader.clone();
    texels::convert_texels(&mut shader, generation);
    match shader.stage {
        Stage::Compute => order_quads(&mut shader),
        Stage::Fragment => place_samples(&mut shader, options.samples),
        _ => {}
    }
    write_out_scans(&mut shader, &lanes::has_scan);
    lower(&mut shader, &machine);
    gather_outputs(&mut shader);
    let has_inline = choices.has_inline_constants;
    let prepared = prepare(&mut shader, options, choices.shape.lanes, has_inline)?;
    optimise(&mut shader);
    place_arrays(&mut shader);
    lower(&mut shader, &machine);
    remove_dead(&mut shader);
    carry_truths_as_words(&mut shader);
    remove_dead(&mut shader);
    Ok((shader, prepared))
}

fn attempt(
    shader: &Shader,
    options: &IntelOptions<'_>,
    choices: Choices,
) -> Result<Attempt, CompileError> {
    let Choices {
        has_scratch, shape, ..
    } = choices;
    let (shader, prepared) = simplified(shader, options, choices)?;
    let inputs = match shader.stage {
        Stage::Vertex => options.attributes.len(),
        _ => prepared.passed.len(),
    };
    let layout = lay_out(
        Stated {
            stage: shader.stage,
            shape,
            user_words: crate::ir::number(prepared.user_data.len()),
            has_late_words: prepared
                .user_data
                .iter()
                .any(|data| matches!(data, UserData::WorkgroupCount(_))),
            inputs: inputs as u16,
        },
        &arguments_used(&shader, shape, has_scratch),
    )?;
    let divergence = Divergence::of(&shader);
    let mut selector = selector(&shader, options, shape, &prepared, &divergence);
    selector.write(&layout, has_scratch);
    if let Some(error) = selector.error {
        return Err(error);
    }
    let mut program = selector.program;
    clean::drop_unused(&mut program, &|own: &IntelInstruction| own.is_effect());
    glue::fold_clamps(&mut program);
    let files = glue::files(shape, has_scratch);
    schedule(&mut program, &files, &IntelTiming);
    let scratch_start = shader.scratch_bytes.next_multiple_of(4) * u32::from(shape.lanes);
    let mut mover = IntelMover {
        shape,
        scratch_start,
        is_out_of_room: false,
        has_scratch,
    };
    let taken =
        allocate(&mut program, &files, &mut mover).map_err(|_| CompileError::OutOfRegisters)?;
    if taken.slots[usize::from(SCALAR)] > 0 {
        return Ok(Attempt::NeedsShared);
    }
    let stored = taken.slots[usize::from(VECTOR)];
    if stored > 0 && !has_scratch {
        return Ok(Attempt::NeedsScratch);
    }
    if mover.is_out_of_room {
        return Err(CompileError::OutOfRegisters);
    }
    let compiled = Compiled {
        code: Vec::new(),
        first_constant: 0,
        lanes: shape.lanes,
        first_words: layout.first_words,
        scratch_bytes: scratch_start + stored * u32::from(shape.generation.register_bytes()),
        shared_bytes: shader.shared_bytes,
        stage: facts(&shader, options, layout, &prepared),
        user_data: prepared.user_data,
    };
    Ok(Attempt::Done(Chosen {
        program,
        shape,
        constants: shader.constant_data,
        compiled,
    }))
}

/// The words of the hardware `shader` reads, or what is written around it does.
fn arguments_used(shader: &Shader, shape: Shape, has_scratch: bool) -> BTreeSet<Argument> {
    const SCRATCH_WORD: u32 = 5;
    let mut used = BTreeSet::new();
    shader.body.for_each(&mut |operation| {
        if let Kind::Own(own) = &operation.kind
            && own.number == own::ARGUMENT
        {
            used.insert(Argument(own.detail));
        }
        if matches!(operation.kind, Kind::Barrier { .. }) && shader.stage == Stage::Compute {
            used.insert(Argument::header(stages::BARRIER_WORD));
        }
        if let Kind::Own(own) = &operation.kind
            && own.number == own::QUAD_PLACE
        {
            used.extend(stages::quad_words(shape).map(Argument::header));
        }
    });
    if has_scratch {
        used.insert(Argument::header(SCRATCH_WORD));
    }
    used
}

fn selector<'a>(
    shader: &'a Shader,
    options: &'a IntelOptions<'a>,
    shape: Shape,
    prepared: &'a Prepared,
    divergence: &'a Divergence,
) -> Selector<'a> {
    let count = shader.widths.len();
    let mut known = shader.constants();
    known.resize(count, None);
    let mut uses = alloc::vec![0u32; count];
    let mut has_live = false;
    shader.body.for_each(&mut |operation| {
        match &operation.kind {
            Kind::Undefined => known[operation.results.first.index()] = Some(0),
            Kind::Demote(_) => has_live = true,
            Kind::Own(own) => has_live |= own.number == own::IS_HELPER,
            Kind::Write { .. }
            | Kind::Atomic { .. }
            | Kind::WriteImage(..)
            | Kind::AtomicImage { .. } => has_live |= shader.stage == Stage::Fragment,
            _ => {}
        }
        operation
            .kind
            .operands(&mut |value| uses[value.index()] += 1);
    });
    Selector {
        shader,
        options,
        shape,
        prepared,
        divergence,
        is_scalar: placement::place(shader, divergence),
        known,
        uses,
        makers: alloc::vec![None; count],
        held: alloc::vec![Held::None; count],
        program: Program::new(),
        arguments: BTreeMap::new(),
        planes: BTreeMap::new(),
        pointers: Vec::new(),
        loaded: Vec::new(),
        constants: Vec::new(),
        first_running: None,
        flow: flow::Flow::default(),
        live: has_live.then(|| glue::live_flag(shape)),
        outputs: BTreeMap::new(),
        error: None,
    }
}

fn facts(
    shader: &Shader,
    options: &IntelOptions<'_>,
    layout: Layout,
    prepared: &Prepared,
) -> StageFacts {
    let written = stages::Written::by(shader);
    let (mut gives_up, mut has_effects, mut has_barrier) = (false, false, false);
    shader
        .body
        .for_each(&mut |operation| match &operation.kind {
            Kind::Demote(_) => gives_up = true,
            Kind::Barrier { execution, .. } => has_barrier |= execution.is_some(),
            Kind::Write { .. }
            | Kind::Atomic { .. }
            | Kind::WriteImage(..)
            | Kind::AtomicImage { .. } => has_effects = true,
            _ => {}
        });
    let has = |slot: Slot| written.has(slot);
    match shader.stage {
        Stage::Vertex => StageFacts::Vertex(VertexFacts {
            components: layout.components,
            is_pulled: layout.is_pulled,
            has_vertex_number: layout.has_vertex_number,
            has_instance_number: layout.has_instance_number,
            clip_distances: written.count(slot::CLIP_DISTANCE),
            cull_distances: written.count(slot::CULL_DISTANCE),
            has_point_size: has(slot::POINT_SIZE),
            has_layer: has(slot::LAYER),
            has_viewport: has(slot::VIEWPORT),
            has_shading_rate: has(slot::SHADING_RATE),
            first_passed: written.first_passed(),
            slots: written.first_passed() + options.passed.len() as u8,
        }),
        Stage::Fragment => StageFacts::Fragment(FragmentFacts {
            ways: layout.ways,
            starts_with_depth: layout.has_depth,
            starts_with_w: layout.has_w,
            starts_with_coverage: layout.has_coverage,
            passed: prepared.passed.clone(),
            has_vertex_values: prepared.has_vertex_values,
            first_inputs: layout.first_inputs,
            has_depth: has(slot::FRAGMENT_DEPTH),
            has_stencil: has(slot::FRAGMENT_STENCIL),
            has_sample_mask: has(slot::SAMPLE_MASK),
            has_second_colour: has(slot::SECOND_COLOUR),
            gives_up,
            has_effects,
            early_tests: shader.execution.early_tests,
            depth: shader.execution.depth,
            is_by_sample: shader.execution.per_sample,
            is_ordered: shader.execution.ordered_fragments,
        }),
        _ => StageFacts::Compute(ComputeFacts {
            workgroup: shader.execution.workgroup,
            is_in_memory: layout.is_in_memory,
            has_thread_number: layout.has_thread_number,
            has_barrier,
        }),
    }
}
