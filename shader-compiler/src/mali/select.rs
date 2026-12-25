//! Chooses the GPU's instructions for a shader.

use super::instruction::{
    From, MaliInstruction, Number, Opcode, Operand, Part, Special, Two, VECTOR, small_constant,
};
use super::memory::TableWord;
use super::prepare::own;
use super::{CompileError, Generation, MOST_USER_DATA, USER_DATA_AT, UserData};
use crate::ir::{Alu, Few, Kind, Operation, Shader, Slot, Stage, Value, Width};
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
    pub generation: Generation,
    pub samples: u32,
    /// How many registers a lane has.
    pub units: u16,
    pub divergence: &'a Divergence,
    pub known: Vec<Option<u64>>,
    pub uses: Vec<u32>,
    pub makers: Vec<Option<Maker>>,
    pub held: Vec<Held>,
    pub program: Program<MaliInstruction>,
    /// The words of descriptor tables that were loaded before, and where they are.
    pub loaded: Vec<(TableWord, Operand)>,
    /// What was taken from the stage before or from memory for a whole vector, by what was
    /// asked.
    pub inputs: Vec<(u32, Register)>,
    pub flow: super::flow::Flow,
    pub outputs: BTreeMap<(Slot, u8), Value>,
    pub user_data: Vec<UserData>,
    /// A bit for each register from r48 on that the hardware fills.
    pub filled: u16,
    /// Where these were moved to.
    pub preloaded: [Option<Register>; 16],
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
        return (words.len() == 1 && words[0].is_plain()).then_some(first);
    };
    let is_next = |(at, word): (u8, &Operand)| {
        let place = Place::Virtual {
            number,
            part: part + at,
        };
        *word == Operand::of(Register { place, ..first })
    };
    let is_aligned = usize::from(part).is_multiple_of(words.len().next_power_of_two());
    let is_whole = first.size == 1 && is_aligned && (0..).zip(words).all(is_next);
    is_whole.then_some(Register {
        size: words.len() as u8,
        ..first
    })
}

/// What an instruction names that isn't in registers. It has room for two words, and all of
/// them that are uniforms must be of one pair.
struct Named {
    has_free_zero: bool,
    words: Vec<From>,
    pair: Option<u16>,
    special: Option<Special>,
}

impl Named {
    const ROOM: usize = 2;

    fn has_room(&self, words: &[From]) -> bool {
        let new = words.iter().filter(|word| !self.words.contains(word));
        self.words.len() + new.count() <= Self::ROOM
    }

    fn take(&mut self, words: &[From]) {
        for word in words {
            if !self.words.contains(word) {
                self.words.push(*word);
            }
        }
    }

    /// Whether there is room for `from` as well, which it takes then.
    fn takes(&mut self, from: From) -> bool {
        let is_free = |pair: u16, named: &Self| {
            named.special.is_none() && named.pair.is_none_or(|known| known == pair)
        };
        let words: Vec<From> = match from {
            From::Register(_) => return true,
            From::Bits(0) if self.has_free_zero => return true,
            From::Bits(_) => alloc::vec![from],
            From::Word(place) if is_free(place / 2, self) => alloc::vec![from],
            From::Pair(place) if is_free(place / 2, self) => {
                alloc::vec![From::Word(place), From::Word(place + 1)]
            }
            From::Special(special) if self.pair.is_none() => {
                if self.special.is_some_and(|known| known != special) {
                    return false;
                }
                alloc::vec![from]
            }
            _ => return false,
        };
        if !self.has_room(&words) {
            return false;
        }
        self.take(&words);
        match from {
            From::Word(place) | From::Pair(place) => self.pair = Some(place / 2),
            From::Special(special) => {
                self.special = Some(special);
                if special.is_wide() {
                    self.words.push(from);
                }
            }
            _ => {}
        }
        true
    }
}

/// Whether an instruction can read a byte of a word as a whole number.
const fn reads_bytes(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::Two(Two::Add | Two::Subtract, Number::Unsigned | Number::Signed)
            | Opcode::Compare {
                number: Number::Unsigned | Number::Signed,
                ..
            }
    )
}

impl Selector<'_> {
    pub(super) fn width(&self, value: Value) -> Width {
        self.shader.width(value)
    }

    pub(super) fn unsupported(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    /// The place of the hardware's register r48 and the ones after it.
    pub(super) const fn upper(&self, after: u16) -> u16 {
        const UPPER: u16 = 16;
        self.units - UPPER + after
    }

    /// A register of so many words, which messages and wide arithmetic can take.
    pub(super) fn register(&mut self, words: u8) -> Register {
        const PAIR: u8 = 2;
        let align = match self.units == Generation::FEW_REGISTERS {
            true => words.next_power_of_two(),
            false => words.min(PAIR),
        };
        self.program.define(VECTOR, words, align)
    }

    /// A register for a value of `width`.
    pub(super) fn register_for(&mut self, width: Width) -> Register {
        self.register(words_of(width))
    }

    /// Adds an instruction as it is.
    pub(super) fn push(&mut self, own: MaliInstruction) {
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

    /// The place of two of the driver's words that an instruction can name as one.
    fn place_of_pair(&mut self, data: [UserData; 2]) -> Option<u16> {
        const FILLER: UserData = UserData::Literal(0);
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
        if self.user_data.len() + 2 > usize::from(MOST_USER_DATA) {
            return None;
        }
        self.user_data.extend(data);
        Some(USER_DATA_AT + self.user_data.len() as u16 - 2)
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

    /// The number of 64 bits with these halves.
    pub(super) fn wide_literal(&mut self, halves: [u32; 2]) -> Operand {
        match self.place_of_pair(halves.map(UserData::Literal)) {
            Some(place) => Operand::uniform_pair(place),
            None => Operand::of(self.join(&halves.map(Operand::word))),
        }
    }

    /// The same operand out of a register.
    pub(super) fn in_register(&mut self, operand: Operand) -> Operand {
        let words = match operand.from {
            From::Register(_) => return operand,
            From::Pair(place) => alloc::vec![Operand::uniform(place), Operand::uniform(place + 1)],
            From::Special(special) if special.is_wide() => return operand,
            from => alloc::vec![Operand {
                from,
                ..Operand::ZERO
            }],
        };
        Operand {
            from: From::Register(self.join(&words)),
            ..operand
        }
    }

    /// The same word where an instruction on 64 bits can name it: at an even place.
    pub(super) fn in_even(&mut self, operand: Operand) -> Operand {
        let is_even = match operand.from {
            From::Word(place) => place.is_multiple_of(2),
            From::Register(register) => match register.place {
                Place::Virtual { number, part } => {
                    let align = self.program.virtuals[number as usize].align;
                    align > 1 && part.is_multiple_of(2)
                }
                Place::Fixed(at) => at.is_multiple_of(2),
            },
            _ => false,
        };
        if is_even && operand.is_plain() {
            return operand;
        }
        if let From::Bits(bits) = operand.from
            && let Some(place) = self.place_of_pair([bits, 0].map(UserData::Literal))
        {
            return Operand::uniform(place);
        }
        let to = self.program.define(VECTOR, 1, 2);
        self.fill(to, &[operand]);
        Operand::of(to)
    }

    /// The same operand, a constant as something the hardware has a name for.
    fn nameable(&mut self, operand: Operand, reads_bytes: bool) -> Operand {
        const BYTES: core::ops::Range<u32> = 0..32;
        let From::Bits(bits) = operand.from else {
            return operand;
        };
        if small_constant(bits).is_some() {
            return operand;
        }
        if reads_bytes && operand.is_plain() && BYTES.contains(&bits) {
            return Operand::count(bits as u8);
        }
        match self.place_of(UserData::Literal(bits)) {
            Some(place) => Operand {
                from: From::Word(place),
                ..operand
            },
            None => self.in_register(operand),
        }
    }

    /// Adds an instruction, with the operands it has no room for moved first.
    pub(super) fn emit(&mut self, mut own: MaliInstruction) {
        let reads_bytes = reads_bytes(own.opcode);
        let mut named = Named {
            has_free_zero: self.generation.has_free_zero(),
            words: Vec::new(),
            pair: None,
            special: None,
        };
        for operand in &mut own.operands {
            *operand = self.nameable(*operand, reads_bytes);
        }
        let goes_first =
            |operand: &Operand| matches!(operand.from, From::Pair(_) | From::Special(_));
        for is_first in [true, false] {
            for operand in &mut own.operands {
                if goes_first(operand) == is_first && !named.takes(operand.from) {
                    *operand = self.in_register(*operand);
                }
            }
        }
        self.push(own);
    }

    /// An instruction's result, one word, in a new register.
    pub(super) fn compute(&mut self, opcode: Opcode, operands: &[Operand]) -> Operand {
        let result = self.register(1);
        self.emit(MaliInstruction::new(opcode, Some(result), operands));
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
        self.emit(MaliInstruction::new(opcode, Some(result), operands));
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
            From::Register(register) => Source::Register(register),
            From::Bits(bits) => Source::Bits(bits),
            _ => {
                let moved = self.register(1);
                self.push(MaliInstruction::new(Opcode::Move, Some(moved), &[from]));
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

    /// `value`, of 64 bits, as one operand.
    pub(super) fn read_wide(&mut self, value: Value) -> Operand {
        let words = self.words(value);
        match [words[0].from, words[1].from] {
            [From::Word(low), From::Word(high)] if low.is_multiple_of(2) && high == low + 1 => {
                Operand::uniform_pair(low)
            }
            [From::Bits(low), From::Bits(high)] => self.wide_literal([low, high]),
            _ => Operand::of(self.in_vector(&words)),
        }
    }

    /// Words side by side in registers.
    pub(super) fn in_vector(&mut self, words: &[Operand]) -> Register {
        match side_by_side(words) {
            Some(register) => register,
            None => self.join(words),
        }
    }

    /// A word that isn't zero where `value` holds, or to the contrary where it doesn't.
    pub(super) fn ask(&mut self, value: Value) -> (Operand, bool) {
        if self.known[value.index()].is_none()
            && let Some(maker) = self.makers[value.index()]
            && maker.alu == Alu::Not
            && self.width(value) == Width::Bool
        {
            let (word, is_contrary) = self.ask(maker.arguments.as_slice()[0]);
            return (word, !is_contrary);
        }
        (self.read(value), false)
    }

    pub(super) fn hold(&mut self, value: Value, held: Held) {
        self.held[value.index()] = held;
    }

    /// Notes that `value` is this one word.
    pub(super) fn keep_one(&mut self, value: Value, word: Operand) {
        let held = match word.from {
            From::Word(place) => Held::Word(place),
            From::Register(register) => Held::Vector(register),
            _ => Held::Vector(self.join(&[word])),
        };
        self.hold(value, held);
    }

    /// Notes that the words of `value` are these.
    pub(super) fn keep_all(&mut self, value: Value, words: &[Operand]) {
        match words {
            [word] => self.keep_one(value, *word),
            _ => {
                let register = self.in_vector(words);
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
        if self.shader.stage == Stage::Fragment {
            self.end_fragment();
        }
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
            Kind::ShaderClock => {
                let time = self.compute_several(Opcode::Clock, &[], 2);
                self.keep_words(results, &Self::all_words(time));
            }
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
            Kind::OrderedPart { .. } => self.unsupported("fragments in the order of primitives"),
            _ => self.unsupported("an operation written out before"),
        }
    }
}

/// The same word, or the lower half or byte a small number of `width` is in.
pub(super) const fn part_of(word: Operand, width: Width) -> Operand {
    match width {
        Width::W16 => word.part(Part::Low),
        Width::W8 => word.part(Part::Byte(0)),
        _ => word,
    }
}
