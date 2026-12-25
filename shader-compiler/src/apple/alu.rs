//! Arithmetic.

use super::instruction::{
    AppleInstruction, BitFunction, Conversion, Field, From, Function, Opcode, Operand, Part,
    Question, Relation, Sum, table,
};
use super::select::{Selector, part_of, words_of};
use crate::fold::{float_bits, half_to_double};
use crate::ir::{Alu, Combine, Derivative, Value, Width};
use alloc::vec::Vec;

const ONE: Operand = Operand::word(1);

/// What a comparison asks.
const fn question_of(alu: Alu) -> Option<Question> {
    Some(match alu {
        Alu::FLess => Question::is(Relation::FloatLess),
        Alu::FLessEqual => Question::is(Relation::FloatLessEqual),
        Alu::FEqual => Question::is(Relation::FloatEqual),
        Alu::FNotEqual => Question::is(Relation::FloatEqual).inverted(),
        Alu::ULess => Question::is(Relation::Below),
        Alu::SLess => Question::is(Relation::Less),
        Alu::IEqual => Question::is(Relation::Equal),
        Alu::INotEqual => Question::is(Relation::Equal).inverted(),
        _ => return None,
    })
}

/// How the first of two numbers compares with the second where it is the one that is kept.
const fn extreme_of(alu: Alu) -> Option<Relation> {
    Some(match alu {
        Alu::UMin => Relation::Below,
        Alu::UMax => Relation::Above,
        Alu::SMin => Relation::Less,
        Alu::SMax => Relation::Greater,
        Alu::FMin => Relation::FloatLeast,
        Alu::FMax => Relation::FloatMost,
        _ => return None,
    })
}

const fn logic_of(alu: Alu) -> Option<u8> {
    Some(match alu {
        Alu::And => table::AND,
        Alu::Or => table::OR,
        Alu::Xor => table::XOR,
        _ => return None,
    })
}

const fn function_of(alu: Alu) -> Option<Function> {
    Some(match alu {
        Alu::FFloor => Function::Floor,
        Alu::FCeil => Function::Ceiling,
        Alu::FTruncate => Function::Truncate,
        Alu::FRoundEven => Function::RoundEven,
        Alu::FReciprocal => Function::Reciprocal,
        Alu::FInverseSqrt => Function::InverseRoot,
        Alu::FExp2 => Function::Exponential,
        Alu::FLog2 => Function::Logarithm,
        _ => return None,
    })
}

impl Selector<'_> {
    pub(super) fn add(&mut self, a: Operand, b: Operand) -> Operand {
        self.compute(Opcode::Add(0), &[a, b])
    }

    pub(super) fn subtract(&mut self, a: Operand, b: Operand) -> Operand {
        self.compute(Opcode::Add(0), &[a, b.negated()])
    }

    pub(super) fn logic(&mut self, table: u8, a: Operand, b: Operand) -> Operand {
        self.compute(Opcode::Logic(table), &[a, b])
    }

    pub(super) fn sum(&mut self, sum: Sum, operands: &[Operand]) -> Operand {
        self.compute(Opcode::Sum(sum), operands)
    }

    pub(super) fn function(&mut self, function: Function, a: Operand) -> Operand {
        self.compute(Opcode::Function(function), &[a])
    }

    pub(super) fn bits(&mut self, function: BitFunction, a: Operand) -> Operand {
        self.compute(Opcode::Bits(function), &[a])
    }

    /// `word` moved up by `by` bits, below 32.
    pub(super) fn moved_up(&mut self, word: Operand, by: Operand) -> Operand {
        self.compute(Opcode::Field(Field::Insert), &[Operand::ZERO, word, by])
    }

    /// `word` moved down by `by` bits, below 32, and `count` of its bits, or all for zero.
    pub(super) fn field(&mut self, word: Operand, by: Operand, count: u8) -> Operand {
        let opcode = Opcode::Field(Field::Extract(count));
        self.compute(opcode, &[Operand::ZERO, word, by])
    }

    /// The third operand where `question` is answered with yes, the fourth elsewhere.
    pub(super) fn choose(
        &mut self,
        question: Question,
        [a, b]: [Operand; 2],
        [when, otherwise]: [Operand; 2],
    ) -> Operand {
        let (when, otherwise) = match question.is_inverted {
            true => (otherwise, when),
            false => (when, otherwise),
        };
        let opcode = Opcode::Choose(question.relation);
        self.compute(opcode, &[a, b, when, otherwise])
    }

    /// 1 where `question` is answered with yes and 0 where it isn't.
    pub(super) fn answer(&mut self, question: Question, operands: [Operand; 2]) -> Operand {
        self.choose(question, operands, [ONE, Operand::ZERO])
    }

    /// `value` as a float operand, with what only changes its sign taken into it.
    fn float(&mut self, value: Value) -> Operand {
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
        let operand = match self.known[from.index()] {
            Some(bits) => self.float_constant(bits as u32, is_half),
            None => {
                let word = self.read(from);
                part_of(word, self.width(from))
            }
        };
        Operand {
            is_negated,
            is_absolute,
            ..operand
        }
    }

    /// A float whose bits are known, as the number itself where eight bits can say it.
    fn float_constant(&mut self, bits: u32, is_half: bool) -> Operand {
        if !is_half {
            return Operand::float(f32::from_bits(bits));
        }
        let number = half_to_double(bits as u16);
        let whole = float_bits(number, Width::W32) as u32;
        match super::instruction::small_float(whole) {
            Some(_) => Operand::float(f32::from_bits(whole)),
            None => Operand::word(bits & 0xFFFF | bits << 16).part(Part::Low),
        }
    }

    /// `value` with its sign as it is, for an instruction that takes nothing but a word.
    pub(super) fn plain_float(&mut self, value: Value) -> Operand {
        let operand = self.float(value);
        if operand.is_negated || operand.is_absolute {
            let word = self.sum(Sum::Add, &[operand, Operand::MINUS_ZERO]);
            if self.width(value) != Width::W16 {
                return word;
            }
            return self.narrowed(word).part(Part::Low);
        }
        operand
    }

    /// The half next to a float of 32 bits.
    fn narrowed(&mut self, word: Operand) -> Operand {
        let operands = [word, Operand::MINUS_ZERO];
        self.float_result(Opcode::Sum(Sum::Add), Width::W16, &operands)
    }

    /// The result of an instruction on floats, a half or a word.
    fn float_result(&mut self, opcode: Opcode, width: Width, operands: &[Operand]) -> Operand {
        if width != Width::W16 {
            return self.compute(opcode, operands);
        }
        let result = self.register(1);
        self.emit(AppleInstruction::new(opcode, Some(result), operands).halved());
        Operand::of(result)
    }

    /// The factors of `value`, where nothing else needs their product.
    fn product(&self, value: Value, alu: Alu) -> Option<[Value; 2]> {
        let maker = self.makers[value.index()]?;
        let is_alone = self.uses[value.index()] == 1 && self.known[value.index()].is_none();
        match *maker.arguments.as_slice() {
            [a, b] if maker.alu == alu && is_alone && !maker.is_exact => Some([a, b]),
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
                    _ => {
                        let low = self.filled(low, from, false);
                        let high = self.filled(high, from, false);
                        let up = self.moved_up(high, Operand::word(from.bits()));
                        alloc::vec![self.logic(table::OR, low, up)]
                    }
                }
            }
            Alu::Low => alloc::vec![self.read(arguments[0])],
            Alu::High => {
                let words = self.words(arguments[0]);
                match from {
                    Width::W64 => alloc::vec![words[1]],
                    _ => {
                        let by = Operand::word(from.bits() / 2);
                        alloc::vec![self.field(words[0], by, 0)]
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
        let (question, asked) = self.ask(arguments[0]);
        let [when, otherwise] = [arguments[1], arguments[2]].map(|value| self.words(value));
        when.into_iter()
            .zip(otherwise)
            .map(|(when, otherwise)| self.choose(question, asked, [when, otherwise]))
            .collect()
    }

    /// `word`, whose lower bits are a number of `width`, with those above filled in.
    pub(super) fn filled(&mut self, word: Operand, width: Width, is_signed: bool) -> Operand {
        const BYTE: Operand = Operand::word(0xFF);
        const ABOVE_BYTE: Operand = Operand::word(24);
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
        match (width, is_signed) {
            (Width::W8, false) => self.logic(table::AND, word, BYTE),
            (Width::W8, true) => {
                let up = self.moved_up(word, ABOVE_BYTE);
                self.compute(Opcode::Field(Field::ShiftSigned), &[up, ABOVE_BYTE])
            }
            (_, false) => self.logic(table::FIRST, word.part(Part::Low), Operand::ZERO),
            (_, true) => self.add(word.part(Part::Low).signed(true), Operand::ZERO),
        }
    }

    /// A whole number or a truth as one of another width.
    fn resized(&mut self, alu: Alu, value: Value, to: Width) -> Vec<Operand> {
        const TOP: Operand = Operand::word(31);
        let from = self.width(value);
        let is_signed = alu == Alu::SToS;
        let word = self.read(value);
        if to == Width::Bool {
            return alloc::vec![self.logic(table::AND, word, ONE)];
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
            true => self.compute(Opcode::Field(Field::ShiftSigned), &[low, TOP]),
            false => Operand::ZERO,
        };
        alloc::vec![low, high]
    }

    /// What `alu` asks of numbers of 32 bits or fewer, and the operands for it.
    pub(super) fn question(
        &mut self,
        alu: Alu,
        arguments: &[Value],
    ) -> Option<(Question, [Operand; 2])> {
        let question = question_of(alu)?;
        let width = self.width(arguments[0]);
        if width == Width::W64 {
            return None;
        }
        let operands = [arguments[0], arguments[1]].map(|value| {
            if question.relation.is_float() {
                return self.float(value);
            }
            let word = self.read(value);
            self.filled(word, width, question.relation.is_signed())
        });
        Some((question, operands))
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
        if let Some((question, operands)) = self.question(alu, arguments) {
            return self.answer(question, operands);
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
        if let Some(function) = function_of(alu) {
            let operand = self.float(arguments[0]);
            return Some(self.float_result(Opcode::Function(function), width, &[operand]));
        }
        if alu == Alu::FAdd && !is_exact {
            for (product, added) in [(arguments[0], arguments[1]), (arguments[1], arguments[0])] {
                if let Some([a, b]) = self.product(product, Alu::FMul) {
                    let operands = [a, b, added].map(|value| self.float(value));
                    let opcode = Opcode::Sum(Sum::MultiplyAdd);
                    return Some(self.float_result(opcode, width, &operands));
                }
            }
        }
        Some(match alu {
            Alu::FAdd | Alu::FMul | Alu::Fma => {
                let sum = match alu {
                    Alu::FAdd => Sum::Add,
                    Alu::FMul => Sum::Multiply,
                    _ => Sum::MultiplyAdd,
                };
                let operands: Vec<Operand> =
                    arguments.iter().map(|&value| self.float(value)).collect();
                self.float_result(Opcode::Sum(sum), width, &operands)
            }
            Alu::FNeg | Alu::FAbs => {
                let operand = self.float(arguments[0]);
                let operand = match alu {
                    Alu::FNeg => operand.negated(),
                    _ => operand.absolute(),
                };
                let operands = [operand, Operand::MINUS_ZERO];
                self.float_result(Opcode::Sum(Sum::Add), width, &operands)
            }
            Alu::FSaturate => {
                let operands = [self.float(arguments[0]), Operand::MINUS_ZERO];
                let result = self.register(1);
                let opcode = Opcode::Sum(Sum::Add);
                let own = AppleInstruction::new(opcode, Some(result), &operands).clamped();
                self.emit(match width {
                    Width::W16 => own.halved(),
                    _ => own,
                });
                Operand::of(result)
            }
            Alu::FMin | Alu::FMax => {
                let relation = match alu {
                    Alu::FMin => Relation::FloatLeast,
                    _ => Relation::FloatMost,
                };
                let asked = [arguments[0], arguments[1]].map(|value| self.plain_float(value));
                let [a, b] = [0, 1].map(|at| self.chosen_part(asked[at], arguments[at]));
                let operands = [asked[0], asked[1], a, b];
                self.float_result(Opcode::Choose(relation), width, &operands)
            }
            Alu::FSqrt => {
                let operand = self.float(arguments[0]);
                let factor = Opcode::Function(Function::RootFactor);
                let factor = self.float_result(factor, width, &[operand]);
                let factor = part_of(factor, width);
                self.float_result(Opcode::Sum(Sum::Multiply), width, &[operand, factor])
            }
            Alu::FSin | Alu::FCos => {
                let operand = self.float(arguments[0]);
                self.sine(operand, alu == Alu::FCos)
            }
            _ => return None,
        })
    }

    /// A float that was compared as what a choice gives, which takes a number's bits.
    fn chosen_part(&mut self, operand: Operand, value: Value) -> Operand {
        match (operand.from, self.known[value.index()]) {
            (From::Float(_), Some(bits)) if self.width(value) == Width::W16 => {
                let bits = bits as u32 & 0xFFFF;
                Operand::word(bits | bits << 16).part(Part::Low)
            }
            (From::Float(bits), _) => Operand::word(bits),
            _ => operand,
        }
    }

    /// The sine or the cosine, which the hardware has over quarter turns from zero to four.
    fn sine(&mut self, x: Operand, is_cosine: bool) -> Operand {
        const TURNS: f32 = 1.0 / core::f32::consts::TAU;
        let more = match is_cosine {
            true => Operand::float(0.25),
            false => Operand::MINUS_ZERO,
        };
        let turns = self.sum(Sum::MultiplyAdd, &[x, Operand::float(TURNS), more]);
        let whole = self.function(Function::Floor, turns);
        let part = self.sum(Sum::Add, &[turns, whole.negated()]);
        let quarters = self.sum(Sum::Multiply, &[part, Operand::float(4.0)]);
        let place = self.function(Function::SinePlace, quarters);
        let over = self.function(Function::SineOverPlace, place);
        self.sum(Sum::Multiply, &[over, place])
    }

    fn converted(&mut self, alu: Alu, value: Value, from: Width, to: Width) -> Option<Operand> {
        Some(match alu {
            Alu::FToF if from == to => self.plain_float(value),
            Alu::FToF => {
                let operands = [self.float(value), Operand::MINUS_ZERO];
                self.float_result(Opcode::Sum(Sum::Add), to, &operands)
            }
            Alu::FToS | Alu::FToU => {
                let operand = match self.known[value.index()] {
                    Some(bits) => {
                        let number = crate::fold::float_value(bits, from);
                        Operand::word(float_bits(number, Width::W32) as u32)
                    }
                    None => self.plain_float(value),
                };
                let conversion = match alu {
                    Alu::FToS => Conversion::ToSigned,
                    _ => Conversion::ToUnsigned,
                };
                self.compute(Opcode::Convert(conversion), &[operand])
            }
            Alu::SToF | Alu::UToF => {
                let word = self.read(value);
                let conversion = match alu {
                    Alu::SToF => Conversion::FromSigned,
                    _ => Conversion::FromUnsigned,
                };
                self.float_result(Opcode::Convert(conversion), to, &[word])
            }
            _ => return None,
        })
    }

    /// How far a shift goes, below 32.
    fn amount(&mut self, value: Value) -> Operand {
        const LAST: Operand = Operand::word(31);
        let word = self.read(value);
        match word.from {
            From::Bits(bits) => Operand::word(bits & 31),
            _ => self.logic(table::AND, word, LAST),
        }
    }

    /// The number a shift up by at most four bits moves, where nothing else needs the result.
    fn moved_little(&mut self, value: Value) -> Option<(Operand, u8)> {
        const MOST: u64 = 4;
        let [number, by] = self.product(value, Alu::ShiftLeft)?;
        let by = self.known[by.index()].filter(|&by| by <= MOST)?;
        (self.width(value) == Width::W32).then(|| (self.read(number), by as u8))
    }

    /// The bits of a number moved down and the lowest ones taken, in one instruction.
    fn shifted_field(&mut self, arguments: &[Value]) -> Option<Operand> {
        for (moved, mask) in [(arguments[0], arguments[1]), (arguments[1], arguments[0])] {
            let mask = self.known[mask.index()].map(|mask| mask as u32);
            let count = mask.map_or(0, u32::trailing_ones);
            let is_field = mask.is_some_and(|mask| mask != 0 && mask >> count == 0);
            if is_field
                && (1..32).contains(&count)
                && self.width(moved) == Width::W32
                && let Some([number, by]) = self.product(moved, Alu::ShiftRight)
                && let Some(by) = self.known[by.index()]
            {
                let number = self.read(number);
                return Some(self.field(number, Operand::word(by as u32 & 31), count as u8));
            }
        }
        None
    }

    /// A sum of whole numbers, with a product or a small shift taken into it.
    fn whole_sum(&mut self, [a, b]: [Value; 2], takes_away: bool, width: Width) -> Operand {
        let sign = |operand: Operand| match takes_away {
            true => operand.negated(),
            false => operand,
        };
        if width == Width::W32 {
            if let Some([x, y]) = self.product(a, Alu::IMul) {
                let operands = [x, y, b].map(|value| self.read(value));
                let operands = [operands[0], operands[1], sign(operands[2])];
                return self.compute(Opcode::MultiplyAdd(0), &operands);
            }
            for (added, moved) in [(a, b), (b, a)] {
                if (moved == b || !takes_away)
                    && let Some((number, by)) = self.moved_little(moved)
                {
                    let added = self.read(added);
                    return self.compute(Opcode::Add(by), &[added, sign(number)]);
                }
            }
        }
        let [a, b] = [a, b].map(|value| self.read(value));
        self.compute(Opcode::Add(0), &[a, sign(b)])
    }

    fn whole(&mut self, alu: Alu, arguments: &[Value], width: Width) -> Operand {
        match (alu, arguments) {
            (Alu::IAdd | Alu::ISub, &[a, b]) => {
                return self.whole_sum([a, b], alu == Alu::ISub, width);
            }
            (Alu::And, _) => {
                if let Some(field) = self.shifted_field(arguments) {
                    return field;
                }
            }
            _ => {}
        }
        let a = self.read(arguments[0]);
        if let (Alu::ShiftLeft | Alu::ShiftRight | Alu::ShiftRightSigned, Some(&by)) =
            (alu, arguments.get(1))
        {
            let by = self.amount(by);
            return match alu {
                Alu::ShiftLeft => self.moved_up(a, by),
                Alu::ShiftRight => self.field(a, by, 0),
                _ => self.compute(Opcode::Field(Field::ShiftSigned), &[a, by]),
            };
        }
        let b = match arguments.get(1) {
            Some(&value) => self.read(value),
            None => Operand::ZERO,
        };
        if let Some(table) = logic_of(alu) {
            return self.logic(table, a, b);
        }
        if let Some(relation) = extreme_of(alu) {
            return self.compute(Opcode::Choose(relation), &[a, b, a, b]);
        }
        match alu {
            Alu::INeg => self.subtract(Operand::ZERO, a),
            Alu::IMul => self.compute(Opcode::MultiplyAdd(0), &[a, b, Operand::ZERO]),
            Alu::UMulHigh | Alu::SMulHigh => {
                let is_signed = alu == Alu::SMulHigh;
                let [a, b] = [a, b].map(|word| {
                    let word = match word.from {
                        From::Bits(_) => self.in_register(word),
                        _ => word,
                    };
                    word.signed(is_signed)
                });
                let product = self.wide_register();
                let operands = [a, b, Operand::ZERO];
                let opcode = Opcode::MultiplyAdd(0);
                self.emit(AppleInstruction::new(opcode, Some(product), &operands));
                Operand::of(product.part(1, 1))
            }
            Alu::Not if width == Width::Bool => self.logic(table::XOR, a, ONE),
            Alu::Not => self.logic(table::NOT_FIRST, a, Operand::ZERO),
            Alu::BitCount => self.bits(BitFunction::Count, a),
            Alu::BitReverse => self.bits(BitFunction::Reverse, a),
            Alu::FindLowest => self.lowest(a),
            Alu::FindHighest => self.bits(BitFunction::Highest, a),
            Alu::FindHighestSigned => {
                const TOP: Operand = Operand::word(31);
                let sign = self.compute(Opcode::Field(Field::ShiftSigned), &[a, TOP]);
                let differing = self.logic(table::XOR, a, sign);
                self.bits(BitFunction::Highest, differing)
            }
            _ => {
                self.unsupported("arithmetic written out before");
                Operand::ZERO
            }
        }
    }

    /// The place of the lowest one, or all ones.
    pub(super) fn lowest(&mut self, word: Operand) -> Operand {
        let negative = self.subtract(Operand::ZERO, word);
        let alone = self.logic(table::AND, word, negative);
        self.bits(BitFunction::Highest, alone)
    }

    /// The sum of a number of 64 bits and one that may be narrower and moved up by a few bits.
    pub(super) fn wide_sum(&mut self, a: Operand, b: Operand, by: u8) -> Operand {
        let result = self.wide_register();
        self.emit(AppleInstruction::new(
            Opcode::Add(by),
            Some(result),
            &[a, b],
        ));
        Operand::of(result)
    }

    /// The word a number of 64 bits was widened from.
    pub(super) fn widened(&mut self, value: Value) -> Option<(Value, bool)> {
        let maker = self.makers[value.index()]?;
        let from = maker.arguments.as_slice()[0];
        let is_known = self.known[value.index()].is_some();
        let is_wider = matches!(maker.alu, Alu::UToU | Alu::SToS);
        let is_word = self.width(from) == Width::W32 && self.width(value) == Width::W64;
        (!is_known && is_wider && is_word).then_some((from, maker.alu == Alu::SToS))
    }

    /// The second operand of a sum of 64 bits, as narrow as it can be.
    fn wide_addend(&mut self, value: Value) -> Operand {
        if let Some((word, is_signed)) = self.widened(value) {
            return self.read(word).signed(is_signed);
        }
        match self.known[value.index()].map(u32::try_from) {
            Some(Ok(bits)) => Operand::word(bits),
            _ => self.read_wide(value),
        }
    }

    fn wide(&mut self, alu: Alu, arguments: &[Value]) -> Vec<Operand> {
        if let (Some(table), &[a, b]) = (logic_of(alu), arguments) {
            let [a, b] = [a, b].map(|value| self.words(value));
            return [0, 1]
                .map(|half: usize| self.logic(table, a[half], b[half]))
                .to_vec();
        }
        if question_of(alu).is_some() {
            let [a, b] = [arguments[0], arguments[1]].map(|value| self.words(value));
            return alloc::vec![self.wide_comparison(alu, [a[0], a[1]], [b[0], b[1]])];
        }
        let result = match (alu, arguments) {
            (Alu::IAdd | Alu::ISub, &[a, b]) => {
                let is_first_wide = self.widened(a).is_none() && self.known[a.index()].is_none();
                let (a, b) = match alu == Alu::IAdd && !is_first_wide {
                    true => (b, a),
                    false => (a, b),
                };
                let a = self.read_wide(a);
                let b = self.wide_addend(b);
                match alu {
                    Alu::ISub => self.wide_sum(a, b.negated(), 0),
                    _ => self.wide_sum(a, b, 0),
                }
            }
            (Alu::INeg, &[a]) => {
                let a = self.read_wide(a);
                self.wide_sum(Operand::ZERO, a.negated(), 0)
            }
            (Alu::Not, &[a]) => {
                return self
                    .words(a)
                    .into_iter()
                    .map(|word| self.logic(table::NOT_FIRST, word, Operand::ZERO))
                    .collect();
            }
            _ => {
                self.unsupported("arithmetic written out before");
                return alloc::vec![Operand::ZERO; 2];
            }
        };
        match result.register() {
            Some(register) => Self::all_words(register),
            None => alloc::vec![Operand::ZERO; 2],
        }
    }

    fn wide_comparison(&mut self, alu: Alu, a: [Operand; 2], b: [Operand; 2]) -> Operand {
        let equal = Question::is(Relation::Equal);
        if matches!(alu, Alu::IEqual | Alu::INotEqual) {
            let [low, high] = [0, 1].map(|half| self.logic(table::XOR, a[half], b[half]));
            let differing = self.logic(table::OR, low, high);
            let question = match alu {
                Alu::IEqual => equal,
                _ => equal.inverted(),
            };
            return self.answer(question, [differing, Operand::ZERO]);
        }
        let above = match alu {
            Alu::SLess => Relation::Less,
            _ => Relation::Below,
        };
        let below = self.answer(Question::is(Relation::Below), [a[0], b[0]]);
        let above = self.answer(Question::is(above), [a[1], b[1]]);
        self.choose(equal, [a[1], b[1]], [below, above])
    }

    /// `a` and `b`, words of each lane, combined.
    pub(super) fn combined(&mut self, combine: Combine, a: Operand, b: Operand) -> Operand {
        let relation = match combine {
            Combine::UMin => Relation::Below,
            Combine::UMax => Relation::Above,
            Combine::SMin => Relation::Less,
            Combine::SMax => Relation::Greater,
            Combine::FMin => Relation::FloatLeast,
            Combine::FMax => Relation::FloatMost,
            Combine::IAdd => return self.add(a, b),
            Combine::IMul => {
                return self.compute(Opcode::MultiplyAdd(0), &[a, b, Operand::ZERO]);
            }
            Combine::FAdd => return self.sum(Sum::Add, &[a, b]),
            Combine::FMul => return self.sum(Sum::Multiply, &[a, b]),
            Combine::And => return self.logic(table::AND, a, b),
            Combine::Or => return self.logic(table::OR, a, b),
            Combine::Xor => return self.logic(table::XOR, a, b),
        };
        self.compute(Opcode::Choose(relation), &[a, b, a, b])
    }

    pub(super) fn derivative(&mut self, result: Value, derivative: Derivative, value: Value) {
        let width = self.width(value);
        let operand = self.float(value);
        let operand = match operand.from {
            From::Float(_) => self.in_register(operand),
            _ => operand,
        };
        let function = match derivative.vertical {
            true => Function::ChangeDown,
            false => Function::ChangeAcross,
        };
        let changed = self.float_result(Opcode::Function(function), width, &[operand]);
        self.keep_one(result, changed);
    }
}
