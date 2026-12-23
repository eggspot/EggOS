//! Writes out the instructions that stand for several, once every register has its place.

use super::encode::lengths;
use super::instruction::{ADDRESS, IntelInstruction, Operand, Piece, Region, Stride, Type, named};
use super::opcodes::Opcode;
use super::{Generation, Shape};
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

/// How many lanes read by address at once.
const LANES_BY_ADDRESS: u8 = 8;
const DESCRIPTOR: Register = Register::fixed(ADDRESS, 0, 2);
const EXTENDED: Register = Register::fixed(ADDRESS, 4, 2);

pub(super) fn expand(program: &mut Program<IntelInstruction>, shape: Shape) {
    for block in &mut program.blocks {
        let mut written = Vec::with_capacity(block.steps.len());
        for step in core::mem::take(&mut block.steps) {
            let Step::Own(own) = step else {
                continue;
            };
            match own.opcode {
                Opcode::PGather => gather(&own, &mut written),
                Opcode::PShuffle => shuffle(&own, shape, &mut written),
                Opcode::PPickLane => pick_lane(&own, shape, &mut written),
                Opcode::PMulHigh => multiply_high(&own, shape, &mut written),
                Opcode::PQuad => quad(&own, &mut written),
                opcode if opcode.is_send() => send(own, shape, &mut written),
                _ => written.push(own),
            }
        }
        block.steps = written.into_iter().map(Step::Own).collect();
    }
}

fn region(operand: Operand) -> Region {
    match operand {
        Operand::Region(region) => region,
        _ => panic!("the operand is a register"),
    }
}

fn gather(own: &IntelInstruction, written: &mut Vec<IntelInstruction>) {
    let result = region(own.result).register;
    for (piece, operand) in own.pieces.iter().zip(&own.operands) {
        let &Piece {
            byte,
            kind,
            every,
            first,
            lanes,
        } = piece;
        written.push(IntelInstruction {
            first,
            is_whole: own.is_whole,
            ..IntelInstruction::new(
                Opcode::Mov,
                lanes,
                Operand::at(result, byte, kind, Stride::every(every)),
                &[*operand],
            )
        });
    }
}

/// One instruction of `own`'s lanes from `first` on.
fn part(
    own: &IntelInstruction,
    opcode: Opcode,
    (first, lanes): (u8, u8),
    result: Operand,
    operands: &[Operand],
) -> IntelInstruction {
    IntelInstruction {
        first: own.first + first,
        is_whole: own.is_whole,
        ..IntelInstruction::new(opcode, lanes, result, operands)
    }
}

/// The byte a register starts at, counted from the first one.
fn start_of(operand: Operand, shape: Shape) -> u16 {
    let region = region(operand);
    shape.byte_of(region.register) as u16 + region.byte
}

fn address(word: u16, stride: Stride) -> Operand {
    Operand::at(Register::fixed(ADDRESS, word, 1), 0, Type::U16, stride)
}

fn shuffle(own: &IntelInstruction, shape: Shape, written: &mut Vec<IntelInstruction>) {
    let base = start_of(own.operands[0], shape);
    for first in (0..own.lanes).step_by(LANES_BY_ADDRESS.into()) {
        let lanes = LANES_BY_ADDRESS.min(own.lanes);
        let run = (first, lanes);
        let result = own.result.read_as(Type::U32).from_lane(first);
        let index = own.operands[1].read_as(Type::U32).from_lane(first);
        let halves = {
            let region = region(result);
            Operand::at(region.register, region.byte, Type::U16, Stride::every(2))
        };
        let most = Operand::word(u32::from(own.lanes) - 1);
        written.push(part(own, Opcode::And, run, result, &[index, most]));
        written.push(part(
            own,
            Opcode::Shl,
            run,
            result,
            &[result, Operand::word(2)],
        ));
        written.push(part(
            own,
            Opcode::Add,
            run,
            address(0, Stride::every(1)),
            &[halves, Operand::half(base)],
        ));
        let from = Operand::Indirect {
            word: 0,
            kind: Type::U32,
            is_by_lane: true,
        };
        written.push(part(own, Opcode::Mov, run, result, &[from]));
    }
}

fn pick_lane(own: &IntelInstruction, shape: Shape, written: &mut Vec<IntelInstruction>) {
    let base = start_of(own.operands[0], shape);
    let index = {
        let region = region(own.operands[1]);
        Operand::at(region.register, region.byte, Type::U16, Stride::ONE)
    };
    let to = address(0, Stride::ONE);
    let most = Operand::half(u16::from(shape.lanes) - 1);
    let mut push = |opcode, result, operands: &[Operand]| {
        written.push(IntelInstruction::whole(opcode, 1, result, operands));
    };
    push(Opcode::And, to, &[index, most]);
    push(Opcode::Shl, to, &[to, Operand::half(2)]);
    push(Opcode::Add, to, &[to, Operand::half(base)]);
    let from = Operand::Indirect {
        word: 0,
        kind: Type::U32,
        is_by_lane: false,
    };
    push(Opcode::Mov, own.result.read_as(Type::U32), &[from]);
}

fn multiply_high(own: &IntelInstruction, shape: Shape, written: &mut Vec<IntelInstruction>) {
    let most = match shape.generation >= Generation::Xe2 {
        true => 16,
        false => 8,
    };
    let kind = own.result.kind();
    let accumulator = Operand::Named {
        number: named::ACCUMULATOR,
        byte: 0,
        kind,
        stride: Stride::every(1),
    };
    for first in (0..own.lanes).step_by(most) {
        let run = (first, own.lanes.min(most as u8));
        let [a, b] = [0, 1].map(|index: usize| own.operands[index].from_lane(first));
        let low = match b {
            Operand::Region(of) => Operand::at(
                of.register,
                of.byte,
                Type::U16,
                match of.stride == Stride::ONE {
                    true => Stride::ONE,
                    false => Stride::every(2),
                },
            ),
            Operand::Bits(bits, _) => Operand::half(bits as u16),
            other => other,
        };
        written.push(part(own, Opcode::Mul, run, accumulator, &[a, low]));
        let result = own.result.from_lane(first);
        written.push(part(own, Opcode::Mach, run, result, &[a, b]));
    }
}

fn quad(own: &IntelInstruction, written: &mut Vec<IntelInstruction>) {
    let result = region(own.result);
    let from = region(own.operands[0]);
    let at = |lane: u8, stride: Stride| {
        Operand::Region(Region {
            byte: from.byte + u16::from(lane) * 4,
            stride,
            ..from
        })
    };
    let to = |lane: u8, every: u8| {
        Operand::at(
            result.register,
            result.byte + u16::from(lane) * 4,
            result.kind,
            Stride::every(every),
        )
    };
    let lanes = own.lanes;
    let whole = |lanes: u8, result: Operand, operand: Operand| {
        IntelInstruction::whole(Opcode::Mov, lanes, result, &[operand])
    };
    match own.quad {
        [a, b, c, d] if a == b && b == c && c == d => {
            written.push(IntelInstruction {
                is_whole: own.is_whole,
                ..whole(lanes, to(0, 1), at(a, Stride::of(4, 4, 0)))
            });
        }
        [a, b, c, d] if a == b && c == d && c == a + 2 => {
            written.push(IntelInstruction {
                is_whole: own.is_whole,
                ..whole(lanes, to(0, 1), at(a, Stride::of(2, 2, 0)))
            });
        }
        [a, b, c, d] if c == a + 2 && d == b + 2 => {
            let every = Stride::of(8, 4, 2);
            written.push(whole(lanes / 2, to(0, 2), at(a, every)));
            written.push(whole(lanes / 2, to(1, 2), at(b, every)));
        }
        pattern => {
            for (lane, from) in (0..).zip(pattern) {
                let every = match lanes / 4 {
                    4 => Stride::of(16, 4, 4),
                    _ => Stride::of(8, 2, 4),
                };
                written.push(whole(lanes / 4, to(lane, 4), at(from, every)));
            }
        }
    }
}

fn send(mut own: IntelInstruction, shape: Shape, written: &mut Vec<IntelInstruction>) {
    let more = lengths(&own, shape);
    let second = own.operands[1]
        .register()
        .map_or(0, |register| shape.registers(register));
    let generation = shape.generation;
    let Some(message) = own.message.as_deref_mut() else {
        return;
    };
    let whole = |opcode, to: Register, operands: &[Operand]| {
        IntelInstruction::whole(
            opcode,
            1,
            Operand::at(to, 0, Type::U32, Stride::ONE),
            operands,
        )
    };
    let word = |register: Register| Operand::of(register, Type::U32);
    if let Some(by) = message.descriptor_by {
        let known = message.descriptor | more | u32::from(message.has_header) << 19;
        written.push(whole(
            Opcode::Or,
            DESCRIPTOR,
            &[word(by), Operand::word(known)],
        ));
        message.descriptor_by = Some(DESCRIPTOR);
    }
    if let Some(by) = message.extended_by {
        let mut known = message.extended;
        if !message.is_surface_alone && generation < Generation::Xe2 {
            known |= second << 6;
        }
        if generation < Generation::Gfx12 {
            known |= message.unit.number() | u32::from(message.is_last) << 5;
        }
        written.push(match known {
            0 => whole(Opcode::Mov, EXTENDED, &[word(by)]),
            _ => whole(Opcode::Or, EXTENDED, &[word(by), Operand::word(known)]),
        });
        message.extended_by = Some(EXTENDED);
    }
    if message.is_last && generation == Generation::Gfx12Half {
        let accumulator = Operand::Named {
            number: named::ACCUMULATOR,
            byte: 0,
            kind: Type::U32,
            stride: Stride::every(1),
        };
        written.push(IntelInstruction::whole(
            Opcode::Mov,
            8,
            accumulator,
            &[Operand::ZERO],
        ));
    }
    written.push(own);
}
