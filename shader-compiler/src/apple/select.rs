//! Chooses the GPU's instructions for a shader.

use super::instruction::{
    AppleInstruction, From, Opcode, Operand, Part, Question, Relation, VECTOR, small_float, table,
};
use super::memory::TableWord;
use super::prepare::own;
use super::{AppleOptions, CompileError, MOST_USER_DATA, USER_DATA_AT, UserData};
use crate::ir::{Alu, Few, Kind, Operation, Shader, Value, Width};
use crate::machine::{Move, Place, Program, Register, Source, Step};
use crate::passes::Divergence;
use alloc::vec::Vec;

/// Where a value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    None,
    /// A word or two in each lane; a truth is 0 or 1, and a small number has anything above it.
    Vector(Register),
    /// From this word of the uniforms on.
    Word(u16),
}

/// The arithmetic a value came from.
#[derive(Debug, Clone, Copy)]
pub(super) struct Maker {
    pub alu: Alu,
    pub arguments: Few,
    pub is_exact: bool,
}

pub(super) struct Selector<'a> {
    pub shader: &'a Shader,
    pub options: &'a AppleOptions<'a>,
    /// Whether the shader runs again for each sample.
    pub is_by_sample: bool,
    pub divergence: &'a Divergence,
    pub known: Vec<Option<u64>>,
    pub uses: Vec<u32>,
    pub makers: Vec<Option<Maker>>,
    pub held: Vec<Held>,
    pub program: Program<AppleInstruction>,
    /// The words of descriptor tables that were loaded before, and where they are.
    pub loaded: Vec<(TableWord, Operand)>,
    /// What was taken from the stage before, from memory or the tile for a whole vector, by what
    /// was asked.
    pub inputs: Vec<((u32, Option<Value>), Register)>,
    pub flow: super::flow::Flow,
    pub user_data: Vec<UserData>,
    /// Where the vertex's and the instance's number were moved to.
    pub preloaded: [Option<Register>; 2],
    pub error: Option<CompileError>,
}

/// How many words a value of `width` takes.
pub(super) const fn words_of(width: Width) -> u8 {
    match width {
        Width::W64 => 2,
        _ => 1,
    }
}

/// The register these words make up, where they lie side by side in one.
pub(super) fn side_by_side(words: &[Operand]) -> Option<Register> {
    let first = words.first()?.register()?;
    let Place::Virtual { number, part } = first.place else {
        return None;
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

/// Whether an instruction can name uniforms for its operands.
const fn reads_uniforms(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::If(_)
            | Opcode::While(_)
            | Opcode::Logic(_)
            | Opcode::Sum(_)
            | Opcode::Function(_)
            | Opcode::Add(_)
            | Opcode::MultiplyAdd(_)
            | Opcode::Field(_)
            | Opcode::Choose(_)
            | Opcode::Bits(_)
            | Opcode::Convert(_)
    )
}

/// Whether it can name small numbers, at least.
const fn reads_numbers(opcode: Opcode) -> bool {
    reads_uniforms(opcode) || matches!(opcode, Opcode::Ballot(_))
}

impl Selector<'_> {
    pub(super) fn width(&self, value: Value) -> Width {
        self.shader.width(value)
    }

    pub(super) fn unsupported(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    /// A register of so many words.
    pub(super) fn register(&mut self, words: u8) -> Register {
        self.program.define(VECTOR, words, 1)
    }

    /// A register for a number of 64 bits.
    pub(super) fn wide_register(&mut self) -> Register {
        self.program.define(VECTOR, 2, 2)
    }

    /// A register for a value of `width`.
    pub(super) fn register_for(&mut self, width: Width) -> Register {
        match width {
            Width::W64 => self.wide_register(),
            _ => self.register(1),
        }
    }

    /// Adds an instruction as it is.
    pub(super) fn push(&mut self, own: AppleInstruction) {
        self.program.push(Step::Own(own));
    }

    /// The place among the uniforms of the driver's word `data`, where there is room for it.
    fn place_of(&mut self, data: UserData) -> Option<u16> {
        let known = self.user_data.iter().position(|one| *one == data);
        let place = known.or_else(|| {
            let is_free = self.user_data.len() < usize::from(MOST_USER_DATA);
            is_free.then(|| {
                self.user_data.push(data);
                self.user_data.len() - 1
            })
        });
        place.map(|place| USER_DATA_AT + place as u16)
    }

    /// The place of two of the driver's words that memory instructions can name as one.
    fn place_of_pair(&mut self, data: [UserData; 2]) -> Option<u16> {
        const FILLER: UserData = UserData::Literal(0);
        const LAST_NAMED: u16 = 128;
        let known = self
            .user_data
            .chunks_exact(2)
            .position(|pair| *pair == data);
        if let Some(pair) = known {
            return Some(USER_DATA_AT + pair as u16 * 2);
        }
        if !self.user_data.len().is_multiple_of(2) {
            self.user_data.push(FILLER);
        }
        let place = USER_DATA_AT + self.user_data.len() as u16;
        if place + 2 > LAST_NAMED {
            return None;
        }
        self.user_data.extend(data);
        Some(place)
    }

    /// The driver's word `data`.
    pub(super) fn user_word(&mut self, data: UserData) -> Operand {
        let place = self.place_of(data);
        if place.is_none() {
            self.unsupported("so many words from the driver");
        }
        Operand::uniform(place.unwrap_or(USER_DATA_AT))
    }

    /// The driver's address `data` says the halves of.
    pub(super) fn user_address(&mut self, data: impl Fn(bool) -> UserData) -> Operand {
        let place = self.place_of_pair([false, true].map(data));
        if place.is_none() {
            self.unsupported("so many words from the driver");
        }
        Operand::uniform_pair(place.unwrap_or(USER_DATA_AT))
    }

    /// The same operand out of a register.
    pub(super) fn in_register(&mut self, operand: Operand) -> Operand {
        let from = match operand.from {
            From::Register(_) => return operand,
            From::Pair(place) => {
                let to = self.wide_register();
                self.fill(to, &[Operand::uniform(place), Operand::uniform(place + 1)]);
                return Operand::of(to);
            }
            From::Float(bits) => From::Bits(bits),
            from => from,
        };
        let word = Operand {
            from,
            ..Operand::ZERO
        };
        Operand {
            from: From::Register(self.join(&[word])),
            ..operand
        }
    }

    /// The same operand as an instruction can name it.
    fn nameable(&mut self, operand: Operand, opcode: Opcode) -> Operand {
        const LAST_NUMBER: u32 = 255;
        let reads_numbers = reads_numbers(opcode);
        let reads_uniforms = reads_uniforms(opcode);
        let bits = match operand.from {
            From::Register(_) => return operand,
            From::Bits(..=LAST_NUMBER) if reads_numbers => return operand,
            From::Float(bits) if reads_numbers && small_float(bits).is_some() => return operand,
            From::Word(_) if reads_uniforms => return operand,
            From::Bits(bits) | From::Float(bits) => bits,
            From::Word(_) | From::Pair(_) => return self.in_register(operand),
        };
        match self.place_of(UserData::Literal(bits)) {
            Some(place) if reads_uniforms => Operand {
                from: From::Word(place),
                ..operand
            },
            _ => self.in_register(operand),
        }
    }

    /// Adds an instruction, with the operands it can't name moved first.
    pub(super) fn emit(&mut self, mut own: AppleInstruction) {
        for operand in &mut own.operands {
            *operand = self.nameable(*operand, own.opcode);
        }
        self.push(own);
    }

    /// An instruction's result, one word, in a new register.
    pub(super) fn compute(&mut self, opcode: Opcode, operands: &[Operand]) -> Operand {
        let result = self.register(1);
        self.emit(AppleInstruction::new(opcode, Some(result), operands));
        Operand::of(result)
    }

    /// The same for one of so many words.
    pub(super) fn compute_several(
        &mut self,
        opcode: Opcode,
        operands: &[Operand],
        words: u8,
    ) -> Register {
        let result = self.register(words);
        self.emit(AppleInstruction::new(opcode, Some(result), operands));
        result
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
            From::Register(register) if from.is_plain() => Source::Register(register),
            From::Bits(bits) | From::Float(bits) if from.part == Part::Whole => Source::Bits(bits),
            _ => {
                let moved = self.register(1);
                let opcode = Opcode::Logic(table::FIRST);
                let operands = [from, Operand::ZERO];
                self.push(AppleInstruction::new(opcode, Some(moved), &operands));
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
                .map(|word| Operand::uniform(place + u16::from(word)))
                .collect(),
        }
    }

    /// `value`, of 32 bits or fewer, or its lowest word.
    pub(super) fn read(&mut self, value: Value) -> Operand {
        self.words(value)[0]
    }

    /// `value`, of 64 bits, in a register for such.
    pub(super) fn read_wide(&mut self, value: Value) -> Operand {
        let words = self.words(value);
        Operand::of(self.in_pair(&words))
    }

    /// Two words in a register for a number of 64 bits.
    pub(super) fn in_pair(&mut self, words: &[Operand]) -> Register {
        if let Some(register) = side_by_side(words)
            && let Place::Virtual { number, part } = register.place
            && self.program.virtuals[number as usize].align > 1
            && part.is_multiple_of(2)
        {
            return register;
        }
        let to = self.wide_register();
        self.fill(to, words);
        to
    }

    /// Words side by side in registers.
    pub(super) fn in_vector(&mut self, words: &[Operand]) -> Register {
        match side_by_side(words) {
            Some(register) => register,
            None => self.join(words),
        }
    }

    /// What to ask so that the answer is yes where `value` holds, and of what.
    pub(super) fn ask(&mut self, value: Value) -> (Question, [Operand; 2]) {
        if self.known[value.index()].is_none()
            && let Some(maker) = self.makers[value.index()]
        {
            let arguments = maker.arguments;
            if maker.alu == Alu::Not && self.width(value) == Width::Bool {
                let (question, operands) = self.ask(arguments.as_slice()[0]);
                return (question.inverted(), operands);
            }
            if self.uses[value.index()] == 1
                && let Some(asked) = self.question(maker.alu, arguments.as_slice())
            {
                return asked;
            }
        }
        let is_not_zero = Question::is(Relation::Equal).inverted();
        (is_not_zero, [self.read(value), Operand::ZERO])
    }

    pub(super) fn hold(&mut self, value: Value, held: Held) {
        self.held[value.index()] = held;
    }

    /// Notes that `value` is this one word.
    pub(super) fn keep_one(&mut self, value: Value, word: Operand) {
        let held = match word.from {
            From::Word(place) if word.is_plain() => Held::Word(place),
            From::Register(register) if word.is_plain() => Held::Vector(register),
            _ => Held::Vector(self.join(&[word])),
        };
        self.hold(value, held);
    }

    /// Notes that the words of `value` are these.
    pub(super) fn keep_all(&mut self, value: Value, words: &[Operand]) {
        match words {
            [word] => self.keep_one(value, *word),
            _ => {
                let register = self.in_pair(words);
                self.hold(value, Held::Vector(register));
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

    /// How much was loaded that can be used again.
    pub(super) const fn known_loads(&self) -> (usize, usize) {
        (self.loaded.len(), self.inputs.len())
    }

    /// Forgets what only some lanes loaded since there was so much.
    pub(super) fn forget_loads(&mut self, (loaded, inputs): (usize, usize)) {
        self.loaded.truncate(loaded);
        self.inputs.truncate(inputs);
    }

    /// Writes the whole program.
    pub(super) fn write(&mut self) {
        self.take_preloaded();
        self.body();
        self.push(AppleInstruction::new(Opcode::Stop, None, &[]));
        self.settle();
    }

    pub(super) fn operation(&mut self, operation: &Operation) {
        let results = operation.results;
        match &operation.kind {
            Kind::Constant(_) | Kind::Undefined => {}
            Kind::Alu {
                alu,
                arguments,
                exact,
            } => {
                let result = results.first;
                self.makers[result.index()] = Some(Maker {
                    alu: *alu,
                    arguments: *arguments,
                    is_exact: *exact,
                });
                self.alu(result, *alu, arguments.as_slice(), *exact);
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
                    let place = USER_DATA_AT + asked.detail as u16;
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
            Kind::OrderedPart { is_start } => self.order_fragments(*is_start),
            _ => self.unsupported("an operation written out before"),
        }
    }
}

/// The same word, or the lower half where a float of `width` is in it.
pub(super) const fn part_of(word: Operand, width: Width) -> Operand {
    match width {
        Width::W16 => word.part(Part::Low),
        _ => word,
    }
}
