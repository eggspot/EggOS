//! The compiler's back end for Apple's GPUs from the M1 and the A14 to the M2.
//!
//! It takes vertex, fragment and compute shaders; the other stages have been written as compute
//! before. A driver gives [`compile`] the shader with its resources in tables and gets the code
//! and the words of the uniforms: the push constants first, then [`Compiled::user_data`] from
//! [`USER_DATA_AT`] on.
//!
//! Images are in one heap of the driver's, whose address is [`UserData::Heap`], 64 bytes each: 24
//! that describe it for reading, 24 for writing, and four words that say where its texels are for
//! atomic operations. Those are the address, then the logarithms of a tile's width and height, five
//! bits each, with the tiles in a row in the upper half, and the texels of a layer. Images of
//! one dimension are described with two, and buffers with two and 1024 texels in a row. An
//! image's entry in a table is four words: its place in the heap in bytes; its width and its
//! height, or a buffer's count of texels, each one less; its levels less one in the lowest byte
//! and the logarithm of its samples in the next; and its depth, its layers or its cubes less
//! one. A sampler's entry is its number in the driver's heap of samplers; the one numbered zero
//! must be there for reads of single texels.
//!
//! These GPUs fetch vertices and blend colours in the shader itself, so the driver compiles
//! for the formats of [`AppleOptions::attributes`] and [`AppleOptions::targets`]. What goes from
//! vertices to fragments is in the order of [`Compiled::handed`], and what a fragment shader
//! takes is bound to the registers of [`Compiled::coefficients`]. Distances to clip at go to the
//! hardware; distances to cull by take the way of geometry shaders. For fans whose first vertex
//! gives the flat inputs the driver draws lists.

mod abilities;
mod alu;
mod encode;
mod ends;
mod flow;
mod glue;
mod images;
mod instruction;
mod lanes;
mod memory;
mod outputs;
mod prepare;
mod select;
mod stages;
mod targets;
#[cfg(test)]
mod tests;
mod waits;

pub use crate::passes::hardware::POINT_COORDINATE;
pub use instruction::MemoryFormat;
pub use outputs::{HandedOn, Linked};
pub use prepare::{
    Attribute, AttributeFormat, AttributeKind, AttributeLayout, Coefficient, Interpolated,
};
pub use targets::{
    Blend, BlendCombination, BlendEquation, BlendFactor, LogicOperation, Target, TargetNumbers,
};

use crate::ir::{Kind, Shader, Slot, Stage, slot};
use crate::machine::allocate::allocate;
use crate::machine::schedule::schedule;
use crate::machine::{Program, Step, clean};
use crate::passes::{
    Divergence, carry_truths_as_words, drop_absent_colours, follow_demotions, gather_outputs,
    lower, optimise, order_quads, place_arrays, place_samples, remove_dead, write_out_scans,
};
use alloc::vec::Vec;
use glue::{AppleMover, AppleTiming};
use instruction::{AppleInstruction, Opcode, VECTOR};
use prepare::{Prepared, prepare};
use select::{Held, Selector};

/// GPUs with the same instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Generation {
    /// The A14 and the M1.
    G13,
    /// The M1 Pro, Max and Ultra.
    G13Large,
    /// The A15, the A16 and the M2 family.
    G14,
}

impl Generation {
    /// Whether atomic operations must reach the caches of other clusters.
    const fn has_far_caches(self) -> bool {
        matches!(self, Self::G13Large)
    }
}

/// How many invocations run together.
pub const LANES: u8 = 32;

/// The words of the uniforms the push constants have, from the first on.
pub const PUSH_CONSTANT_WORDS: u16 = 64;

/// The word of the uniforms the driver's own start at.
pub const USER_DATA_AT: u16 = PUSH_CONSTANT_WORDS;

/// The most words the driver is asked for.
pub const MOST_USER_DATA: u16 = 192;

/// What the driver knows of the pipeline around a shader.
#[derive(Debug, Clone, Copy)]
pub struct AppleOptions<'a> {
    pub generation: Generation,
    pub attributes: &'a [Attribute],
    /// What goes from vertices to fragments: a vertex shader's to hand on.
    pub varyings: &'a [Linked],
    /// Where a fragment shader's colours go.
    pub targets: [Option<Target>; 8],
    /// The samples of a pixel.
    pub samples: u32,
}

impl AppleOptions<'_> {
    /// The options of a shader with nothing around it.
    pub const fn new(generation: Generation) -> Self {
        Self {
            generation,
            attributes: &[],
            varyings: &[],
            targets: [None; 8],
            samples: 1,
        }
    }
}

/// A word the driver gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserData {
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
    /// Half of the address of the push constants in memory.
    PushConstants {
        is_high: bool,
    },
    /// Half of the address of the images' heap.
    Heap {
        is_high: bool,
    },
    /// Half of the address of the buffer of vertices with this number.
    VertexBuffer {
        buffer: u8,
        is_high: bool,
    },
    /// The last element of the attribute with this place in [`AppleOptions::attributes`].
    LastElement(u8),
    BaseVertex,
    BaseInstance,
    DrawIndex,
    ViewIndex,
    WorkgroupCount(u8),
    /// A component of the colour that blending can take.
    BlendConstant(u8),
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

/// What only a vertex shader's setup needs: which of what isn't for fragments it hands on,
/// in this order after [`Compiled::handed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexFacts {
    pub has_point_size: bool,
    /// Whether there is a word with the layer and the viewport, a half each.
    pub has_layer: bool,
    pub clip_distances: u8,
    /// How many words are handed on in all.
    pub words: u8,
}

/// What only a fragment shader's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentFacts {
    /// Whether it tests its samples itself, or gives them up.
    pub tests_samples: bool,
    /// Whether it writes memory.
    pub has_effects: bool,
    /// Whether it reads what was drawn before, or leaves some of it.
    pub reads_tile: bool,
    pub writes_depth: bool,
    pub writes_stencil: bool,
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
    /// The code and the constants after it, to be placed at a multiple of 128 bytes.
    pub code: Vec<u8>,
    /// The byte of [`Compiled::code`] the constants start at.
    pub first_constant: u32,
    /// How many words of registers each invocation takes.
    pub registers: u16,
    /// The memory each invocation needs for arrays and stored registers, a multiple of 16.
    pub scratch_bytes: u32,
    pub shared_bytes: u32,
    /// The words of the uniforms from [`USER_DATA_AT`] on.
    pub user_data: Vec<UserData>,
    /// What a vertex shader hands on to fragments, after the four words of its place.
    pub handed: Vec<HandedOn>,
    /// What a fragment shader takes, from the first coefficient register on.
    pub coefficients: Vec<Coefficient>,
    pub stage: StageFacts,
}

/// A shader's instructions with their registers, before they are written out as code.
struct Chosen {
    program: Program<AppleInstruction>,
    constants: Vec<u8>,
    /// Everything but the code.
    compiled: Compiled,
}

/// The code of `shader` for a GPU of [`AppleOptions::generation`].
///
/// # Errors
/// When the shader is of a stage or uses something the GPU is not given here, or doesn't fit.
pub fn compile(shader: &Shader, options: &AppleOptions<'_>) -> Result<Compiled, CompileError> {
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
    waits::put_waits(&mut program);
    flow::drop_short_jumps(&mut program);
    (compiled.code, compiled.first_constant) =
        encode::encode(&program, options.generation, &constants);
    Ok(compiled)
}

/// Whether the shader runs again for each sample of a pixel.
const fn is_by_sample(shader: &Shader, options: &AppleOptions<'_>) -> bool {
    shader.execution.per_sample && options.samples > 1
}

/// Brings `shader` down to what the hardware does and starts with.
fn simplified(
    shader: &Shader,
    options: &AppleOptions<'_>,
) -> Result<(Shader, Prepared), CompileError> {
    let machine = abilities::AppleMachine;
    let mut shader = shader.clone();
    match shader.stage {
        Stage::Compute => order_quads(&mut shader),
        Stage::Fragment => place_samples(&mut shader, options.samples),
        _ => {}
    }
    write_out_scans(&mut shader, &lanes::has_scan);
    follow_demotions(&mut shader);
    lower(&mut shader, &machine);
    gather_outputs(&mut shader);
    if shader.stage == Stage::Fragment {
        let targets = options.targets.map(|target| target.is_some());
        drop_absent_colours(&mut shader, &targets);
    }
    let mut prepared = prepare(&mut shader, options)?;
    match shader.stage {
        Stage::Vertex => outputs::write_outputs(&mut shader, options, &mut prepared),
        Stage::Fragment => ends::write_ends(&mut shader, options, &mut prepared),
        _ => {}
    }
    optimise(&mut shader);
    place_arrays(&mut shader);
    lower(&mut shader, &machine);
    remove_dead(&mut shader);
    carry_truths_as_words(&mut shader);
    remove_dead(&mut shader);
    Ok((shader, prepared))
}

/// Chooses the instructions of `shader` and their registers.
fn choose(shader: &Shader, options: &AppleOptions<'_>) -> Result<Chosen, CompileError> {
    let has_effects = has_effects(shader);
    let (shader, prepared) = simplified(shader, options)?;
    let own_scratch = shader.scratch_bytes.next_multiple_of(16);
    let divergence = Divergence::of(&shader);
    let mut selector = selector(&shader, options, &prepared, &divergence);
    selector.write();
    if let Some(error) = selector.error {
        return Err(error);
    }
    let (mut program, user_data) = (selector.program, selector.user_data);
    let slots = place_registers(&mut program, own_scratch)?;
    let scratch_bytes = (own_scratch + slots * 4).next_multiple_of(16);
    if scratch_bytes > glue::MOST_SCRATCH {
        return Err(CompileError::OutOfRegisters);
    }
    if scratch_bytes > 0 {
        take_stack(&mut program, scratch_bytes);
    }
    Ok(Chosen {
        compiled: Compiled {
            code: Vec::new(),
            first_constant: 0,
            registers: glue::words_used(&program),
            scratch_bytes,
            shared_bytes: shader.shared_bytes,
            user_data,
            stage: facts(&shader, &prepared, has_effects),
            handed: prepared.handed,
            coefficients: prepared.coefficients,
        },
        program,
        constants: shader.constant_data,
    })
}

/// Has `program` take the memory for so many bytes of each lane first.
fn take_stack(program: &mut Program<AppleInstruction>, bytes: u32) {
    const WORDS_OF_THE_HARDWARE: u32 = 10;
    let words = (bytes.div_ceil(4) + WORDS_OF_THE_HARDWARE).next_multiple_of(4);
    let take = AppleInstruction::new(Opcode::TakeStack, None, &[]).with(words);
    program.blocks[0].steps.insert(0, Step::Own(take));
}

/// Orders the instructions and gives each value its registers; gives back how many words are
/// stored.
fn place_registers(
    program: &mut Program<AppleInstruction>,
    scratch_start: u32,
) -> Result<u32, CompileError> {
    clean::drop_unused(program, &|own: &AppleInstruction| own.is_effect());
    glue::fold_clamps(program);
    let files = glue::FILES;
    schedule(program, &files, &AppleTiming);
    let mut mover = AppleMover { scratch_start };
    let taken = allocate(program, &files, &mut mover).map_err(|_| CompileError::OutOfRegisters)?;
    Ok(taken.slots[usize::from(VECTOR)])
}

fn selector<'a>(
    shader: &'a Shader,
    options: &'a AppleOptions<'a>,
    prepared: &Prepared,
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
    Selector {
        shader,
        options,
        is_by_sample: is_by_sample(shader, options),
        divergence,
        known,
        uses,
        makers: alloc::vec![None; count],
        held: alloc::vec![Held::None; count],
        program: Program::new(),
        loaded: Vec::new(),
        inputs: Vec::new(),
        flow: flow::Flow::default(),
        user_data: prepared.user_data.clone(),
        preloaded: [None; 2],
        error: None,
    }
}

fn has_effects(shader: &Shader) -> bool {
    let mut has_effects = false;
    shader.body.for_each(&mut |operation| {
        has_effects |= matches!(
            operation.kind,
            Kind::Write { .. }
                | Kind::Atomic { .. }
                | Kind::WriteImage(..)
                | Kind::AtomicImage { .. }
        );
    });
    has_effects
}

fn facts(shader: &Shader, prepared: &Prepared, has_effects: bool) -> StageFacts {
    let writes = |slot: Slot| shader.outputs.iter().any(|varying| varying.slot == slot);
    match shader.stage {
        Stage::Vertex => StageFacts::Vertex(VertexFacts {
            has_point_size: writes(slot::POINT_SIZE),
            has_layer: writes(slot::LAYER) || writes(slot::VIEWPORT),
            clip_distances: outputs::clip_distances(&shader.outputs),
            words: prepared.words,
        }),
        Stage::Fragment => StageFacts::Fragment(FragmentFacts {
            tests_samples: prepared.tests_samples,
            has_effects,
            reads_tile: prepared.reads_tile,
            writes_depth: writes(slot::FRAGMENT_DEPTH),
            writes_stencil: writes(slot::FRAGMENT_STENCIL),
        }),
        _ => {
            let mut has_barrier = false;
            shader.body.for_each(&mut |operation| {
                has_barrier |= matches!(
                    operation.kind,
                    Kind::Barrier {
                        execution: Some(_),
                        ..
                    }
                );
            });
            StageFacts::Compute(ComputeFacts {
                workgroup: shader.execution.workgroup,
                has_barrier,
            })
        }
    }
}
