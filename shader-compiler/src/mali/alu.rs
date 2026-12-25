//! Arithmetic.

use super::instruction::{
    Clamp, Condition, From, Joined, Logic, MaliInstruction, Number, One, Opcode, Operand, Part,
    Purpose, Rounding, Shift, Truth, Two, Wide, small_constant, small_half,
};
use super::select::{Selector, part_of, words_of};
use crate::fold::{float_bits, half_to_double};
use crate::ir::{Alu, Combine, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

const ALL_ONES: Operand = Operand::word(u32::MAX);
const NOT_SHIFTED: Operand = Operand::count(0);

/// What a comparison asks for, and of which numbers.
const fn question_of(alu: Alu) -> Option<(Number, Condition)> {
    Some(match alu {
        Alu::FLess => (Number::Float, Condition::Less),
        Alu::FLessEqual => (Number::Float, Condition::LessEqual),
        Alu::FEqual => (Number::Float, Condition::Equal),
        Alu::FNotEqual => (Number::Float, Condition::NotEqual),
        Alu::ULess => (Number::Unsigned, Condition::Less),
        Alu::SLess => (Number::Signed, Condition::Less),
        Alu::IEqual => (Number::Unsigned, Condition::Equal),
        Alu::INotEqual => (Number::Unsigned, Condition::NotEqual),
        _ => return None,
    })
}

/// How the first of two numbers compares with the second where it is the one that is kept.
const fn extreme_of(alu: Alu) -> Option<(Number, Condition)> {
    Some(match alu {
        Alu::UMin => (Number::Unsigned, Condition::Less),
        Alu::UMax => (Number::Unsigned, Condition::Greater),
        Alu::SMin => (Number::Signed, Condition::Less),
        Alu::SMax => (Number::Signed, Condition::Greater),
        _ => return None,
    })
}

const fn logic_of(alu: Alu) -> Option<Logic> {
    Some(match alu {
        Alu::And => Logic::And,
        Alu::Or => Logic::Or,
        Alu::Xor => Logic::Xor,
        _ => return None,
    })
}

const fn shift_of(alu: Alu) -> Option<Shift> {
    Some(match alu {
        Alu::ShiftLeft => Shift::Left,
        Alu::ShiftRight => Shift::Right,
        Alu::ShiftRightSigned => Shift::RightSigned,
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

const fn plain_logic(logic: Logic, shift: Shift) -> Opcode {
    Opcode::Logic {
        logic,
        shift,
        is_wide: false,
        turns_last: false,
        turns_result: false,
    }
}

const fn wide_logic(logic: Logic, shift: Shift, turns_result: bool) -> Opcode {
    Opcode::Logic {
        logic,
        shift,
        is_wide: true,
        turns_last: false,
        turns_result,
    }
}

/// A float whose bits are known, by the name of a constant or of its negative.
fn float_constant(bits: u32, is_half: bool) -> Operand {
    const SIGN: u32 = 1 << 31;
    const HALF_SIGN: u16 = 1 << 15;
    if !is_half {
        let is_named = small_constant(bits).is_some() || small_constant(bits ^ SIGN).is_none();
        return match is_named {
            true => Operand::word(bits),
            false => Operand::word(bits ^ SIGN).negated(),
        };
    }
    let half = bits as u16;
    if let Some((word, part)) = small_half(half) {
        return Operand::word(word).part(part);
    }
    match small_half(half ^ HALF_SIGN) {
        Some((word, part)) => Operand::word(word).part(part).negated(),
        None => Operand::word(half.into()).part(Part::Low),
    }
}

impl Selector<'_> {
    pub(super) fn one(&mut self, one: One, a: Operand) -> Operand {
        self.compute(Opcode::One(one), &[a])
    }

    pub(super) fn two(&mut self, two: Two, number: Number, a: Operand, b: Operand) -> Operand {
        self.compute(Opcode::Two(two, number), &[a, b])
    }

    pub(super) fn add(&mut self, a: Operand, b: Operand) -> Operand {
        for (word, other) in [(a, b), (b, a)] {
            if let From::Bits(bits) = other.from
                && other.is_plain()
                && word.is_plain()
                && small_constant(bits).is_none()
                && !matches!(word.from, From::Bits(_))
            {
                let result = self.register(1);
                let own = MaliInstruction::new(Opcode::AddImmediate, Some(result), &[word]);
                self.emit(own.with(bits));
                return Operand::of(result);
            }
        }
        self.two(Two::Add, Number::Unsigned, a, b)
    }

    pub(super) fn subtract(&mut self, a: Operand, b: Operand) -> Operand {
        if let From::Bits(bits) = b.from
            && b.is_plain()
        {
            return self.add(a, Operand::word(bits.wrapping_neg()));
        }
        self.two(Two::Subtract, Number::Unsigned, a, b)
    }

    pub(super) fn fused(&mut self, a: Operand, b: Operand, added: Operand) -> Operand {
        self.compute(Opcode::MultiplyAdd(Number::Float), &[a, b, added])
    }

    /// 1 where a comparison holds and 0 where it doesn't.
    pub(super) fn compare(
        &mut self,
        number: Number,
        condition: Condition,
        a: Operand,
        b: Operand,
    ) -> Operand {
        self.truth(number, condition, [a, b], Truth::One)
    }

    /// `gives` where a comparison holds and 0 where it doesn't.
    pub(super) fn truth(
        &mut self,
        number: Number,
        condition: Condition,
        [a, b]: [Operand; 2],
        gives: Truth,
    ) -> Operand {
        let opcode = Opcode::Compare {
            number,
            condition,
            gives,
            joined: Joined::Or,
        };
        self.compute(opcode, &[a, b, Operand::ZERO])
    }

    /// The first operand where `truth` isn't zero, the second elsewhere.
    pub(super) fn select(&mut self, truth: Operand, when: Operand, otherwise: Operand) -> Operand {
        let opcode = Opcode::Choose(Number::Unsigned, Condition::NotEqual);
        self.compute(opcode, &[truth, Operand::ZERO, when, otherwise])
    }

    pub(super) fn logic(&mut self, logic: Logic, a: Operand, b: Operand) -> Operand {
        self.compute(plain_logic(logic, Shift::Left), &[a, NOT_SHIFTED, b])
    }

    /// `word` moved by `by` bits, below 32.
    pub(super) fn shifted_by(&mut self, shift: Shift, word: Operand, by: u8) -> Operand {
        let operands = [word, Operand::count(by), Operand::ZERO];
        self.compute(plain_logic(Logic::Or, shift), &operands)
    }

    /// `word` moved up by `by` bits, with the bits of `below` in it too.
    pub(super) fn above(&mut self, word: Operand, by: u8, below: Operand) -> Operand {
        let operands = [word, Operand::count(by), below];
        self.compute(plain_logic(Logic::Or, Shift::Left), &operands)
    }

    /// The lower halves, or the parts that are named, of two words in one.
    pub(super) fn halves(&mut self, low: Operand, high: Operand) -> Operand {
        self.two(Two::JoinHalves, Number::Unsigned, low, high)
    }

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
            return float_constant(if is_negated { bits ^ sign } else { bits }, is_half);
        }
        let word = self.read(from);
        Operand {
            is_negated,
            is_absolute,
            ..part_of(word, self.width(from))
        }
    }

    /// `value` as an operand of an instruction on whole floats that can read a half.
    fn float_or_half(&mut self, value: Value) -> Operand {
        match (self.width(value), self.known[value.index()]) {
            (Width::W16, Some(bits)) => {
                let number = half_to_double(bits as u16);
                float_constant(float_bits(number, Width::W32) as u32, false)
            }
            _ => self.float(value),
        }
    }

    /// `value` as a float of 32 bits, for an instruction that reads no halves.
    pub(super) fn whole_float(&mut self, value: Value) -> Operand {
        let operand = self.float_or_half(value);
        match operand.part {
            Part::Whole => operand,
            _ => self.two(Two::Add, Number::Float, operand, Operand::MINUS_ZERO),
        }
    }

    /// The same with its sign as it is, for one that takes nothing but a word.
    fn plain_float(&mut self, value: Value) -> Operand {
        let operand = self.whole_float(value);
        match operand.is_plain() {
            true => operand,
            false => self.two(Two::Add, Number::Float, operand, Operand::MINUS_ZERO),
        }
    }

    /// The half next to a float of 32 bits.
    pub(super) fn narrowed(&mut self, word: Operand) -> Operand {
        let result = self.register(1);
        let opcode = Opcode::Two(Two::Add, Number::Float);
        let operands = [word, Operand::MINUS_ZERO];
        self.emit(MaliInstruction::new(opcode, Some(result), &operands).halved());
        Operand::of(result)
    }

    /// The factors of `value`, where nothing else needs their product.
    fn product(&self, value: Value) -> Option<[Value; 2]> {
        let maker = self.makers[value.index()]?;
        let is_alone = self.uses[value.index()] == 1 && self.known[value.index()].is_none();
        match *maker.arguments.as_slice() {
            [a, b] if maker.alu == Alu::FMul && is_alone && !maker.is_exact => Some([a, b]),
            _ => None,
        }
    }

    pub(super) fn alu(&mut self, result: Value, alu: Alu, arguments: &[Value], is_exact: bool) {
        let from = self.width(arguments[0]);
        let to = self.width(result);
        let words = match alu {
            Alu::Join => {
                let [low, high] = [arguments[0], arguments[1]].map(|value| self.read(value));
                match from {
                    Width::W32 => alloc::vec![low, high],
                    Width::W16 => {
                        let [low, high] = [low, high].map(|word| word.part(Part::Low));
                        alloc::vec![self.halves(low, high)]
                    }
                    _ => {
                        let low = self.filled(low, from, false);
                        alloc::vec![self.above(high, from.bits() as u8, low)]
                    }
                }
            }
            Alu::Low => alloc::vec![self.read(arguments[0])],
            Alu::High => {
                let words = self.words(arguments[0]);
                match from {
                    Width::W64 => alloc::vec![words[1]],
                    _ => {
                        let by = (from.bits() / 2) as u8;
                        alloc::vec![self.shifted_by(Shift::Right, words[0], by)]
                    }
                }
            }
            Alu::Select => self.chosen(arguments),
            Alu::UToU | Alu::SToS => self.resized(alu, arguments[0], to),
            _ if from == Width::W64 => self.wide(alu, arguments),
            _ => alloc::vec![self.single(alu, arguments, from, to, is_exact)],
        };
        let words = &words[..usize::from(words_of(to)).min(words.len())];
        self.keep_all(result, words);
    }

    fn chosen(&mut self, arguments: &[Value]) -> Vec<Operand> {
        let condition = arguments[0];
        let maker = self.makers[condition.index()];
        let is_alone = self.uses[condition.index()] == 1 && self.known[condition.index()].is_none();
        let asked = maker
            .filter(|_| is_alone)
            .and_then(|maker| self.question(maker.alu, maker.arguments.as_slice()))
            .filter(|(_, _, operands)| operands.iter().all(|operand| operand.is_plain()));
        let (number, condition, [a, b]) = match asked {
            Some(asked) => asked,
            None => {
                let truth = self.read(condition);
                let operands = [truth, Operand::ZERO];
                (Number::Unsigned, Condition::NotEqual, operands)
            }
        };
        let [when, otherwise] = [arguments[1], arguments[2]].map(|value| self.words(value));
        when.into_iter()
            .zip(otherwise)
            .map(|(when, otherwise)| {
                let opcode = Opcode::Choose(number, condition);
                self.compute(opcode, &[a, b, when, otherwise])
            })
            .collect()
    }

    /// `word`, whose lower bits are a number of `width`, with those above filled in.
    pub(super) fn filled(&mut self, word: Operand, width: Width, is_signed: bool) -> Operand {
        if width.bits() >= Width::W32.bits() || width == Width::Bool {
            return word;
        }
        if let From::Bits(bits) = word.from {
            let above = Width::W32.bits() - width.bits();
            return Operand::word(match is_signed {
                true => ((bits << above) as i32 >> above) as u32,
                false => bits << above >> above,
            });
        }
        self.one(One::Widen { is_signed }, part_of(word, width))
    }

    /// A whole number or a truth as one of another width.
    fn resized(&mut self, alu: Alu, value: Value, to: Width) -> Vec<Operand> {
        const TOP: u8 = 31;
        const ONE: Operand = Operand::word(1);
        let from = self.width(value);
        let is_signed = alu == Alu::SToS;
        let word = self.read(value);
        if to == Width::Bool {
            return alloc::vec![self.logic(Logic::And, word, ONE)];
        }
        if to.bits() <= from.bits() {
            return self.words(value);
        }
        let low = match from {
            Width::Bool if is_signed => self.subtract(Operand::ZERO, word),
            _ => self.filled(word, from, is_signed),
        };
        if to != Width::W64 {
            return alloc::vec![low];
        }
        let high = match is_signed {
            true => self.shifted_by(Shift::RightSigned, low, TOP),
            false => Operand::ZERO,
        };
        alloc::vec![low, high]
    }

    /// What `alu` asks of numbers of 32 bits or fewer, and the operands for it.
    pub(super) fn question(
        &mut self,
        alu: Alu,
        arguments: &[Value],
    ) -> Option<(Number, Condition, [Operand; 2])> {
        let (number, condition) = question_of(alu)?;
        let width = self.width(arguments[0]);
        if width == Width::W64 {
            return None;
        }
        let operands = [arguments[0], arguments[1]].map(|value| {
            if number == Number::Float {
                return self.float_or_half(value);
            }
            let word = self.read(value);
            match word.from {
                From::Bits(_) => self.filled(word, width, number == Number::Signed),
                _ => part_of(word, width),
            }
        });
        Some((number, condition, operands))
    }

    /// Arithmetic on numbers of 32 bits or fewer with a result of one word.
    fn single(
        &mut self,
        alu: Alu,
        arguments: &[Value],
        from: Width,
        to: Width,
        is_exact: bool,
    ) -> Operand {
        if let Some((number, condition, [a, b])) = self.question(alu, arguments) {
            return self.compare(number, condition, a, b);
        }
        if let Some(answer) = self.float_arithmetic(alu, arguments, from, is_exact) {
            return answer;
        }
        if let Some(answer) = self.converted(alu, arguments[0], from, to) {
            return answer;
        }
        self.whole(alu, arguments, from)
    }

    /// Arithmetic with floats of 16 or 32 bits that gives such.
    fn float_arithmetic(
        &mut self,
        alu: Alu,
        arguments: &[Value],
        width: Width,
        is_exact: bool,
    ) -> Option<Operand> {
        let number = match width {
            Width::W16 => Number::Halves,
            _ => Number::Float,
        };
        let sum = Opcode::MultiplyAdd(number);
        if alu == Alu::FAdd && !is_exact {
            for (product, added) in [(arguments[0], arguments[1]), (arguments[1], arguments[0])] {
                if let Some([a, b]) = self.product(product) {
                    let operands = [a, b, added].map(|value| self.float(value));
                    return Some(self.compute(sum, &operands));
                }
            }
        }
        Some(match alu {
            Alu::FAdd | Alu::FMin | Alu::FMax => {
                let two = match alu {
                    Alu::FAdd => Two::Add,
                    Alu::FMin => Two::Least,
                    _ => Two::Most,
                };
                let [a, b] = [arguments[0], arguments[1]].map(|value| self.float(value));
                self.two(two, number, a, b)
            }
            Alu::FMul => {
                let [a, b] = [arguments[0], arguments[1]].map(|value| self.float(value));
                self.compute(sum, &[a, b, Operand::MINUS_ZERO])
            }
            Alu::Fma => {
                let operands: Vec<Operand> =
                    arguments.iter().map(|&value| self.float(value)).collect();
                self.compute(sum, &operands)
            }
            Alu::FNeg | Alu::FAbs => {
                let operand = self.float(arguments[0]);
                let operand = match alu {
                    Alu::FNeg => operand.negated(),
                    _ => operand.absolute(),
                };
                self.two(Two::Add, number, operand, Operand::MINUS_ZERO)
            }
            Alu::FSaturate => {
                let operands = [self.float(arguments[0]), Operand::MINUS_ZERO];
                let result = self.register(1);
                let opcode = Opcode::Two(Two::Add, number);
                let own = MaliInstruction::new(opcode, Some(result), &operands);
                self.emit(own.clamped(Clamp::BetweenZeroAndOne));
                Operand::of(result)
            }
            _ => return self.function(alu, arguments[0]),
        })
    }

    /// A function of one float of 32 bits.
    fn function(&mut self, alu: Alu, value: Value) -> Option<Operand> {
        if let Some(rounding) = rounding_of(alu) {
            let operand = self.whole_float(value);
            return Some(self.one(One::Round(rounding), operand));
        }
        if !matches!(
            alu,
            Alu::FReciprocal
                | Alu::FInverseSqrt
                | Alu::FSqrt
                | Alu::FExp2
                | Alu::FLog2
                | Alu::FSin
                | Alu::FCos
        ) {
            return None;
        }
        let x = self.plain_float(value);
        Some(match alu {
            Alu::FReciprocal => self.one(One::Reciprocal, x),
            Alu::FInverseSqrt => self.one(One::InverseRoot, x),
            Alu::FSqrt => self.root(x),
            Alu::FExp2 => self.power_of_two(x),
            Alu::FLog2 => self.logarithm(x),
            _ => self.sine(x, alu == Alu::FCos),
        })
    }

    fn root(&mut self, x: Operand) -> Operand {
        let part = self.one(One::Fraction(Purpose::Root), x);
        let inverse = self.one(One::InverseRoot, part);
        let exponent = self.one(One::Exponent(Purpose::Root), x);
        let scaled = Opcode::MultiplyAddScaled { is_root: true };
        self.compute(scaled, &[part, inverse, Operand::MINUS_ZERO, exponent])
    }

    fn power_of_two(&mut self, x: Operand) -> Operand {
        const FRACTION_BITS: Operand = Operand::word(24);
        let scaled = Opcode::MultiplyAddScaled { is_root: false };
        let operands = [x, Operand::float(1.0), Operand::MINUS_ZERO, FRACTION_BITS];
        let scaled = self.compute(scaled, &operands);
        let fixed = self.one(One::ToSigned(Rounding::Nearest), scaled);
        self.two(Two::Exponential, Number::Float, fixed, scaled)
    }

    fn logarithm(&mut self, x: Operand) -> Operand {
        let exponent = self.one(One::Exponent(Purpose::Logarithm), x);
        let exponent = self.one(One::FromSigned, exponent);
        let less_one = self.two(
            Two::AddScaled,
            Number::Float,
            Operand::float(1.0).negated(),
            x,
        );
        let entry = self.one(One::LogarithmEntry, x);
        self.fused(entry, less_one, exponent)
    }

    /// The sine or the cosine: that of the nearest of 64 places in a turn from a table, and the
    /// first terms of the series around it.
    fn sine(&mut self, x: Operand, is_cosine: bool) -> Operand {
        const ROUNDS_TO_PLACES: f32 = 786_432.0;
        const HALVED: Operand = Operand::word(u32::MAX);
        let quarters = core::f32::consts::FRAC_2_PI;
        let quarter = core::f32::consts::FRAC_PI_2;
        let bias = Operand::float(ROUNDS_TO_PLACES);
        let place = self.fused(x, Operand::float(quarters), bias);
        let rounded = self.two(Two::Add, Number::Float, place, bias.negated());
        let left = self.fused(rounded, Operand::float(-quarter), x);
        let [sine, cosine] = [One::SineEntry, One::CosineEntry].map(|entry| self.one(entry, place));
        let (own, slope) = match is_cosine {
            true => (cosine, sine.negated()),
            false => (sine, cosine),
        };
        let scaled = Opcode::MultiplyAddScaled { is_root: false };
        let half_square = self.compute(scaled, &[left, left, Operand::MINUS_ZERO, HALVED]);
        let bend = self.fused(half_square.negated(), own, Operand::MINUS_ZERO);
        let result = self.register(1);
        let more = Opcode::MultiplyAdd(Number::Float);
        let more = MaliInstruction::new(more, Some(result), &[left, slope, bend]);
        self.emit(more.clamped(Clamp::BetweenMinusOneAndOne));
        self.two(Two::Add, Number::Float, Operand::of(result), own)
    }

    fn converted(&mut self, alu: Alu, value: Value, from: Width, to: Width) -> Option<Operand> {
        Some(match alu {
            Alu::FToF if from == to => self.plain_float(value),
            Alu::FToF if to == Width::W16 => {
                let operand = self.whole_float(value);
                self.narrowed(operand)
            }
            Alu::FToF => self.whole_float(value),
            Alu::FToS | Alu::FToU => {
                let operand = self.whole_float(value);
                self.one(
                    match alu {
                        Alu::FToS => One::ToSigned(Rounding::ToZero),
                        _ => One::ToUnsigned(Rounding::ToZero),
                    },
                    operand,
                )
            }
            Alu::SToF | Alu::UToF => {
                let word = self.read(value);
                let whole = match alu {
                    Alu::SToF => One::FromSigned,
                    _ => One::FromUnsigned,
                };
                let float = self.one(whole, word);
                match to {
                    Width::W16 => self.narrowed(float),
                    _ => float,
                }
            }
            _ => return None,
        })
    }

    /// How far a shift goes, as the byte that instructions take it from.
    fn amount(&mut self, value: Value) -> Operand {
        const LAST: u64 = 31;
        match self.known[value.index()] {
            Some(bits) if self.width(value) != Width::W64 => Operand::count((bits & LAST) as u8),
            _ => self.read(value).part(Part::Byte(0)),
        }
    }

    /// The shift `value` came from, where nothing else needs it: which, of what and how far.
    fn shifted(&mut self, value: Value) -> Option<(Shift, Operand, Operand)> {
        let maker = self.makers[value.index()]?;
        let shift = shift_of(maker.alu)?;
        let is_alone = self.uses[value.index()] == 1 && self.known[value.index()].is_none();
        let &[number, by] = maker.arguments.as_slice() else {
            return None;
        };
        if !is_alone || self.width(value) != Width::W32 {
            return None;
        }
        let number = self.read(number);
        Some((shift, number, self.amount(by)))
    }

    /// `value`, or what it has the turned bits of.
    fn turned(&mut self, value: Value) -> (Operand, bool) {
        if self.known[value.index()].is_none()
            && let Some(maker) = self.makers[value.index()]
            && maker.alu == Alu::Not
            && self.width(value) != Width::Bool
        {
            return (self.read(maker.arguments.as_slice()[0]), true);
        }
        (self.read(value), false)
    }

    fn whole_logic(&mut self, logic: Logic, [a, b]: [Value; 2]) -> Operand {
        for (first, last) in [(a, b), (b, a)] {
            if let Some((shift, number, by)) = self.shifted(first) {
                let (last, turns_last) = self.turned(last);
                let opcode = Opcode::Logic {
                    logic,
                    shift,
                    is_wide: false,
                    turns_last,
                    turns_result: false,
                };
                return self.compute(opcode, &[number, by, last]);
            }
        }
        for (first, last) in [(a, b), (b, a)] {
            let (last, turns_last) = self.turned(last);
            if turns_last {
                let opcode = Opcode::Logic {
                    logic,
                    shift: Shift::Left,
                    is_wide: false,
                    turns_last,
                    turns_result: false,
                };
                let first = self.read(first);
                return self.compute(opcode, &[first, NOT_SHIFTED, last]);
            }
        }
        let [a, b] = [a, b].map(|value| self.read(value));
        self.logic(logic, a, b)
    }

    fn whole(&mut self, alu: Alu, arguments: &[Value], width: Width) -> Operand {
        if let (Some(logic), &[a, b]) = (logic_of(alu), arguments) {
            return self.whole_logic(logic, [a, b]);
        }
        let a = self.read(arguments[0]);
        if let (Some(shift), Some(&by)) = (shift_of(alu), arguments.get(1)) {
            let by = self.amount(by);
            return self.compute(plain_logic(Logic::Or, shift), &[a, by, Operand::ZERO]);
        }
        let b = match arguments.get(1) {
            Some(&value) => self.read(value),
            None => Operand::ZERO,
        };
        if let Some((number, condition)) = extreme_of(alu) {
            return self.extreme(number, condition, a, b);
        }
        match alu {
            Alu::IAdd => self.add(a, b),
            Alu::ISub => self.subtract(a, b),
            Alu::INeg => self.subtract(Operand::ZERO, a),
            Alu::IMul => self.two(Two::Multiply, Number::Unsigned, a, b),
            Alu::UMulHigh | Alu::SMulHigh => {
                let product = self.wide_product(a, b, alu == Alu::SMulHigh);
                Operand::of(product.part(1, 1))
            }
            Alu::Not if width == Width::Bool => {
                self.compare(Number::Unsigned, Condition::Equal, a, Operand::ZERO)
            }
            Alu::Not => {
                let opcode = Opcode::Logic {
                    logic: Logic::Or,
                    shift: Shift::Left,
                    is_wide: false,
                    turns_last: false,
                    turns_result: true,
                };
                self.compute(opcode, &[a, NOT_SHIFTED, Operand::ZERO])
            }
            Alu::BitCount => self.one(One::CountBits, a),
            Alu::BitReverse => self.one(One::ReverseBits, a),
            Alu::FindLowest => {
                let place = self.lowest(a);
                let opcode = Opcode::Choose(Number::Unsigned, Condition::Equal);
                self.compute(opcode, &[a, Operand::ZERO, ALL_ONES, place])
            }
            Alu::FindHighest => self.highest(a),
            Alu::FindHighestSigned => {
                let differing = plain_logic(Logic::Xor, Shift::RightSigned);
                let differing = self.compute(differing, &[a, Operand::count(31), a]);
                self.highest(differing)
            }
            _ => {
                self.unsupported("arithmetic written out before");
                Operand::ZERO
            }
        }
    }

    fn extreme(&mut self, number: Number, condition: Condition, a: Operand, b: Operand) -> Operand {
        self.compute(Opcode::Choose(number, condition), &[a, b, a, b])
    }

    /// The place of the lowest one, or 32.
    pub(super) fn lowest(&mut self, word: Operand) -> Operand {
        let turned = self.one(One::ReverseBits, word);
        self.one(One::LeadingZeros, turned)
    }

    /// The place of the highest one, or all ones.
    fn highest(&mut self, word: Operand) -> Operand {
        const LAST: Operand = Operand::count(31);
        let above = self.one(One::LeadingZeros, word);
        self.two(Two::Subtract, Number::Unsigned, LAST, above)
    }

    /// The 64 bits of a product of two words.
    fn wide_product(&mut self, a: Operand, b: Operand, is_signed: bool) -> Register {
        let operands = [a, b].map(|word| self.in_even(word).part(Part::Widened));
        let opcode = Opcode::Wide {
            wide: Wide::Multiply,
            is_signed,
        };
        self.compute_several(opcode, &operands, 2)
    }

    /// The sum or the difference of two numbers of 64 bits, the second perhaps a word that is
    /// widened.
    pub(super) fn wide_sum(
        &mut self,
        wide: Wide,
        a: Operand,
        b: Operand,
        is_signed: bool,
    ) -> Register {
        self.compute_several(Opcode::Wide { wide, is_signed }, &[a, b], 2)
    }

    /// The word a number of 64 bits was widened from, and whether with its sign.
    fn widened(&mut self, value: Value) -> Option<(Operand, bool)> {
        let maker = self.makers[value.index()]?;
        let from = maker.arguments.as_slice()[0];
        let is_known = self.known[value.index()].is_some();
        let is_wider = matches!(maker.alu, Alu::UToU | Alu::SToS);
        if is_known || !is_wider || self.width(from) != Width::W32 {
            return None;
        }
        let word = self.read(from);
        let word = self.in_even(word).part(Part::Widened);
        Some((word, maker.alu == Alu::SToS))
    }

    fn wide(&mut self, alu: Alu, arguments: &[Value]) -> Vec<Operand> {
        if question_of(alu).is_some() {
            let [a, b] = [arguments[0], arguments[1]].map(|value| self.words(value));
            return alloc::vec![self.wide_comparison(alu, [a[0], a[1]], [b[0], b[1]])];
        }
        if alu == Alu::IAdd {
            for (a, b) in [(arguments[0], arguments[1]), (arguments[1], arguments[0])] {
                if let Some((word, is_signed)) = self.widened(b) {
                    let a = self.read_wide(a);
                    return Self::all_words(self.wide_sum(Wide::Add, a, word, is_signed));
                }
            }
        }
        let a = self.read_wide(arguments[0]);
        let zero = |selector: &mut Self| selector.wide_literal([0; 2]);
        if let (Some(logic), Some(&b)) = (logic_of(alu), arguments.get(1)) {
            let b = self.read_wide(b);
            let opcode = wide_logic(logic, Shift::Left, false);
            return Self::all_words(self.compute_several(opcode, &[a, NOT_SHIFTED, b], 2));
        }
        if let (Some(shift), Some(&by)) = (shift_of(alu), arguments.get(1)) {
            const LAST: u32 = 63;
            let by = match self.known[by.index()] {
                Some(bits) => Operand::word(bits as u32 & LAST),
                None => self.read(by),
            };
            let by = by.part(Part::Byte(0));
            let zero = zero(self);
            let opcode = wide_logic(Logic::Or, shift, false);
            return Self::all_words(self.compute_several(opcode, &[a, by, zero], 2));
        }
        let result = match (alu, arguments.get(1)) {
            (Alu::IAdd | Alu::ISub, Some(&b)) => {
                let b = self.read_wide(b);
                let wide = match alu {
                    Alu::IAdd => Wide::Add,
                    _ => Wide::Subtract,
                };
                self.wide_sum(wide, a, b, false)
            }
            (Alu::INeg, _) => {
                let zero = zero(self);
                self.wide_sum(Wide::Subtract, zero, a, false)
            }
            (Alu::Not, _) => {
                let zero = zero(self);
                let opcode = wide_logic(Logic::Or, Shift::Left, true);
                self.compute_several(opcode, &[a, NOT_SHIFTED, zero], 2)
            }
            _ => {
                self.unsupported("arithmetic written out before");
                return alloc::vec![Operand::ZERO; 2];
            }
        };
        Self::all_words(result)
    }

    /// Compares two numbers of 64 bits: their lower words, then the upper ones with what that
    /// gave.
    fn wide_comparison(&mut self, alu: Alu, a: [Operand; 2], b: [Operand; 2]) -> Operand {
        let (number, condition, below, joined) = match alu {
            Alu::IEqual => (
                Number::Unsigned,
                Condition::Equal,
                (Truth::One, Joined::Or),
                Joined::And,
            ),
            Alu::INotEqual => (
                Number::Unsigned,
                Condition::NotEqual,
                (Truth::One, Joined::Or),
                Joined::Or,
            ),
            _ => (
                match alu {
                    Alu::SLess => Number::Signed,
                    _ => Number::Unsigned,
                },
                Condition::Less,
                (Truth::Carried, Joined::Below),
                Joined::Below,
            ),
        };
        let first = Opcode::Compare {
            number: Number::Unsigned,
            condition,
            gives: below.0,
            joined: below.1,
        };
        let first = self.compute(first, &[a[0], b[0], Operand::ZERO]);
        let second = Opcode::Compare {
            number,
            condition,
            gives: Truth::One,
            joined,
        };
        self.compute(second, &[a[1], b[1], first])
    }

    /// `a` and `b`, words of each lane, combined.
    pub(super) fn combined(&mut self, combine: Combine, a: Operand, b: Operand) -> Operand {
        let extreme = match combine {
            Combine::UMin => extreme_of(Alu::UMin),
            Combine::UMax => extreme_of(Alu::UMax),
            Combine::SMin => extreme_of(Alu::SMin),
            Combine::SMax => extreme_of(Alu::SMax),
            _ => None,
        };
        if let Some((number, condition)) = extreme {
            return self.extreme(number, condition, a, b);
        }
        match combine {
            Combine::IMul => self.two(Two::Multiply, Number::Unsigned, a, b),
            Combine::FAdd => self.two(Two::Add, Number::Float, a, b),
            Combine::FMul => self.fused(a, b, Operand::MINUS_ZERO),
            Combine::FMin => self.two(Two::Least, Number::Float, a, b),
            Combine::FMax => self.two(Two::Most, Number::Float, a, b),
            Combine::And => self.logic(Logic::And, a, b),
            Combine::Or => self.logic(Logic::Or, a, b),
            Combine::Xor => self.logic(Logic::Xor, a, b),
            _ => self.add(a, b),
        }
    }
}
