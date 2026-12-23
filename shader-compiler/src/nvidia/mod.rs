//! The compiler's back end for NVIDIA's GPUs, from Turing to Blackwell.
//!
//! It takes vertex, fragment and compute shaders; the other stages have been written as compute
//! before. A driver gives [`compile`] the shader with its resources in tables and gets the code,
//! the header the hardware reads before a drawing shader, what to put in constant buffer 0, and
//! how to set up the stage. Constant buffer 0 starts with the push constants, and
//! [`Compiled::user_data`] follows at [`USER_DATA_AT`]. The word of a table that stands for an
//! image or a sampler is its number in the driver's heap of texture or sampler headers.

mod abilities;
mod alu;
mod encode;
mod flow;
mod glue;
mod header;
mod images;
mod instruction;
mod lanes;
mod memory;
mod placement;
mod prepare;
mod select;
mod stages;
#[cfg(test)]
mod tests;
mod waits;

pub use crate::passes::hardware::POINT_COORDINATE;
pub use prepare::input_address;
use prepare::{Prepared, prepare};

use crate::ir::{DepthPromise, Kind, Shader, Slot, Stage};
use crate::machine::allocate::allocate;
use crate::machine::schedule::schedule;
use crate::machine::{Program, clean};
use crate::passes::{
    Divergence, carry_truths_as_words, drop_absent_colours, gather_outputs, lower, optimise,
    order_quads, place_arrays, place_samples, remove_dead, write_out_scans,
};
use alloc::vec::Vec;
use glue::{NvidiaMover, NvidiaTiming};
use instruction::{NvidiaInstruction, SCALAR, SHARED_TRUTH, TRUTH, VECTOR};
use select::{Held, Selector};

/// A family of GPUs with the same instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Generation {
    /// RTX 20 and GTX 16.
    Turing,
    /// RTX 30.
    Ampere,
    /// RTX 40.
    Ada,
    /// RTX 50.
    Blackwell,
}

/// How many invocations run together.
pub const LANES: u8 = 32;

/// The bytes of constant buffer 0 the push constants have, from its start on.
pub const PUSH_CONSTANT_BYTES: u32 = 256;

/// Where in constant buffer 0 the driver's words start.
pub const USER_DATA_AT: u32 = PUSH_CONSTANT_BYTES;

/// How much scratch memory is kept for stored truths before that of stored numbers.
const TRUTH_BYTES: u32 = 256;

/// What the driver knows of the pipeline around a shader.
#[derive(Debug, Clone, Copy)]
pub struct NvidiaOptions<'a> {
    pub generation: Generation,
    /// A vertex shader's attributes, in the order of the hardware's.
    pub attributes: &'a [Slot],
    /// Whether there is a target for each of a fragment shader's colours.
    pub targets: [bool; 8],
    /// The samples of a pixel.
    pub samples: u32,
}

impl NvidiaOptions<'_> {
    /// The options of a shader with nothing around it.
    pub const fn new(generation: Generation) -> Self {
        Self {
            generation,
            attributes: &[],
            targets: [false; 8],
            samples: 1,
        }
    }
}

/// A word the driver gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserData {
    /// Half of a descriptor table's address.
    Table {
        table: u8,
        is_high: bool,
    },
    /// Half of the address of the constants after the code.
    Constants {
        is_high: bool,
    },
    BaseVertex,
    BaseInstance,
    DrawIndex,
    ViewIndex,
    WorkgroupCount(u8),
}

/// Why a shader can't be compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileError {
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
    pub has_barrier: bool,
}

/// What only a vertex shader's setup needs. Clip distances are the hardware's first distances,
/// cull distances its last ones, counted down. The driver gives the hardware the first vertex to
/// count from; instances are counted from zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexFacts {
    /// The hardware's distances that clip and that cull, a bit each.
    pub clip_distances: u8,
    pub cull_distances: u8,
    pub has_point_size: bool,
    pub has_layer: bool,
    pub has_viewport: bool,
    pub has_shading_rate: bool,
}

/// What only a fragment shader's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentFacts {
    /// The colours it writes, four bits for the components of each.
    pub colours: u32,
    pub has_depth: bool,
    pub has_sample_mask: bool,
    /// Whether it may give fragments up.
    pub gives_up: bool,
    /// Whether it writes memory.
    pub has_effects: bool,
    /// Whether it asks which samples are covered.
    pub reads_coverage: bool,
    pub early_tests: bool,
    pub depth: DepthPromise,
    pub is_by_sample: bool,
}

/// What only one stage's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageFacts {
    Compute(ComputeFacts),
    Vertex(VertexFacts),
    Fragment(FragmentFacts),
}

/// A shader the GPU can run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// The code and the constants after it, to be placed at a multiple of 128 bytes, or right
    /// after the header.
    pub code: Vec<u32>,
    /// What the hardware reads before the code of a drawing shader.
    pub header: Option<[u32; 32]>,
    /// The word of [`Compiled::code`] the constants start at.
    pub first_constant: u32,
    /// How many registers each invocation takes, those the hardware keeps among them.
    pub registers: u16,
    /// How many of the hardware's meeting points it uses.
    pub barriers: u8,
    /// The scratch memory of each invocation, a multiple of 16.
    pub scratch_bytes: u32,
    pub shared_bytes: u32,
    /// The words of constant buffer 0 from [`USER_DATA_AT`] on.
    pub user_data: Vec<UserData>,
    pub stage: StageFacts,
}

/// A shader's instructions with their registers, before they are written out as code.
struct Chosen {
    program: Program<NvidiaInstruction>,
    constants: Vec<u8>,
    /// Everything but the code.
    compiled: Compiled,
}

/// The code of `shader` for a GPU of [`NvidiaOptions::generation`].
///
/// # Errors
/// When the shader is of a stage or uses something the GPU is not given here, or doesn't fit.
pub fn compile(shader: &Shader, options: &NvidiaOptions<'_>) -> Result<Compiled, CompileError> {
    if !matches!(
        shader.stage,
        Stage::Vertex | Stage::Fragment | Stage::Compute
    ) {
        return Err(CompileError::Unsupported("a stage written out before"));
    }
    let Chosen {
        mut program,
        constants,
        mut compiled,
    } = choose(shader, options)?;
    waits::put_waits(&mut program, options.generation);
    (compiled.code, compiled.first_constant) =
        encode::encode(&program, &constants, options.generation);
    Ok(compiled)
}

fn choose(shader: &Shader, options: &NvidiaOptions<'_>) -> Result<Chosen, CompileError> {
    match attempt(shader, options, true)? {
        Some(chosen) => Ok(chosen),
        None => attempt(shader, options, false)?.ok_or(CompileError::OutOfRegisters),
    }
}

/// Brings `shader` down to what the hardware does and starts with.
fn simplified(
    shader: &Shader,
    options: &NvidiaOptions<'_>,
) -> Result<(Shader, Prepared), CompileError> {
    let machine = abilities::NvidiaMachine {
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
    if shader.stage == Stage::Fragment {
        drop_absent_colours(&mut shader, &options.targets);
    }
    let prepared = prepare(&mut shader, options)?;
    optimise(&mut shader);
    place_arrays(&mut shader);
    lower(&mut shader, &machine);
    remove_dead(&mut shader);
    carry_truths_as_words(&mut shader);
    remove_dead(&mut shader);
    Ok((shader, prepared))
}

/// Compiles `shader`, or gives nothing back when the values held once for all lanes don't fit;
/// `has_shared` says whether any are.
fn attempt(
    shader: &Shader,
    options: &NvidiaOptions<'_>,
    has_shared: bool,
) -> Result<Option<Chosen>, CompileError> {
    const KEPT_REGISTERS: u16 = 2;
    let (shader, prepared) = simplified(shader, options)?;
    let divergence = Divergence::of(&shader);
    let mut selector = selector(&shader, options, &prepared, &divergence, has_shared);
    selector.write();
    if let Some(error) = selector.error {
        return Err(error);
    }
    let barriers = selector.flow.most_barriers;
    let mut program = selector.program;
    clean::drop_unused(&mut program, &|own: &NvidiaInstruction| own.is_effect());
    glue::fold_clamps(&mut program);
    let files = glue::files();
    schedule(&mut program, &files, &NvidiaTiming);
    let scratch_start = shader.scratch_bytes.next_multiple_of(16);
    let mut mover = NvidiaMover {
        scratch_start,
        is_out_of_room: false,
    };
    let Ok(taken) = allocate(&mut program, &files, &mut mover) else {
        return match has_shared {
            true => Ok(None),
            false => Err(CompileError::OutOfRegisters),
        };
    };
    let slots = |file: u8| taken.slots[usize::from(file)];
    if slots(SCALAR) > 0 || slots(SHARED_TRUTH) > 0 || mover.is_out_of_room {
        return Ok(None);
    }
    let stored = match slots(VECTOR) + slots(TRUTH) {
        0 => 0,
        _ => TRUTH_BYTES + slots(VECTOR) * 4,
    };
    let stage = facts(&shader);
    let mut compiled = Compiled {
        code: Vec::new(),
        header: None,
        first_constant: 0,
        registers: glue::registers_used(&program) + KEPT_REGISTERS,
        barriers,
        scratch_bytes: (scratch_start + stored).next_multiple_of(16),
        shared_bytes: shader.shared_bytes,
        stage,
        user_data: prepared.user_data.clone(),
    };
    compiled.header = header::header(&shader, &compiled, &prepared, &program);
    Ok(Some(Chosen {
        program,
        constants: shader.constant_data,
        compiled,
    }))
}

fn selector<'a>(
    shader: &'a Shader,
    options: &'a NvidiaOptions<'a>,
    prepared: &'a Prepared,
    divergence: &'a Divergence,
    has_shared: bool,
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
    Selector {
        shader,
        options,
        prepared,
        divergence,
        has_shared,
        is_scalar: placement::place(shader, divergence, has_shared),
        known,
        uses,
        makers: alloc::vec![None; count],
        held: alloc::vec![Held::None; count],
        program: Program::new(),
        pointers: Vec::new(),
        loaded: Vec::new(),
        flow: flow::Flow::default(),
        outputs: alloc::collections::BTreeMap::new(),
        error: None,
    }
}

fn facts(shader: &Shader) -> StageFacts {
    use crate::ir::slot;
    let written = stages::Written::by(shader);
    let (mut gives_up, mut has_effects, mut has_barrier) = (false, false, false);
    let mut reads_coverage = false;
    shader
        .body
        .for_each(&mut |operation| match &operation.kind {
            Kind::Demote(_) => gives_up = true,
            Kind::Barrier { execution, .. } => has_barrier |= execution.is_some(),
            Kind::Write { .. }
            | Kind::Atomic { .. }
            | Kind::WriteImage(..)
            | Kind::AtomicImage { .. } => has_effects = true,
            Kind::Own(own) => {
                reads_coverage |= own.number == prepare::own::PIXEL
                    && own.detail == u32::from(instruction::pixel::COVERAGE);
            }
            _ => {}
        });
    let has = |slot: Slot| written.has(slot);
    match shader.stage {
        Stage::Vertex => StageFacts::Vertex(VertexFacts {
            clip_distances: written.distances(false),
            cull_distances: written.distances(true),
            has_point_size: has(slot::POINT_SIZE),
            has_layer: has(slot::LAYER),
            has_viewport: has(slot::VIEWPORT),
            has_shading_rate: has(slot::SHADING_RATE),
        }),
        Stage::Fragment => StageFacts::Fragment(FragmentFacts {
            colours: written.colours(),
            has_depth: has(slot::FRAGMENT_DEPTH),
            has_sample_mask: has(slot::SAMPLE_MASK),
            gives_up,
            has_effects,
            reads_coverage,
            early_tests: shader.execution.early_tests,
            depth: shader.execution.depth,
            is_by_sample: shader.execution.per_sample,
        }),
        _ => StageFacts::Compute(ComputeFacts {
            workgroup: shader.execution.workgroup,
            has_barrier,
        }),
    }
}
