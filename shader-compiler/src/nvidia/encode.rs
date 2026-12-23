//! Writes instructions as the 128 bits the hardware reads.

use super::Generation;
use super::instruction::{
    Atom, From, Layout, LevelMode, Look, Meeting, Memory, NvidiaInstruction, Opcode, Operand,
    Partner, Reach, Reduction, Rounding, SCALAR, SHARED_TRUTH, Shift, Size, Spot, Texture, Truth,
    VECTOR, Vote, Waits,
};
use crate::ir::Width;
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

/// The instructions the hardware fetches at once.
const FETCHED: usize = 8;
const WORDS: usize = 4;
/// The number of the register that is always zero, and of the truth that always holds.
const ZERO_REGISTER: u128 = 255;
const ALWAYS: u128 = 7;

/// The forms of arithmetic, by where its second and third operands are.
mod form {
    pub(super) const REGISTERS: u128 = 1;
    pub(super) const THIRD_BITS: u128 = 2;
    pub(super) const THIRD_CONSTANT: u128 = 3;
    pub(super) const SECOND_BITS: u128 = 4;
    pub(super) const SECOND_CONSTANT: u128 = 5;
    pub(super) const SECOND_SHARED: u128 = 6;
    pub(super) const THIRD_SHARED: u128 = 7;
}

/// The code of `program` with `constants` after it, and the word they start at.
pub(super) fn encode(
    program: &Program<NvidiaInstruction>,
    constants: &[u8],
    generation: Generation,
) -> (Vec<u32>, u32) {
    let mut starts = Vec::with_capacity(program.blocks.len());
    let mut count = 0i64;
    for block in &program.blocks {
        starts.push(count);
        count += block.steps.len() as i64;
    }
    let mut code = Vec::new();
    let steps = program.blocks.iter().flat_map(|block| &block.steps);
    for (at, step) in (0..).zip(steps) {
        let Step::Own(own) = step else {
            continue;
        };
        let distance = own.goal.map_or(0, |goal| starts[goal as usize] - at - 1);
        push(&mut code, encode_one(own, distance, generation));
    }
    let stay = NvidiaInstruction::jump(Opcode::Jump, 0, Truth::ALWAYS);
    push(&mut code, encode_one(&stay, -1, generation));
    let nothing = encode_one(&NvidiaInstruction::pause(0), 0, generation);
    while !code.len().is_multiple_of(FETCHED * WORDS) {
        push(&mut code, nothing);
    }
    let first_constant = crate::ir::number(code.len());
    code.extend(constants.chunks(4).map(|bytes| {
        let mut word = [0; 4];
        word[..bytes.len()].copy_from_slice(bytes);
        u32::from_le_bytes(word)
    }));
    (code, first_constant)
}

fn push(code: &mut Vec<u32>, bits: u128) {
    code.extend((0..WORDS).map(|word| (bits >> (32 * word)) as u32));
}

/// The bits of one instruction, whose goal is `distance` instructions after the next one.
pub(super) fn encode_one(own: &NvidiaInstruction, distance: i64, generation: Generation) -> u128 {
    let mut word = Encoder {
        bits: 0,
        generation,
    };
    word.truth(12, own.guard);
    word.operation(own, distance);
    word.waits(own.waits, own.opcode);
    word.bits
}

struct Encoder {
    bits: u128,
    generation: Generation,
}

const fn size_code(width: Width) -> u128 {
    match width {
        Width::W64 => 3,
        Width::W32 => 2,
        Width::W16 => 1,
        _ => 0,
    }
}

/// Whether arithmetic reads two small floats in each word.
const fn reads_halves(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::HAdd
            | Opcode::HMul
            | Opcode::HMultiplyAdd
            | Opcode::HExtreme
            | Opcode::HCompare(..)
    )
}

const fn is_shared_register(operand: Operand) -> bool {
    matches!(operand.from, From::Register(register) if register.file == SCALAR)
}

impl Encoder {
    fn put(&mut self, at: u32, count: u32, value: impl Into<u128>) {
        let mask = (1u128 << count) - 1;
        self.bits = self.bits & !(mask << at) | (value.into() & mask) << at;
    }

    fn flag(&mut self, at: u32, is_set: bool) {
        self.put(at, 1, u8::from(is_set));
    }

    fn is_new(&self) -> bool {
        self.generation == Generation::Blackwell
    }

    /// The bits of the name of a register all lanes share.
    fn shared_bits(&self) -> u32 {
        if self.is_new() { 8 } else { 6 }
    }

    fn register(&mut self, at: u32, register: Option<Register>) {
        let number = register.map_or(ZERO_REGISTER, |register| register.at().into());
        self.put(at, 8, number);
    }

    fn shared_register(&mut self, at: u32, register: Option<Register>) {
        let bits = self.shared_bits();
        let none = (1u128 << bits) - 1;
        self.put(
            at,
            bits,
            register.map_or(none, |register| register.at().into()),
        );
    }

    fn result(&mut self, register: Option<Register>) {
        match register {
            Some(shared) if shared.file == SCALAR => self.shared_register(16, register),
            _ => self.register(16, register),
        }
    }

    /// A truth that is read, with the bit that inverts it after its number.
    fn truth(&mut self, at: u32, truth: Truth) {
        let number = truth
            .register
            .map_or(ALWAYS, |register| register.at().into());
        self.put(at, 3, number);
        self.flag(at + 3, truth.is_inverted);
    }

    /// A truth that is written.
    fn answer(&mut self, at: u32, truth: Option<Register>) {
        self.put(at, 3, truth.map_or(ALWAYS, |register| register.at().into()));
    }

    fn answers(&mut self, own: &NvidiaInstruction) {
        self.answer(81, own.truths[0]);
        self.answer(84, own.truths[1]);
    }

    fn code(&mut self, code: u16) {
        self.put(0, 12, code);
    }

    fn vector(&mut self, at: u32, own: &NvidiaInstruction, index: usize) {
        let register = own.operands.get(index).and_then(|one| one.register());
        self.register(at, register);
    }

    fn first(&mut self, operand: Option<Operand>) {
        let Some(operand) = operand else {
            return;
        };
        match operand.register() {
            Some(register) if register.file == SCALAR => {
                self.shared_register(24, Some(register));
            }
            register => self.register(24, register),
        }
        self.flag(72, operand.is_negated);
        self.flag(73, operand.is_absolute);
    }

    /// The operand with a place of its own that only takes a register.
    fn last(&mut self, operand: Option<Operand>, (is_shared, is_half): (bool, bool)) {
        let Some(operand) = operand else {
            return;
        };
        match is_shared {
            true => self.shared_register(64, operand.register()),
            false => self.register(64, operand.register()),
        }
        let (absolute, negated) = if is_half { (83, 84) } else { (74, 75) };
        if !operand.is_plain() {
            self.flag(absolute, operand.is_absolute);
            self.flag(negated, operand.is_negated);
        }
    }

    /// The operand with the place that takes every kind.
    fn any(&mut self, operand: Operand, is_shared: bool) {
        match operand.from {
            From::Bits(bits) => {
                self.put(32, 32, bits);
                return;
            }
            From::Constant(byte) => self.put(38, 16, byte),
            From::Register(register) if register.file == SCALAR => {
                self.shared_register(32, Some(register));
                self.flag(91, true);
            }
            _ if is_shared => self.shared_register(32, None),
            _ => self.register(32, operand.register()),
        }
        self.flag(62, operand.is_absolute);
        self.flag(63, operand.is_negated);
    }

    /// Arithmetic with up to three operands, by the low bits of its code for each lane and once
    /// for all.
    fn arithmetic(
        &mut self,
        own: &NvidiaInstruction,
        (code, shared_code): (u16, u16),
        [first, second, third]: [Option<Operand>; 3],
    ) {
        let is_shared = own.is_shared();
        let is_half = reads_halves(own.opcode);
        self.result(own.results[0]);
        self.first(first);
        let needs_place = |operand: Operand| match operand.from {
            From::Bits(_) | From::Constant(_) => true,
            _ => !is_shared && is_shared_register(operand),
        };
        let form = if let Some(third) = third.filter(|&third| needs_place(third)) {
            self.any(third, is_shared);
            self.last(second, (is_shared, is_half));
            match third.from {
                From::Bits(_) => form::THIRD_BITS,
                From::Constant(_) => form::THIRD_CONSTANT,
                _ => form::THIRD_SHARED,
            }
        } else {
            self.last(third, (is_shared, is_half));
            if let Some(second) = second {
                self.any(second, is_shared);
            }
            match second.map(|second| second.from) {
                Some(From::Bits(_)) => form::SECOND_BITS,
                Some(From::Constant(_)) => form::SECOND_CONSTANT,
                Some(From::Register(register)) if !is_shared && register.file == SCALAR => {
                    form::SECOND_SHARED
                }
                _ => form::REGISTERS,
            }
        };
        self.flag(91, is_shared || self.bits >> 91 & 1 != 0);
        self.put(0, 9, if is_shared { shared_code } else { code });
        self.put(9, 3, form);
    }

    /// One whose second operand goes in the third place unless it is a register.
    fn sum(&mut self, own: &NvidiaInstruction, code: u16) {
        let [first, second] = [0, 1].map(|index: usize| own.operands[index]);
        let is_register = match second.from {
            From::Zero => true,
            From::Register(register) => register.file == VECTOR,
            _ => false,
        };
        let places = match is_register {
            true => [Some(first), Some(second), None],
            false => [Some(first), Some(Operand::ZERO), Some(second)],
        };
        self.arithmetic(own, (code, code), places);
    }

    fn float_modes(&mut self, own: &NvidiaInstruction) {
        self.put(78, 2, own.modes.rounding.code());
        self.flag(80, own.modes.flushes);
    }

    /// How a truth given is met by a comparison's answer.
    fn met(&mut self, at: u32, meeting: Meeting, own: &NvidiaInstruction) {
        self.put(at, 2, u8::from(meeting == Meeting::Or));
        self.answers(own);
        self.truth(87, own.conditions.first().copied().unwrap_or(Truth::ALWAYS));
    }

    fn conversion(&mut self, own: &NvidiaInstruction, code: u16, (from, to): (Width, Width)) {
        let is_wide = from == Width::W64 || to == Width::W64;
        let code = if is_wide { code + 0xC } else { code };
        self.arithmetic(own, (code, code), [None, Some(own.operands[0]), None]);
        self.put(75, 2, size_code(to));
        self.put(84, 2, size_code(from));
        self.float_modes(own);
    }

    fn operation(&mut self, own: &NvidiaInstruction, distance: i64) {
        let operand = |index: usize| own.operands.get(index).copied();
        let three = [operand(0), operand(1), operand(2)];
        match own.opcode {
            Opcode::FAdd => {
                self.sum(own, 0x021);
                self.flag(77, own.modes.is_clamped);
                self.float_modes(own);
            }
            Opcode::FMul | Opcode::FMulZero => {
                const UNSCALED: u8 = 4;
                let places = [operand(0), operand(1), Some(Operand::ZERO)];
                self.arithmetic(own, (0x020, 0x020), places);
                self.put(84, 3, UNSCALED);
                self.flag(76, own.opcode == Opcode::FMulZero);
                self.flag(77, own.modes.is_clamped);
                self.float_modes(own);
            }
            Opcode::FMultiplyAdd => {
                self.arithmetic(own, (0x023, 0x023), three);
                self.flag(77, own.modes.is_clamped);
                self.float_modes(own);
            }
            Opcode::FExtreme => {
                self.arithmetic(own, (0x009, 0x009), three);
                self.truth(87, own.conditions[0]);
                self.flag(80, own.modes.flushes);
            }
            Opcode::FCompare(condition, meeting) => {
                self.arithmetic(own, (0x00B, 0x00B), three);
                self.met(74, meeting, own);
                self.put(76, 4, condition.code());
                self.flag(80, own.modes.flushes);
            }
            Opcode::FQuadDifference(is_vertical) => {
                const ACROSS: u8 = 0b01_10_01_10;
                const DOWN: u8 = 0b01_01_10_10;
                self.code(0x822);
                self.result(own.results[0]);
                self.vector(24, own, 0);
                self.vector(64, own, 1);
                self.put(32, 8, if is_vertical { DOWN } else { ACROSS });
                self.float_modes(own);
            }
            Opcode::Math(function) => {
                self.arithmetic(own, (0x108, 0x108), [None, operand(0), None]);
                self.put(74, 6, function.code());
            }
            Opcode::DAdd => {
                self.arithmetic(own, (0x029, 0x029), [operand(0), None, operand(1)]);
                self.put(78, 2, own.modes.rounding.code());
            }
            Opcode::DMul => {
                self.arithmetic(own, (0x028, 0x028), [operand(0), operand(1), None]);
                self.put(78, 2, own.modes.rounding.code());
            }
            Opcode::DMultiplyAdd => {
                self.arithmetic(own, (0x02B, 0x02B), three);
                self.put(78, 2, own.modes.rounding.code());
            }
            Opcode::DCompare(condition, meeting) => {
                self.arithmetic(own, (0x02A, 0x02A), three);
                self.met(74, meeting, own);
                self.put(76, 4, condition.code());
            }
            Opcode::HAdd => {
                self.sum(own, 0x030);
                self.half_modes(own);
            }
            Opcode::HMul => {
                let places = [operand(0), operand(1), Some(Operand::ZERO)];
                self.arithmetic(own, (0x032, 0x032), places);
                self.half_modes(own);
            }
            Opcode::HMultiplyAdd => {
                self.arithmetic(own, (0x031, 0x031), three);
                self.half_modes(own);
            }
            Opcode::HExtreme => {
                self.arithmetic(own, (0x040, 0x040), three);
                self.truth(87, own.conditions[0]);
                self.flag(80, own.modes.flushes);
            }
            Opcode::HCompare(condition, meeting) => {
                self.arithmetic(own, (0x034, 0x034), three);
                self.met(69, meeting, own);
                self.put(76, 4, condition.code());
                self.flag(80, own.modes.flushes);
            }
            _ => self.whole_operation(own, distance),
        }
    }

    fn half_modes(&mut self, own: &NvidiaInstruction) {
        self.flag(77, own.modes.is_clamped);
        self.flag(80, own.modes.flushes);
    }

    /// Whole numbers, truths and conversions.
    fn whole_operation(&mut self, own: &NvidiaInstruction, distance: i64) {
        let operand = |index: usize| own.operands.get(index).copied();
        let three = [operand(0), operand(1), operand(2)];
        let condition = |index: usize, otherwise: Truth| {
            let given = own.conditions.get(index).copied();
            given.unwrap_or(otherwise)
        };
        match own.opcode {
            Opcode::Add3 { has_carry } => {
                self.arithmetic(own, (0x010, 0x090), three);
                self.flag(74, has_carry);
                if let Some(third) = operand(2) {
                    self.flag(75, third.is_negated);
                }
                self.truth(87, condition(0, Truth::NEVER));
                self.truth(77, condition(1, Truth::NEVER));
                self.answers(own);
            }
            Opcode::MultiplyAdd => {
                self.arithmetic(own, (0x024, 0x0A4), three);
                self.answer(81, None);
                self.truth(87, Truth::NEVER);
            }
            Opcode::MultiplyAddWide { is_signed } => {
                self.arithmetic(own, (0x025, 0x0A5), three);
                self.flag(73, is_signed);
                self.answer(81, None);
                self.truth(87, Truth::NEVER);
            }
            Opcode::Extreme { is_signed } => {
                self.arithmetic(own, (0x017, 0x085), three);
                self.flag(73, is_signed);
                if self.is_new() {
                    self.truth(77, Truth::NEVER);
                    self.answers(own);
                }
                self.truth(87, own.conditions[0]);
            }
            Opcode::Compare {
                condition: asked,
                meeting,
                is_signed,
                has_lower,
            } => {
                self.arithmetic(own, (0x00C, 0x08C), three);
                self.flag(72, has_lower);
                self.flag(73, is_signed);
                self.met(74, meeting, own);
                self.put(76, 3, asked.code());
                self.truth(68, condition(1, Truth::ALWAYS));
            }
            Opcode::Logic(table) => {
                self.arithmetic(own, (0x012, 0x092), three);
                self.put(72, 8, table);
                self.answer(81, None);
                self.truth(87, Truth::NEVER);
            }
            Opcode::CountBits => self.arithmetic(own, (0x109, 0x0BF), [None, operand(0), None]),
            Opcode::ReverseBits => {
                self.arithmetic(own, (0x101, 0x0BE), [None, operand(0), None]);
            }
            Opcode::FindHighest {
                is_signed,
                gives_distance,
            } => {
                self.arithmetic(own, (0x100, 0x0BD), [None, operand(0), None]);
                self.flag(73, is_signed);
                self.flag(74, gives_distance);
                self.answer(81, None);
            }
            Opcode::Shift(Shift {
                is_wide,
                is_signed,
                is_right,
                gives_high,
            }) => {
                self.arithmetic(own, (0x019, 0x099), three);
                let kind = u8::from(!is_signed) | u8::from(!is_wide) << 1;
                self.put(73, 2, kind);
                self.flag(75, true);
                self.flag(76, is_right);
                self.flag(80, gives_high);
            }
            Opcode::FieldMask => self.arithmetic(own, (0x01B, 0x09B), three),
            Opcode::SignExtend => {
                self.arithmetic(own, (0x01A, 0x09A), three);
                self.flag(73, true);
            }
            Opcode::Select => {
                self.arithmetic(own, (0x007, 0x087), three);
                self.truth(87, own.conditions[0]);
            }
            Opcode::Move => self.plain_move(own),
            Opcode::Truths(first, second) => {
                let [a, b, c] = [0, 1, 2].map(|index| condition(index, Truth::ALWAYS));
                self.code(if own.is_shared() { 0x89C } else { 0x81C });
                self.put(16, 8, second);
                self.put(64, 3, first & 7);
                self.put(72, 5, first >> 3);
                self.truth(87, a);
                self.truth(77, b);
                self.truth(68, c);
                let is_from_shared = c.register.is_some_and(|c| c.file == SHARED_TRUTH);
                self.flag(67, is_from_shared && !own.is_shared());
                self.answers(own);
            }
            Opcode::FloatToFloat { from, to } => self.conversion(own, 0x104, (from, to)),
            Opcode::FloatToWhole {
                from,
                to,
                is_signed,
            } => {
                self.conversion(own, 0x105, (from, to));
                self.put(78, 2, Rounding::ToZero.code());
                self.flag(72, is_signed);
            }
            Opcode::WholeToFloat {
                from,
                to,
                is_signed,
            } => {
                self.conversion(own, 0x106, (from, to));
                self.flag(74, is_signed);
            }
            Opcode::Round(width) => self.conversion(own, 0x107, (width, width)),
            _ => self.lane_operation(own, distance),
        }
    }

    fn plain_move(&mut self, own: &NvidiaInstruction) {
        const WHOLE_QUAD: u8 = 0xF;
        let from = own.operands[0];
        if !own.is_shared() {
            self.arithmetic(own, (0x002, 0x002), [None, Some(from), None]);
            self.put(72, 4, WHOLE_QUAD);
            return;
        }
        self.result(own.results[0]);
        self.any(from, true);
        self.put(0, 9, 0x082u16);
        let form = match from.from {
            From::Bits(_) => form::SECOND_BITS,
            _ => {
                self.flag(91, true);
                form::SECOND_SHARED
            }
        };
        self.put(9, 3, form);
    }

    /// What asks other lanes or the hardware's own registers, and jumps.
    fn lane_operation(&mut self, own: &NvidiaInstruction, distance: i64) {
        match own.opcode {
            Opcode::ReadSystem(number) => {
                self.code(0x919);
                self.result(own.results[0]);
                self.put(72, 8, number);
            }
            Opcode::ReadClock => {
                const CLOCK: u8 = 0x50;
                self.code(0x805);
                self.result(own.results[0]);
                self.put(72, 8, CLOCK);
                self.flag(80, true);
            }
            Opcode::ToShared => {
                self.code(if self.is_new() { 0x2CA } else { 0x3C2 });
                self.result(own.results[0]);
                self.vector(24, own, 0);
                self.answer(81, None);
            }
            Opcode::Shuffle(partner) => self.shuffle(own, partner),
            Opcode::Vote(vote) => {
                self.code(if own.is_shared() { 0x886 } else { 0x806 });
                self.result(own.results[0]);
                self.put(72, 2, u8::from(vote == Vote::Any));
                self.truth(87, own.conditions[0]);
                self.answer(81, own.truths[0]);
            }
            Opcode::MatchAll { is_wide } => {
                self.code(0x3A1);
                self.result(None);
                self.vector(24, own, 0);
                self.flag(73, is_wide);
                self.answer(81, own.truths[0]);
            }
            Opcode::ReduceShared {
                reduction,
                is_signed,
            } => {
                let code: u8 = match reduction {
                    Reduction::And => 0,
                    Reduction::Or => 1,
                    Reduction::Xor => 2,
                    Reduction::Sum => 3,
                    Reduction::Least => 4,
                    Reduction::Most => 5,
                };
                self.code(0x3C4);
                self.result(own.results[0]);
                self.vector(24, own, 0);
                self.flag(73, is_signed);
                self.put(78, 3, code);
            }
            Opcode::GiveUp => self.steering(0x95B),
            Opcode::End => self.steering(0x94D),
            Opcode::Nothing => self.code(0x918),
            Opcode::Jump => {
                self.steering(0x947);
                let words = (distance * WORDS as i64) as u64;
                match self.is_new() {
                    true => {
                        self.put(16, 8, words);
                        self.put(34, 48, words >> 8);
                    }
                    false => self.put(34, 48, words),
                }
            }
            Opcode::Open(barrier) => {
                self.steering(0x945);
                self.put(16, 4, barrier);
                self.put(34, 30, (distance * WORDS as i64) as u64);
            }
            Opcode::Meet(barrier) => {
                self.steering(0x941);
                self.put(16, 4, barrier);
            }
            Opcode::Leave(barrier) => {
                self.steering(0x942);
                self.put(16, 4, barrier);
            }
            _ => self.memory_operation(own),
        }
    }

    fn steering(&mut self, code: u16) {
        self.code(code);
        self.truth(87, Truth::ALWAYS);
    }

    fn shuffle(&mut self, own: &NvidiaInstruction, partner: Partner) {
        let [lane, control] = [1, 2].map(|index: usize| own.operands[index]);
        self.result(own.results[0]);
        self.vector(24, own, 0);
        self.put(
            58,
            2,
            match partner {
                Partner::Named => 0u8,
                Partner::Across => 3,
            },
        );
        self.answer(81, own.truths[0]);
        match (lane.known(), control.known()) {
            (Some(lane), Some(control)) => {
                self.code(0xF89);
                self.put(53, 5, lane);
                self.put(40, 13, control);
            }
            (None, Some(control)) => {
                self.code(0x589);
                self.vector(32, own, 1);
                self.put(40, 13, control);
            }
            (Some(lane), None) => {
                self.code(0x989);
                self.put(53, 5, lane);
                self.vector(64, own, 2);
            }
            (None, None) => {
                self.code(0x389);
                self.vector(32, own, 1);
                self.vector(64, own, 2);
            }
        }
    }

    /// Who sees an access, for memory and images alike.
    fn reach(&mut self, reach: Reach) {
        const EVICT_NORMALLY: u8 = 1;
        self.put(84, 3, EVICT_NORMALLY);
        if self.generation == Generation::Turing {
            let (scope, order) = match reach {
                Reach::Constant => (3u8, 0u8),
                Reach::Near => (0, 1),
                Reach::Far => (2, 2),
                Reach::Everywhere => (3, 2),
            };
            self.put(77, 2, scope);
            self.put(79, 2, order);
            return;
        }
        let order: u8 = match reach {
            Reach::Constant => 4,
            Reach::Near => 0,
            Reach::Far => 7,
            Reach::Everywhere => 0xA,
        };
        self.put(77, 4, order);
    }

    /// An address in a register, of each lane's own or shared; `shared_at` is where the latter
    /// goes and `wide_at` the bit that says each lane's own is of 64 bits.
    fn address(
        &mut self,
        own: &NvidiaInstruction,
        memory: Memory,
        (shared_at, wide_at): (u32, u32),
    ) {
        const SHARED_IS_WIDE: u32 = 72;
        let address = own.operands[0].register();
        let is_shared = address.is_some_and(|register| register.file == SCALAR);
        let is_global = memory == Memory::Global;
        self.put(40, 24, own.offset as u32);
        self.register(24, address.filter(|_| !is_shared));
        if memory != Memory::Shared {
            self.shared_register(shared_at, address.filter(|_| is_shared));
            self.flag(91, true);
        }
        if is_global {
            self.flag(wide_at, true);
            self.flag(SHARED_IS_WIDE, true);
        }
    }

    fn memory_operation(&mut self, own: &NvidiaInstruction) {
        match own.opcode {
            Opcode::Load(memory, size, reach) => {
                self.code(match memory {
                    Memory::Global => 0x981,
                    Memory::Shared => 0x984,
                    Memory::Scratch => 0x983,
                });
                self.result(own.results[0]);
                self.address(own, memory, (32, 90));
                self.put(73, 3, size.code());
                match memory {
                    Memory::Global => {
                        self.reach(reach);
                        self.answer(81, None);
                    }
                    Memory::Scratch => self.put(84, 3, 1u8),
                    Memory::Shared => {}
                }
            }
            Opcode::Store(memory, size, reach) => {
                self.code(match memory {
                    Memory::Global => 0x986,
                    Memory::Shared => 0x988,
                    Memory::Scratch => 0x987,
                });
                self.vector(32, own, 1);
                self.address(own, memory, (64, 90));
                self.put(73, 3, size.code());
                match memory {
                    Memory::Global => self.reach(reach),
                    Memory::Scratch => self.put(84, 3, 1u8),
                    Memory::Shared => {}
                }
            }
            Opcode::LoadShared(size) => {
                self.code(0x8B8);
                self.result(own.results[0]);
                self.shared_register(24, own.operands[0].register());
                self.put(38, 32, own.offset as u32);
                self.put(73, 3, size.code());
                self.truth(87, Truth::ALWAYS);
                self.flag(91, true);
            }
            Opcode::LoadConstant(size) => {
                self.result(own.results[0]);
                self.put(38, 16, own.offset as u32);
                self.put(73, 3, size.code());
                match own.is_shared() {
                    true => self.code(0xAB9),
                    false => {
                        self.code(0xB82);
                        self.vector(24, own, 0);
                    }
                }
            }
            Opcode::AtomicChange(memory, atomic, atom) => {
                self.result(own.results[0]);
                self.vector(32, own, 1);
                self.put(73, 3, atom.code());
                match (memory, own.results[0]) {
                    (Memory::Shared, _) => {
                        self.code(0x98C);
                        self.address(own, memory, (64, 70));
                        self.put(87, 4, atomic.code());
                    }
                    (_, Some(_)) => {
                        self.code(0x9A8);
                        self.address(own, memory, (64, 70));
                        self.put(87, 4, atomic.code());
                        self.reach(Reach::Far);
                        self.answer(81, None);
                    }
                    (_, None) => {
                        self.code(0x98E);
                        self.bits &= !(0xFF << 16);
                        self.address(own, memory, (64, 90));
                        self.put(87, 3, atomic.code());
                        self.reach(Reach::Far);
                    }
                }
            }
            Opcode::AtomicExchangeIf(memory, atom) => {
                self.code(match memory {
                    Memory::Shared => 0x38D,
                    _ => 0x3A9,
                });
                self.result(own.results[0]);
                self.vector(24, own, 0);
                self.vector(32, own, 1);
                self.vector(64, own, 2);
                self.put(40, 24, own.offset as u32);
                self.put(73, 3, atom.code());
                if memory != Memory::Shared {
                    self.flag(72, true);
                    self.reach(Reach::Far);
                    self.answer(81, None);
                }
            }
            Opcode::Fence(reach) => {
                self.code(0x992);
                let scope: u8 = match reach {
                    Reach::Constant | Reach::Near => 0,
                    Reach::Far => 2,
                    Reach::Everywhere => 3,
                };
                self.put(76, 3, scope);
            }
            Opcode::WriteBack | Opcode::DropCached => {
                const WRITE_BACK_ALL: u8 = 7;
                const DROP_ALL: u8 = 4;
                self.code(0x98F);
                self.register(24, None);
                self.put(
                    87,
                    4,
                    match own.opcode {
                        Opcode::WriteBack => WRITE_BACK_ALL,
                        _ => DROP_ALL,
                    },
                );
            }
            Opcode::MeetWorkgroup => self.code(0xB1D),
            _ => self.image_operation(own),
        }
    }

    fn layout(&mut self, layout: Layout, is_image: bool) {
        let code: u8 = match (layout, is_image) {
            (Layout::One, _) => 0,
            (Layout::Two, false) => 1,
            (Layout::Three, false) => 2,
            (Layout::Cube, false) => 3,
            (Layout::OneLayered, false) => 4,
            (Layout::TwoLayered, false) => 5,
            (Layout::CubeLayered, false) => 7,
            (Layout::Buffer, false) => 0,
            (Layout::Buffer, true) => 1,
            (Layout::OneLayered, true) => 2,
            (Layout::Two, true) => 3,
            (Layout::TwoLayered | Layout::Cube | Layout::CubeLayered, true) => 4,
            (Layout::Three, true) => 5,
        };
        self.put(61, 3, code);
    }

    fn image_operation(&mut self, own: &NvidiaInstruction) {
        match own.opcode {
            Opcode::Sample(texture) => self.texture(own, texture),
            Opcode::ReadTexel(layout, mask, reach) => {
                self.code(0x998);
                self.texel(own, layout, 1);
                self.reach(reach);
                self.put(72, 4, mask);
            }
            Opcode::WriteTexel(layout, mask, reach) => {
                self.code(0x99C);
                self.texel(own, layout, 2);
                self.vector(32, own, 1);
                self.reach(reach);
                self.bits &= !(0xFF << 16);
                self.put(72, 4, mask);
            }
            Opcode::TexelChange(layout, atomic, atom) => {
                self.code(match own.results[0] {
                    Some(_) => 0x394,
                    None => 0x3A0,
                });
                self.texel(own, layout, 2);
                self.vector(32, own, 1);
                self.reach(Reach::Far);
                self.put(73, 3, atom.code());
                self.put(87, 4, atomic.code());
            }
            Opcode::TexelExchangeIf(layout, atom) => {
                self.code(0x396);
                self.texel(own, layout, 2);
                self.vector(32, own, 1);
                self.reach(Reach::Far);
                self.put(73, 3, atom.code());
            }
            Opcode::ReadAttribute => {
                self.code(0x321);
                self.result(own.results[0]);
                self.register(24, None);
                self.register(32, None);
                self.put(40, 10, own.offset as u32);
                let count = own.results[0].map_or(1, |register| register.size);
                self.put(74, 2, count - 1);
            }
            Opcode::WriteAttribute => {
                self.code(0x322);
                self.register(24, None);
                self.vector(32, own, 0);
                self.register(64, None);
                self.put(40, 10, own.offset as u32);
                let count = own.operands[0]
                    .register()
                    .map_or(1, |register| register.size);
                self.put(74, 2, count - 1);
            }
            Opcode::Interpolate(spot, is_constant) => {
                self.code(0x326);
                self.result(own.results[0]);
                self.vector(32, own, 0);
                self.put(64, 8, own.offset as u32 >> 2);
                self.put(
                    76,
                    2,
                    match spot {
                        Spot::Centre => 0u8,
                        Spot::Centroid => 1,
                        Spot::Offset => 2,
                    },
                );
                self.put(78, 2, u8::from(is_constant));
                self.answer(81, None);
            }
            Opcode::ReadVertices(is_third) => {
                self.code(0x3AD);
                self.result(own.results[0]);
                self.shared_register(24, None);
                self.put(64, 8, own.offset as u32 >> 2);
                self.flag(72, is_third);
                self.flag(91, true);
            }
            Opcode::ReadPixel(kind) => {
                self.code(0x925);
                self.result(own.results[0]);
                self.put(78, 3, kind);
                self.answer(81, None);
            }
            _ => {}
        }
    }

    fn texel(&mut self, own: &NvidiaInstruction, layout: Layout, handle: usize) {
        self.result(own.results[0]);
        self.vector(24, own, 0);
        self.vector(64, own, handle);
        self.layout(layout, true);
        self.answer(81, None);
        if self.is_new() {
            self.shared_register(48, None);
        }
    }

    fn level(&mut self, level: LevelMode) {
        self.put(87, 3, level.code());
    }

    fn texture(&mut self, own: &NvidiaInstruction, texture: Texture) {
        const BY_HANDLE: u32 = 59;
        let is_new = self.is_new();
        let is_query = matches!(
            texture.look,
            Look::SizeQuery | Look::SampleCountQuery | Look::SamplePlaceQuery
        );
        let code = match texture.look {
            Look::Filter => 0x361,
            Look::Fetch => 0x367,
            Look::Gather(_) => 0x364,
            Look::Changing => 0x36D,
            Look::LevelQuery => 0x36A,
            _ => 0x370,
        };
        let has_new_code = is_new && !matches!(code, 0x36A | 0x370);
        self.code(if has_new_code { code | 0xC00 } else { code });
        self.result(own.results[0]);
        self.register(64, own.results[1]);
        self.answer(81, own.truths[0]);
        self.vector(24, own, 0);
        self.vector(32, own, 1);
        self.put(72, 4, texture.mask);
        match is_new {
            true => {
                self.flag(91, has_new_code);
                self.shared_register(40, None);
                if !is_query && texture.look != Look::LevelQuery {
                    self.shared_register(48, None);
                }
            }
            false => self.flag(BY_HANDLE, true),
        }
        if is_query {
            self.register(32, None);
            let what: u8 = match texture.look {
                Look::SizeQuery => 0,
                Look::SampleCountQuery => 1,
                _ => 2,
            };
            self.put(62, 2, what);
            return;
        }
        self.layout(texture.layout, false);
        if texture.look == Look::LevelQuery {
            return;
        }
        self.put(84, 3, 1u8);
        let is_gather = matches!(texture.look, Look::Gather(_));
        if is_new {
            self.put(56, 2, u8::from(texture.has_offset));
        } else if is_gather {
            self.put(76, 2, u8::from(texture.has_offset));
        } else {
            self.flag(76, texture.has_offset);
        }
        match texture.look {
            Look::Gather(component) => {
                self.flag(78, texture.is_compared);
                self.put(87, 2, component);
            }
            Look::Fetch => {
                self.flag(if is_new { 77 } else { 78 }, texture.is_multisampled);
                self.level(texture.level);
            }
            Look::Changing => {}
            _ => {
                self.flag(78, texture.is_compared);
                self.level(texture.level);
            }
        }
    }

    fn waits(&mut self, waits: Waits, opcode: Opcode) {
        const NONE: u8 = 7;
        self.put(105, 4, waits.delay);
        if !self.is_new() {
            let lets_others = matches!(
                opcode,
                Opcode::MeetWorkgroup | Opcode::Open(_) | Opcode::Meet(_)
            );
            self.flag(109, lets_others);
        }
        self.put(110, 3, waits.on_written.unwrap_or(NONE));
        self.put(113, 3, waits.on_read.unwrap_or(NONE));
        self.put(116, 6, waits.needs);
    }
}

/// How an atomic operation's operand is read.
pub(super) const fn atom_of(width: Width, is_float: bool, is_signed: bool) -> Atom {
    match (width, is_float, is_signed) {
        (Width::W64, true, _) => Atom::WideFloat,
        (Width::W64, _, true) => Atom::WideSigned,
        (Width::W64, _, _) => Atom::WideUnsigned,
        (_, true, _) => Atom::Float,
        (_, _, true) => Atom::Signed,
        _ => Atom::Unsigned,
    }
}

/// The size for so many words at a place that is a multiple of `alignment` bytes.
pub(super) const fn size_for(words: u8, alignment: u32) -> Size {
    match (words, alignment) {
        (4.., 16..) => Size::Four,
        (2.., 8..) => Size::Two,
        _ => Size::One,
    }
}
