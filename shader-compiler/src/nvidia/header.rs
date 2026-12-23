//! The header the hardware reads before the code of a drawing shader: what the shader takes,
//! what it gives, and what memory it needs.

use super::instruction::{Memory, NvidiaInstruction, Opcode};
use super::prepare::Prepared;
use super::{Compiled, StageFacts};
use crate::ir::{Shader, Stage, Width};
use crate::machine::{Program, Step};

/// Places in the header, in bits.
mod place {
    pub(super) const KIND: u32 = 0;
    pub(super) const VERSION: u32 = 5;
    pub(super) const STAGE: u32 = 10;
    pub(super) const HAS_TARGETS: u32 = 14;
    pub(super) const GIVES_UP: u32 = 15;
    pub(super) const STORES: u32 = 16;
    pub(super) const CODE_VERSION: u32 = 17;
    pub(super) const LOADS_OR_STORES: u32 = 26;
    pub(super) const HAS_DOUBLES: u32 = 27;
    pub(super) const SCRATCH: u32 = 32;
    pub(super) const FIRST_KEPT_OUTPUT: u32 = 140;
    pub(super) const TARGETS: u32 = 576;
    pub(super) const SAMPLE_MASK: u32 = 608;
    pub(super) const DEPTH: u32 = 609;
    pub(super) const AT_VERTICES: u32 = 672;
}

/// Where the bits of a group of attributes are: from which address on, up to which, at which
/// bit, and how many bits each word has.
type Group = (u32, u32, u32, u32);

const GENERIC: u32 = 0x080;
const GENERIC_END: u32 = 0x280;

const VERTEX_INPUTS: [Group; 4] = [
    (0x000, GENERIC, 160, 1),
    (GENERIC, GENERIC_END, 192, 1),
    (0x2C0, 0x300, 336, 1),
    (0x3A0, 0x3C0, 392, 1),
];
const VERTEX_OUTPUTS: [Group; 4] = [
    (0x000, GENERIC, 400, 1),
    (GENERIC, GENERIC_END, 432, 1),
    (0x2C0, 0x300, 576, 1),
    (0x3A0, 0x3C0, 632, 1),
];
const FRAGMENT_INPUTS: [Group; 4] = [
    (0x000, GENERIC, 160, 1),
    (GENERIC, GENERIC_END, 192, 2),
    (0x2C0, 0x300, 464, 1),
    (0x3A0, 0x3C0, 560, 2),
];

/// How a fragment's input is spread over its primitive.
mod spread {
    pub(super) const CONSTANT: u32 = 1;
    pub(super) const IN_PERSPECTIVE: u32 = 2;
    pub(super) const ACROSS_THE_SCREEN: u32 = 3;
}

struct Header([u32; 32]);

impl Header {
    fn put(&mut self, at: u32, count: u32, value: u32) {
        for bit in 0..count {
            let place = (at + bit) as usize;
            self.0[place / 32] |= (value >> bit & 1) << (place % 32);
        }
    }

    fn attribute(&mut self, groups: &[Group], address: u32, how: u32) {
        let group = groups
            .iter()
            .find(|(from, to, ..)| (*from..*to).contains(&address));
        if let Some(&(from, _, at, bits)) = group {
            let how = if bits == 1 { 1 } else { how };
            self.put(at + (address - from) / 4 * bits, bits, how);
        }
    }
}

fn has_doubles(opcode: Opcode) -> bool {
    match opcode {
        Opcode::DAdd | Opcode::DMul | Opcode::DMultiplyAdd | Opcode::DCompare(..) => true,
        Opcode::Round(width) => width == Width::W64,
        Opcode::FloatToFloat { from, to }
        | Opcode::FloatToWhole { from, to, .. }
        | Opcode::WholeToFloat { from, to, .. } => from == Width::W64 || to == Width::W64,
        _ => false,
    }
}

/// The header of a drawing shader; none for a compute shader.
pub(super) fn header(
    shader: &Shader,
    compiled: &Compiled,
    prepared: &Prepared,
    program: &Program<NvidiaInstruction>,
) -> Option<[u32; 32]> {
    const FOR_VERTICES: u32 = 1;
    const FOR_PIXELS: u32 = 2;
    const HEADER_VERSION: u32 = 4;
    const NO_KEPT_OUTPUT: u32 = 0xFF;
    let (kind, stage) = match shader.stage {
        Stage::Vertex => (FOR_VERTICES, 1),
        Stage::Fragment => (FOR_PIXELS, 5),
        _ => return None,
    };
    let mut header = Header([0; 32]);
    header.put(place::KIND, 5, kind);
    header.put(place::VERSION, 5, HEADER_VERSION);
    header.put(place::STAGE, 4, stage);
    header.put(place::CODE_VERSION, 4, 1);
    header.put(place::SCRATCH, 24, compiled.scratch_bytes);
    let is_fragment = shader.stage == Stage::Fragment;
    header.put(place::HAS_TARGETS, 1, u32::from(is_fragment));
    if !is_fragment {
        header.put(place::FIRST_KEPT_OUTPUT, 8, NO_KEPT_OUTPUT);
    }
    let steps = program.blocks.iter().flat_map(|block| &block.steps);
    for step in steps {
        let Step::Own(own) = step else {
            continue;
        };
        let first = own.offset as u32;
        match own.opcode {
            Opcode::Load(Memory::Global, ..) | Opcode::LoadShared(_) | Opcode::ReadTexel(..) => {
                header.put(place::LOADS_OR_STORES, 1, 1);
            }
            Opcode::Store(Memory::Global, ..)
            | Opcode::AtomicChange(Memory::Global, ..)
            | Opcode::AtomicExchangeIf(Memory::Global, _)
            | Opcode::WriteTexel(..)
            | Opcode::TexelChange(..)
            | Opcode::TexelExchangeIf(..) => {
                header.put(place::LOADS_OR_STORES, 1, 1);
                header.put(place::STORES, 1, 1);
            }
            Opcode::GiveUp => header.put(place::GIVES_UP, 1, 1),
            Opcode::ReadAttribute => {
                let count = own.results[0].map_or(0, |register| register.size);
                for word in 0..u32::from(count) {
                    header.attribute(&VERTEX_INPUTS, first + word * 4, 1);
                }
            }
            Opcode::WriteAttribute => {
                let data = own.operands[0].register();
                for word in 0..data.map_or(1, |register| register.size).into() {
                    header.attribute(&VERTEX_OUTPUTS, first + word * 4, 1);
                }
            }
            Opcode::Interpolate(_, is_constant) => {
                let how = match is_constant {
                    true => spread::CONSTANT,
                    false if prepared.linear.contains(&first) => spread::ACROSS_THE_SCREEN,
                    false => spread::IN_PERSPECTIVE,
                };
                header.attribute(&FRAGMENT_INPUTS, first, how);
            }
            Opcode::ReadVertices(_) if (GENERIC..GENERIC_END).contains(&first) => {
                header.put(place::AT_VERTICES + (first - GENERIC) / 4, 1, 1);
            }
            opcode => header.put(place::HAS_DOUBLES, 1, u32::from(has_doubles(opcode))),
        }
    }
    if let StageFacts::Fragment(facts) = compiled.stage {
        header.put(place::TARGETS, 32, facts.colours);
        header.put(place::SAMPLE_MASK, 1, u32::from(facts.has_sample_mask));
        header.put(place::DEPTH, 1, u32::from(facts.has_depth));
    }
    Some(header.0)
}
