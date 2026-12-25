//! The compiler's back end for Qualcomm's Adreno GPUs, from the 6xx to the 8xx.
//!
//! It takes vertex, fragment and compute shaders; the other stages have been written as compute
//! before. A driver gives [`compile`] the shader with its resources in tables and gets the code,
//! what to put among the constants, which registers the hardware must fill before a lane starts
//! and in which it finds what the shader hands on. The constants start with the push constants;
//! [`Compiled::user_data`] follows at [`USER_DATA_AT`]. The word of a table that stands for an
//! image or a sampler is its number in the driver's one heap of descriptors of 64 bytes.
//!
//! What is the same for a whole draw is computed once, before its lanes start, and kept among
//! the constants. That code may read any word of a table the shader names, so the driver points
//! tables a program left out at zeros.

mod abilities;
mod alu;
mod encode;
mod flow;
mod glue;
mod images;
mod instruction;
mod lanes;
mod memory;
mod preamble;
mod prepare;
mod select;
mod stages;
#[cfg(test)]
mod tests;
mod waits;

pub use crate::passes::hardware::POINT_COORDINATE;
pub use prepare::{Input, Preloaded};
pub use stages::Output;

use crate::ir::{DepthPromise, Kind, Shader, Slot, Stage};
use crate::machine::allocate::allocate;
use crate::machine::schedule::schedule;
use crate::machine::{Program, clean};
use crate::passes::{
    Divergence, carry_truths_as_words, drop_absent_colours, follow_demotions, gather_outputs,
    lower, optimise, order_quads, place_arrays, place_samples, remove_dead, write_out_scans,
};
use alloc::vec::Vec;
use glue::{AdrenoMover, AdrenoTiming};
use instruction::{AdrenoInstruction, HALVED_WORDS, VECTOR};
use preamble::Preamble;
use prepare::{Prepared, prepare};
use select::{Held, Selector};

/// A family of GPUs with the same instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Generation {
    /// The 6xx before the 650.
    Adreno6,
    /// The 650, 660 and 690, which know a lane's number.
    Adreno6Late,
    Adreno7,
    /// The 740 and 750, with atomic operations on 64 bits.
    Adreno7Late,
    Adreno8,
}

impl Generation {
    /// Whether twice as many lanes can run together, with half the registers each.
    const fn has_wide_waves(self) -> bool {
        !matches!(self, Self::Adreno8)
    }
}

const NARROW_LANES: u8 = 64;
const WIDE_LANES: u8 = 128;

/// The words of the constants the push constants have, from the first on.
pub const PUSH_CONSTANT_WORDS: u16 = 64;

/// The word of the constants the driver's own start at.
pub const USER_DATA_AT: u16 = PUSH_CONSTANT_WORDS;

/// What the driver knows of the pipeline around a shader.
#[derive(Debug, Clone, Copy)]
pub struct AdrenoOptions<'a> {
    pub generation: Generation,
    /// How many invocations must run together, or none to have the compiler choose.
    pub lanes: Option<u8>,
    /// A vertex shader's attributes, in the order of the hardware's.
    pub attributes: &'a [Slot],
    /// Whether there is a target for each of a fragment shader's colours.
    pub targets: [bool; 8],
    /// The samples of a pixel.
    pub samples: u32,
}

impl AdrenoOptions<'_> {
    /// The options of a shader with nothing around it.
    pub const fn new(generation: Generation) -> Self {
        Self {
            generation,
            lanes: None,
            attributes: &[],
            targets: [false; 8],
            samples: 1,
        }
    }
}

/// A word the driver gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserData {
    /// The code writes it before the lanes start; what the driver puts there isn't read.
    Computed,
    /// These bits.
    Literal(u32),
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

/// What only a fragment shader's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentFacts {
    /// Whether it may give fragments up.
    pub gives_up: bool,
    /// Whether it writes memory.
    pub has_effects: bool,
    /// Whether it compares pixels of a quad, so that those beside a primitive must run too.
    pub needs_quads: bool,
    pub early_tests: bool,
    pub depth: DepthPromise,
    pub is_by_sample: bool,
}

/// What only one stage's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageFacts {
    Compute(ComputeFacts),
    Vertex,
    Fragment(FragmentFacts),
}

/// A shader the GPU can run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// The code and the constants after it, to be placed at a multiple of 128 bytes.
    pub code: Vec<u32>,
    /// The word of [`Compiled::code`] the constants start at.
    pub first_constant: u32,
    /// How many invocations run together.
    pub lanes: u8,
    /// How many words of registers each invocation takes.
    pub registers: u16,
    /// How many places lanes that went different ways may wait at, at most.
    pub parted_places: u8,
    /// Whether the code computes constants before the lanes start.
    pub has_preamble: bool,
    /// The scratch memory of each invocation, a multiple of 16.
    pub scratch_bytes: u32,
    pub shared_bytes: u32,
    /// The words of the constants from [`USER_DATA_AT`] on.
    pub user_data: Vec<UserData>,
    /// What the hardware puts in registers before a lane starts, and the first word of each.
    pub preloaded: Vec<(Preloaded, u8)>,
    /// What a fragment shader takes from the stage before, by its place in the hardware's order.
    pub inputs: Vec<Input>,
    /// What a vertex or a fragment shader leaves in registers.
    pub outputs: Vec<Output>,
    pub stage: StageFacts,
}

/// A shader's instructions with their registers, before they are written out as code.
struct Chosen {
    program: Program<AdrenoInstruction>,
    constants: Vec<u8>,
    /// Everything but the code.
    compiled: Compiled,
}

/// The code of `shader` for a GPU of [`AdrenoOptions::generation`].
///
/// # Errors
/// When the shader is of a stage or uses something the GPU is not given here, or doesn't fit.
pub fn compile(shader: &Shader, options: &AdrenoOptions<'_>) -> Result<Compiled, CompileError> {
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
    (compiled.code, compiled.first_constant) = encode::encode(&program, &constants);
    Ok(compiled)
}

/// Runs as many lanes together as have enough registers without storing any.
fn choose(shader: &Shader, options: &AdrenoOptions<'_>) -> Result<Chosen, CompileError> {
    let can_be_wide = options.generation.has_wide_waves() && shader.stage != Stage::Vertex;
    match options.lanes {
        Some(WIDE_LANES) if can_be_wide => attempt(shader, options, WIDE_LANES),
        Some(NARROW_LANES) => attempt(shader, options, NARROW_LANES),
        Some(_) => Err(CompileError::Unsupported("this many lanes")),
        None => {
            if can_be_wide
                && let Ok(chosen) = attempt(shader, options, WIDE_LANES)
                && chosen.compiled.scratch_bytes == own_scratch(shader)
            {
                return Ok(chosen);
            }
            attempt(shader, options, NARROW_LANES)
        }
    }
}

/// The scratch memory `shader` has without stored registers, as an invocation is given it.
const fn own_scratch(shader: &Shader) -> u32 {
    shader.scratch_bytes.next_multiple_of(16)
}

/// Brings `shader` down to what the hardware does and starts with.
fn simplified(
    shader: &Shader,
    options: &AdrenoOptions<'_>,
    lanes: u8,
) -> Result<(Shader, Prepared), CompileError> {
    let machine = abilities::AdrenoMachine {
        generation: options.generation,
    };
    let mut shader = shader.clone();
    match shader.stage {
        Stage::Compute => order_quads(&mut shader),
        Stage::Fragment => place_samples(&mut shader, options.samples),
        _ => {}
    }
    write_out_scans(&mut shader, &lanes::has_scan);
    lanes::name_lanes(&mut shader);
    follow_demotions(&mut shader);
    lower(&mut shader, &machine);
    gather_outputs(&mut shader);
    if shader.stage == Stage::Fragment {
        drop_absent_colours(&mut shader, &options.targets);
    }
    let prepared = prepare(&mut shader, options, lanes)?;
    optimise(&mut shader);
    place_arrays(&mut shader);
    lower(&mut shader, &machine);
    remove_dead(&mut shader);
    carry_truths_as_words(&mut shader);
    remove_dead(&mut shader);
    Ok((shader, prepared))
}

/// Compiles `shader` for `lanes` lanes together.
fn attempt(
    shader: &Shader,
    options: &AdrenoOptions<'_>,
    lanes: u8,
) -> Result<Chosen, CompileError> {
    let (shader, prepared) = simplified(shader, options, lanes)?;
    let own_scratch = own_scratch(&shader);
    let divergence = Divergence::of(&shader);
    let before = Preamble::of(&shader).and_then(|plan| {
        let written = preamble::write(&shader, options, &prepared, &divergence, &plan, lanes);
        written.map(|written| (plan, written))
    });
    let nothing = Preamble::default();
    let plan = before.as_ref().map_or(&nothing, |(plan, _)| plan);
    let mut selector = selector(&shader, options, &prepared, &divergence, plan);
    if let Some((_, written)) = &before {
        selector.user_data.clone_from(&written.user_data);
    }
    selector.take_computed(plan);
    selector.write();
    if let Some(error) = selector.error {
        return Err(error);
    }
    let (mut program, user_data, outputs) = (selector.program, selector.user_data, selector.places);
    let slots = place_registers(&mut program, glue::words_for(lanes), own_scratch)?;
    let mut registers = glue::words_used(&program).max(prepared.preloaded_words());
    let has_preamble = before.is_some();
    if let Some((_, written)) = before {
        registers = registers.max(glue::words_used(&written.program));
        program = preamble::joined(written.program, program);
    }
    Ok(Chosen {
        compiled: Compiled {
            code: Vec::new(),
            first_constant: 0,
            lanes,
            registers,
            parted_places: waits::most_parted(&program),
            has_preamble,
            scratch_bytes: (own_scratch + slots * 4).next_multiple_of(16),
            shared_bytes: shader.shared_bytes,
            user_data,
            preloaded: prepared.places(),
            inputs: prepared.inputs.clone(),
            outputs,
            stage: facts(&shader),
        },
        program,
        constants: shader.constant_data,
    })
}

/// Orders the instructions and gives each value one of the first `units` words; gives back how
/// many words are stored.
fn place_registers(
    program: &mut Program<AdrenoInstruction>,
    units: u16,
    scratch_start: u32,
) -> Result<u32, CompileError> {
    clean::drop_unused(program, &|own: &AdrenoInstruction| own.is_effect());
    glue::fold_clamps(program);
    let files = glue::files(units);
    schedule(program, &files, &AdrenoTiming);
    let mut mover = AdrenoMover { scratch_start };
    let taken = allocate(program, &files, &mut mover).map_err(|_| CompileError::OutOfRegisters)?;
    Ok(taken.slots[usize::from(VECTOR)])
}

fn selector<'a>(
    shader: &'a Shader,
    options: &'a AdrenoOptions<'a>,
    prepared: &'a Prepared,
    divergence: &'a Divergence,
    plan: &Preamble<'_>,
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
    let mut user_data = alloc::vec![UserData::Computed; plan.words().into()];
    user_data.extend(&prepared.user_data);
    Selector {
        shader,
        generation: options.generation,
        prepared,
        divergence,
        known,
        uses,
        makers: alloc::vec![None; count],
        held: alloc::vec![Held::None; count],
        program: Program::new(),
        loaded: Vec::new(),
        flow: flow::Flow::default(),
        outputs: alloc::collections::BTreeMap::new(),
        places: Vec::new(),
        user_data,
        computed: plan.words(),
        is_computed: plan.is_computed.clone(),
        halved: HALVED_WORDS,
        preloaded: Vec::new(),
        error: None,
    }
}

fn facts(shader: &Shader) -> StageFacts {
    let (mut gives_up, mut has_effects, mut has_barrier) = (false, false, false);
    let mut needs_quads = false;
    shader
        .body
        .for_each(&mut |operation| match &operation.kind {
            Kind::Demote(_) => gives_up = true,
            Kind::Barrier { execution, .. } => has_barrier |= execution.is_some(),
            Kind::Write { .. }
            | Kind::Atomic { .. }
            | Kind::WriteImage(..)
            | Kind::AtomicImage { .. } => has_effects = true,
            Kind::Derivative(..) | Kind::Subgroup { .. } => needs_quads = true,
            Kind::Sample(sample) => needs_quads |= images::looks_across(sample),
            _ => {}
        });
    match shader.stage {
        Stage::Vertex => StageFacts::Vertex,
        Stage::Fragment => StageFacts::Fragment(FragmentFacts {
            gives_up,
            has_effects,
            needs_quads,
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
