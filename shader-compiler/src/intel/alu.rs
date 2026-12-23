//! Arithmetic, done once where all lanes have the same and for each lane where they don't.

use super::Generation;
use super::glue::flag_bits;
use super::instruction::{IntelInstruction, Operand, Predicate, SCALAR, Stride, Type, VECTOR};
use super::opcodes::{Condition, Opcode, function};
use super::select::{Held, Maker, Selector, float_type, words_of};
use crate::ir::{Alu, Derivative, Few, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

const ONE: Operand = Operand::word(1);
const SIGN: Operand = Operand::word(31);

/// The instruction for whole numbers with the same operands that gives `alu`.
const fn integer_opcode(alu: Alu) -> Option<(Opcode, Type)> {
    Some(match alu {
        Alu::IAdd => (Opcode::Add, Type::S32),
        Alu::And => (Opcode::And, Type::U32),
        Alu::Or => (Opcode::Or, Type::U32),
        Alu::Xor => (Opcode::Xor, Type::U32),
        Alu::Not => (Opcode::Not, Type::U32),
        Alu::ShiftLeft => (Opcode::Shl, Type::U32),
        Alu::ShiftRight => (Opcode::Shr, Type::U32),
        Alu::ShiftRightSigned => (Opcode::Asr, Type::S32),
        Alu::BitCount => (Opcode::Cbit, Type::U32),
        Alu::BitReverse => (Opcode::Bfrev, Type::U32),
        Alu::FindLowest => (Opcode::Fbl, Type::U32),
        _ => return None,
    })
}

/// The instruction for floats with the same operands that gives `alu`.
const fn float_opcode(alu: Alu) -> Option<Opcode> {
    Some(match alu {
        Alu::FAdd => Opcode::Add,
        Alu::FMul => Opcode::Mul,
        Alu::FFloor => Opcode::Rndd,
        Alu::FCeil => Opcode::Rndu,
        Alu::FTruncate => Opcode::Rndz,
        Alu::FRoundEven => Opcode::Rnde,
        Alu::FFraction => Opcode::Frc,
        Alu::FNeg | Alu::FAbs | Alu::FSaturate => Opcode::Mov,
        _ => return None,
    })
}

const fn math_function(alu: Alu) -> Option<u8> {
    Some(match alu {
        Alu::FReciprocal => function::RECIPROCAL,
        Alu::FSqrt => function::SQUARE_ROOT,
        Alu::FInverseSqrt => function::INVERSE_SQUARE_ROOT,
        Alu::FExp2 => function::EXP2,
        Alu::FLog2 => function::LOG2,
        Alu::FSin => function::SINE,
        Alu::FCos => function::COSINE,
        _ => return None,
    })
}

/// Which of two numbers a minimum or maximum takes, and how they are read.
const fn extreme_of(alu: Alu, width: Width) -> Option<(Condition, Type)> {
    Some(match alu {
        Alu::FMin => (Condition::Less, float_type(width)),
        Alu::FMax => (Condition::GreaterEqual, float_type(width)),
        Alu::UMin => (Condition::Less, Type::U32),
        Alu::UMax => (Condition::GreaterEqual, Type::U32),
        Alu::SMin => (Condition::Less, Type::S32),
        Alu::SMax => (Condition::GreaterEqual, Type::S32),
        _ => return None,
    })
}

const fn comparison(alu: Alu, width: Width) -> Option<(Condition, Type)> {
    Some(match alu {
        Alu::FLess => (Condition::Less, float_type(width)),
        Alu::FLessEqual => (Condition::LessEqual, float_type(width)),
        Alu::FEqual => (Condition::Equal, float_type(width)),
        Alu::FNotEqual => (Condition::NotEqual, float_type(width)),
        Alu::ULess => (Condition::Less, Type::U32),
        Alu::SLess => (Condition::Less, Type::S32),
        Alu::IEqual => (Condition::Equal, Type::U32),
        Alu::INotEqual => (Condition::NotEqual, Type::U32),
        _ => return None,
    })
}

impl Selector<'_> {
    /// The value a float is the negated or positive form of.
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

    /// A float as an instruction reads it, its sign changed by the instruction itself.
    pub(super) fn float(&mut self, value: Value) -> Operand {
        let (value, is_negated, is_absolute) = self.peeled(value);
        let kind = float_type(self.width(value));
        let mut operand = self.read(value, kind);
        if is_absolute {
            operand = operand.absolute();
        }
        match is_negated {
            true => operand.negated(),
            false => operand,
        }
    }

    fn floats(&mut self, arguments: &[Value]) -> Vec<Operand> {
        arguments.iter().map(|&value| self.float(value)).collect()
    }

    fn integers(&mut self, arguments: &[Value], kind: Type) -> Vec<Operand> {
        arguments
            .iter()
            .map(|&value| self.read(value, kind))
            .collect()
    }

    fn file_of(&self, result: Value) -> u8 {
        match self.is_scalar[result.index()] {
            true => SCALAR,
            false => VECTOR,
        }
    }

    /// The factors of `value`, where it is a product nothing else uses.
    fn product(&self, value: Value) -> Option<Few> {
        let maker = self.makers[value.index()]?;
        let is_alone = self.uses[value.index()] == 1 && !maker.is_exact;
        (maker.alu == Alu::FMul && is_alone).then_some(maker.arguments)
    }

    pub(super) fn alu(&mut self, result: Value, alu: Alu, arguments: &[Value], is_exact: bool) {
        let from = self.width(match alu {
            Alu::Select => arguments[1],
            _ => arguments[0],
        });
        let to = self.width(result);
        let file = self.file_of(result);
        if to == Width::Bool {
            self.truth(result, alu, arguments, from);
            return;
        }
        let register = if from == Width::Bool {
            self.from_truth(alu, arguments[0], to, file)
        } else if matches!(
            alu,
            Alu::Low | Alu::High | Alu::Join | Alu::UToU | Alu::SToS
        ) {
            self.resize(alu, arguments, (from, to), file)
        } else {
            self.arithmetic(alu, arguments, (from, to), file, is_exact)
        };
        self.keep(result, register);
    }

    fn arithmetic(
        &mut self,
        alu: Alu,
        arguments: &[Value],
        (from, to): (Width, Width),
        file: u8,
        is_exact: bool,
    ) -> Register {
        if alu == Alu::FAdd
            && !is_exact
            && file == VECTOR
            && let Some(register) = self.fused(arguments, from)
        {
            return register;
        }
        if let Some(opcode) = float_opcode(alu) {
            let operands = match alu {
                Alu::FNeg => alloc::vec![self.float(arguments[0]).negated()],
                Alu::FAbs => alloc::vec![self.float(arguments[0]).absolute()],
                _ => self.floats(arguments),
            };
            let result = self.register(file, 1);
            let to = Operand::of(result, float_type(from));
            self.emit(IntelInstruction {
                is_clamped: alu == Alu::FSaturate,
                ..self.instruction(opcode, file, to, &operands)
            });
            return result;
        }
        if let Some(function) = math_function(alu) {
            let operand = self.float(arguments[0]);
            return self.math(function, file, operand);
        }
        if let Some((condition, kind)) = extreme_of(alu, from) {
            let operands = match kind.is_float() {
                true => self.floats(arguments),
                false => self.integers(arguments, kind),
            };
            return self.extreme(condition, kind, file, &operands);
        }
        if from == Width::W64 {
            return self.wide(alu, arguments, file);
        }
        if let Some((opcode, kind)) = integer_opcode(alu) {
            let operands = self.integers(arguments, kind);
            return self.compute(opcode, kind, file, &operands);
        }
        match alu {
            Alu::Fma => {
                let factors = self.floats(arguments);
                let operands = [factors[2], factors[0], factors[1]];
                self.compute(Opcode::Mad, float_type(from), VECTOR, &operands)
            }
            Alu::ISub => {
                let [first, second] =
                    [arguments[0], arguments[1]].map(|value| self.read(value, Type::S32));
                self.compute(Opcode::Add, Type::S32, file, &[first, second.negated()])
            }
            Alu::INeg => {
                let operand = self.read(arguments[0], Type::S32).negated();
                self.compute(Opcode::Mov, Type::S32, file, &[operand])
            }
            Alu::IMul => {
                let operands = [arguments[0], arguments[1]];
                let known = operands.map(|value| self.known[value.index()]);
                let [first, second] = operands.map(|value| self.read(value, Type::U32));
                match known {
                    [_, Some(_)] => self.multiply(file, first, second),
                    _ => self.multiply(file, second, first),
                }
            }
            Alu::UMulHigh | Alu::SMulHigh => {
                let kind = match alu {
                    Alu::UMulHigh => Type::U32,
                    _ => Type::S32,
                };
                let operands = self.integers(arguments, kind);
                self.compute(Opcode::PMulHigh, kind, VECTOR, &operands)
            }
            Alu::FindHighest | Alu::FindHighestSigned => {
                let mut value = self.read(arguments[0], Type::U32);
                if alu == Alu::FindHighestSigned {
                    let signs = [value.read_as(Type::S32), SIGN];
                    let signs = self.compute(Opcode::Asr, Type::S32, file, &signs);
                    let flipped = [value, Operand::of(signs, Type::U32)];
                    let flipped = self.compute(Opcode::Xor, Type::U32, file, &flipped);
                    value = Operand::of(flipped, Type::U32);
                }
                let zeros = self.compute(Opcode::Lzd, Type::U32, file, &[value]);
                let zeros = Operand::of(zeros, Type::S32).negated();
                self.compute(
                    Opcode::Add,
                    Type::S32,
                    file,
                    &[zeros, SIGN.read_as(Type::S32)],
                )
            }
            Alu::ExtractUnsigned | Alu::ExtractSigned => {
                let kind = match alu {
                    Alu::ExtractUnsigned => Type::U32,
                    _ => Type::S32,
                };
                let of = self.integers(arguments, kind);
                self.compute(Opcode::Bfe, kind, VECTOR, &[of[2], of[1], of[0]])
            }
            Alu::Select => {
                let [when, otherwise] =
                    [arguments[1], arguments[2]].map(|value| self.read(value, Type::U32));
                self.chosen(arguments[0], file, when, otherwise)
            }
            Alu::FToF | Alu::FToS | Alu::FToU => {
                let kind = match alu {
                    Alu::FToF => float_type(to),
                    Alu::FToS => Type::S32,
                    _ => Type::U32,
                };
                let operand = self.float(arguments[0]);
                self.compute(Opcode::Mov, kind, file, &[operand])
            }
            Alu::SToF | Alu::UToF => {
                let kind = match alu {
                    Alu::SToF => Type::S32,
                    _ => Type::U32,
                };
                let operand = self.read(arguments[0], kind);
                self.compute(Opcode::Mov, float_type(to), file, &[operand])
            }
            _ => {
                self.unsupported("arithmetic written out before");
                self.register(file, words_of(to))
            }
        }
    }

    pub(super) fn math(&mut self, function: u8, file: u8, operand: Operand) -> Register {
        let result = self.register(file, 1);
        let to = Operand::of(result, operand.kind());
        let own = match file {
            SCALAR => IntelInstruction {
                is_whole: true,
                ..IntelInstruction::math(function, 1, to, operand)
            },
            _ => IntelInstruction::math(function, self.lanes(), to, operand),
        };
        self.emit(own);
        result
    }

    /// One of two words by a truth.
    fn chosen(&mut self, truth: Value, file: u8, when: Operand, otherwise: Operand) -> Register {
        if file == VECTOR {
            let mask = self.mask(truth);
            return self.select(mask, Type::U32, when, otherwise);
        }
        let flag = self.flag_register();
        let word = self.read(truth, Type::U32);
        let test = self
            .instruction(
                Opcode::Cmp,
                SCALAR,
                Operand::null(Type::U32),
                &[word, Operand::ZERO],
            )
            .comparing(Condition::NotEqual, flag);
        self.emit(test);
        let result = self.scalar_register(1);
        let own = self
            .instruction(
                Opcode::Sel,
                SCALAR,
                Operand::of(result, Type::U32),
                &[when, otherwise],
            )
            .with(Predicate::on(flag));
        self.emit(own);
        result
    }

    /// The low half of a product; `second` is the known factor, if one is.
    pub(super) fn multiply(&mut self, file: u8, first: Operand, second: Operand) -> Register {
        if self.generation() == Generation::Gfx9 {
            let operands = [first, second].map(|operand| operand.read_as(Type::S32));
            return self.compute(Opcode::Mul, Type::S32, file, &operands);
        }
        let first = match first {
            Operand::Bits(bits, kind) => self.constant(bits, kind),
            other => other,
        };
        let halves = match second {
            Operand::Bits(bits, _) => [bits as u16, (bits >> 16) as u16].map(Operand::half),
            Operand::Region(region) => {
                let low = Operand::of(region.register, Type::U16);
                [low, low.after(2)]
            }
            other => [other; 2],
        };
        let low = self.compute(Opcode::Mul, Type::U32, file, &[first, halves[0]]);
        if halves[1] == Operand::half(0) {
            return low;
        }
        let high = self.compute(Opcode::Mul, Type::U32, file, &[first, halves[1]]);
        let upper = Operand::of(low, Type::U16).after(2);
        let added = self.instruction(
            Opcode::Add,
            file,
            upper,
            &[upper, Operand::of(high, Type::U16)],
        );
        self.push(IntelInstruction {
            is_updated: true,
            ..added
        });
        low
    }

    /// A sum with a product as one instruction, where one of the two is a lone product.
    fn fused(&mut self, arguments: &[Value], from: Width) -> Option<Register> {
        if from == Width::W16 && self.generation().is_nine() {
            return None;
        }
        for (product, other) in [(0, 1), (1, 0)] {
            let (inner, is_negated, is_absolute) = self.peeled(arguments[product]);
            if is_absolute
                || inner != arguments[product] && self.uses[arguments[product].index()] > 1
            {
                continue;
            }
            let Some(factors) = self.product(inner) else {
                continue;
            };
            let [first, second] = [0, 1].map(|index: usize| factors.as_slice()[index]);
            let first = self.float(first);
            let first = match is_negated {
                true => first.negated(),
                false => first,
            };
            let second = self.float(second);
            let addend = self.float(arguments[other]);
            let operands = [addend, first, second];
            return Some(self.compute(Opcode::Mad, float_type(from), VECTOR, &operands));
        }
        None
    }

    /// Whole numbers of 64 bits.
    fn wide(&mut self, alu: Alu, arguments: &[Value], file: u8) -> Register {
        let first = match alu {
            Alu::Select => 1,
            _ => 0,
        };
        let halves: Vec<Vec<Operand>> = arguments[first..]
            .iter()
            .map(|&value| self.words(value))
            .collect();
        let words = match alu {
            Alu::IAdd => {
                let [a, b] = [0, 1].map(|index: usize| [halves[index][0], halves[index][1]]);
                return self.wide_sum(file, a, b);
            }
            Alu::Select => {
                let [when, otherwise] = [&halves[0], &halves[1]];
                [0, 1]
                    .map(|half: usize| self.chosen(arguments[0], file, when[half], otherwise[half]))
            }
            _ => {
                let Some((opcode, kind)) = integer_opcode(alu) else {
                    self.unsupported("wide arithmetic written out before");
                    return self.register(file, 2);
                };
                [0, 1].map(|half: usize| {
                    let operands: Vec<Operand> = halves.iter().map(|words| words[half]).collect();
                    self.compute(opcode, kind, file, &operands)
                })
            }
        };
        self.join(file, &words.map(|word| Operand::of(word, Type::U32)))
    }

    /// The sum of two numbers of 64 bits, given by their words.
    pub(super) fn wide_sum(&mut self, file: u8, a: [Operand; 2], b: [Operand; 2]) -> Register {
        if a[0] == Operand::ZERO || b[0] == Operand::ZERO {
            let low = match a[0] == Operand::ZERO {
                true => b[0],
                false => a[0],
            };
            let high = self.compute(Opcode::Add, Type::U32, file, &[a[1], b[1]]);
            return self.join(file, &[low, Operand::of(high, Type::U32)]);
        }
        let low = self.compute(Opcode::Add, Type::U32, file, &[a[0], b[0]]);
        let low = Operand::of(low, Type::U32);
        let carry = self.compared_word(Condition::Less, file, &[low, b[0]]);
        let carry = Operand::of(carry, Type::S32).negated();
        let mut high = a[1];
        if b[1] != Operand::ZERO {
            let sum = self.compute(Opcode::Add, Type::U32, file, &[a[1], b[1]]);
            high = Operand::of(sum, Type::U32);
        }
        let high = self.compute(
            Opcode::Add,
            Type::S32,
            file,
            &[carry, high.read_as(Type::S32)],
        );
        self.join(file, &[low, Operand::of(high, Type::U32)])
    }

    /// All ones where a comparison holds, 0 elsewhere.
    fn compared_word(&mut self, condition: Condition, file: u8, operands: &[Operand]) -> Register {
        let flag = self.flag_register();
        let result = self.register(file, 1);
        let to = Operand::of(result, operands[0].kind());
        let own = self
            .instruction(Opcode::Cmp, file, to, operands)
            .comparing(condition, flag);
        self.emit(own);
        result
    }

    /// The operands of a comparison of numbers and what is asked of them.
    fn compared_operands(
        &mut self,
        alu: Alu,
        arguments: &[Value],
        file: u8,
    ) -> Option<(Condition, [Operand; 2])> {
        let from = self.width(arguments[0]);
        let (condition, kind) = comparison(alu, from)?;
        if from != Width::W64 {
            let operands = match kind.is_float() {
                true => self.floats(arguments),
                false => self.integers(arguments, kind),
            };
            return Some((condition, [operands[0], operands[1]]));
        }
        let [a, b] = [arguments[0], arguments[1]].map(|value| self.words(value));
        let differences = [0, 1].map(|half: usize| match b[half] == Operand::ZERO {
            true => a[half],
            false => {
                let word = self.compute(Opcode::Xor, Type::U32, file, &[a[half], b[half]]);
                Operand::of(word, Type::U32)
            }
        });
        let any = self.compute(Opcode::Or, Type::U32, file, &differences);
        Some((condition, [Operand::of(any, Type::U32), Operand::ZERO]))
    }

    /// The lanes in which what `maker` compared holds.
    pub(super) fn compared_mask(&mut self, maker: Maker) -> Option<Register> {
        let arguments = maker.arguments;
        let arguments = arguments.as_slice();
        if self.width(arguments[0]) == Width::Bool || comparison(maker.alu, Width::W32).is_none() {
            return None;
        }
        let (condition, operands) = self.compared_operands(maker.alu, arguments, VECTOR)?;
        Some(self.compare(condition, &operands))
    }

    fn truth(&mut self, result: Value, alu: Alu, arguments: &[Value], from: Width) {
        let is_scalar = self.is_scalar[result.index()];
        if from == Width::Bool {
            let held = match is_scalar {
                true => Held::Scalar(self.combine_words(alu, arguments)),
                false => Held::Mask(self.combine_masks(alu, arguments)),
            };
            self.hold(result, held);
            return;
        }
        if matches!(alu, Alu::UToU | Alu::SToS | Alu::Low) {
            let low = self.words(arguments[0])[0];
            let file = self.file_of(result);
            let bit = self.compute(Opcode::And, Type::U32, file, &[low, ONE]);
            let held = match is_scalar {
                true => Held::Scalar(bit),
                false => {
                    let operands = [Operand::of(bit, Type::U32), Operand::ZERO];
                    Held::Mask(self.compare(Condition::NotEqual, &operands))
                }
            };
            self.hold(result, held);
            return;
        }
        let file = self.file_of(result);
        let Some((condition, operands)) = self.compared_operands(alu, arguments, file) else {
            self.unsupported("a comparison");
            return;
        };
        let held = match is_scalar {
            true => {
                let all = self.compared_word(condition, SCALAR, &operands);
                Held::Scalar(self.shared(Opcode::And, &[Operand::of(all, Type::U32), ONE]))
            }
            false => Held::Mask(self.compare(condition, &operands)),
        };
        self.hold(result, held);
    }

    fn combine_words(&mut self, alu: Alu, arguments: &[Value]) -> Register {
        let words = self.integers(arguments, Type::U32);
        match alu {
            Alu::And => self.shared(Opcode::And, &words),
            Alu::Or => self.shared(Opcode::Or, &words),
            Alu::Not => self.shared(Opcode::Xor, &[words[0], ONE]),
            Alu::IEqual => {
                let differs = self.shared(Opcode::Xor, &words);
                self.shared(Opcode::Xor, &[Operand::of(differs, Type::U32), ONE])
            }
            Alu::Select => self.chosen(arguments[0], SCALAR, words[1], words[2]),
            _ => self.shared(Opcode::Xor, &words),
        }
    }

    fn combine_masks(&mut self, alu: Alu, arguments: &[Value]) -> Register {
        let masks: Vec<Operand> = arguments
            .iter()
            .map(|&value| flag_bits(self.mask(value)))
            .collect();
        match alu {
            Alu::And => self.combine(Opcode::And, &masks),
            Alu::Or => self.combine(Opcode::Or, &masks),
            Alu::Not => self.combine(Opcode::Not, &masks),
            Alu::IEqual => self.combine(Opcode::Xor, &[masks[0].negated(), masks[1]]),
            Alu::Select => {
                let when = self.combine(Opcode::And, &[masks[1], masks[0]]);
                let otherwise = self.combine(Opcode::And, &[masks[2], masks[0].negated()]);
                self.combine(Opcode::Or, &[flag_bits(when), flag_bits(otherwise)])
            }
            _ => self.combine(Opcode::Xor, &masks),
        }
    }

    /// A truth as a number.
    fn from_truth(&mut self, alu: Alu, truth: Value, to: Width, file: u8) -> Register {
        let one = match alu {
            Alu::SToS => Operand::word(u32::MAX),
            Alu::UToF | Alu::SToF => Operand::word(crate::fold::float_bits(1.0, to) as u32),
            _ => ONE,
        };
        let low = if file == SCALAR {
            let word = self.read(truth, Type::S32);
            match one == ONE {
                true => self.shared(Opcode::Mov, &[word.read_as(Type::U32)]),
                false => {
                    let all = self.compute(Opcode::Mov, Type::S32, SCALAR, &[word.negated()]);
                    match alu {
                        Alu::SToS => all,
                        _ => self.shared(Opcode::And, &[Operand::of(all, Type::U32), one]),
                    }
                }
            }
        } else {
            let mask = self.mask(truth);
            self.select(mask, Type::U32, one, Operand::ZERO)
        };
        let word = Operand::of(low, Type::U32);
        match (to, alu) {
            (Width::W64, Alu::SToS) => self.join(file, &[word, word]),
            (Width::W64, _) => self.join(file, &[word, Operand::ZERO]),
            _ => low,
        }
    }

    /// The number of `width` in the low bits of a word, the rest filled.
    fn filled(&mut self, word: Operand, width: Width, is_signed: bool, file: u8) -> Register {
        let kind = match (width, is_signed) {
            (Width::W8, false) => Type::U8,
            (Width::W8, true) => Type::S8,
            (Width::W16, false) => Type::U16,
            (Width::W16, true) => Type::S16,
            _ => Type::U32,
        };
        let from = match word {
            Operand::Region(region) => Operand::of(region.register, kind),
            Operand::Bits(bits, _) => {
                let unused = 32 - width.bits().min(32);
                Operand::word(match is_signed {
                    true => ((bits << unused) as i32 >> unused) as u32,
                    false => bits << unused >> unused,
                })
            }
            other => other,
        };
        let to = match is_signed {
            true => Type::S32,
            false => Type::U32,
        };
        self.compute(Opcode::Mov, to, file, &[from])
    }

    fn one_word(&mut self, word: Operand, file: u8) -> Register {
        match word {
            Operand::Region(region) if region.register.file == file => region.register,
            _ => self.join(file, &[word]),
        }
    }

    /// Whole numbers cut, filled, put together and taken apart.
    fn resize(
        &mut self,
        alu: Alu,
        arguments: &[Value],
        (from, to): (Width, Width),
        file: u8,
    ) -> Register {
        let words = self.words(arguments[0]);
        let is_signed = alu == Alu::SToS;
        match (alu, from, to) {
            (Alu::Join, Width::W32, _) => {
                let high = self.words(arguments[1])[0];
                self.join(file, &[words[0], high])
            }
            (Alu::Join, ..) => {
                let high = self.words(arguments[1])[0];
                let low = self.filled(words[0], from, false, file);
                let by = Operand::word(from.bits());
                let high = self.compute(Opcode::Shl, Type::U32, file, &[high, by]);
                let halves = [low, high].map(|half| Operand::of(half, Type::U32));
                self.compute(Opcode::Or, Type::U32, file, &halves)
            }
            (Alu::High, Width::W64, _) => self.one_word(words[1], file),
            (Alu::High, ..) => {
                let by = Operand::word(to.bits());
                self.compute(Opcode::Shr, Type::U32, file, &[words[0], by])
            }
            (Alu::Low, ..) => self.one_word(words[0], file),
            _ if to.bits() <= from.bits() && to != Width::W64 => self.one_word(words[0], file),
            (_, Width::W64, _) => self.join(file, &words),
            _ => {
                let low = match from {
                    Width::W32 => words[0],
                    _ => Operand::of(self.filled(words[0], from, is_signed, file), Type::U32),
                };
                match (to, is_signed) {
                    (Width::W64, false) => self.join(file, &[low, Operand::ZERO]),
                    (Width::W64, true) => {
                        let operands = [low.read_as(Type::S32), SIGN];
                        let high = self.compute(Opcode::Asr, Type::S32, file, &operands);
                        self.join(file, &[low, Operand::of(high, Type::U32)])
                    }
                    _ => self.one_word(low, file),
                }
            }
        }
    }

    /// How much `value` changes from one pixel of a quad to the next.
    pub(super) fn derivative(&mut self, result: Value, derivative: Derivative, value: Value) {
        let kind = float_type(self.width(value));
        let row = self.read_vector(value);
        let is_vertical_fine = derivative.vertical && derivative.fine;
        if self.generation() >= Generation::Gfx12Half || is_vertical_fine {
            let (from, to) = match (derivative.vertical, derivative.fine) {
                (false, false) => ([0; 4], [1; 4]),
                (false, true) => ([0, 0, 2, 2], [1, 1, 3, 3]),
                (true, false) => ([0; 4], [2; 4]),
                (true, true) => ([0, 1, 0, 1], [2, 3, 2, 3]),
            };
            let [before, after] = [from, to].map(|lanes| {
                let row = self.of_quads(row, lanes);
                Self::row_operand(row, kind)
            });
            let register = self.compute(Opcode::Add, kind, VECTOR, &[after, before.negated()]);
            self.keep(result, register);
            return;
        }
        let elements = (4 / kind.bytes()) as u8;
        let (step, width) = match (derivative.vertical, derivative.fine) {
            (true, _) => (2, 4),
            (false, true) => (1, 2),
            (false, false) => (1, 4),
        };
        let stride = Stride::of(width * elements, width, 0);
        let [before, after] = [0, step].map(|lane: u16| Operand::at(row, lane * 4, kind, stride));
        let register = self.compute(Opcode::Add, kind, VECTOR, &[after, before.negated()]);
        self.keep(result, register);
    }

    /// For each lane what the named lane of its quad has, in a row for whichever lanes run.
    pub(super) fn of_quads(&mut self, row: Register, quad: [u8; 4]) -> Register {
        let result = self.row_register();
        self.push(IntelInstruction {
            quad,
            is_early: true,
            ..IntelInstruction::whole(
                Opcode::PQuad,
                self.lanes(),
                Self::row_operand(result, Type::U32),
                &[Operand::of(row, Type::U32)],
            )
        });
        result
    }
}
