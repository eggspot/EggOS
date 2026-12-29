//! Copies and fills of memory by compute shaders of ours, for GPUs whose engines don't do them
//! along with drawing.

use crate::builtin::push_constant;
use crate::words::halves;
use alloc::vec::Vec;
use eggos_shader_compiler::builder::Builder;
use eggos_shader_compiler::ir::{
    Access, Alu, Few, Kind, Shader, Space, Stage, SystemValue, Value, Width,
};

/// What an invocation moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Unit {
    Byte,
    Word,
    FourWords,
}

impl Unit {
    const fn bytes(self) -> u32 {
        match self {
            Self::Byte => 1,
            Self::Word => 4,
            Self::FourWords => 16,
        }
    }
}

/// The shader of a move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MoveShader {
    pub unit: Unit,
    /// Whether it writes the same word again and again, instead of what is elsewhere.
    pub is_fill: bool,
}

/// What is moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Moved {
    From(u64),
    Word(u32),
}

/// One dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Move {
    pub shader: MoveShader,
    /// Where to, where from or the word, and how many units.
    pub constants: [u32; 5],
    pub groups: u32,
}

const TO: u32 = 0;
const FROM: u32 = 2;
const COUNT: u32 = 4;
const GROUP: u32 = 64;
const MOST_GROUPS: u64 = 65535;

fn units(to: u64, moved: Moved, shader: MoveShader, count: u64, moves: &mut Vec<Move>) {
    let most = MOST_GROUPS * u64::from(GROUP);
    let bytes = u64::from(shader.unit.bytes());
    let mut done = 0;
    while done < count {
        let own = (count - done).min(most);
        let [to_low, to_high] = halves(to + done * bytes);
        let [from_low, from_high] = match moved {
            Moved::From(from) => halves(from + done * bytes),
            Moved::Word(word) => [word, 0],
        };
        moves.push(Move {
            shader,
            constants: [to_low, to_high, from_low, from_high, own as u32],
            groups: (own as u32).div_ceil(GROUP),
        });
        done += own;
    }
}

/// The dispatches that write `bytes` bytes at `to`. None of them needs what another wrote.
pub(crate) fn moves(to: u64, moved: Moved, bytes: u64) -> Vec<Move> {
    let is_fill = matches!(moved, Moved::Word(_));
    let of = |unit| MoveShader { unit, is_fill };
    let mut own = Vec::new();
    let mixed = match moved {
        Moved::From(from) => to | from | bytes,
        Moved::Word(_) => 0,
    };
    if mixed % 4 != 0 {
        units(to, moved, of(Unit::Byte), bytes, &mut own);
        return own;
    }
    units(to, moved, of(Unit::FourWords), bytes / 16, &mut own);
    let done = bytes / 16 * 16;
    let rest = match moved {
        Moved::From(from) => Moved::From(from + done),
        word => word,
    };
    units(
        to + done,
        rest,
        of(Unit::Word),
        (bytes - done) / 4,
        &mut own,
    );
    own
}

fn address(builder: &mut Builder, place: u32, index: Value, unit: Unit) -> Value {
    let halves = [place, place + 1].map(|place| push_constant(builder, place));
    let start = builder.alu_to(Alu::Join, &halves, Width::W64);
    let far = builder.alu_to(Alu::UToU, &[index], Width::W64);
    let by = builder.constant(unit.bytes().into(), Width::W64);
    let far = builder.alu(Alu::IMul, &[far, by]);
    builder.iadd(start, far)
}

impl MoveShader {
    pub(crate) fn shader(self) -> Shader {
        let mut shader = Shader::new(Stage::Compute);
        shader.execution.workgroup = [GROUP, 1, 1];
        let mut builder = Builder::new(shader);
        let group = builder.system(SystemValue::WorkgroupId(0));
        let first = builder.imul_constant(group, GROUP);
        let own = builder.system(SystemValue::LocalInvocationId(0));
        let index = builder.iadd(first, own);
        let count = push_constant(&mut builder, COUNT);
        let is_there = builder.alu(Alu::ULess, &[index, count]);
        builder.begin_if(is_there);
        let (width, numbers) = match self.unit {
            Unit::Byte => (Width::W8, 1),
            Unit::Word => (Width::W32, 1),
            Unit::FourWords => (Width::W32, 4),
        };
        let alignment = self.unit.bytes().min(4);
        let values = match self.is_fill {
            true => alloc::vec![push_constant(&mut builder, FROM); numbers],
            false => {
                let address = address(&mut builder, FROM, index, self.unit);
                let read = Kind::Read {
                    space: Space::Global,
                    address,
                    alignment,
                    access: Access::default(),
                };
                builder.several(read, width, numbers)
            }
        };
        let address = address(&mut builder, TO, index, self.unit);
        builder.effect(Kind::Write {
            space: Space::Global,
            address,
            values: Few::new(&values),
            alignment,
            access: Access::default(),
        });
        builder.end();
        builder.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_use_the_largest_units_that_fit() {
        let own = moves(0x1000, Moved::From(0x2000), 40);
        let units: Vec<(Unit, u32)> = own
            .iter()
            .map(|one| (one.shader.unit, one.constants[4]))
            .collect();
        assert_eq!(units, [(Unit::FourWords, 2), (Unit::Word, 2)]);
        assert_eq!(own[1].constants[..4], [0x1020, 0, 0x2020, 0]);
        let own = moves(0x1001, Moved::From(0x2000), 100);
        assert_eq!(own.len(), 1);
        assert_eq!((own[0].shader.unit, own[0].groups), (Unit::Byte, 2));
    }

    #[test]
    fn large_fills_take_several_dispatches() {
        let bytes = 100 << 20;
        let own = moves(0x1_0000_0000, Moved::Word(7), bytes);
        assert_eq!(own.len(), 2);
        assert!(own.iter().all(|one| u64::from(one.groups) <= MOST_GROUPS));
        assert!(own.iter().all(|one| one.constants[2] == 7));
        let moved: u64 = own.iter().map(|one| u64::from(one.constants[4]) * 16).sum();
        assert_eq!(moved, bytes);
        let second = u64::from(own[1].constants[0]) | u64::from(own[1].constants[1]) << 32;
        assert_eq!(second, 0x1_0000_0000 + MOST_GROUPS * 64 * 16);
    }
}
