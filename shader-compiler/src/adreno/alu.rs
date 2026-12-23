//! Arithmetic.

use super::instruction::{
    AdrenoInstruction, Compared, Condition, From, Function, Opcode, Operand, Rounding, Three, Two,
    Type,
};
use super::select::Selector;
use crate::ir::{Alu, Combine, Derivative, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

const ALL_ONES: Operand = Operand::word(u32::MAX);
const ONE: Operand = Operand::word(1);

const fn function_of(alu: Alu) -> Option<Function> {
    Some(match alu {
        Alu::FSqrt => Function::SquareRoot,
        Alu::FInverseSqrt => Function::InverseSquareRoot,
        Alu::FReciprocal => Function::Reciprocal,
        Alu::FExp2 => Function::Exponential,
        Alu::FLog2 => Function::Logarithm,
        Alu::FSin => Function::Sine,
        Alu::FCos => Function::Cosine,
        _ => return None,
    })
}

const fn float_operation(alu: Alu) -> Option<Two> {
    Some(match alu {
        Alu::FAdd => Two::FAdd,
        Alu::FMul => Two::FMul,
        Alu::FMin => Two::FMin,
        Alu::FMax => Two::FMax,
        Alu::FFloor => Two::FFloor,
        Alu::FCeil => Two::FCeil,
        Alu::FTruncate => Two::FTruncate,
        Alu::FRoundEven => Two::FRoundEven,
        _ => return None,
    })
}

/// What a comparison asks for, and whether of floats.
const fn question_of(alu: Alu) -> Option<(Compared, Condition)> {
    Some(match alu {
        Alu::FLess => (Compared::Float, Condition::Less),
        Alu::FLessEqual => (Compared::Float, Condition::LessEqual),
        Alu::FEqual => (Compared::Float, Condition::Equal),
        Alu::FNotEqual => (Compared::Float, Condition::NotEqual),
        Alu::ULess => (Compared::Unsigned, Condition::Less),
        Alu::SLess => (Compared::Signed, Condition::Less),
        Alu::IEqual => (Compared::Unsigned, Condition::Equal),
        Alu::INotEqual => (Compared::Unsigned, Condition::NotEqual),
        _ => return None,
    })
}

const fn extreme_of(alu: Alu) -> Option<Two> {
    Some(match alu {
        Alu::UMin => Two::UMin,
        Alu::UMax => Two::UMax,
        Alu::SMin => Two::SMin,
        Alu::SMax => Two::SMax,
        _ => return None,
    })
}

const fn logic_of(alu: Alu) -> Option<Two> {
    Some(match alu {
        Alu::And => Two::And,
        Alu::Or => Two::Or,
        Alu::Xor => Two::Xor,
        _ => return None,
    })
}

impl Selector<'_> {
    /// `value` as a float operand, with what only changes its sign taken into it.
    fn float(&mut self, value: Value) -> Operand {
        const SIGN: u32 = 1 << 31;
        const HALF_SIGN: u32 = 1 << 15;
        let is_half = self.width(value) == Width::W16;
        let (mut from, mut is_negated, mut is_absolute) = (value, false, false);
        while self.known[from.index()].is_none()
            && let Some(maker) = self.makers[from.index()]
        {
            match maker.alu {
                Alu::FNeg => is_negated ^= !is_absolute,
                Alu::FAbs => is_absolute = true,
                _ => break,
            }
            from = maker.arguments.as_slice()[0];
        }
        if let Some(bits) = self.known[from.index()] {
            let sign = if is_half { HALF_SIGN } else { SIGN };
            let bits = bits as u32;
            let bits = if is_absolute { bits & !sign } else { bits };
            let word = Operand::word(if is_negated { bits ^ sign } else { bits });
            return if is_half { word.half() } else { word };
        }
        let operand = match is_half {
            true => self.read_half(from),
            false => self.read(from),
        };
        Operand {
            is_negated,
            is_absolute,
            ..operand
        }
    }

    /// The result of an instruction on floats of `width`, whose small ones are halves.
    fn float_result(&mut self, opcode: Opcode, width: Width, operands: &[Operand]) -> Operand {
        if width != Width::W16 {
            return self.compute(opcode, operands);
        }
        let result = self.halved_register();
        self.emit(AdrenoInstruction::new(opcode, Some(result), operands).halved());
        Operand::of(result)
    }

    /// The factors of `value`, where nothing else needs their product.
    fn product(&self, value: Value) -> Option<[Value; 2]> {
        let maker = self.makers[value.index()]?;
        let is_alone = self.uses[value.index()] == 1 && self.known[value.index()].is_none();
        match *maker.arguments.as_slice() {
            [a, b] if maker.alu == Alu::FMul && is_alone => Some([a, b]),
            _ => None,
        }
    }

    /// A product and a sum in one instruction, which rounds twice as two do.
    fn multiply_add(&mut self, width: Width, factors: [Value; 2], added: Value) -> Operand {
        let three = match width {
            Width::W16 => Three::HalfMultiplyAdd,
            _ => Three::MultiplyAdd,
        };
        let operands =
            [factors[0], factors[1], added].map(|value| self.without_absolute(value, width));
        self.float_result(Opcode::Three(three), width, &operands)
    }

    /// The same as an operand for an instruction that can change its sign but not drop it.
    fn without_absolute(&mut self, value: Value, width: Width) -> Operand {
        let operand = self.float(value);
        match operand.is_absolute {
            true => {
                let own = self.float_result(Opcode::Two(Two::FSign), width, &[operand]);
                if width == Width::W16 { own.half() } else { own }
            }
            false => operand,
        }
    }

    pub(super) fn alu(&mut self, result: Value, alu: Alu, arguments: &[Value]) {
        let from = self.width(arguments[0]);
        let to = self.width(result);
        let words = match alu {
            Alu::Join => {
                let [low, high] = [arguments[0], arguments[1]].map(|value| self.read(value));
                let half = match from {
                    Width::W32 => None,
                    _ => Some(from.bits()),
                };
                match half {
                    None => alloc::vec![low, high],
                    Some(bits) => alloc::vec![self.joined_small(low, high, from, bits)],
                }
            }
            Alu::Low => alloc::vec![self.read(arguments[0])],
            Alu::High => {
                let words = self.words(arguments[0]);
                match from {
                    Width::W64 => alloc::vec![words[1]],
                    _ => {
                        let by = Operand::word(from.bits() / 2);
                        alloc::vec![self.two(Two::ShiftRight, words[0], by)]
                    }
                }
            }
            Alu::Select => self.chosen(arguments),
            Alu::UToU | Alu::SToS => self.resized(alu, arguments[0], to),
            _ if from == Width::W64 => self.wide(alu, arguments),
            _ => alloc::vec![self.single(alu, arguments, from, to)],
        };
        let words = &words[..usize::from(super::select::words_of(to)).min(words.len())];
        self.keep_all(result, words);
    }

    fn joined_small(&mut self, low: Operand, high: Operand, width: Width, bits: u32) -> Operand {
        let low = self.filled(low, width, false);
        let high = self.two(Two::ShiftLeft, high, Operand::word(bits));
        self.two(Two::Or, low, high)
    }

    fn chosen(&mut self, arguments: &[Value]) -> Vec<Operand> {
        let truth = self.read(arguments[0]);
        let [when, otherwise] = [arguments[1], arguments[2]].map(|value| self.words(value));
        when.into_iter()
            .zip(otherwise)
            .map(|(when, otherwise)| self.select(truth, when, otherwise))
            .collect()
    }

    /// `word`, whose lower bits are a number of `width`, with those above filled in.
    pub(super) fn filled(&mut self, word: Operand, width: Width, is_signed: bool) -> Operand {
        const BYTE: Operand = Operand::word(0xFF);
        const ABOVE_BYTE: Operand = Operand::word(24);
        if let From::Bits(bits) = word.from {
            let above = 32 - width.bits().min(32);
            return Operand::word(match is_signed {
                true => ((bits << above) as i32 >> above) as u32,
                false => bits << above >> above,
            });
        }
        match (width, is_signed) {
            (Width::W16, _) => {
                let half = self.half_of(word);
                let (from, to) = match is_signed {
                    true => (Type::S16, Type::S32),
                    false => (Type::U16, Type::U32),
                };
                self.converted(half, from, to, Rounding::ToZero)
            }
            (Width::W8, false) => self.two(Two::And, word, BYTE),
            (Width::W8, true) => {
                let up = self.two(Two::ShiftLeft, word, ABOVE_BYTE);
                self.two(Two::ShiftRightSigned, up, ABOVE_BYTE)
            }
            _ => word,
        }
    }

    fn converted(&mut self, from: Operand, kind: Type, to: Type, rounding: Rounding) -> Operand {
        let opcode = Opcode::Convert {
            from: kind,
            to,
            rounding,
        };
        if !to.is_half() {
            return self.compute(opcode, &[from]);
        }
        let result = self.halved_register();
        self.emit(AdrenoInstruction::new(opcode, Some(result), &[from]).halved());
        Operand::of(result)
    }

    /// A whole number or a truth as one of another width.
    fn resized(&mut self, alu: Alu, value: Value, to: Width) -> Vec<Operand> {
        const TOP: Operand = Operand::word(31);
        let from = self.width(value);
        let is_signed = alu == Alu::SToS;
        let word = self.read(value);
        if to == Width::Bool {
            return alloc::vec![self.two(Two::And, word, ONE)];
        }
        if to.bits() <= from.bits() {
            return self.words(value);
        }
        let low = match from {
            Width::Bool if is_signed => self.one(Two::Sign, word.negated()),
            Width::Bool => word,
            _ => self.filled(word, from, is_signed),
        };
        if to != Width::W64 {
            return alloc::vec![low];
        }
        let high = match is_signed {
            true => self.two(Two::ShiftRightSigned, low, TOP),
            false => Operand::ZERO,
        };
        alloc::vec![low, high]
    }

    /// The opcode and operands that ask what `alu` does of numbers of 32 bits or fewer.
    pub(super) fn question(
        &mut self,
        alu: Alu,
        arguments: &[Value],
    ) -> Option<(Opcode, Vec<Operand>)> {
        let (compared, condition) = question_of(alu)?;
        let width = self.width(arguments[0]);
        if width == Width::W64 {
            return None;
        }
        let operands = arguments
            .iter()
            .map(|&value| match (compared, width) {
                (Compared::Float, _) => self.float(value),
                (_, Width::W8) => {
                    let word = self.read(value);
                    self.filled(word, width, compared == Compared::Signed)
                }
                (_, Width::W16) => self.read_half(value),
                _ => self.read(value),
            })
            .collect();
        Some((Opcode::Compare(compared, condition), operands))
    }

    /// Arithmetic on numbers of 32 bits or fewer with a result of one word.
    fn single(&mut self, alu: Alu, arguments: &[Value], from: Width, to: Width) -> Operand {
        if let Some((opcode, operands)) = self.question(alu, arguments) {
            return self.compute(opcode, &operands);
        }
        if let Some(answer) = self.float_arithmetic(alu, arguments, from, to) {
            return answer;
        }
        self.whole(alu, arguments, from)
    }

    fn float_arithmetic(
        &mut self,
        alu: Alu,
        arguments: &[Value],
        from: Width,
        to: Width,
    ) -> Option<Operand> {
        if let Some(function) = function_of(alu) {
            let word = self.read(arguments[0]);
            return Some(self.math(function, word));
        }
        if alu == Alu::FAdd {
            for (product, added) in [(arguments[0], arguments[1]), (arguments[1], arguments[0])] {
                if let Some(factors) = self.product(product) {
                    return Some(self.multiply_add(from, factors, added));
                }
            }
        }
        if let Some(two) = float_operation(alu) {
            let operands: Vec<Operand> = arguments.iter().map(|&value| self.float(value)).collect();
            return Some(self.float_result(Opcode::Two(two), from, &operands));
        }
        let kind_of = |width: Width| match width {
            Width::W16 => Type::F16,
            _ => Type::F32,
        };
        Some(match alu {
            Alu::Fma => {
                let factors = [arguments[0], arguments[1]];
                self.multiply_add(from, factors, arguments[2])
            }
            Alu::FNeg | Alu::FAbs => {
                let operand = self.float(arguments[0]);
                let operand = match alu {
                    Alu::FNeg => operand.negated(),
                    _ => operand.absolute(),
                };
                self.float_result(Opcode::Two(Two::FSign), from, &[operand])
            }
            Alu::FSaturate => {
                let operand = self.float(arguments[0]);
                let result = self.register_for(from);
                let opcode = Opcode::Two(Two::FMax);
                let operand = self.in_register(operand);
                let mut own = AdrenoInstruction::new(opcode, Some(result), &[operand, operand]);
                own.is_clamped = true;
                own.is_half_result = from == Width::W16;
                self.push(own);
                Operand::of(result)
            }
            Alu::FToF => {
                let operand = self.plain_float(arguments[0]);
                self.converted(operand, kind_of(from), kind_of(to), Rounding::Nearest)
            }
            Alu::FToS | Alu::FToU => {
                let operand = self.plain_float(arguments[0]);
                let whole = match alu {
                    Alu::FToS => Type::S32,
                    _ => Type::U32,
                };
                self.converted(operand, kind_of(from), whole, Rounding::ToZero)
            }
            Alu::SToF | Alu::UToF => {
                let operand = self.read(arguments[0]);
                let whole = match alu {
                    Alu::SToF => Type::S32,
                    _ => Type::U32,
                };
                self.converted(operand, whole, kind_of(to), Rounding::Nearest)
            }
            _ => return None,
        })
    }

    /// `value` as an operand of an instruction that takes no signs.
    fn plain_float(&mut self, value: Value) -> Operand {
        match self.width(value) {
            Width::W16 => {
                let half = self.read_half(value);
                self.in_register(half)
            }
            _ => self.read(value),
        }
    }

    /// A function of one float. Those of an angle are exact only within one turn.
    fn math(&mut self, function: Function, word: Operand) -> Operand {
        const TURNS: f32 = 1.0 / core::f32::consts::TAU;
        if !matches!(function, Function::Sine | Function::Cosine) {
            return self.compute(Opcode::Math(function), &[word]);
        }
        let float = |number: f32| Operand::word(number.to_bits());
        let turns = Opcode::Three(Three::MultiplyAdd);
        let turns = self.compute(turns, &[word, float(TURNS), float(0.5)]);
        let whole = self.one(Two::FFloor, turns);
        let part = self.two(Two::FAdd, turns, whole.negated());
        let angle = Opcode::Three(Three::MultiplyAdd);
        let operands = [
            part,
            float(core::f32::consts::TAU),
            float(-core::f32::consts::PI),
        ];
        let angle = self.compute(angle, &operands);
        self.compute(Opcode::Math(function), &[angle])
    }

    /// The lowest 32 bits of a product.
    pub(super) fn multiplied(&mut self, a: Operand, b: Operand) -> Operand {
        const HALF: u32 = 0xFFFF;
        let has_upper = |operand: Operand| match operand.from {
            From::Bits(bits) => bits > HALF,
            _ => true,
        };
        let mut sum = self.two(Two::MultiplyHalves, a, b);
        for (upper, lower) in [(a, b), (b, a)] {
            if has_upper(upper) {
                let opcode = Opcode::Three(Three::AddUpperProduct);
                sum = self.compute(opcode, &[upper, lower, sum]);
            }
        }
        sum
    }

    fn whole(&mut self, alu: Alu, arguments: &[Value], width: Width) -> Operand {
        if let Some(two) = extreme_of(alu)
            && width == Width::W16
        {
            let operands: Vec<Operand> = arguments
                .iter()
                .map(|&value| self.read_half(value))
                .collect();
            return self.float_result(Opcode::Two(two), width, &operands);
        }
        let words: Vec<Operand> = arguments.iter().map(|&value| self.read(value)).collect();
        let a = words[0];
        let b = words.get(1).copied().unwrap_or(Operand::ZERO);
        if let Some(two) = logic_of(alu).or(extreme_of(alu)) {
            if alu == Alu::And
                && let Some(field) = self.shifted_field(arguments)
            {
                return field;
            }
            return self.two(two, a, b);
        }
        match alu {
            Alu::IAdd => self.two(Two::Add, a, b),
            Alu::ISub => self.two(Two::Subtract, a, b),
            Alu::INeg => self.one(Two::Sign, a.negated()),
            Alu::IMul => self.multiplied(a, b),
            Alu::Not if width == Width::Bool => self.two(Two::Xor, a, ONE),
            Alu::Not => self.one(Two::Not, a),
            Alu::ShiftLeft => self.two(Two::ShiftLeft, a, b),
            Alu::ShiftRight => self.two(Two::ShiftRight, a, b),
            Alu::ShiftRightSigned => self.two(Two::ShiftRightSigned, a, b),
            Alu::BitCount => self.count_bits(a),
            Alu::BitReverse => self.one(Two::ReverseBits, a),
            Alu::FindLowest => {
                let turned = self.one(Two::ReverseBits, a);
                self.one(Two::LeadingZeros, turned)
            }
            Alu::FindHighest => self.highest(a),
            Alu::FindHighestSigned => {
                let sign = self.two(Two::ShiftRightSigned, a, Operand::word(31));
                let differing = self.two(Two::Xor, a, sign);
                self.highest(differing)
            }
            _ => {
                self.unsupported("arithmetic written out before");
                Operand::ZERO
            }
        }
    }

    /// The bits of a number moved down and the lowest ones taken, in one instruction.
    fn shifted_field(&mut self, arguments: &[Value]) -> Option<Operand> {
        const MOST_MASK: u64 = 0xFFF;
        const SHIFTS: u32 = 31;
        for (moved, mask) in [(arguments[0], arguments[1]), (arguments[1], arguments[0])] {
            let mask = self.known[mask.index()].filter(|&mask| mask <= MOST_MASK);
            if let Some(mask) = mask
                && let Some(maker) = self.makers[moved.index()]
                && maker.alu == Alu::ShiftRight
                && self.width(moved) == Width::W32
                && let [number, by] = *maker.arguments.as_slice()
                && let Some(by) = self.known[by.index()]
            {
                let number = self.read(number);
                let operands = [
                    Operand::word(by as u32 & SHIFTS),
                    number,
                    Operand::word(mask as u32),
                ];
                return Some(self.compute(Opcode::Three(Three::ShiftRightAnd), &operands));
            }
        }
        None
    }

    /// The place of the highest one, or all ones.
    fn highest(&mut self, word: Operand) -> Operand {
        let above = self.one(Two::LeadingZeros, word);
        let place = self.two(Two::Subtract, Operand::word(31), above);
        self.select(word, place, ALL_ONES)
    }

    fn count_bits(&mut self, word: Operand) -> Operand {
        const HALF: Operand = Operand::word(16);
        let upper = self.two(Two::ShiftRight, word, HALF);
        let [low, high] = [word, upper].map(|word| {
            let half = self.half_of(word);
            self.float_result(Opcode::Two(Two::CountBits), Width::W16, &[half])
                .half()
        });
        let sum = self.float_result(Opcode::Two(Two::Add), Width::W16, &[low, high]);
        self.converted(sum.half(), Type::U16, Type::U32, Rounding::ToZero)
    }

    /// The sum of two numbers of two words.
    pub(super) fn wide_sum(&mut self, a: [Operand; 2], b: [Operand; 2]) -> [Operand; 2] {
        let low = self.two(Two::Add, a[0], b[0]);
        let carry = self.compare(Compared::Unsigned, Condition::Less, low, a[0]);
        let high = self.two(Two::Add, a[1], b[1]);
        [low, self.two(Two::Add, high, carry)]
    }

    fn wide_difference(&mut self, a: [Operand; 2], b: [Operand; 2]) -> [Operand; 2] {
        let borrow = self.compare(Compared::Unsigned, Condition::Less, a[0], b[0]);
        let low = self.two(Two::Subtract, a[0], b[0]);
        let high = self.two(Two::Subtract, a[1], b[1]);
        [low, self.two(Two::Subtract, high, borrow)]
    }

    fn wide(&mut self, alu: Alu, arguments: &[Value]) -> Vec<Operand> {
        let halves = |words: Vec<Operand>| [words[0], words.get(1).copied().unwrap_or(words[0])];
        let a = halves(self.words(arguments[0]));
        let b = match arguments.get(1) {
            Some(&value) => halves(self.words(value)),
            None => [Operand::ZERO; 2],
        };
        if let Some(two) = logic_of(alu) {
            return [0, 1].map(|half| self.two(two, a[half], b[half])).to_vec();
        }
        match alu {
            Alu::Not => a.map(|word| self.one(Two::Not, word)).to_vec(),
            Alu::IAdd => self.wide_sum(a, b).to_vec(),
            Alu::ISub => self.wide_difference(a, b).to_vec(),
            Alu::INeg => self.wide_difference([Operand::ZERO; 2], a).to_vec(),
            Alu::IEqual | Alu::INotEqual => {
                let [low, high] = [0, 1].map(|half| self.two(Two::Xor, a[half], b[half]));
                let differing = self.two(Two::Or, low, high);
                let condition = match alu {
                    Alu::IEqual => Condition::Equal,
                    _ => Condition::NotEqual,
                };
                let answer = self.compare(Compared::Unsigned, condition, differing, Operand::ZERO);
                alloc::vec![answer]
            }
            Alu::ULess | Alu::SLess => {
                let compared = match alu {
                    Alu::SLess => Compared::Signed,
                    _ => Compared::Unsigned,
                };
                let is_less = self.compare(compared, Condition::Less, a[1], b[1]);
                let is_same = self.compare(Compared::Unsigned, Condition::Equal, a[1], b[1]);
                let is_less_below = self.compare(Compared::Unsigned, Condition::Less, a[0], b[0]);
                alloc::vec![self.select(is_same, is_less_below, is_less)]
            }
            _ => {
                self.unsupported("arithmetic written out before");
                alloc::vec![Operand::ZERO; 2]
            }
        }
    }

    /// `a` and `b`, words of each lane, combined.
    pub(super) fn combined(&mut self, combine: Combine, a: Operand, b: Operand) -> Operand {
        let two = match combine {
            Combine::IMul => return self.multiplied(a, b),
            Combine::IAdd => Two::Add,
            Combine::FAdd => Two::FAdd,
            Combine::FMul => Two::FMul,
            Combine::UMin => Two::UMin,
            Combine::SMin => Two::SMin,
            Combine::FMin => Two::FMin,
            Combine::UMax => Two::UMax,
            Combine::SMax => Two::SMax,
            Combine::FMax => Two::FMax,
            Combine::And => Two::And,
            Combine::Or => Two::Or,
            Combine::Xor => Two::Xor,
        };
        self.two(two, a, b)
    }

    pub(super) fn derivative(&mut self, result: Value, derivative: Derivative, value: Value) {
        let width = self.width(value);
        let word = self.plain_float(value);
        let word = match width {
            Width::W16 => self.converted(word, Type::F16, Type::F32, Rounding::ToZero),
            _ => word,
        };
        let from = self.in_vector(&[word]);
        let opcode = Opcode::Change {
            is_vertical: derivative.vertical,
            is_fine: derivative.fine,
        };
        let changed: Register = self.register(1);
        self.push(AdrenoInstruction::new(
            opcode,
            Some(changed),
            &[Operand::of(from)],
        ));
        let changed = Operand::of(changed);
        let changed = match width {
            Width::W16 => self.converted(changed, Type::F32, Type::F16, Rounding::Nearest),
            _ => changed,
        };
        self.keep_one(result, changed);
    }
}
