//! Arithmetic: whole numbers and truths once for all lanes where they all have the same, and
//! everything else for each lane.

use super::glue::table;
use super::instruction::{
    Condition, Function, Meeting, NvidiaInstruction, Opcode, Operand, Partner, Rounding, Shift,
    Truth, VECTOR, sign_of,
};
use super::lanes::{NEXT_ACROSS, NEXT_DOWN};
use super::select::{Held, Selector, side_by_side, words_of};
use crate::fold::float_bits;
use crate::ir::{Alu, Derivative, Few, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

const ONE_BY_TURN: f64 = 0.159_154_943_091_895_35;
const LAST_BIT: Operand = Operand::word(31);

/// The two halves of a number of 64 bits.
pub(super) type Halves = [Operand; 2];

const fn function_of(alu: Alu) -> Option<Function> {
    Some(match alu {
        Alu::FSqrt => Function::SquareRoot,
        Alu::FInverseSqrt => Function::InverseSquareRoot,
        Alu::FReciprocal => Function::Reciprocal,
        Alu::FExp2 => Function::Exponential,
        Alu::FLog2 => Function::Logarithm,
        _ => return None,
    })
}

const fn rounding_of(alu: Alu) -> Option<Rounding> {
    Some(match alu {
        Alu::FFloor => Rounding::Down,
        Alu::FCeil => Rounding::Up,
        Alu::FTruncate => Rounding::ToZero,
        Alu::FRoundEven => Rounding::Nearest,
        _ => return None,
    })
}

/// What a comparison asks, and whether its numbers have signs.
const fn question_of(alu: Alu) -> Option<(Condition, bool)> {
    Some(match alu {
        Alu::FLess => (Condition::Less, false),
        Alu::FLessEqual => (Condition::LessEqual, false),
        Alu::FEqual => (Condition::Equal, false),
        Alu::FNotEqual => (Condition::NotEqualOrUnordered, false),
        Alu::ULess => (Condition::Less, false),
        Alu::SLess => (Condition::Less, true),
        Alu::IEqual => (Condition::Equal, false),
        Alu::INotEqual => (Condition::NotEqual, false),
        _ => return None,
    })
}

const fn is_of_floats(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::FLess | Alu::FLessEqual | Alu::FEqual | Alu::FNotEqual
    )
}

/// The three instructions floats of a width have in common: a sum, a product and both.
const fn float_opcodes(width: Width) -> [Opcode; 3] {
    match width {
        Width::W64 => [Opcode::DAdd, Opcode::DMul, Opcode::DMultiplyAdd],
        Width::W32 => [Opcode::FAdd, Opcode::FMul, Opcode::FMultiplyAdd],
        _ => [Opcode::HAdd, Opcode::HMul, Opcode::HMultiplyAdd],
    }
}

impl Selector<'_> {
    /// Whether floats of `width` that are too small become zero.
    const fn flushes(&self, width: Width) -> bool {
        matches!(width, Width::W32) && !self.shader.floats.keep_small_32
    }

    /// `value` without the changes of sign before it: whether it is negated, and whether its
    /// sign was dropped before that.
    fn peeled(&self, mut value: Value) -> (Value, bool, bool) {
        let (mut is_negated, mut is_absolute) = (false, false);
        while let Some(maker) = self.makers[value.index()] {
            match maker.alu {
                Alu::FNeg => is_negated ^= !is_absolute,
                Alu::FAbs => is_absolute = true,
                _ => break,
            }
            value = maker.arguments.as_slice()[0];
        }
        (value, is_negated, is_absolute)
    }

    /// The register pair, or the high word of a number whose low one is zero.
    fn double(&mut self, value: Value) -> Operand {
        let words = self.words(value);
        if let [Some(0), Some(high)] = [words[0].known(), words[1].known()] {
            return Operand::word(high);
        }
        match self.held[value.index()] {
            Held::Scalar(register) | Held::Vector(register)
                if self.known[value.index()].is_none() =>
            {
                Operand::of(register)
            }
            _ => Operand::of(self.join(VECTOR, &words)),
        }
    }

    /// A float as an instruction reads it, its sign changed by the instruction itself.
    pub(super) fn float(&mut self, value: Value) -> Operand {
        let (value, is_negated, is_absolute) = self.peeled(value);
        let width = self.width(value);
        let mut operand = match width {
            Width::W64 => self.double(value),
            Width::W16 => {
                let word = self.read(value);
                match word.known() {
                    Some(bits) => Operand::word((bits & 0xFFFF) * 0x1_0001),
                    None => word,
                }
            }
            _ => self.read(value),
        };
        if is_absolute {
            operand = operand.absolute_float(width);
        }
        match is_negated {
            true => operand.negated_float(width),
            false => operand,
        }
    }

    /// The same for an instruction that can't drop a sign.
    fn factor(&mut self, value: Value) -> Operand {
        let width = self.width(value);
        let operand = self.float(value);
        if !operand.is_absolute {
            return operand;
        }
        let bare = Operand {
            is_negated: false,
            is_absolute: false,
            ..operand
        };
        Operand {
            is_negated: operand.is_negated,
            ..Operand::of(self.with_sign(bare, width, table::AND_NOT))
        }
    }

    /// A float whose sign bit met one by `table`.
    fn with_sign(&mut self, operand: Operand, width: Width, table: u8) -> Register {
        let sign = Operand::word(sign_of(width));
        let logic = |this: &mut Self, word: Operand| {
            this.word(Opcode::Logic(table), VECTOR, &[word, sign, Operand::ZERO])
        };
        if width != Width::W64 {
            return self.compute(
                Opcode::Logic(table),
                VECTOR,
                &[operand, sign, Operand::ZERO],
            );
        }
        let [low, high] = match operand.register() {
            Some(pair) => [0, 1].map(|word| Operand::of(pair.part(word, 1))),
            None => [Operand::ZERO, operand],
        };
        let high = logic(self, high);
        self.join(VECTOR, &[low, high])
    }

    /// A float instruction's result.
    pub(super) fn float_result(
        &mut self,
        opcode: Opcode,
        width: Width,
        operands: &[Operand],
        rounding: Rounding,
    ) -> Register {
        let words = if width == Width::W64 { 2 } else { 1 };
        let result = self.vector_register(words);
        let mut own = NvidiaInstruction::new(opcode, Some(result), operands);
        own.modes.flushes = self.flushes(width);
        own.modes.rounding = rounding;
        self.emit(own);
        result
    }

    /// The factors of `value`, where it is a product nothing else uses.
    fn product(&self, value: Value, alu: Alu) -> Option<Few> {
        let maker = self.makers[value.index()]?;
        let is_alone = self.uses[value.index()] == 1 && !maker.is_exact;
        (maker.alu == alu && is_alone).then_some(maker.arguments)
    }

    /// A sum of which one part is a product only it uses, in one instruction.
    fn fused(&mut self, arguments: &[Value], width: Width) -> Option<Register> {
        for (product, other) in [(0, 1), (1, 0)] {
            let (inner, is_negated, is_absolute) = self.peeled(arguments[product]);
            let is_shared =
                inner != arguments[product] && self.uses[arguments[product].index()] > 1;
            if is_absolute || is_shared {
                continue;
            }
            let Some(factors) = self.product(inner, Alu::FMul) else {
                continue;
            };
            let [first, second] = [0, 1].map(|index: usize| factors.as_slice()[index]);
            let mut first = self.factor(first);
            if is_negated {
                first = first.negated_float(width);
            }
            let second = self.factor(second);
            let addend = self.factor(arguments[other]);
            let [.., opcode] = float_opcodes(width);
            let operands = [first, second, addend];
            return Some(self.float_result(opcode, width, &operands, Rounding::Nearest));
        }
        None
    }

    pub(super) fn alu(&mut self, result: Value, alu: Alu, arguments: &[Value], is_exact: bool) {
        let from = self.width(match alu {
            Alu::Select => arguments[1],
            _ => arguments[0],
        });
        let to = self.width(result);
        let file = self.file_of(result);
        if to == Width::Bool {
            let truth = self.truth(alu, arguments, from, file);
            self.keep_truth(result, truth);
            return;
        }
        let register = match alu {
            _ if from == Width::Bool => self.from_truth(alu, arguments[0], to, file),
            Alu::Low | Alu::High | Alu::Join | Alu::UToU | Alu::SToS => {
                self.resize(alu, arguments, (from, to), file)
            }
            Alu::Select => {
                let truth = self.mask_for(file, arguments[0]);
                let [when, otherwise] = [1, 2].map(|index: usize| self.words(arguments[index]));
                let words: Vec<Operand> = when
                    .iter()
                    .zip(otherwise)
                    .map(|(&when, otherwise)| {
                        Operand::of(self.select(truth, file, when, otherwise))
                    })
                    .collect();
                self.one_or_joined(file, &words)
            }
            Alu::And | Alu::Or | Alu::Xor | Alu::Not => {
                let words: Vec<Vec<Operand>> =
                    arguments.iter().map(|&value| self.words(value)).collect();
                let table = match alu {
                    Alu::And => table::AND,
                    Alu::Or => table::OR,
                    Alu::Xor => table::XOR,
                    _ => table::NOT,
                };
                let parts: Vec<Operand> = (0..words[0].len())
                    .map(|word| {
                        let second = words.get(1).map_or(Operand::ZERO, |words| words[word]);
                        let operands = [words[0][word], second, Operand::ZERO];
                        self.word(Opcode::Logic(table), file, &operands)
                    })
                    .collect();
                self.one_or_joined(file, &parts)
            }
            _ => match self.float_arithmetic(alu, arguments, (from, to), is_exact) {
                Some(register) => register,
                None if from == Width::W64 => self.wide(alu, arguments, file),
                None => self.whole(alu, arguments, file),
            },
        };
        self.keep(result, register);
    }

    fn one_or_joined(&mut self, file: u8, words: &[Operand]) -> Register {
        match side_by_side(words) {
            Some(register) if register.file == file => register,
            _ => self.join(file, words),
        }
    }

    /// Floats, and what makes them or takes them; none for whole numbers.
    fn float_arithmetic(
        &mut self,
        alu: Alu,
        arguments: &[Value],
        (from, to): (Width, Width),
        is_exact: bool,
    ) -> Option<Register> {
        const NEAREST: Rounding = Rounding::Nearest;
        let first = arguments[0];
        if let Some(function) = function_of(alu) {
            let operand = self.float(first);
            return Some(self.math(function, operand));
        }
        if let Some(rounding) = rounding_of(alu) {
            let operand = self.float(first);
            return Some(self.float_result(Opcode::Round(from), from, &[operand], rounding));
        }
        let [sum, product, both] = float_opcodes(from);
        Some(match alu {
            Alu::FAdd => {
                if !is_exact && let Some(register) = self.fused(arguments, from) {
                    return Some(register);
                }
                let operands = [first, arguments[1]].map(|value| self.float(value));
                self.float_result(sum, from, &operands, NEAREST)
            }
            Alu::FMul => {
                let operands = [first, arguments[1]].map(|value| self.float(value));
                self.float_result(product, from, &operands, NEAREST)
            }
            Alu::FMulZero => {
                let operands = [first, arguments[1]].map(|value| self.float(value));
                self.float_result(Opcode::FMulZero, from, &operands, NEAREST)
            }
            Alu::Fma => {
                let operands = [0, 1, 2].map(|index: usize| self.factor(arguments[index]));
                self.float_result(both, from, &operands, NEAREST)
            }
            Alu::FNeg | Alu::FAbs => {
                let operand = match from {
                    Width::W64 => self.double(first),
                    _ => self.read(first),
                };
                let table = match alu {
                    Alu::FNeg => table::XOR,
                    _ => table::AND_NOT,
                };
                self.with_sign(operand, from, table)
            }
            Alu::FSaturate => {
                let operand = self.float(first);
                let result = self.vector_register(1);
                let minus_zero = Operand::ZERO.negated_float(from);
                let mut own = NvidiaInstruction::new(sum, Some(result), &[operand, minus_zero]);
                own.modes.is_clamped = true;
                own.modes.flushes = self.flushes(from);
                self.emit(own);
                result
            }
            Alu::FMin | Alu::FMax => {
                let operands = [first, arguments[1]].map(|value| self.float(value));
                self.extreme_float(alu == Alu::FMin, from, &operands)
            }
            Alu::FSin | Alu::FCos => {
                let operand = self.float(first);
                let by = Operand::word((ONE_BY_TURN as f32).to_bits());
                let turns = self.float_result(product, from, &[operand, by], NEAREST);
                let function = match alu {
                    Alu::FSin => Function::Sine,
                    _ => Function::Cosine,
                };
                self.math(function, Operand::of(turns))
            }
            Alu::FFraction => {
                let operand = self.float(first);
                let below =
                    self.float_result(Opcode::Round(from), from, &[operand], Rounding::Down);
                let below = Operand::of(below).negated_float(from);
                self.float_result(sum, from, &[operand, below], NEAREST)
            }
            Alu::FToF => {
                let operand = self.float(first);
                let opcode = Opcode::FloatToFloat { from, to };
                let words = if to == Width::W64 { 2 } else { 1 };
                let result = self.vector_register(words);
                let mut own = NvidiaInstruction::new(opcode, Some(result), &[operand]);
                own.modes.flushes = self.flushes(from) || self.flushes(to) && from != Width::W16;
                self.emit(own);
                result
            }
            Alu::FToS | Alu::FToU => {
                let operand = self.float(first);
                let is_signed = alu == Alu::FToS;
                let opcode = Opcode::FloatToWhole {
                    from,
                    to,
                    is_signed,
                };
                self.float_result(opcode, to, &[operand], Rounding::ToZero)
            }
            Alu::SToF | Alu::UToF => {
                let operand = match from {
                    Width::W64 => {
                        let pair = self.read_vector(first);
                        Operand::of(pair)
                    }
                    _ => self.read(first),
                };
                let is_signed = alu == Alu::SToF;
                let opcode = Opcode::WholeToFloat {
                    from,
                    to,
                    is_signed,
                };
                self.float_result(opcode, to, &[operand], NEAREST)
            }
            _ => return None,
        })
    }

    pub(super) fn math(&mut self, function: Function, operand: Operand) -> Register {
        self.compute(Opcode::Math(function), VECTOR, &[operand])
    }

    /// The smaller or the greater of two floats, and the number where one isn't.
    pub(super) fn extreme_float(
        &mut self,
        is_least: bool,
        width: Width,
        operands: &[Operand; 2],
    ) -> Register {
        if width == Width::W64 {
            return self.extreme_double(is_least, operands);
        }
        let opcode = match width {
            Width::W32 => Opcode::FExtreme,
            _ => Opcode::HExtreme,
        };
        let result = self.vector_register(1);
        let mut own = NvidiaInstruction::new(opcode, Some(result), operands).with(&[if is_least {
            Truth::ALWAYS
        } else {
            Truth::NEVER
        }]);
        own.modes.flushes = self.flushes(width);
        self.emit(own);
        result
    }

    fn extreme_double(&mut self, is_least: bool, operands: &[Operand; 2]) -> Register {
        let [first, second] = operands.map(|operand| self.bare_double(operand));
        let condition = match is_least {
            true => Condition::Less,
            false => Condition::Greater,
        };
        let is_wanted = self.ask(
            Opcode::DCompare(condition, Meeting::And),
            VECTOR,
            &[first, second].map(Operand::of),
            &[],
        );
        let is_first = self.ask(
            Opcode::DCompare(Condition::Unordered, Meeting::Or),
            VECTOR,
            &[second, second].map(Operand::of),
            &[Truth::of(is_wanted)],
        );
        let words = [0, 1].map(|word| {
            let [when, otherwise] = [first, second].map(|pair| Operand::of(pair.part(word, 1)));
            Operand::of(self.select(Truth::of(is_first), VECTOR, when, otherwise))
        });
        self.join(VECTOR, &words)
    }

    /// A double in registers of each lane's own, its sign as it is.
    fn bare_double(&mut self, operand: Operand) -> Register {
        if operand.is_plain()
            && let Some(register) = operand.register()
        {
            return register;
        }
        let bare = Operand {
            is_negated: false,
            is_absolute: false,
            ..operand
        };
        let mut pair = match (bare.register(), bare.known()) {
            (Some(register), _) => register,
            (None, high) => {
                let high = Operand::word(high.unwrap_or(0));
                self.join(VECTOR, &[Operand::ZERO, high])
            }
        };
        if operand.is_absolute {
            pair = self.with_sign(Operand::of(pair), Width::W64, table::AND_NOT);
        }
        if operand.is_negated {
            pair = self.with_sign(Operand::of(pair), Width::W64, table::XOR);
        }
        pair
    }

    /// Whole numbers of 32 bits.
    fn whole(&mut self, alu: Alu, arguments: &[Value], file: u8) -> Register {
        const ZERO: Operand = Operand::ZERO;
        let first = self.read(arguments[0]);
        let second = match arguments.get(1) {
            Some(&value) => self.read(value),
            None => ZERO,
        };
        let find = |is_signed: bool, gives_distance: bool| Opcode::FindHighest {
            is_signed,
            gives_distance,
        };
        match alu {
            Alu::IAdd => {
                for (product, other) in [(0, second), (1, first)] {
                    if let Some(factors) = self.product(arguments[product], Alu::IMul)
                        && self.width(factors.as_slice()[0]) == Width::W32
                    {
                        let [a, b] = [0, 1].map(|index: usize| factors.as_slice()[index]);
                        let operands = [self.read(a), self.read(b), other];
                        return self.compute(Opcode::MultiplyAdd, file, &operands);
                    }
                }
                self.sum_of(file, [first, second, ZERO])
            }
            Alu::ISub => self.sum_of(file, [first, second.subtracted(), ZERO]),
            Alu::INeg => self.sum_of(file, [ZERO, first.subtracted(), ZERO]),
            Alu::IMul => self.compute(Opcode::MultiplyAdd, file, &[first, second, ZERO]),
            Alu::UMulHigh | Alu::SMulHigh => {
                let is_signed = alu == Alu::SMulHigh;
                self.wide_product(file, [first, second], is_signed)
                    .part(1, 1)
            }
            Alu::ShiftLeft => self.shift_word(file, first, second, false, false),
            Alu::ShiftRight => self.shift_word(file, first, second, true, false),
            Alu::ShiftRightSigned => self.shift_word(file, first, second, true, true),
            Alu::UMin | Alu::SMin | Alu::UMax | Alu::SMax => {
                let is_least = matches!(alu, Alu::UMin | Alu::SMin);
                let is_signed = matches!(alu, Alu::SMin | Alu::SMax);
                self.extreme_whole(is_least, is_signed, [first, second])
            }
            Alu::BitCount => self.compute(Opcode::CountBits, file, &[first]),
            Alu::BitReverse => self.compute(Opcode::ReverseBits, file, &[first]),
            Alu::FindLowest => {
                let reversed = self.word(Opcode::ReverseBits, file, &[first]);
                self.compute(find(false, true), file, &[reversed])
            }
            Alu::FindHighest => self.compute(find(false, false), file, &[first]),
            Alu::FindHighestSigned => self.compute(find(true, false), file, &[first]),
            Alu::ExtractUnsigned | Alu::ExtractSigned => {
                let count = self.read(arguments[2]);
                let moved = match second.known() {
                    Some(0) => first,
                    _ => Operand::of(self.shift_word(file, first, second, true, false)),
                };
                if alu == Alu::ExtractSigned {
                    return self.compute(Opcode::SignExtend, file, &[moved, count]);
                }
                let mask = match count.known() {
                    Some(count) => {
                        Operand::word(1u32.checked_shl(count).unwrap_or(0).wrapping_sub(1))
                    }
                    None => self.word(Opcode::FieldMask, file, &[ZERO, count]),
                };
                self.compute(Opcode::Logic(table::AND), file, &[moved, mask, ZERO])
            }
            _ => {
                self.unsupported("arithmetic written out before");
                self.join(file, &[ZERO])
            }
        }
    }

    pub(super) fn sum_of(&mut self, file: u8, operands: [Operand; 3]) -> Register {
        self.compute(Opcode::Add3 { has_carry: false }, file, &operands)
    }

    pub(super) fn extreme_whole(
        &mut self,
        is_least: bool,
        is_signed: bool,
        operands: [Operand; 2],
    ) -> Register {
        let result = self.vector_register(1);
        let own = NvidiaInstruction::new(Opcode::Extreme { is_signed }, Some(result), &operands);
        self.emit(own.with(&[if is_least {
            Truth::ALWAYS
        } else {
            Truth::NEVER
        }]));
        result
    }

    pub(super) fn shift_word(
        &mut self,
        file: u8,
        word: Operand,
        by: Operand,
        is_right: bool,
        is_signed: bool,
    ) -> Register {
        let opcode = Opcode::Shift(Shift {
            is_wide: false,
            is_signed,
            is_right,
            gives_high: is_right,
        });
        let operands = match is_right {
            true => [Operand::ZERO, by, word],
            false => [word, by, Operand::ZERO],
        };
        self.compute(opcode, file, &operands)
    }

    /// A product of 64 bits.
    pub(super) fn wide_product(&mut self, file: u8, factors: Halves, is_signed: bool) -> Register {
        let result = self.register(file, 2);
        let opcode = Opcode::MultiplyAddWide { is_signed };
        let operands = [factors[0], factors[1], Operand::ZERO];
        self.emit(NvidiaInstruction::new(opcode, Some(result), &operands));
        result
    }

    /// The sum of two numbers of 64 bits.
    pub(super) fn wide_sum(&mut self, file: u8, a: Halves, b: Halves) -> Register {
        let low = self.register(file, 1);
        let carry = self.truth_beside(file);
        let mut own = NvidiaInstruction::new(
            Opcode::Add3 { has_carry: false },
            Some(low),
            &[a[0], b[0], Operand::ZERO],
        );
        own.truths[0] = Some(carry);
        self.emit(own);
        let high = self.register(file, 1);
        let operands = [a[1], b[1], Operand::ZERO];
        let own = NvidiaInstruction::new(Opcode::Add3 { has_carry: true }, Some(high), &operands);
        self.emit(own.with(&[Truth::of(carry)]));
        self.join(file, &[low, high].map(Operand::of))
    }

    /// Whole numbers of 64 bits.
    fn wide(&mut self, alu: Alu, arguments: &[Value], file: u8) -> Register {
        const ZERO: Operand = Operand::ZERO;
        let halves = |words: Vec<Operand>| [words[0], words.get(1).copied().unwrap_or(ZERO)];
        let first = halves(self.words(arguments[0]));
        let second = match arguments.get(1) {
            Some(&value) => halves(self.words(value)),
            None => [ZERO; 2],
        };
        match alu {
            Alu::IAdd => self.wide_sum(file, first, second),
            Alu::ISub => self.wide_difference(file, first, second),
            Alu::INeg => self.wide_difference(file, [ZERO; 2], first),
            Alu::IMul => {
                let lowest = self.wide_product(file, [first[0], second[0]], false);
                let [low, high] = [0, 1].map(|word| Operand::of(lowest.part(word, 1)));
                let mut high = high;
                for factors in [[first[0], second[1]], [first[1], second[0]]] {
                    let operands = [factors[0], factors[1], high];
                    high = self.word(Opcode::MultiplyAdd, file, &operands);
                }
                self.join(file, &[low, high])
            }
            Alu::ShiftLeft | Alu::ShiftRight | Alu::ShiftRightSigned => {
                let words = [false, true].map(|gives_high| {
                    let opcode = Opcode::Shift(Shift {
                        is_wide: true,
                        is_signed: alu == Alu::ShiftRightSigned,
                        is_right: alu != Alu::ShiftLeft,
                        gives_high,
                    });
                    self.word(opcode, file, &[first[0], second[0], first[1]])
                });
                self.join(file, &words)
            }
            _ => {
                self.unsupported("arithmetic written out before");
                self.join(file, &[ZERO; 2])
            }
        }
    }

    fn wide_difference(&mut self, file: u8, a: Halves, b: Halves) -> Register {
        if let [Some(low), Some(high)] = b.map(Operand::known) {
            let number = (u64::from(high) << 32 | u64::from(low)).wrapping_neg();
            let words = [number as u32, (number >> 32) as u32].map(Operand::word);
            return self.wide_sum(file, a, words);
        }
        let low = match b[0].known() {
            Some(low) => Operand::of(self.join(file, &[Operand::word(low)])),
            None => b[0],
        };
        let turned = [low.subtracted(), b[1].turned()];
        self.wide_sum(file, a, turned)
    }

    /// A truth from a comparison or from other truths.
    fn truth(&mut self, alu: Alu, arguments: &[Value], from: Width, file: u8) -> Register {
        if from == Width::Bool {
            return self.combined_truth(alu, arguments, file);
        }
        if matches!(alu, Alu::UToU | Alu::SToS | Alu::Low) {
            let low = self.read(arguments[0]);
            let operands = [low, Operand::word(1), Operand::ZERO];
            let bit = self.word(Opcode::Logic(table::AND), file, &operands);
            return self.compare(Condition::NotEqual, file, [bit, Operand::ZERO], false);
        }
        let Some((condition, is_signed)) = question_of(alu) else {
            self.unsupported("a comparison written out before");
            return self.truth_beside(file);
        };
        if is_of_floats(alu) {
            let operands = [arguments[0], arguments[1]].map(|value| self.float(value));
            let opcode = match from {
                Width::W64 => Opcode::DCompare(condition, Meeting::And),
                Width::W32 => Opcode::FCompare(condition, Meeting::And),
                _ => Opcode::HCompare(condition, Meeting::And),
            };
            let truth = self.truth_register();
            let mut own = NvidiaInstruction::asking(opcode, truth, &operands);
            own.modes.flushes = self.flushes(from);
            self.emit(own);
            return truth;
        }
        let [a, b] = [arguments[0], arguments[1]].map(|value| self.words(value));
        if from != Width::W64 {
            return self.compare(condition, file, [a[0], b[0]], is_signed);
        }
        if alu == Alu::ULess || alu == Alu::SLess {
            let lower = self.compare(condition, file, [a[0], b[0]], false);
            let opcode = Opcode::Compare {
                condition,
                meeting: Meeting::And,
                is_signed,
                has_lower: true,
            };
            let conditions = [Truth::ALWAYS, Truth::of(lower)];
            return self.ask(opcode, file, &[a[1], b[1]], &conditions);
        }
        let lower = self.compare(condition, file, [a[0], b[0]], false);
        let meeting = match alu {
            Alu::IEqual => Meeting::And,
            _ => Meeting::Or,
        };
        let opcode = Opcode::Compare {
            condition,
            meeting,
            is_signed: false,
            has_lower: false,
        };
        self.ask(opcode, file, &[a[1], b[1]], &[Truth::of(lower)])
    }

    fn combined_truth(&mut self, alu: Alu, arguments: &[Value], file: u8) -> Register {
        let truths: Vec<Truth> = arguments
            .iter()
            .map(|&value| self.mask_for(file, value))
            .collect();
        let table = match alu {
            Alu::And => table::AND,
            Alu::Or => table::OR,
            Alu::Xor | Alu::INotEqual => table::XOR,
            Alu::IEqual => !table::XOR,
            Alu::Not => table::NOT,
            Alu::Select => table::CHOOSE,
            Alu::UToU | Alu::SToS | Alu::Low => table::FIRST,
            _ => {
                self.unsupported("a truth written out before");
                table::FIRST
            }
        };
        self.combine(table, file, &truths)
    }

    /// A number from a truth: one, or every bit where it is a whole number with a sign.
    fn from_truth(&mut self, alu: Alu, truth: Value, to: Width, file: u8) -> Register {
        let one = match alu {
            Alu::SToS => u64::MAX,
            Alu::SToF | Alu::UToF => float_bits(1.0, to),
            _ => 1,
        };
        let truth = self.mask_for(file, truth);
        let words: Vec<Operand> = (0..words_of(to))
            .map(|word| match (one >> (32 * u32::from(word))) as u32 {
                0 => Operand::ZERO,
                bits => {
                    let bits = Operand::word(bits);
                    Operand::of(self.select(truth.not(), file, Operand::ZERO, bits))
                }
            })
            .collect();
        self.one_or_joined(file, &words)
    }

    /// The number of `width` in the low bits of a word, the rest filled.
    pub(super) fn filled(
        &mut self,
        word: Operand,
        width: Width,
        is_signed: bool,
        file: u8,
    ) -> Operand {
        if width.bits() >= 32 {
            return word;
        }
        if is_signed {
            let operands = [word, Operand::word(width.bits())];
            return self.word(Opcode::SignExtend, file, &operands);
        }
        let operands = [word, Operand::word(width.mask() as u32), Operand::ZERO];
        self.word(Opcode::Logic(table::AND), file, &operands)
    }

    /// Changes how many bits a whole number has.
    fn resize(
        &mut self,
        alu: Alu,
        arguments: &[Value],
        (from, to): (Width, Width),
        file: u8,
    ) -> Register {
        let words = self.words(arguments[0]);
        let is_signed = alu == Alu::SToS;
        let one = match (alu, from) {
            (Alu::Join, Width::W32) => {
                let high = self.read(arguments[1]);
                return self.join(file, &[words[0], high]);
            }
            (Alu::Join, _) => {
                let high = self.read(arguments[1]);
                let low = self.filled(words[0], from, false, file);
                let high = self.shift_word(file, high, Operand::word(from.bits()), false, false);
                let operands = [Operand::of(high), low, Operand::ZERO];
                self.word(Opcode::Logic(table::OR), file, &operands)
            }
            (Alu::High, Width::W64) => words[1],
            (Alu::High, _) => {
                let by = Operand::word(to.bits());
                Operand::of(self.shift_word(file, words[0], by, true, false))
            }
            (Alu::Low, _) => words[0],
            _ if from == Width::W64 && to == Width::W64 => return self.join(file, &words),
            _ if to.bits() <= from.bits() => words[0],
            _ => {
                let low = self.filled(words[0], from, is_signed, file);
                if to != Width::W64 {
                    low
                } else {
                    let high = match is_signed {
                        true => Operand::of(self.shift_word(file, low, LAST_BIT, true, true)),
                        false => Operand::ZERO,
                    };
                    return self.join(file, &[low, high]);
                }
            }
        };
        self.one_or_joined(file, &[one])
    }

    /// How much a float changes to the next pixel of the quad.
    pub(super) fn derivative(&mut self, result: Value, derivative: Derivative, value: Value) {
        let width = self.width(value);
        let mut own = self.float(value);
        if width == Width::W16 {
            let opcode = Opcode::FloatToFloat {
                from: Width::W16,
                to: Width::W32,
            };
            own = Operand::of(self.float_result(opcode, Width::W32, &[own], Rounding::Nearest));
        }
        let own = match own.is_plain() {
            true => self.in_vector(&[own]),
            false => {
                let minus_zero = Operand::ZERO.negated_float(Width::W32);
                let operands = [own, minus_zero];
                self.float_result(Opcode::FAdd, Width::W32, &operands, Rounding::Nearest)
            }
        };
        let step = if derivative.vertical {
            NEXT_DOWN
        } else {
            NEXT_ACROSS
        };
        let other = self.of_quad(own, Partner::Across, Operand::word(step));
        let mut change = self.float_result(
            Opcode::FQuadDifference(derivative.vertical),
            Width::W32,
            &[other, own].map(Operand::of),
            Rounding::Nearest,
        );
        if width == Width::W16 {
            let opcode = Opcode::FloatToFloat {
                from: Width::W32,
                to: Width::W16,
            };
            change = self.compute(opcode, VECTOR, &[Operand::of(change)]);
        }
        self.keep(result, change);
    }
}
