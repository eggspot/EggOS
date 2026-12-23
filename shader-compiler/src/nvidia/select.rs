//! Chooses the GPU's instructions for a shader.

use super::glue::{copy_truth, is_not_zero, word_of_truth};
use super::instruction::{
    Condition, From, NvidiaInstruction, Opcode, Operand, SCALAR, SHARED_TRUTH, Size, TRUTH, Truth,
    VECTOR,
};
use super::prepare::{Prepared, own};
use super::{CompileError, NvidiaOptions, USER_DATA_AT, UserData};
use crate::ir::{Alu, Few, Kind, Operation, Shader, Slot, Value, Width};
use crate::machine::{Move, Place, Program, Register, Source, Step};
use crate::passes::Divergence;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Where a value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    None,
    /// Once for all lanes.
    Scalar(Register),
    /// A word or two in each lane.
    Vector(Register),
    /// A truth in each lane.
    Mask(Register),
    /// A truth all lanes share.
    SharedMask(Register),
    /// From this byte of constant buffer 0 on.
    Word(u16),
}

/// The arithmetic a value came from.
#[derive(Debug, Clone, Copy)]
pub(super) struct Maker {
    pub alu: Alu,
    pub arguments: Few,
    pub is_exact: bool,
}

/// What the driver gives the address of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pointed {
    Table(u8),
    Constants,
}

/// What was loaded from a descriptor table: its number, the offset and the byte after it.
pub(super) type Loaded = (u8, Value, u32);

pub(super) struct Selector<'a> {
    pub shader: &'a Shader,
    pub options: &'a NvidiaOptions<'a>,
    pub prepared: &'a Prepared,
    pub divergence: &'a Divergence,
    /// Whether any value is held once for all lanes.
    pub has_shared: bool,
    pub is_scalar: Vec<bool>,
    pub known: Vec<Option<u64>>,
    pub uses: Vec<u32>,
    pub makers: Vec<Option<Maker>>,
    pub held: Vec<Held>,
    pub program: Program<NvidiaInstruction>,
    pub pointers: Vec<(Pointed, Register)>,
    pub loaded: Vec<(Loaded, Operand)>,
    pub flow: super::flow::Flow,
    pub outputs: BTreeMap<(Slot, u8), Value>,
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
    let count = words.len() as u8;
    let is_next = |(at, word): (u8, &Operand)| {
        let place = Place::Virtual {
            number,
            part: part + at,
        };
        *word == Operand::of(Register { place, ..first })
    };
    let is_aligned = part.is_multiple_of(align_of(count));
    let is_whole = first.size == 1 && is_aligned && (0..).zip(words).all(is_next);
    is_whole.then_some(Register {
        size: count,
        ..first
    })
}

const fn align_of(words: u8) -> u8 {
    match words {
        1 => 1,
        2 => 2,
        _ => 4,
    }
}

/// Whether an instruction's only operand has the place that takes every kind.
const fn takes_any(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::CountBits
            | Opcode::ReverseBits
            | Opcode::FindHighest { .. }
            | Opcode::Math(_)
            | Opcode::FloatToFloat { .. }
            | Opcode::FloatToWhole { .. }
            | Opcode::WholeToFloat { .. }
            | Opcode::Round(_)
            | Opcode::Move
    )
}

/// Whether it reads up to three operands of which one can be something else than a register.
const fn is_arithmetic(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::FAdd
            | Opcode::FMul
            | Opcode::FMulZero
            | Opcode::FMultiplyAdd
            | Opcode::FExtreme
            | Opcode::FCompare(..)
            | Opcode::DAdd
            | Opcode::DMul
            | Opcode::DMultiplyAdd
            | Opcode::DCompare(..)
            | Opcode::HAdd
            | Opcode::HMul
            | Opcode::HMultiplyAdd
            | Opcode::HExtreme
            | Opcode::HCompare(..)
            | Opcode::Add3 { .. }
            | Opcode::MultiplyAdd
            | Opcode::MultiplyAddWide { .. }
            | Opcode::Extreme { .. }
            | Opcode::Compare { .. }
            | Opcode::Logic(_)
            | Opcode::Shift(_)
            | Opcode::FieldMask
            | Opcode::SignExtend
            | Opcode::Select
    )
}

/// How many words an instruction reads of its operand number `place`.
const fn words_read(opcode: Opcode, place: usize) -> u8 {
    match opcode {
        Opcode::DAdd | Opcode::DMul | Opcode::DMultiplyAdd | Opcode::DCompare(..) => 2,
        Opcode::MultiplyAddWide { .. } if place == 2 => 2,
        _ => 1,
    }
}

/// The answers of three bits' function when the first two are exchanged.
const fn exchanged_table(table: u8) -> u8 {
    const SAME: u8 = 0b1100_0011;
    table & SAME | (table & 0b0011_0000) >> 2 | (table & 0b0000_1100) << 2
}

/// The same instruction with its first two operands exchanged, where there is one.
fn exchanged(own: &NvidiaInstruction) -> Option<NvidiaInstruction> {
    let mut other = own.clone();
    other.operands.swap(0, 1);
    other.opcode = match own.opcode {
        Opcode::FCompare(condition, meeting) => Opcode::FCompare(condition.exchanged(), meeting),
        Opcode::DCompare(condition, meeting) => Opcode::DCompare(condition.exchanged(), meeting),
        Opcode::HCompare(condition, meeting) => Opcode::HCompare(condition.exchanged(), meeting),
        Opcode::Compare {
            condition,
            meeting,
            is_signed,
            has_lower,
        } => Opcode::Compare {
            condition: condition.exchanged(),
            meeting,
            is_signed,
            has_lower,
        },
        Opcode::Logic(table) => Opcode::Logic(exchanged_table(table)),
        Opcode::Select => {
            other.conditions[0] = other.conditions[0].not();
            Opcode::Select
        }
        Opcode::Shift(_) | Opcode::FieldMask | Opcode::SignExtend => return None,
        opcode => opcode,
    };
    Some(other)
}

impl Selector<'_> {
    pub(super) fn width(&self, value: Value) -> Width {
        self.shader.width(value)
    }

    pub(super) fn unsupported(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    /// Whether what is computed now may be held once for all lanes.
    pub(super) const fn can_share(&self) -> bool {
        self.has_shared && !self.flow.is_apart()
    }

    pub(super) fn register(&mut self, file: u8, words: u8) -> Register {
        self.program.define(file, words, align_of(words))
    }

    pub(super) fn vector_register(&mut self, words: u8) -> Register {
        self.register(VECTOR, words)
    }

    pub(super) fn truth_register(&mut self) -> Register {
        self.program.define(TRUTH, 1, 1)
    }

    pub(super) fn file_of(&self, result: Value) -> u8 {
        match self.is_scalar[result.index()] {
            true => SCALAR,
            false => VECTOR,
        }
    }

    /// Adds an instruction as it is.
    pub(super) fn push(&mut self, own: NvidiaInstruction) {
        self.program.push(Step::Own(own));
    }

    /// Adds arithmetic, with the operands its encoding can't take moved first.
    pub(super) fn emit(&mut self, mut own: NvidiaInstruction) {
        let file = if own.is_shared() { SCALAR } else { VECTOR };
        if file == SCALAR {
            for operand in &mut own.operands {
                if matches!(operand.from, From::Constant(_)) {
                    *operand = self.in_register(*operand, SCALAR, 1);
                }
            }
        }
        let is_foreign = |operand: Operand| match operand.from {
            From::Zero => false,
            From::Register(register) => register.file != file,
            _ => true,
        };
        if takes_any(own.opcode) || !is_arithmetic(own.opcode) {
            self.push(own);
            return;
        }
        if is_foreign(own.operands[0])
            && own.operands.len() > 1
            && !is_foreign(own.operands[1])
            && let Some(other) = exchanged(&own)
        {
            own = other;
        }
        let mut has_other = false;
        for place in 0..own.operands.len() {
            if !is_foreign(own.operands[place]) {
                continue;
            }
            if place == 0 || has_other {
                let words = words_read(own.opcode, place);
                own.operands[place] = self.in_register(own.operands[place], file, words);
            } else {
                has_other = true;
            }
        }
        self.push(own);
    }

    /// The same operand out of a register of `file`; one of two words is a register pair, a
    /// place in the constant buffer, or a double's high word.
    fn in_register(&mut self, operand: Operand, file: u8, words: u8) -> Operand {
        let parts: Vec<Operand> = match (operand.from, words) {
            (From::Register(register), _) => (0..words)
                .map(|word| Operand::of(register.part(word, 1)))
                .collect(),
            (From::Constant(byte), _) => (0..u16::from(words))
                .map(|word| Operand::constant(byte + word * 4))
                .collect(),
            (From::Bits(high), 2) => alloc::vec![Operand::ZERO, Operand::word(high)],
            (From::Bits(bits), _) => alloc::vec![Operand::word(bits)],
            (From::Zero, _) => alloc::vec![Operand::ZERO; words.into()],
        };
        Operand {
            from: From::Register(self.join(file, &parts)),
            ..operand
        }
    }

    /// An instruction's result, one word, in a new register of `file`.
    pub(super) fn compute(&mut self, opcode: Opcode, file: u8, operands: &[Operand]) -> Register {
        let result = self.register(file, 1);
        self.emit(NvidiaInstruction::new(opcode, Some(result), operands));
        result
    }

    /// The same as an operand of the next.
    pub(super) fn word(&mut self, opcode: Opcode, file: u8, operands: &[Operand]) -> Operand {
        Operand::of(self.compute(opcode, file, operands))
    }

    /// A new truth, shared where `file` is the shared registers', from a comparison.
    pub(super) fn ask(
        &mut self,
        opcode: Opcode,
        file: u8,
        operands: &[Operand],
        conditions: &[Truth],
    ) -> Register {
        let truth = self.truth_beside(file);
        self.emit(NvidiaInstruction::asking(opcode, truth, operands).with(conditions));
        truth
    }

    /// A new truth of the file that belongs to `file`.
    pub(super) fn truth_beside(&mut self, file: u8) -> Register {
        let file = if file == SCALAR { SHARED_TRUTH } else { TRUTH };
        self.program.define(file, 1, 1)
    }

    /// Whether a comparison of whole numbers holds.
    pub(super) fn compare(
        &mut self,
        condition: Condition,
        file: u8,
        operands: [Operand; 2],
        is_signed: bool,
    ) -> Register {
        let opcode = Opcode::Compare {
            condition,
            meeting: super::instruction::Meeting::And,
            is_signed,
            has_lower: false,
        };
        self.ask(opcode, file, &operands, &[])
    }

    /// The first operand where `truth` holds, the second elsewhere.
    pub(super) fn select(
        &mut self,
        truth: Truth,
        file: u8,
        when: Operand,
        otherwise: Operand,
    ) -> Register {
        let result = self.register(file, 1);
        let own = NvidiaInstruction::new(Opcode::Select, Some(result), &[when, otherwise]);
        self.emit(own.with(&[truth]));
        result
    }

    /// A function of up to three truths, by the table of its answers.
    pub(super) fn combine(&mut self, table: u8, file: u8, truths: &[Truth]) -> Register {
        let mut conditions = [Truth::ALWAYS; 3];
        conditions[..truths.len()].copy_from_slice(truths);
        let truth = self.truth_beside(file);
        let own = NvidiaInstruction::asking(Opcode::Truths(table, 0), truth, &[]);
        self.push(own.with(&conditions));
        truth
    }

    /// Adds moves made at the same time.
    pub(super) fn moves(&mut self, moves: Vec<Move>) {
        if !moves.is_empty() {
            self.program.push(Step::Moves(moves));
        }
    }

    /// Adds the move of one word to `moves`.
    pub(super) fn move_word(&mut self, moves: &mut Vec<Move>, to: Register, from: Operand) {
        if let Some(bits) = from.known()
            && from.is_plain()
        {
            moves.push(Move {
                to,
                from: Source::Bits(bits),
            });
            return;
        }
        let from = match from.from {
            From::Register(register) if from.is_plain() => match (register.file, to.file) {
                (VECTOR, SCALAR) => self.given_to_all(register),
                _ => register,
            },
            From::Constant(byte) if to.file == SCALAR => {
                let loaded = self.register(SCALAR, 1);
                self.push(NvidiaInstruction {
                    offset: byte.into(),
                    ..NvidiaInstruction::new(Opcode::LoadConstant(Size::One), Some(loaded), &[])
                });
                loaded
            }
            _ => {
                let moved = self.register(to.file, 1);
                self.push(NvidiaInstruction::new(Opcode::Move, Some(moved), &[from]));
                moved
            }
        };
        moves.push(Move {
            to,
            from: Source::Register(from),
        });
    }

    /// Moves `words` to the words of `to`, all at the same time.
    pub(super) fn fill(&mut self, to: Register, words: &[Operand]) {
        let mut moves = Vec::with_capacity(words.len());
        for (word, &from) in (0..).zip(words) {
            self.move_word(&mut moves, to.part(word, 1), from);
        }
        self.moves(moves);
    }

    /// The words side by side in a new register of `file`.
    pub(super) fn join(&mut self, file: u8, words: &[Operand]) -> Register {
        let to = self.register(file, words.len() as u8);
        self.fill(to, words);
        to
    }

    /// One word that every lane has, once for all of them.
    fn given_to_all(&mut self, register: Register) -> Register {
        let shared = self.register(SCALAR, 1);
        self.push(NvidiaInstruction::new(
            Opcode::ToShared,
            Some(shared),
            &[Operand::of(register)],
        ));
        shared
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
            Held::Scalar(register) | Held::Vector(register) => Self::all_words(register),
            Held::Word(byte) => (0..count)
                .map(|word| Operand::constant(byte + u16::from(word) * 4))
                .collect(),
            Held::Mask(truth) => {
                let word = self.vector_register(1);
                self.push(word_of_truth(word, Truth::of(truth)));
                alloc::vec![Operand::of(word)]
            }
            Held::SharedMask(truth) => {
                let file = if self.can_share() { SCALAR } else { VECTOR };
                let truth = match file {
                    SCALAR => truth,
                    _ => self.own_truth(truth),
                };
                let word = self.register(file, 1);
                self.push(word_of_truth(word, Truth::of(truth)));
                alloc::vec![Operand::of(word)]
            }
        }
    }

    /// `value`, of 32 bits or fewer, or its lowest word.
    pub(super) fn read(&mut self, value: Value) -> Operand {
        self.words(value)[0]
    }

    /// `value` in registers of each lane's own.
    pub(super) fn read_vector(&mut self, value: Value) -> Register {
        if let Held::Vector(register) = self.held[value.index()]
            && self.known[value.index()].is_none()
        {
            return register;
        }
        let words = self.words(value);
        self.in_vector(&words)
    }

    /// Words side by side in registers of each lane's own.
    pub(super) fn in_vector(&mut self, words: &[Operand]) -> Register {
        match side_by_side(words) {
            Some(register) if register.file == VECTOR => register,
            _ => self.join(VECTOR, words),
        }
    }

    /// A copy of a shared truth for each lane.
    fn own_truth(&mut self, shared: Register) -> Register {
        let truth = self.truth_register();
        self.push(copy_truth(truth, Truth::of(shared)));
        truth
    }

    /// Whether `value` holds, as an instruction of each lane reads it.
    pub(super) fn mask(&mut self, value: Value) -> Truth {
        if let Some(bits) = self.known[value.index()] {
            return if bits & 1 != 0 {
                Truth::ALWAYS
            } else {
                Truth::NEVER
            };
        }
        Truth::of(match self.held[value.index()] {
            Held::Mask(truth) => truth,
            Held::SharedMask(truth) => self.own_truth(truth),
            _ => {
                let word = self.read(value);
                let truth = self.truth_register();
                self.emit(is_not_zero(truth, word));
                truth
            }
        })
    }

    /// The same as an instruction that runs once for all lanes reads it.
    pub(super) fn shared_mask(&mut self, value: Value) -> Truth {
        if self.known[value.index()].is_some() {
            return self.mask(value);
        }
        Truth::of(match self.held[value.index()] {
            Held::SharedMask(truth) => truth,
            _ => {
                let word = self.read(value);
                let word = Operand::of(self.join(SCALAR, &[word]));
                let truth = self.truth_beside(SCALAR);
                self.emit(is_not_zero(truth, word));
                truth
            }
        })
    }

    /// The same for an instruction whose result goes to `file`.
    pub(super) fn mask_for(&mut self, file: u8, value: Value) -> Truth {
        match file {
            SCALAR => self.shared_mask(value),
            _ => self.mask(value),
        }
    }

    pub(super) fn hold(&mut self, value: Value, held: Held) {
        self.held[value.index()] = held;
    }

    /// Notes that `value` is in `register`, moved to where other places look for it.
    pub(super) fn keep(&mut self, value: Value, register: Register) {
        let held = match (self.is_scalar[value.index()], register.file) {
            (true, VECTOR) => {
                let words = Self::all_words(register);
                Held::Scalar(self.join(SCALAR, &words))
            }
            (_, SCALAR) => Held::Scalar(register),
            _ => Held::Vector(register),
        };
        self.hold(value, held);
    }

    /// Notes where `value` holds.
    pub(super) fn keep_truth(&mut self, value: Value, truth: Register) {
        if truth.file == SHARED_TRUTH {
            self.hold(value, Held::SharedMask(truth));
            return;
        }
        if !self.is_scalar[value.index()] {
            self.hold(value, Held::Mask(truth));
            return;
        }
        let word = self.vector_register(1);
        self.push(word_of_truth(word, Truth::of(truth)));
        self.keep(value, word);
    }

    /// The full address of what the driver names in two of its words.
    pub(super) fn pointer(&mut self, pointed: Pointed) -> Register {
        match self.pointers.iter().find(|(known, _)| *known == pointed) {
            Some(&(_, register)) => register,
            None => {
                self.unsupported("an address the driver isn't asked for");
                self.join(VECTOR, &[Operand::ZERO; 2])
            }
        }
    }

    /// Writes the whole program.
    pub(super) fn write(&mut self) {
        self.load_pointers();
        self.body();
        self.finish();
        self.settle();
    }

    /// Loads every address the driver gives where all lanes still go the same way.
    fn load_pointers(&mut self) {
        let given = |data: UserData| {
            let place = self.prepared.user_data.iter().position(|one| *one == data);
            let byte = USER_DATA_AT + 4 * crate::ir::number(place.unwrap_or(0));
            Operand::constant(byte as u16)
        };
        let mut halves = Vec::new();
        for data in &self.prepared.user_data {
            match *data {
                UserData::Table {
                    table,
                    is_high: false,
                } => halves.push((
                    Pointed::Table(table),
                    [false, true].map(|is_high| given(UserData::Table { table, is_high })),
                )),
                UserData::Constants { is_high: false } => halves.push((
                    Pointed::Constants,
                    [false, true].map(|is_high| given(UserData::Constants { is_high })),
                )),
                _ => {}
            }
        }
        let file = if self.has_shared { SCALAR } else { VECTOR };
        for (pointed, words) in halves {
            let register = self.join(file, &words);
            self.pointers.push((pointed, register));
        }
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
            Kind::ShaderClock => self.clock(results),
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
                access,
            } => self.read_memory(results, space, *address, *alignment, *access),
            Kind::Write {
                space,
                address,
                values,
                alignment,
                access,
            } => self.write_memory(space, *address, values.as_slice(), *alignment, *access),
            Kind::Atomic {
                space,
                operation,
                address,
                value,
                compare,
            } => {
                let result = results.iter().next();
                self.atomic(result, space, *operation, *address, *value, *compare);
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
                self.atomic_image(result, image, *operation, *value, *compare);
            }
            Kind::QueryImage {
                image,
                shape,
                query,
                level,
            } => self.query_image(results, image, *shape, *query, *level),
            Kind::Own(asked) => match asked.number {
                own::USER => {
                    let byte = USER_DATA_AT + 4 * asked.detail;
                    self.hold(results.first, Held::Word(byte as u16));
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
