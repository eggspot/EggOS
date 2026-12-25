//! The compiler's back end for Arm's Mali GPUs since Valhall, from the G57 to the G1.
//!
//! It takes vertex, fragment and compute shaders; the other stages have been written as compute
//! before. A driver gives [`compile`] the shader with its resources in tables and gets the code
//! and the words of the uniforms: the push constants first, then [`Compiled::user_data`] from
//! [`USER_DATA_AT`] on.
//!
//! An image's entry in a table is four words: the handle of its descriptor, 24 bits of index
//! under eight of the hardware's table; its width and its height, or a buffer's count of
//! texels, each one less; its levels less one in the lowest byte and the logarithm of its
//! samples in the next, or how a buffer's texels are converted; and its depth, its layers or its
//! cubes less one. A sampler's entry is the handle, the least level in the lower half of a word
//! and the greatest in the upper, in parts of 256, and a word that isn't zero where the nearest
//! level is taken. The sampler of handle zero must be there for reads of single texels.
//!
//! Before the G720 the driver compiles a vertex shader twice, once for what places primitives
//! and once for what goes to fragments; [`VertexPart`] says for which. Attributes are in the
//! hardware's table [`ATTRIBUTE_TABLE`], in the order of [`MaliOptions::attributes`]. What goes
//! to fragments has 16 bytes for each of [`MaliOptions::varyings`]. The code of a blend shader is
//! called with the colour in the first four registers, a second one in the next four, the
//! coverage in r60 and, with several samples, the sample's number in r61, and goes back to the
//! address in r48. Distances to clip at are taken as varyings, and fragments beyond them are
//! given up; distances to cull by take the way of geometry shaders.

mod abilities;
mod alu;
mod encode;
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
#[cfg(test)]
mod tests;
mod waits;

pub use crate::passes::hardware::POINT_COORDINATE;

use crate::ir::{DepthPromise, Kind, Shader, Slot, Stage, slot};
use crate::machine::allocate::allocate;
use crate::machine::schedule::schedule;
use crate::machine::{Program, clean};
use crate::passes::{
    Divergence, carry_truths_as_words, drop_absent_colours, follow_demotions, gather_outputs,
    lower, optimise, order_quads, place_arrays, place_samples, remove_dead, write_out_scans,
};
use alloc::vec::Vec;
use glue::{MaliMover, MaliTiming};
use instruction::{MaliInstruction, VECTOR};
use prepare::{Prepared, prepare};
use select::{Held, Selector};

/// GPUs with the same instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Generation {
    /// The G57, G68, G77 and G78, of architecture 9.
    G57,
    /// The G310, G510, G610 and G710, of architecture 10.
    G610,
    /// The G615 and G715, of architecture 11.
    G715,
    /// The G620 and G720, of architecture 12.
    G720,
    /// The G625 and G725, of architecture 13.
    G725,
    /// The G1, of architecture 14.
    G1,
}

impl Generation {
    /// The registers a lane has where twice as many run at a time.
    const FEW_REGISTERS: u16 = 32;
    const MOST_REGISTERS: u16 = 64;

    /// Whether one shader writes all of a vertex.
    const fn has_whole_vertices(self) -> bool {
        matches!(self, Self::G720 | Self::G725 | Self::G1)
    }

    /// Whether a zero takes no room among an instruction's constants.
    const fn has_free_zero(self) -> bool {
        self.has_whole_vertices()
    }

    /// Whether some GPUs run fragments on whose coverage's test has taken all samples from.
    const fn runs_uncovered(self) -> bool {
        matches!(self, Self::G57)
    }
}

/// How many invocations run together.
pub const LANES: u8 = 16;

/// The words of the uniforms the push constants have, from the first on.
pub const PUSH_CONSTANT_WORDS: u16 = 64;

/// The word of the uniforms the driver's own start at.
pub const USER_DATA_AT: u16 = PUSH_CONSTANT_WORDS;

/// The most words the driver is asked for.
pub const MOST_USER_DATA: u16 = 192;

/// The hardware's table that has the vertex attributes.
pub const ATTRIBUTE_TABLE: u8 = 1;

/// What one invocation of a vertex shader writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VertexPart {
    /// Everything, where the hardware asks for it.
    All,
    /// The place, the point's size, the layer and the primitive's number.
    Positions,
    /// What goes to the fragments.
    Varyings,
}

/// A slot that goes from vertices to fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Linked {
    pub slot: Slot,
    /// Whether it is interpolated straight across the screen.
    pub is_linear: bool,
}

/// What the driver knows of the pipeline around a shader.
#[derive(Debug, Clone, Copy)]
pub struct MaliOptions<'a> {
    pub generation: Generation,
    /// How many registers an invocation may have, or none to have the compiler choose.
    pub registers: Option<u16>,
    /// A vertex shader's attributes, in the order of the hardware's.
    pub attributes: &'a [Slot],
    /// What goes from vertices to fragments, in the order of its places in memory.
    pub varyings: &'a [Linked],
    pub part: VertexPart,
    /// Whether there is a target for each of a fragment shader's colours.
    pub targets: [bool; 8],
    /// The samples of a pixel.
    pub samples: u32,
    /// How many distances fragments are clipped at.
    pub clip_distances: u8,
}

impl MaliOptions<'_> {
    /// The options of a shader with nothing around it.
    pub const fn new(generation: Generation) -> Self {
        Self {
            generation,
            registers: None,
            attributes: &[],
            varyings: &[],
            part: VertexPart::All,
            targets: [false; 8],
            samples: 1,
            clip_distances: 0,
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
    BaseVertex,
    BaseInstance,
    DrawIndex,
    ViewIndex,
    WorkgroupCount(u8),
    /// What a place between -1 and 1 along an axis is multiplied by for the screen's.
    ViewportScale(u8),
    /// Where on the screen the middle of an axis is.
    ViewportOffset(u8),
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

/// What only a vertex shader's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexFacts {
    pub has_point_size: bool,
    pub has_layer: bool,
    pub has_primitive_number: bool,
}

/// What only a fragment shader's setup needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentFacts {
    /// Whether it may give fragments up or take samples from them.
    pub gives_up: bool,
    /// Whether it writes memory.
    pub has_effects: bool,
    /// Whether it compares pixels of a quad, so that those beside a primitive must run too.
    pub needs_quads: bool,
    pub early_tests: bool,
    pub writes_depth: bool,
    pub writes_stencil: bool,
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
    /// The code and the constants after it, to be placed at a multiple of 128 bytes.
    pub code: Vec<u32>,
    /// The word of [`Compiled::code`] the constants start at.
    pub first_constant: u32,
    /// How many registers each invocation takes: 32 or 64.
    pub registers: u16,
    /// A bit for each register from r48 on that the hardware must fill before a lane starts.
    pub preloaded: u16,
    /// The scratch memory of each invocation, a multiple of 16.
    pub scratch_bytes: u32,
    pub shared_bytes: u32,
    /// The words of the uniforms from [`USER_DATA_AT`] on.
    pub user_data: Vec<UserData>,
    pub stage: StageFacts,
}

/// A shader's instructions with their registers, before they are written out as code.
struct Chosen {
    program: Program<MaliInstruction>,
    constants: Vec<u8>,
    /// Everything but the code.
    compiled: Compiled,
}

/// The code of `shader` for a GPU of [`MaliOptions::generation`].
///
/// # Errors
/// When the shader is of a stage or uses something the GPU is not given here, or doesn't fit.
pub fn compile(shader: &Shader, options: &MaliOptions<'_>) -> Result<Compiled, CompileError> {
    match shader.stage {
        Stage::Fragment | Stage::Compute => {}
        Stage::Vertex => {
            let is_whole = options.part == VertexPart::All;
            if is_whole && !options.generation.has_whole_vertices() {
                return Err(CompileError::Unsupported("all of a vertex at once"));
            }
        }
        _ => return Err(CompileError::Unsupported("a stage written out before")),
    }
    let Chosen {
        mut program,
        constants,
        mut compiled,
    } = choose(shader, options)?;
    waits::put_waits(&mut program);
    let form = encode::Form {
        generation: options.generation,
        units: compiled.registers,
    };
    (compiled.code, compiled.first_constant) = encode::encode(&program, form, &constants);
    Ok(compiled)
}

/// Gives each lane few registers where that takes no storing.
fn choose(shader: &Shader, options: &MaliOptions<'_>) -> Result<Chosen, CompileError> {
    const FEW: u16 = Generation::FEW_REGISTERS;
    const MOST: u16 = Generation::MOST_REGISTERS;
    match options.registers {
        Some(registers @ (FEW | MOST)) => attempt(shader, options, registers),
        Some(_) => Err(CompileError::Unsupported("this many registers")),
        None => match attempt(shader, options, FEW) {
            Ok(chosen) if chosen.compiled.scratch_bytes == own_scratch(shader) => Ok(chosen),
            Ok(_) | Err(CompileError::OutOfRegisters) => attempt(shader, options, MOST),
            Err(error) => Err(error),
        },
    }
}

/// The scratch memory `shader` has without stored registers, as an invocation is given it.
const fn own_scratch(shader: &Shader) -> u32 {
    shader.scratch_bytes.next_multiple_of(16)
}

/// Brings `shader` down to what the hardware does and starts with.
fn simplified(
    shader: &Shader,
    options: &MaliOptions<'_>,
) -> Result<(Shader, Prepared), CompileError> {
    let machine = abilities::MaliMachine;
    let mut shader = shader.clone();
    match shader.stage {
        Stage::Compute => order_quads(&mut shader),
        Stage::Fragment => {
            stages::clip(&mut shader, options.clip_distances);
            place_samples(&mut shader, options.samples);
        }
        _ => {}
    }
    write_out_scans(&mut shader, &lanes::has_scan);
    follow_demotions(&mut shader);
    lower(&mut shader, &machine);
    gather_outputs(&mut shader);
    if shader.stage == Stage::Fragment {
        drop_absent_colours(&mut shader, &options.targets);
    }
    let mut prepared = prepare(&mut shader, options)?;
    if shader.stage == Stage::Vertex {
        outputs::write_outputs(&mut shader, options, &mut prepared)?;
    }
    optimise(&mut shader);
    place_arrays(&mut shader);
    lower(&mut shader, &machine);
    remove_dead(&mut shader);
    carry_truths_as_words(&mut shader);
    remove_dead(&mut shader);
    Ok((shader, prepared))
}

/// Compiles `shader` with so many registers for each lane.
fn attempt(
    shader: &Shader,
    options: &MaliOptions<'_>,
    registers: u16,
) -> Result<Chosen, CompileError> {
    let stage = facts(shader);
    let (shader, prepared) = simplified(shader, options)?;
    let own_scratch = own_scratch(&shader);
    let divergence = Divergence::of(&shader);
    let mut selector = selector(&shader, options, registers, &prepared, &divergence);
    selector.write();
    if let Some(error) = selector.error {
        return Err(error);
    }
    let (mut program, user_data) = (selector.program, selector.user_data);
    let slots = place_registers(&mut program, registers, own_scratch)?;
    let scratch_bytes = (own_scratch + slots * 4).next_multiple_of(16);
    if slots > 0 && scratch_bytes > glue::MOST_SCRATCH {
        return Err(CompileError::OutOfRegisters);
    }
    Ok(Chosen {
        compiled: Compiled {
            code: Vec::new(),
            first_constant: 0,
            registers,
            preloaded: prepared.preloaded,
            scratch_bytes,
            shared_bytes: shader.shared_bytes,
            user_data,
            stage,
        },
        program,
        constants: shader.constant_data,
    })
}

/// Orders the instructions and gives each value one of the first `units` registers; gives back
/// how many words are stored.
fn place_registers(
    program: &mut Program<MaliInstruction>,
    units: u16,
    scratch_start: u32,
) -> Result<u32, CompileError> {
    clean::drop_unused(program, &|own: &MaliInstruction| own.is_effect());
    glue::fold_clamps(program);
    let files = glue::files(units);
    schedule(program, &files, &MaliTiming);
    let mut mover = MaliMover { scratch_start };
    let taken = allocate(program, &files, &mut mover).map_err(|_| CompileError::OutOfRegisters)?;
    Ok(taken.slots[usize::from(VECTOR)])
}

fn selector<'a>(
    shader: &'a Shader,
    options: &MaliOptions<'_>,
    units: u16,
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
        generation: options.generation,
        samples: options.samples,
        units,
        divergence,
        known,
        uses,
        makers: alloc::vec![None; count],
        held: alloc::vec![Held::None; count],
        program: Program::new(),
        loaded: Vec::new(),
        inputs: Vec::new(),
        flow: flow::Flow::default(),
        outputs: alloc::collections::BTreeMap::new(),
        user_data: prepared.user_data.clone(),
        filled: prepared.preloaded,
        preloaded: [None; 16],
        error: None,
    }
}

/// What the setup of the shader as it was given needs.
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
    let writes = |slot: Slot| shader.outputs.iter().any(|varying| varying.slot == slot);
    match shader.stage {
        Stage::Vertex => StageFacts::Vertex(VertexFacts {
            has_point_size: writes(slot::POINT_SIZE),
            has_layer: writes(slot::LAYER),
            has_primitive_number: writes(slot::PRIMITIVE_ID),
        }),
        Stage::Fragment => StageFacts::Fragment(FragmentFacts {
            gives_up: gives_up || writes(slot::SAMPLE_MASK),
            has_effects,
            needs_quads,
            early_tests: shader.execution.early_tests,
            writes_depth: writes(slot::FRAGMENT_DEPTH),
            writes_stencil: writes(slot::FRAGMENT_STENCIL),
            depth: shader.execution.depth,
            is_by_sample: shader.execution.per_sample,
        }),
        _ => StageFacts::Compute(ComputeFacts {
            workgroup: shader.execution.workgroup,
            has_barrier,
        }),
    }
}
