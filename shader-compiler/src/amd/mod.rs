//! The compiler's back end for AMD's GPUs, from Vega to RDNA 4.
//!
//! It takes vertex, fragment and compute shaders; the other stages have been written as compute
//! before. A driver gives [`compile`] the shader with its resources in tables and gets the
//! code, what to put in the registers the shader starts with, and how to set up the stage.
//! Everything the driver names by the low half of an address is in one range of 4 GiB, whose
//! high half is [`AmdOptions::address_high`].

mod abilities;
mod alu;
mod arguments;
mod encode;
mod flow;
mod glue;
mod images;
mod instruction;
mod lanes;
mod memory;
mod opcodes;
mod placement;
mod prepare;
mod select;
mod stages;
#[cfg(test)]
mod tests;
mod waits;

pub use prepare::Passed;
use prepare::{Prepared, own, prepare};

use crate::ir::{
    DepthPromise, Kind, Level, SampleKind, Shader, Slot, Stage, SubgroupOperation, slot,
};
use crate::machine::allocate::allocate;
use crate::machine::schedule::schedule;
use crate::machine::{File, Place, Program, Register};
use crate::passes::{
    Divergence, carry_truths_as_words, gather_outputs, lower, optimise, order_quads, place_arrays,
    place_samples, remove_dead, write_out_scans,
};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use arguments::{Argument, Layout, Stated, lay_out};
use encode::EncodeError;
use glue::{AmdMover, AmdTiming, VECTOR_UNITS, WHOLE_FOR_VALUES};
use instruction::{AmdInstruction, EXEC, SCALAR, VECTOR, WHOLE};
use select::{Held, Selector};

/// The input slot of a fragment shader for its place in a point, which the hardware makes.
pub const POINT_COORDINATE: Slot = 120;

/// A family of GPUs with the same instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Generation {
    /// Vega.
    Gfx9,
    /// RDNA.
    Gfx10,
    /// RDNA 2.
    Gfx10_3,
    /// RDNA 3.
    Gfx11,
    /// RDNA 3.5.
    Gfx11_5,
    /// RDNA 4.
    Gfx12,
}

impl Generation {
    /// How many invocations run together.
    pub const fn lanes(self) -> u32 {
        match self {
            Generation::Gfx9 => 64,
            _ => 32,
        }
    }

    /// The scalar registers a shader may use, besides those with names.
    const fn scalar_units(self) -> u16 {
        match self {
            Generation::Gfx9 => 102,
            _ => 106,
        }
    }
}

/// How often a vertex attribute moves on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rate {
    Vertex,
    /// Once every so many instances, or never for 0.
    Instance(u32),
}

/// An attribute the driver has a typed buffer descriptor for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attribute {
    pub slot: Slot,
    pub rate: Rate,
}

/// How a colour leaves the shader, by what its target's format can take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColourExport {
    /// There is no target.
    #[default]
    None,
    Red32,
    RedGreen32,
    RedAlpha32,
    /// Four 16-bit floats.
    Half,
    Unorm16,
    Snorm16,
    Uint16,
    Sint16,
    All32,
}

/// What the driver knows of the pipeline around a shader.
#[derive(Debug, Clone, Copy)]
pub struct AmdOptions<'a> {
    pub generation: Generation,
    /// The high half of every address the driver gives the low half of.
    pub address_high: u32,
    /// A vertex shader's attributes; the place here is that of its descriptor in
    /// [`UserData::Attributes`].
    pub attributes: &'a [Attribute],
    /// The slots a vertex shader hands on: those of the fragment shader's
    /// [`FragmentFacts::passed`] but for [`POINT_COORDINATE`].
    pub passed: &'a [Slot],
    /// Whether a primitive's last vertex stands for it, not its first.
    pub provokes_last: bool,
    /// The vertices of a primitive.
    pub primitive_vertices: u8,
    /// By a fragment shader's output slot. Targets with [`ColourExport::None`] take no place in
    /// the order the colours leave in.
    pub colours: [ColourExport; 8],
    /// The samples of a pixel.
    pub samples: u32,
}

impl AmdOptions<'_> {
    /// The options of a shader with nothing around it.
    pub const fn new(generation: Generation) -> Self {
        Self {
            generation,
            address_high: 0,
            attributes: &[],
            passed: &[],
            provokes_last: false,
            primitive_vertices: 3,
            colours: [ColourExport::None; 8],
            samples: 1,
        }
    }
}

/// A word the driver puts in a scalar register before the shader starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserData {
    /// The low half of a descriptor table's address.
    Table(u8),
    /// The low half of the push constants' address.
    PushConstants,
    /// One word of the push constants themselves.
    PushConstant(u32),
    /// The low half of the address of the attributes' buffer descriptors.
    Attributes,
    BaseVertex,
    BaseInstance,
    DrawIndex,
    ViewIndex,
    WorkgroupCount(u8),
    /// The scratch memory's address.
    ScratchLow,
    ScratchHigh,
    /// The low half of the address of the attribute ring's buffer descriptor.
    AttributeRing,
}

/// An address a shader loads from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pointed {
    Table(u8),
    PushConstants,
    Attributes,
    AttributeRing,
    Constants,
}

/// Why a shader can't be compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileError {
    /// It asks the driver for more words than there are registers.
    TooManyArguments,
    /// More values are needed at once than fit, and they can't be stored.
    OutOfRegisters,
    /// A jump goes further than an instruction can say.
    TooLong,
    /// A resource has not been given a place in a table by [`crate::passes::layout`].
    NoLayout,
    Unsupported(&'static str),
}

/// What only a compute shader's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeFacts {
    pub workgroup: [u32; 3],
    /// The parts of the workgroup's place to start the shader with.
    pub workgroup_place: [bool; 3],
    /// Whether the word with the wave's number is among them.
    pub has_subgroup: bool,
}

/// What only a vertex shader's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexFacts {
    /// How many groups of four words leave as the position and what goes with it.
    pub positions: u8,
    /// How many clip distances there are, and cull distances after them.
    pub clip_distances: u8,
    pub cull_distances: u8,
    pub has_point_size: bool,
    pub has_layer: bool,
    pub has_viewport: bool,
    pub has_shading_rate: bool,
    /// Whether the hardware's number of the primitive is read.
    pub has_primitive_number: bool,
}

/// What only a fragment shader's setup needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentFacts {
    /// The mask of the words the hardware starts it with.
    pub inputs: u32,
    /// The slots it reads, in the order of the hardware's attributes.
    pub passed: Vec<Passed>,
    pub has_depth: bool,
    pub has_stencil: bool,
    pub has_sample_mask: bool,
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
    /// The code and the constants after it, to be placed at a multiple of 256 bytes.
    pub code: Vec<u32>,
    /// How many of its words are run.
    pub run_words: u32,
    /// How many scalar registers it uses, not counting those with names.
    pub scalars: u16,
    pub vectors: u16,
    /// The scratch memory of each lane.
    pub scratch_bytes: u32,
    pub shared_bytes: u32,
    /// The rounding and the treatment of small floats, as the hardware's mode register has it.
    pub float_mode: u8,
    /// The words the driver gives, in the order of the registers.
    pub user_data: Vec<UserData>,
    pub stage: StageFacts,
}

/// A shader's instructions with their registers, before they are written out as code.
struct Chosen {
    program: Program<AmdInstruction>,
    /// What comes after the code.
    constants: Vec<u8>,
    /// Everything but the code.
    compiled: Compiled,
}

/// What an attempt found to be needed.
enum Attempt {
    Done(Chosen),
    NeedsScratch,
}

/// How an attempt goes about it.
#[derive(Clone, Copy)]
struct Choices {
    has_inline_constants: bool,
    has_scratch: bool,
}

/// The code of `shader` for a GPU of [`AmdOptions::generation`].
///
/// # Errors
/// When the shader is of a stage or uses something the GPU is not given here, or doesn't fit.
pub fn compile(shader: &Shader, options: &AmdOptions<'_>) -> Result<Compiled, CompileError> {
    if !matches!(
        shader.stage,
        Stage::Vertex | Stage::Fragment | Stage::Compute
    ) {
        return Err(CompileError::Unsupported("a stage written out before"));
    }
    let Chosen {
        program,
        constants,
        mut compiled,
    } = choose(shader, options)?;
    let encoded = encode::encode(&program, options.generation, &constants);
    (compiled.code, compiled.run_words) = encoded.map_err(|error| match error {
        EncodeError::TooLong => CompileError::TooLong,
        EncodeError::Missing(_) => CompileError::Unsupported("an instruction the generation lacks"),
    })?;
    Ok(compiled)
}

fn choose(shader: &Shader, options: &AmdOptions<'_>) -> Result<Chosen, CompileError> {
    let mut choices = Choices {
        has_inline_constants: true,
        has_scratch: false,
    };
    loop {
        match attempt(shader, options, choices) {
            Ok(Attempt::Done(chosen)) => return Ok(chosen),
            Ok(Attempt::NeedsScratch) => choices.has_scratch = true,
            Err(CompileError::TooManyArguments) if choices.has_inline_constants => {
                choices.has_inline_constants = false;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Brings `shader` down to what the hardware does and starts with.
fn simplified(
    shader: &Shader,
    options: &AmdOptions<'_>,
    choices: Choices,
) -> Result<(Shader, Prepared), CompileError> {
    let machine = abilities::AmdMachine {
        generation: options.generation,
    };
    let mut shader = shader.clone();
    match shader.stage {
        Stage::Compute => order_quads(&mut shader),
        Stage::Fragment => place_samples(&mut shader, options.samples),
        _ => {}
    }
    write_out_scans(&mut shader, &lanes::has_scan);
    lower(&mut shader, &machine);
    gather_outputs(&mut shader);
    let mut prepared = prepare(&mut shader, options, choices.has_inline_constants)?;
    optimise(&mut shader);
    place_arrays(&mut shader);
    lower(&mut shader, &machine);
    remove_dead(&mut shader);
    carry_truths_as_words(&mut shader);
    remove_dead(&mut shader);
    let is_ring = shader.stage == Stage::Vertex && options.generation >= Generation::Gfx11;
    if is_ring && !options.passed.is_empty() {
        prepared.user_data.push(UserData::AttributeRing);
    }
    Ok((shader, prepared))
}

fn attempt(
    shader: &Shader,
    options: &AmdOptions<'_>,
    choices: Choices,
) -> Result<Attempt, CompileError> {
    let (shader, mut prepared) = simplified(shader, options, choices)?;
    let is_scratch_given = options.generation < Generation::Gfx11;
    let has_scratch = is_scratch_given && (choices.has_scratch || shader.scratch_bytes > 0);
    if has_scratch {
        prepared
            .user_data
            .extend([UserData::ScratchLow, UserData::ScratchHigh]);
    }
    let layout = lay_out(
        Stated {
            stage: shader.stage,
            generation: options.generation,
            user_words: crate::ir::number(prepared.user_data.len()),
            has_scratch,
        },
        &arguments_used(&shader, options),
    )?;
    let divergence = Divergence::of(&shader);
    let mut selector = selector(&shader, options, &prepared, &divergence);
    selector.write(&layout);
    if let Some(error) = selector.error {
        return Err(error);
    }
    let mut program = selector.program;
    glue::drop_unused(&mut program);
    glue::fold_clamps(&mut program);
    let files = [
        File {
            units: options.generation.scalar_units(),
            is_uniform: true,
        },
        File {
            units: VECTOR_UNITS,
            is_uniform: false,
        },
        File {
            units: WHOLE_FOR_VALUES,
            is_uniform: true,
        },
    ];
    schedule(&mut program, &files, &AmdTiming);
    let scratch_start = shader.scratch_bytes.next_multiple_of(4);
    let mut mover = AmdMover {
        generation: options.generation,
        lanes: options.generation.lanes() as u16,
        scratch_start,
        is_out_of_room: false,
    };
    let taken =
        allocate(&mut program, &files, &mut mover).map_err(|_| CompileError::OutOfRegisters)?;
    if mover.is_out_of_room {
        return Err(CompileError::OutOfRegisters);
    }
    let stored = taken.slots[usize::from(VECTOR)];
    if stored > 0 && is_scratch_given && !has_scratch {
        return Ok(Attempt::NeedsScratch);
    }
    let own_vectors = taken.units[usize::from(VECTOR)].max(layout.vectors);
    let whole = place_whole(&mut program, own_vectors);
    waits::add_waits(&mut program, options.generation);
    let shares_numbers = shader.stage == Stage::Vertex
        && options.generation >= Generation::Gfx11
        && keeps_words_in_shared(&shader, options);
    let compiled = Compiled {
        code: Vec::new(),
        run_words: 0,
        scalars: taken.units[usize::from(SCALAR)].max(layout.scalars),
        vectors: own_vectors + whole,
        scratch_bytes: scratch_start + stored * 4,
        shared_bytes: match shares_numbers {
            true => MOST_GROUP_VERTICES * 4,
            false => shader.shared_bytes,
        },
        float_mode: float_mode(&shader),
        user_data: prepared.user_data,
        stage: facts(&shader, options, &layout, prepared.passed),
    };
    Ok(Attempt::Done(Chosen {
        program,
        constants: shader.constant_data,
        compiled,
    }))
}

/// The most vertices the hardware runs together.
const MOST_GROUP_VERTICES: u32 = 256;

/// The words of the hardware `shader` reads, or what is written around it does.
fn arguments_used(shader: &Shader, options: &AmdOptions<'_>) -> BTreeSet<Argument> {
    let mut used = BTreeSet::new();
    shader.body.for_each(&mut |operation| {
        if let Kind::Own(own) = &operation.kind
            && own.number == own::ARGUMENT
        {
            used.insert(Argument(own.detail));
        }
    });
    if shader.stage == Stage::Vertex && keeps_words_in_shared(shader, options) {
        used.insert(Argument::PRIMITIVE);
    }
    used
}

/// Whether a vertex shader hands on the hardware's number of the primitive, which from
/// generation 11 on goes from the primitives to their vertices through shared memory.
fn keeps_words_in_shared(shader: &Shader, options: &AmdOptions<'_>) -> bool {
    let is_written = shader
        .outputs
        .iter()
        .any(|varying| varying.slot == slot::PRIMITIVE_ID);
    options.passed.contains(&slot::PRIMITIVE_ID) && !is_written
}

/// Whether 32-bit floats too small for a normal one must stay as they are.
fn keeps_small(selector: &Selector<'_>) -> bool {
    selector.shader.floats.keep_small_32
}

/// The mode register's bits: to the nearest, with small floats kept or not.
fn float_mode(shader: &Shader) -> u8 {
    const KEEP_SMALL_32: u8 = 3 << 4;
    const KEEP_SMALL_OTHERS: u8 = 3 << 6;
    match shader.floats.keep_small_32 {
        true => KEEP_SMALL_32 | KEEP_SMALL_OTHERS,
        false => KEEP_SMALL_OTHERS,
    }
}

/// Whether lanes that only help their quad must run, and whether some lanes may not count.
fn quad_needs(shader: &Shader, generation: Generation) -> (bool, bool) {
    if shader.stage != Stage::Fragment {
        return (false, false);
    }
    let (mut is_whole, mut has_others) = (false, false);
    shader
        .body
        .for_each(&mut |operation| match &operation.kind {
            Kind::Derivative(..) => is_whole = true,
            Kind::Demote(_) => has_others = true,
            Kind::Sample(sample) => {
                is_whole |= matches!(sample.level, Level::Implicit | Level::Bias(_))
                    && !matches!(sample.kind, SampleKind::Fetch);
            }
            Kind::Subgroup { operation, .. } => {
                is_whole |= matches!(
                    operation,
                    SubgroupOperation::QuadRead
                        | SubgroupOperation::QuadSwapHorizontal
                        | SubgroupOperation::QuadSwapVertical
                        | SubgroupOperation::QuadSwapDiagonal
                );
            }
            Kind::Own(own) => match own.number {
                own::INTERPOLATE | own::PLANE => is_whole |= generation >= Generation::Gfx11,
                own::IS_HELPER => has_others = true,
                _ => {}
            },
            _ => {}
        });
    (is_whole, is_whole || has_others)
}

fn selector<'a>(
    shader: &'a Shader,
    options: &'a AmdOptions<'a>,
    prepared: &'a Prepared,
    divergence: &'a Divergence,
) -> Selector<'a> {
    let count = shader.widths.len();
    let mut known = shader.constants();
    known.resize(count, None);
    let mut uses = alloc::vec![0u32; count];
    shader.body.for_each(&mut |operation| {
        if matches!(operation.kind, Kind::Undefined) {
            known[operation.results.first.index()] = Some(0);
        }
        operation
            .kind
            .operands(&mut |value| uses[value.index()] += 1);
    });
    let (is_whole_quad, has_live) = quad_needs(shader, options.generation);
    Selector {
        shader,
        options,
        prepared,
        divergence,
        is_scalar: placement::place(shader, divergence),
        known,
        uses,
        makers: alloc::vec![None; count],
        held: alloc::vec![Held::None; count],
        program: Program::new(),
        arguments: BTreeMap::new(),
        pointers: Vec::new(),
        loaded: Vec::new(),
        flow: flow::Flow::default(),
        live: has_live.then_some(EXEC),
        is_whole_quad,
        outputs: BTreeMap::new(),
        error: None,
    }
}

/// Puts the registers every lane counts in after the others, and says how many there are.
fn place_whole(program: &mut Program<AmdInstruction>, first: u16) -> u16 {
    let mut count = 0;
    for step in program.blocks.iter_mut().flat_map(|block| &mut block.steps) {
        step.registers_mut(&mut |register, _| {
            if register.file == WHOLE
                && let Place::Fixed(at) = register.place
            {
                count = count.max(at + u16::from(register.size));
                *register = Register::fixed(VECTOR, first + at, register.size);
            }
        });
    }
    count
}

fn facts(
    shader: &Shader,
    options: &AmdOptions<'_>,
    layout: &Layout,
    passed: Vec<Passed>,
) -> StageFacts {
    let mut written: BTreeSet<(Slot, u8)> = BTreeSet::new();
    let (mut gives_up, mut has_effects) = (false, false);
    shader
        .body
        .for_each(&mut |operation| match &operation.kind {
            Kind::WriteOutput {
                slot,
                component,
                values,
                ..
            } => {
                for further in 0..values.as_slice().len() as u8 {
                    written.insert((*slot, component + further));
                }
            }
            Kind::Demote(_) => gives_up = true,
            Kind::Write { .. }
            | Kind::Atomic { .. }
            | Kind::WriteImage(..)
            | Kind::AtomicImage { .. } => has_effects = true,
            _ => {}
        });
    let has = |slot: Slot| written.contains(&(slot, 0));
    let count = |first: Slot| {
        let within = |slot: Slot| (first..first + 2).contains(&slot);
        written.iter().filter(|(slot, _)| within(*slot)).count() as u8
    };
    match shader.stage {
        Stage::Vertex => {
            let has_shading_rate =
                has(slot::SHADING_RATE) && options.generation >= Generation::Gfx10_3;
            let mut facts = VertexFacts {
                positions: 1,
                clip_distances: count(slot::CLIP_DISTANCE),
                cull_distances: count(slot::CULL_DISTANCE),
                has_point_size: has(slot::POINT_SIZE),
                has_layer: has(slot::LAYER),
                has_viewport: has(slot::VIEWPORT),
                has_shading_rate,
                has_primitive_number: keeps_words_in_shared(shader, options),
            };
            let has_others = facts.has_point_size
                || facts.has_layer
                || facts.has_viewport
                || facts.has_shading_rate;
            facts.positions +=
                u8::from(has_others) + (facts.clip_distances + facts.cull_distances).div_ceil(4);
            StageFacts::Vertex(facts)
        }
        Stage::Fragment => StageFacts::Fragment(FragmentFacts {
            inputs: layout.fragment_inputs,
            passed,
            has_depth: has(slot::FRAGMENT_DEPTH),
            has_stencil: has(slot::FRAGMENT_STENCIL),
            has_sample_mask: has(slot::SAMPLE_MASK),
            gives_up,
            has_effects,
            early_tests: shader.execution.early_tests,
            depth: shader.execution.depth,
            is_by_sample: shader.execution.per_sample,
            is_ordered: shader.execution.ordered_fragments,
        }),
        _ => StageFacts::Compute(ComputeFacts {
            workgroup: shader.execution.workgroup,
            workgroup_place: layout.workgroup,
            has_subgroup: layout.has_subgroup,
        }),
    }
}
