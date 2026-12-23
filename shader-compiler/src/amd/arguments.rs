//! What the hardware puts in registers before a shader starts, and where.

use super::instruction::{FLAGS, SCALAR, VECTOR};
use super::{CompileError, Generation};
use crate::ir::Stage;
use crate::machine::Register;
use alloc::collections::{BTreeMap, BTreeSet};

/// One word the hardware hands a shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Argument(pub u32);

/// The registers a compute shader finds its workgroup's place in on generation 12.
const FIRST_TRAP_UNIT: u16 = 20;

/// A register of the ones kept for trap handlers.
pub(super) const fn trap(number: u16) -> Register {
    Register::fixed(FLAGS, FIRST_TRAP_UNIT + number, 1)
}

/// The number of a trap handler's register in an instruction, by its unit.
pub(super) const fn trap_code(unit: u16) -> Option<u16> {
    const FIRST_CODE: u16 = 108;
    match unit.checked_sub(FIRST_TRAP_UNIT) {
        Some(number) => Some(FIRST_CODE + number),
        None => None,
    }
}

impl Argument {
    pub(super) const WORKGROUP: Self = Self(32);
    pub(super) const SUBGROUP: Self = Self(35);
    pub(super) const PRIMITIVE_MASK: Self = Self(36);
    pub(super) const GROUP_COUNTS: Self = Self(37);
    pub(super) const WAVE_COUNTS: Self = Self(38);
    pub(super) const RING_OFFSET: Self = Self(39);
    pub(super) const SCRATCH_OFFSET: Self = Self(40);
    const FIRST_VECTOR: u32 = 48;
    pub(super) const LOCAL_PLACE: Self = Self(48);
    pub(super) const VERTEX: Self = Self(51);
    pub(super) const INSTANCE: Self = Self(52);
    pub(super) const PRIMITIVE: Self = Self(53);
    pub(super) const PRIMITIVE_EXPORT: Self = Self(54);
    const FIRST_FRAGMENT: u32 = 64;
    pub(super) const FRAGMENT_PLACE: Self = Self(64 + 16);
    pub(super) const FACE: Self = Self(64 + 20);
    pub(super) const ANCILLARY: Self = Self(64 + 21);
    pub(super) const COVERAGE: Self = Self(64 + 22);

    /// The driver's own word `index`.
    pub(super) const fn user(index: u32) -> Self {
        Self(index)
    }

    pub(super) const fn after(self, count: u32) -> Self {
        Self(self.0 + count)
    }

    /// A weight of the primitive's vertices.
    pub(super) const fn weight(weights: Weights, component: u32) -> Self {
        let first = match weights {
            Weights::Sample => 0,
            Weights::Centre => 2,
            Weights::Centroid => 4,
            Weights::OverW => 6,
            Weights::LinearSample => 9,
            Weights::LinearCentre => 11,
            Weights::LinearCentroid => 13,
        };
        Self(Self::FIRST_FRAGMENT + first + component)
    }

    /// Whether all lanes have the same.
    pub(super) const fn is_shared(self) -> bool {
        self.0 < Self::FIRST_VECTOR
    }
}

/// Where a fragment's weights are taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Weights {
    Sample,
    Centre,
    Centroid,
    /// The weights at the centre divided by w, then 1/w.
    OverW,
    LinearSample,
    LinearCentre,
    LinearCentroid,
}

/// How many registers each bit of a fragment shader's input mask stands for.
const FRAGMENT_INPUTS: [u32; 16] = [2, 2, 2, 3, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1];
const CENTRE_WEIGHTS: u32 = 1 << 1;
const ALL_WEIGHTS: u32 = 0x7F;

/// Where the words are when the shader starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Layout {
    pub places: BTreeMap<Argument, Register>,
    /// How many registers of each kind are filled in.
    pub scalars: u16,
    pub vectors: u16,
    /// A fragment shader's input mask.
    pub fragment_inputs: u32,
    /// The components a compute shader's workgroup place is asked for.
    pub workgroup: [bool; 3],
    pub has_subgroup: bool,
}

/// What decides a layout besides the words used.
#[derive(Debug, Clone, Copy)]
pub(super) struct Stated {
    pub stage: Stage,
    pub generation: Generation,
    /// How many words the driver gives.
    pub user_words: u32,
    /// Whether the scratch memory's place in the wave's share is given.
    pub has_scratch: bool,
}

/// The first scalar register that is the driver's, where a vertex shader runs as primitives.
const PRIMITIVE_USER_BASE: u16 = 8;

pub(super) fn lay_out(stated: Stated, used: &BTreeSet<Argument>) -> Result<Layout, CompileError> {
    let Stated {
        stage,
        generation,
        user_words,
        has_scratch,
    } = stated;
    let most = match stage {
        Stage::Compute => 16,
        _ => 32,
    };
    if user_words > most {
        return Err(CompileError::TooManyArguments);
    }
    let mut layout = Layout::default();
    let is_primitive_shader = stage == Stage::Vertex && generation >= Generation::Gfx11;
    let mut at = match is_primitive_shader {
        true => PRIMITIVE_USER_BASE,
        false => 0,
    };
    for index in 0..user_words {
        let place = Register::fixed(SCALAR, at, 1);
        layout.places.insert(Argument::user(index), place);
        at += 1;
    }
    let mut scalar = |layout: &mut Layout, argument: Argument| {
        layout
            .places
            .insert(argument, Register::fixed(SCALAR, at, 1));
        at += 1;
    };
    let asks = |argument: Argument| used.contains(&argument);
    match stage {
        Stage::Compute if generation == Generation::Gfx12 => {
            for (argument, register) in [
                (Argument::WORKGROUP, trap(9)),
                (Argument::WORKGROUP.after(1), trap(7)),
                (Argument::SUBGROUP, trap(8)),
            ] {
                layout.places.insert(argument, register);
            }
            layout.workgroup = [true; 3];
        }
        Stage::Compute => {
            for axis in 0..3 {
                let argument = Argument::WORKGROUP.after(axis);
                if asks(argument) {
                    layout.workgroup[axis as usize] = true;
                    scalar(&mut layout, argument);
                }
            }
            if asks(Argument::SUBGROUP) {
                layout.has_subgroup = true;
                scalar(&mut layout, Argument::SUBGROUP);
            }
        }
        Stage::Fragment => scalar(&mut layout, Argument::PRIMITIVE_MASK),
        _ if is_primitive_shader => {
            for (argument, place) in [
                (Argument::GROUP_COUNTS, 2),
                (Argument::WAVE_COUNTS, 3),
                (Argument::RING_OFFSET, 5),
            ] {
                layout
                    .places
                    .insert(argument, Register::fixed(SCALAR, place, 1));
            }
        }
        _ => {}
    }
    if has_scratch && generation < Generation::Gfx11 {
        scalar(&mut layout, Argument::SCRATCH_OFFSET);
    }
    layout.scalars = at;
    let mut vector = |argument: Argument, place: u16| {
        let register = Register::fixed(VECTOR, place, 1);
        layout.places.insert(argument, register);
        layout.vectors = layout.vectors.max(place + 1);
    };
    match stage {
        Stage::Compute if generation >= Generation::Gfx11 => vector(Argument::LOCAL_PLACE, 0),
        Stage::Compute => {
            for axis in 0..3u16 {
                vector(Argument::LOCAL_PLACE.after(u32::from(axis)), axis);
            }
        }
        Stage::Fragment => {
            let mut mask = 0;
            let mut first = 0;
            for (bit, count) in FRAGMENT_INPUTS.into_iter().enumerate() {
                let is_used = (first..first + count)
                    .any(|word| asks(Argument(Argument::FIRST_FRAGMENT + word)));
                mask |= u32::from(is_used) << bit;
                first += count;
            }
            if mask & ALL_WEIGHTS == 0 {
                mask |= CENTRE_WEIGHTS;
            }
            let (mut word, mut place) = (0, 0);
            for (bit, count) in FRAGMENT_INPUTS.into_iter().enumerate() {
                for further in 0..count {
                    if mask >> bit & 1 != 0 {
                        vector(Argument(Argument::FIRST_FRAGMENT + word + further), place);
                        place += 1;
                    }
                }
                word += count;
            }
            layout.fragment_inputs = mask;
        }
        _ => {
            let places = match generation {
                Generation::Gfx9 => [0, 1, 2],
                Generation::Gfx10 | Generation::Gfx10_3 => [0, 3, 2],
                Generation::Gfx11 | Generation::Gfx11_5 => [5, 8, 2],
                Generation::Gfx12 => [3, 4, 1],
            };
            let arguments = [Argument::VERTEX, Argument::INSTANCE, Argument::PRIMITIVE];
            for (argument, place) in arguments.into_iter().zip(places) {
                if asks(argument) {
                    vector(argument, place);
                }
            }
            if is_primitive_shader {
                vector(Argument::PRIMITIVE_EXPORT, 0);
            }
        }
    }
    Ok(layout)
}
