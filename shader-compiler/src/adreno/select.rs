//! Chooses the GPU's instructions for a shader.

use super::encode::{float_number, holds_whole};
use super::instruction::{
    AdrenoInstruction, CONDITION, Compared, Condition, From, Opcode, Operand, Three, Two, VECTOR,
};
use super::preamble::{Preamble, TableWord};
use super::prepare::{Prepared, own};
use super::{CompileError, Generation, Output, USER_DATA_AT, UserData};
use crate::ir::{Alu, Few, Kind, Operation, Shader, Slot, Value, Width};
use crate::machine::{Move, Place, Program, Register, Source, Step};
use crate::passes::Divergence;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Where a value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    None,
    /// A word or two in each lane; a truth is 0 or 1, and a small number has anything above it.
    Vector(Register),
    /// From this word of the constants on.
    Word(u16),
}

/// The arithmetic a value came from.
#[derive(Debug, Clone, Copy)]
pub(super) struct Maker {
    pub alu: Alu,
    pub arguments: Few,
}

pub(super) struct Selector<'a> {
    pub shader: &'a Shader,
    pub generation: Generation,
    pub prepared: &'a Prepared,
    pub divergence: &'a Divergence,
    pub known: Vec<Option<u64>>,
    pub uses: Vec<u32>,
    pub makers: Vec<Option<Maker>>,
    pub held: Vec<Held>,
    pub program: Program<AdrenoInstruction>,
    /// The words of descriptor tables that were loaded before, and where they are.
    pub loaded: Vec<(TableWord, Operand)>,
    pub flow: super::flow::Flow,
    pub outputs: BTreeMap<(Slot, u8), Value>,
    /// Where the outputs were left.
    pub places: Vec<Output>,
    pub user_data: Vec<UserData>,
    /// How many of the driver's words the code before the lanes writes.
    pub computed: u16,
    /// By each value, whether that code computes it.
    pub is_computed: Vec<bool>,
    /// How many of the first registers have a half an instruction can name.
    pub halved: u16,
    /// Where what the hardware put in registers was moved to, in the order it was asked for.
    pub preloaded: Vec<Register>,
    pub error: Option<CompileError>,
}

/// How many words a value of `width` takes.
pub(super) const fn words_of(width: Width) -> u8 {
    match width {
        Width::W64 => 2,
        _ => 1,
    }
}

const fn is_small(width: Width) -> bool {
    matches!(width, Width::W8 | Width::W16)
}

/// The register these words make up, where they lie side by side in one.
pub(super) fn side_by_side(words: &[Operand]) -> Option<Register> {
    let first = words.first()?.register()?;
    let Place::Virtual { number, part } = first.place else {
        return (words.len() == 1 && words[0].is_plain()).then_some(first);
    };
    let is_next = |(at, word): (u8, &Operand)| {
        let place = Place::Virtual {
            number,
            part: part + at,
        };
        *word == Operand::of(Register { place, ..first })
    };
    let is_whole = first.size == 1 && (0..).zip(words).all(is_next);
    is_whole.then_some(Register {
        size: words.len() as u8,
        ..first
    })
}

impl Selector<'_> {
    pub(super) fn width(&self, value: Value) -> Width {
        self.shader.width(value)
    }

    pub(super) fn unsupported(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    pub(super) fn register(&mut self, words: u8) -> Register {
        self.program.define(VECTOR, words, 1)
    }

    /// A register whose lower half an instruction can name.
    pub(super) fn halved_register(&mut self) -> Register {
        self.program.define_within(VECTOR, 1, 1, self.halved)
    }

    /// A register for a value of `width`.
    pub(super) fn register_for(&mut self, width: Width) -> Register {
        match is_small(width) {
            true => self.halved_register(),
            false => self.register(words_of(width)),
        }
    }

    fn has_half(&self, register: Register) -> bool {
        match register.place {
            Place::Fixed(at) => at < self.halved && register.file == VECTOR,
            Place::Virtual { number, .. } => {
                self.program.virtuals[number as usize].reach <= self.halved
            }
        }
    }

    /// Adds an instruction as it is.
    pub(super) fn push(&mut self, own: AdrenoInstruction) {
        self.program.push(Step::Own(own));
    }

    /// The constant with these bits, or a register where there is no more room for constants.
    fn literal(&mut self, bits: u32) -> Operand {
        const MOST_USER_DATA: usize = 400;
        let literal = UserData::Literal(bits);
        let known = self.user_data.iter().position(|data| *data == literal);
        let place = match known {
            Some(place) => place,
            None if self.user_data.len() < MOST_USER_DATA => {
                self.user_data.push(literal);
                self.user_data.len() - 1
            }
            None => return Operand::of(self.join(&[Operand::word(bits)])),
        };
        Operand::constant(USER_DATA_AT + place as u16)
    }

    /// The same operand out of a register.
    pub(super) fn in_register(&mut self, operand: Operand) -> Operand {
        if operand.register().is_some() {
            return operand;
        }
        let to = match operand.is_half {
            true => self.halved_register(),
            false => self.register(1),
        };
        let from = Operand {
            from: operand.from,
            ..Operand::ZERO
        };
        self.fill(to, &[from]);
        Operand {
            from: From::Register(to),
            ..operand
        }
    }

    /// The same operand as arithmetic on two can take it.
    fn beside_another(&mut self, operand: Operand, is_float: bool) -> Operand {
        match operand.from {
            From::Word(_) if operand.is_half => self.in_register(operand),
            From::Bits(bits) => {
                let is_held = match is_float {
                    true => float_number(bits, operand.is_half).is_some(),
                    false => holds_whole(bits, operand.is_half),
                };
                match (is_held, operand.is_half) {
                    (true, _) => operand,
                    (false, true) => self.in_register(operand),
                    (false, false) => Operand {
                        from: self.literal(bits).from,
                        ..operand
                    },
                }
            }
            _ => operand,
        }
    }

    /// The same operand as arithmetic on three can take it first or last.
    fn around_another(&mut self, operand: Operand) -> Operand {
        match operand.from {
            From::Register(_) => operand,
            From::Word(_) if !operand.is_half => operand,
            From::Bits(bits) if !operand.is_half => Operand {
                from: self.literal(bits).from,
                ..operand
            },
            _ => self.in_register(operand),
        }
    }

    /// Adds an instruction, with the operands its encoding can't take moved first.
    pub(super) fn emit(&mut self, mut own: AdrenoInstruction) {
        match own.opcode {
            Opcode::Two(_) | Opcode::Compare(..) => {
                let is_float = match own.opcode {
                    Opcode::Two(two) => two.is_float(),
                    _ => matches!(own.opcode, Opcode::Compare(Compared::Float, _)),
                };
                for operand in &mut own.operands {
                    *operand = self.beside_another(*operand, is_float);
                }
                if let [first, second] = &mut own.operands[..]
                    && core::mem::discriminant(&first.from) == core::mem::discriminant(&second.from)
                {
                    *first = self.in_register(*first);
                }
            }
            Opcode::Three(Three::ShiftRightAnd) => {
                const MOST: u32 = 0xFFF;
                own.operands[1] = self.in_register(own.operands[1]);
                for place in [0, 2] {
                    if !matches!(own.operands[place].from, From::Bits(0..=MOST)) {
                        own.operands[place] = self.in_register(own.operands[place]);
                    }
                }
            }
            Opcode::Three(three) => {
                let is_product = matches!(three, Three::MultiplyAdd | Three::HalfMultiplyAdd);
                if is_product && own.operands[1].register().is_none() {
                    own.operands.swap(0, 1);
                }
                own.operands[1] = self.in_register(own.operands[1]);
                for place in [0, 2] {
                    own.operands[place] = self.around_another(own.operands[place]);
                }
            }
            Opcode::Move | Opcode::Convert { .. } => {}
            _ => {
                for operand in &mut own.operands {
                    *operand = self.in_register(*operand);
                }
            }
        }
        self.push(own);
    }

    /// An instruction's result, one word, in a new register.
    pub(super) fn compute(&mut self, opcode: Opcode, operands: &[Operand]) -> Operand {
        let result = self.register(1);
        self.emit(AdrenoInstruction::new(opcode, Some(result), operands));
        Operand::of(result)
    }

    pub(super) fn two(&mut self, two: Two, a: Operand, b: Operand) -> Operand {
        self.compute(Opcode::Two(two), &[a, b])
    }

    pub(super) fn one(&mut self, two: Two, a: Operand) -> Operand {
        self.compute(Opcode::Two(two), &[a])
    }

    /// 1 where a comparison holds and 0 where it doesn't.
    pub(super) fn compare(
        &mut self,
        compared: Compared,
        condition: Condition,
        a: Operand,
        b: Operand,
    ) -> Operand {
        self.compute(Opcode::Compare(compared, condition), &[a, b])
    }

    /// The first operand where `truth` isn't zero, the second elsewhere.
    pub(super) fn select(&mut self, truth: Operand, when: Operand, otherwise: Operand) -> Operand {
        self.compute(Opcode::Three(Three::Select), &[when, truth, otherwise])
    }

    /// Adds moves made at the same time.
    pub(super) fn moves(&mut self, moves: Vec<Move>) {
        if !moves.is_empty() {
            self.program.push(Step::Moves(moves));
        }
    }

    /// Adds the move of one word to `moves`.
    pub(super) fn move_word(&mut self, moves: &mut Vec<Move>, to: Register, from: Operand) {
        let from = match from.from {
            From::Register(register) if from.is_plain() && register.file == VECTOR => {
                Source::Register(register)
            }
            From::Bits(bits) if from.is_plain() => Source::Bits(bits),
            _ => {
                let moved = self.register(1);
                self.push(AdrenoInstruction::new(Opcode::Move, Some(moved), &[from]));
                Source::Register(moved)
            }
        };
        moves.push(Move { to, from });
    }

    /// Moves `words` to the words of `to`, all at the same time.
    pub(super) fn fill(&mut self, to: Register, words: &[Operand]) {
        let mut moves = Vec::with_capacity(words.len());
        for (word, &from) in (0..).zip(words) {
            self.move_word(&mut moves, to.part(word, 1), from);
        }
        self.moves(moves);
    }

    /// The words side by side in a new register.
    pub(super) fn join(&mut self, words: &[Operand]) -> Register {
        let to = self.register(words.len() as u8);
        self.fill(to, words);
        to
    }

    /// The words of a register.
    pub(super) fn all_words(register: Register) -> Vec<Operand> {
        (0..register.size)
            .map(|word| Operand::of(register.part(word, 1)))
            .collect()
    }

    /// The words of `value`, the lowest first.
    pub(super) fn words(&mut self, value: Value) -> Vec<Operand> {
        let count = words_of(self.width(value));
        if let Some(bits) = self.known[value.index()] {
            return (0..count)
                .map(|word| Operand::word((bits >> (32 * u32::from(word))) as u32))
                .collect();
        }
        match self.held[value.index()] {
            Held::None => alloc::vec![Operand::ZERO; count.into()],
            Held::Vector(register) => Self::all_words(register),
            Held::Word(place) => (0..count)
                .map(|word| Operand::constant(place + u16::from(word)))
                .collect(),
        }
    }

    /// `value`, of 32 bits or fewer, or its lowest word.
    pub(super) fn read(&mut self, value: Value) -> Operand {
        self.words(value)[0]
    }

    /// `word`'s lower half as an instruction can name it.
    pub(super) fn half_of(&mut self, word: Operand) -> Operand {
        const HALF: u32 = 0xFFFF;
        match word.from {
            From::Bits(bits) => Operand::word(bits & HALF).half(),
            From::Register(register) if self.has_half(register) => word.half(),
            _ => {
                let to = self.halved_register();
                self.fill(to, &[word]);
                Operand::of(to).half()
            }
        }
    }

    /// `value`, of 16 bits or fewer, as a half.
    pub(super) fn read_half(&mut self, value: Value) -> Operand {
        let word = self.read(value);
        self.half_of(word)
    }

    /// `value` in registers.
    pub(super) fn read_vector(&mut self, value: Value) -> Register {
        let words = self.words(value);
        self.in_vector(&words)
    }

    /// Words side by side in registers.
    pub(super) fn in_vector(&mut self, words: &[Operand]) -> Register {
        match side_by_side(words) {
            Some(register) if register.file == VECTOR => register,
            _ => self.join(words),
        }
    }

    /// Sets what a branch reads to whether `value` holds; gives back whether to the contrary.
    pub(super) fn ask(&mut self, value: Value) -> bool {
        if self.known[value.index()].is_none()
            && self.uses[value.index()] == 1
            && let Some(maker) = self.makers[value.index()]
        {
            let arguments = maker.arguments;
            if maker.alu == Alu::Not && self.width(value) == Width::Bool {
                return !self.ask(arguments.as_slice()[0]);
            }
            if let Some((opcode, operands)) = self.question(maker.alu, arguments.as_slice()) {
                self.emit(AdrenoInstruction::new(opcode, Some(CONDITION), &operands));
                return false;
            }
        }
        let word = self.read(value);
        self.ask_word(word);
        false
    }

    /// Sets what a branch reads to whether `word` isn't zero.
    pub(super) fn ask_word(&mut self, word: Operand) {
        let opcode = Opcode::Compare(Compared::Unsigned, Condition::NotEqual);
        let operands = [word, Operand::ZERO];
        self.emit(AdrenoInstruction::new(opcode, Some(CONDITION), &operands));
    }

    pub(super) fn hold(&mut self, value: Value, held: Held) {
        self.held[value.index()] = held;
    }

    /// Notes that `value` is in `register`, moved to where a small number's half can be named.
    pub(super) fn keep(&mut self, value: Value, register: Register) {
        let is_out_of_reach = is_small(self.width(value)) && !self.has_half(register);
        let register = match is_out_of_reach {
            true => {
                let to = self.halved_register();
                self.fill(to, &[Operand::of(register)]);
                to
            }
            false => register,
        };
        self.hold(value, Held::Vector(register));
    }

    /// Notes that `value` is this one word.
    pub(super) fn keep_one(&mut self, value: Value, word: Operand) {
        match word.from {
            From::Word(place) if word.is_plain() && !is_small(self.width(value)) => {
                self.hold(value, Held::Word(place));
            }
            From::Register(register) if word.is_plain() && register.file == VECTOR => {
                self.keep(value, register);
            }
            _ => {
                let register = self.register_for(self.width(value));
                self.fill(register, &[word]);
                self.keep(value, register);
            }
        }
    }

    /// Notes that the words of `value` are these.
    pub(super) fn keep_all(&mut self, value: Value, words: &[Operand]) {
        match words {
            [word] => self.keep_one(value, *word),
            _ => {
                let register = self.in_vector(words);
                self.keep(value, register);
            }
        }
    }

    /// Notes that each of `results` is in the next of `words`.
    pub(super) fn keep_words(&mut self, results: crate::ir::Results, words: &[Operand]) {
        let mut left = words;
        for value in results.iter() {
            let count = usize::from(words_of(self.width(value)));
            if left.len() < count {
                return;
            }
            let (own, rest) = left.split_at(count);
            left = rest;
            self.keep_all(value, own);
        }
    }

    /// The place among the constants of the driver's word `data`.
    pub(super) fn user_word(&mut self, data: UserData) -> Operand {
        let place = self.user_data.iter().position(|one| *one == data);
        if place.is_none() {
            self.unsupported("an address the driver isn't asked for");
        }
        Operand::constant(USER_DATA_AT + place.unwrap_or(0) as u16)
    }

    /// Notes where the code before the lanes leaves what it computes.
    pub(super) fn take_computed(&mut self, plan: &Preamble<'_>) {
        for (value, place) in plan.kept_places() {
            self.hold(value, Held::Word(place));
        }
        for (word, place) in plan.loaded_places() {
            self.loaded.push((word, Operand::constant(place)));
        }
    }

    /// Writes the whole program.
    pub(super) fn write(&mut self) {
        self.take_preloaded();
        self.body();
        self.finish();
        self.settle();
    }

    /// Whether the code before the lanes has computed all of an operation.
    fn was_computed(&self, operation: &Operation) -> bool {
        let first = operation.results.iter().next();
        first.is_some_and(|value| {
            let is_computed = self.is_computed.get(value.index());
            is_computed.copied().unwrap_or(false)
        })
    }

    pub(super) fn operation(&mut self, operation: &Operation) {
        let results = operation.results;
        if self.was_computed(operation) {
            return;
        }
        match &operation.kind {
            Kind::Constant(_) | Kind::Undefined => {}
            Kind::Alu { alu, arguments, .. } => {
                let result = results.first;
                self.makers[result.index()] = Some(Maker {
                    alu: *alu,
                    arguments: *arguments,
                });
                self.alu(result, *alu, arguments.as_slice());
            }
            Kind::WriteOutput {
                slot,
                component,
                values,
                ..
            } => {
                for (component, &value) in (*component..).zip(values.as_slice()) {
                    self.outputs.insert((*slot, component), value);
                }
            }
            Kind::Derivative(derivative, value) => {
                self.derivative(results.first, *derivative, *value);
            }
            Kind::Demote(condition) => self.demote(*condition),
            Kind::Barrier {
                execution,
                memory,
                ordered,
            } => self.barrier(*execution, *memory, *ordered),
            Kind::ShaderClock => self.unsupported("a clock the shader reads"),
            Kind::Subgroup {
                operation,
                value,
                index,
                cluster,
            } => self.subgroup(results, *operation, *value, *index, *cluster),
            Kind::Read {
                space,
                address,
                alignment,
                ..
            } => self.read_memory(results, space, *address, *alignment),
            Kind::Write {
                space,
                address,
                values,
                alignment,
                ..
            } => self.write_memory(space, *address, values.as_slice(), *alignment),
            Kind::Atomic {
                space,
                operation,
                address,
                value,
                compare,
            } => {
                let result = results.iter().next();
                self.atomic(result, space, *operation, *address, (*value, *compare));
            }
            Kind::BufferSize(resource) => self.buffer_size(results.first, resource),
            Kind::Sample(sample) => self.sample(results, sample),
            Kind::ReadImage(access) => self.read_image(results, access),
            Kind::WriteImage(access, values) => self.write_image(access, values.as_slice()),
            Kind::AtomicImage {
                image,
                operation,
                value,
                compare,
            } => {
                let result = results.iter().next();
                self.atomic_image(result, image, *operation, (*value, *compare));
            }
            Kind::QueryImage {
                image,
                shape,
                query,
                level,
            } => self.query_image(results, image, *shape, *query, *level),
            Kind::Own(asked) => match asked.number {
                own::USER => {
                    let place = USER_DATA_AT + self.computed + asked.detail as u16;
                    self.hold(results.first, Held::Word(place));
                }
                _ => self.own(results, asked),
            },
            Kind::If { .. }
            | Kind::Block { .. }
            | Kind::Loop { .. }
            | Kind::Yield(_)
            | Kind::Branch { .. }
            | Kind::Return
            | Kind::Unreachable => self.flow_operation(operation),
            Kind::OrderedPart { .. } => self.unsupported("fragments in the order of primitives"),
            _ => self.unsupported("an operation written out before"),
        }
    }
}
