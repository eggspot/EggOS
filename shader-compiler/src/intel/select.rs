//! Chooses the GPU's instructions for a shader.

use super::arguments::Argument;
use super::glue::{flag_bits, only};
use super::instruction::{
    FLAG, IntelInstruction, Operand, Predicate, SCALAR, Stride, Type, VECTOR,
};
use super::opcodes::{Condition, Opcode};
use super::prepare::Prepared;
use super::{CompileError, Generation, IntelOptions, Shape, own};
use crate::ir::{Alu, Few, Kind, Operation, Shader, Slot, Stage, Value, Width};
use crate::machine::{Move, Program, Register, Source, Step};
use crate::passes::Divergence;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Where a value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    None,
    /// Once for all lanes; a truth as 0 or 1.
    Scalar(Register),
    /// A word or two in each lane.
    Vector(Register),
    /// A truth as a bit for each lane, any at all for the ones not running.
    Mask(Register),
}

/// The arithmetic a value came from.
#[derive(Debug, Clone, Copy)]
pub(super) struct Maker {
    pub alu: Alu,
    pub arguments: Few,
    pub is_exact: bool,
}

/// An address a shader loads from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pointed {
    Table(u8),
    PushConstants,
    Constants,
}

/// What was loaded from a descriptor table: its number, the offset and the words.
pub(super) type Loaded = (u8, Value, u8);

pub(super) struct Selector<'a> {
    pub shader: &'a Shader,
    pub options: &'a IntelOptions<'a>,
    pub shape: Shape,
    pub prepared: &'a Prepared,
    pub divergence: &'a Divergence,
    pub is_scalar: Vec<bool>,
    pub known: Vec<Option<u64>>,
    pub uses: Vec<u32>,
    pub makers: Vec<Option<Maker>>,
    pub held: Vec<Held>,
    pub program: Program<IntelInstruction>,
    /// The hardware's words, copied out of the way.
    pub arguments: BTreeMap<Argument, Register>,
    /// A fragment's inputs by number and component: the value at the first vertex and what the
    /// hardware gives for the other two.
    pub planes: BTreeMap<(u16, u8), Register>,
    /// The full addresses of what the driver names by their low halves.
    pub pointers: Vec<(Pointed, Register)>,
    pub loaded: Vec<(Loaded, Register)>,
    /// Numbers in registers, for operands that can't be written in the instruction.
    pub constants: Vec<(u32, Register)>,
    /// The number of the first lane that runs, while the same ones do.
    pub first_running: Option<Register>,
    pub flow: super::flow::Flow,
    /// The lanes whose fragments still count, where others run too.
    pub live: Option<Register>,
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

/// How the numbers of `width` are read, by whether they are floats.
pub(super) const fn float_type(width: Width) -> Type {
    match width {
        Width::W64 => Type::F64,
        Width::W32 => Type::F32,
        _ => Type::F16,
    }
}

impl Selector<'_> {
    pub(super) const fn generation(&self) -> Generation {
        self.shape.generation
    }

    pub(super) const fn lanes(&self) -> u8 {
        self.shape.lanes
    }

    pub(super) fn width(&self, value: Value) -> Width {
        self.shader.width(value)
    }

    pub(super) const fn is_fragment(&self) -> bool {
        matches!(self.shader.stage, Stage::Fragment)
    }

    pub(super) fn unsupported(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    /// Registers for `words` words all lanes share.
    pub(super) fn scalar_register(&mut self, words: u8) -> Register {
        let align = match words {
            1 => 1,
            2 => 2,
            _ => 4,
        };
        self.program.define(SCALAR, words, align)
    }

    /// The same, starting at one of the hardware's registers and filling whole ones.
    pub(super) fn aligned_register(&mut self, words: u8) -> Register {
        let size = self.generation().register_bytes() / 4;
        let words = words.next_multiple_of(size);
        self.program.define(SCALAR, words, size)
    }

    /// Registers for `words` words of each lane.
    pub(super) fn vector_register(&mut self, words: u8) -> Register {
        let row = self.shape.row();
        self.program.define(VECTOR, words * row, row)
    }

    pub(super) fn register(&mut self, file: u8, words: u8) -> Register {
        match file {
            SCALAR => self.scalar_register(words),
            _ => self.vector_register(words),
        }
    }

    pub(super) fn flag_register(&mut self) -> Register {
        self.program.define(FLAG, 1, 1)
    }

    /// A word for each lane, for whichever lanes run, laid out like one of a lane's own words.
    pub(super) fn row_register(&mut self) -> Register {
        self.aligned_register(self.shape.lanes)
    }

    /// One word of a register with several.
    pub(super) fn word_of(&self, register: Register, word: u8) -> Register {
        match register.file {
            SCALAR => register.part(word, 1),
            _ => {
                let row = self.shape.row();
                register.part(word * row, row)
            }
        }
    }

    /// A [`Self::row_register`] as an instruction for every lane reads or writes it.
    pub(super) const fn row_operand(register: Register, kind: Type) -> Operand {
        let every = (4 / kind.bytes()) as u8;
        Operand::at(register, 0, kind, Stride::every(every))
    }

    /// Adds an instruction as it is.
    pub(super) fn push(&mut self, own: IntelInstruction) {
        self.program.push(Step::Own(own));
    }

    /// Adds an instruction, with the operands its encoding can't take moved first.
    pub(super) fn emit(&mut self, mut own: IntelInstruction) {
        let is_two = own.operands.len() == 2 && own.opcode != Opcode::Math;
        if is_two && own.operands[0].is_bits() && !own.operands[1].is_bits() {
            let can_swap = match own.opcode {
                Opcode::Cmp => {
                    if let Some(compared) = &mut own.compared {
                        compared.condition = compared.condition.exchanged();
                    }
                    true
                }
                Opcode::Sel => {
                    if let Some(predicate) = &mut own.predicate {
                        predicate.is_inverted = !predicate.is_inverted;
                    }
                    true
                }
                opcode => opcode.is_commutative() || opcode == Opcode::PMulHigh,
            };
            if can_swap {
                own.operands.swap(0, 1);
            }
        }
        let most = match own.operands.len() {
            _ if own.opcode == Opcode::Math => 0,
            1 => 1,
            2 => 2,
            _ => 0,
        };
        for place in 0..own.operands.len() {
            let is_last = place + 1 == most;
            if let Operand::Bits(bits, kind) = own.operands[place]
                && !is_last
            {
                own.operands[place] = self.constant(bits, kind);
            }
        }
        self.push(own);
    }

    /// A number in a register, read as `kind`.
    pub(super) fn constant(&mut self, bits: u32, kind: Type) -> Operand {
        let known = self.constants.iter().find(|(known, _)| *known == bits);
        let register = match known {
            Some(&(_, register)) => register,
            None => {
                let register = self.scalar_register(1);
                self.push(IntelInstruction::whole(
                    Opcode::Mov,
                    1,
                    Operand::of(register, Type::U32),
                    &[Operand::word(bits)],
                ));
                self.constants.push((bits, register));
                register
            }
        };
        Operand::of(register, kind)
    }

    /// An instruction that runs once for all lanes, or for each, by where its result goes.
    pub(super) fn instruction(
        &self,
        opcode: Opcode,
        file: u8,
        result: Operand,
        operands: &[Operand],
    ) -> IntelInstruction {
        match file {
            SCALAR => IntelInstruction::whole(opcode, 1, result, operands),
            _ => IntelInstruction::new(opcode, self.shape.lanes, result, operands),
        }
    }

    /// An instruction's result, one word of `kind`, in a new register of `file`.
    pub(super) fn compute(
        &mut self,
        opcode: Opcode,
        kind: Type,
        file: u8,
        operands: &[Operand],
    ) -> Register {
        let result = self.register(file, 1);
        let own = self.instruction(opcode, file, Operand::of(result, kind), operands);
        self.emit(own);
        result
    }

    /// The same for whole numbers all lanes share.
    pub(super) fn shared(&mut self, opcode: Opcode, operands: &[Operand]) -> Register {
        self.compute(opcode, Type::U32, SCALAR, operands)
    }

    /// The same for each lane's own.
    pub(super) fn by_lane(&mut self, opcode: Opcode, operands: &[Operand]) -> Register {
        self.compute(opcode, Type::U32, VECTOR, operands)
    }

    /// The smaller or, with [`Condition::GreaterEqual`], the greater of two numbers.
    pub(super) fn extreme(
        &mut self,
        condition: Condition,
        kind: Type,
        file: u8,
        operands: &[Operand],
    ) -> Register {
        const UNUSED: Register = Register::fixed(FLAG, 0, 1);
        let result = self.register(file, 1);
        let own = self
            .instruction(Opcode::Sel, file, Operand::of(result, kind), operands)
            .comparing(condition, UNUSED);
        self.emit(own);
        result
    }

    /// The first operand in the lanes of `flag`, the second in the others.
    pub(super) fn select(
        &mut self,
        flag: Register,
        kind: Type,
        when: Operand,
        otherwise: Operand,
    ) -> Register {
        let result = self.vector_register(1);
        let own = self
            .instruction(
                Opcode::Sel,
                VECTOR,
                Operand::of(result, kind),
                &[when, otherwise],
            )
            .with(Predicate::on(flag));
        self.emit(own);
        result
    }

    /// The lanes for which a comparison holds.
    pub(super) fn compare(&mut self, condition: Condition, operands: &[Operand]) -> Register {
        let flag = self.flag_register();
        let result = Operand::null(operands[0].kind());
        let own = self
            .instruction(Opcode::Cmp, VECTOR, result, operands)
            .comparing(condition, flag);
        self.emit(own);
        flag
    }

    /// Computes a flag from others, whichever lanes run.
    pub(super) fn combine(&mut self, opcode: Opcode, operands: &[Operand]) -> Register {
        let flag = self.flag_register();
        self.push(IntelInstruction::whole(
            opcode,
            1,
            flag_bits(flag),
            operands,
        ));
        flag
    }

    /// Adds moves made at the same time.
    pub(super) fn moves(&mut self, moves: Vec<Move>) {
        if !moves.is_empty() {
            self.program.push(Step::Moves(moves));
        }
    }

    /// Adds the moves of one word, read as 32 bits, to `moves`.
    pub(super) fn move_word(&mut self, moves: &mut Vec<Move>, to: Register, from: Operand) {
        let from = match from {
            Operand::Bits(bits, _) => {
                moves.push(Move {
                    to,
                    from: Source::Bits(bits),
                });
                return;
            }
            Operand::Region(region) if from == Operand::of(region.register, region.kind) => {
                region.register
            }
            other => self.compute(Opcode::Mov, Type::U32, to.file, &[other]),
        };
        let from = match (to.file, from.file) {
            (SCALAR, VECTOR) => self.first_lane(from),
            _ => from,
        };
        if to.file == from.file {
            moves.push(Move {
                to,
                from: Source::Register(from),
            });
            return;
        }
        for unit in 0..to.size {
            moves.push(Move {
                to: to.part(unit, 1),
                from: Source::Register(from),
            });
        }
    }

    /// Moves `words` to the words of `to`, all at the same time.
    pub(super) fn fill(&mut self, to: Register, words: &[Operand]) {
        let mut moves = Vec::with_capacity(words.len());
        for (word, &from) in (0..).zip(words) {
            let to = self.word_of(to, word);
            self.move_word(&mut moves, to, from);
        }
        self.moves(moves);
    }

    /// The words side by side in a new register of `file`.
    pub(super) fn join(&mut self, file: u8, words: &[Operand]) -> Register {
        let to = self.register(file, words.len() as u8);
        self.fill(to, words);
        to
    }

    /// How many words a register has.
    pub(super) const fn word_count(&self, register: Register) -> u8 {
        match register.file {
            SCALAR => register.size,
            _ => register.size / self.shape.row(),
        }
    }

    fn all_words(&self, register: Register) -> Vec<Operand> {
        (0..self.word_count(register))
            .map(|word| Operand::of(self.word_of(register, word), Type::U32))
            .collect()
    }

    /// The same words in registers of each lane's own.
    pub(super) fn to_vector(&mut self, register: Register) -> Register {
        match register.file {
            VECTOR => register,
            _ => {
                let words = self.all_words(register);
                self.join(VECTOR, &words)
            }
        }
    }

    /// The lanes that run now.
    pub(super) fn running(&mut self) -> Register {
        let flag = self.combine(Opcode::Mov, &[Operand::half(0)]);
        let mut own = IntelInstruction::new(
            Opcode::Mov,
            self.shape.lanes,
            Operand::null(Type::S32),
            &[Operand::Bits(1, Type::S32)],
        )
        .comparing(Condition::NotEqual, flag);
        if let Some(compared) = &mut own.compared {
            compared.is_kept = true;
        }
        self.push(own);
        flag
    }

    /// The number of the first lane of `flag`.
    pub(super) fn first_of(&mut self, flag: Register) -> Register {
        let bits = self.shared(Opcode::Mov, &[flag_bits(flag)]);
        self.shared(Opcode::Fbl, &[Operand::of(bits, Type::U32)])
    }

    /// The words of the lane with the number in `lane`.
    pub(super) fn pick_lane(&mut self, register: Register, lane: Register) -> Register {
        let count = self.word_count(register);
        let picked: Vec<Operand> = (0..count)
            .map(|word| {
                let from = Operand::of(self.word_of(register, word), Type::U32);
                let operands = [from, Operand::of(lane, Type::U32)];
                Operand::of(self.shared(Opcode::PPickLane, &operands), Type::U32)
            })
            .collect();
        match picked[..] {
            [Operand::Region(only)] => only.register,
            _ => self.join(SCALAR, &picked),
        }
    }

    /// What the first lane that runs has, once for all lanes.
    pub(super) fn first_lane(&mut self, register: Register) -> Register {
        if register.file == SCALAR {
            return register;
        }
        let lane = match self.first_running {
            Some(lane) => lane,
            None => {
                let running = self.running();
                let lane = self.first_of(running);
                self.first_running = Some(lane);
                lane
            }
        };
        self.pick_lane(register, lane)
    }

    /// `value`, of 32 bits or fewer, as an instruction reads it.
    pub(super) fn read(&mut self, value: Value, kind: Type) -> Operand {
        if let Some(bits) = self.known[value.index()] {
            let bits = match kind.bytes() {
                1 => bits as u32 & 0xFF,
                2 => bits as u32 & 0xFFFF,
                _ => bits as u32,
            };
            return Operand::Bits(bits, kind);
        }
        match self.held[value.index()] {
            Held::None => Operand::Bits(0, kind),
            Held::Scalar(register) | Held::Vector(register) => Operand::of(register, kind),
            Held::Mask(mask) => {
                let word = self.select(mask, Type::U32, Operand::word(1), Operand::ZERO);
                Operand::of(word, kind)
            }
        }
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
            Held::Scalar(register) | Held::Vector(register) => self.all_words(register),
            _ => {
                let low = self.read(value, Type::U32);
                let mut words = alloc::vec![low];
                words.resize(count.into(), Operand::ZERO);
                words
            }
        }
    }

    /// `value` in registers of each lane's own.
    pub(super) fn read_vector(&mut self, value: Value) -> Register {
        if let Held::Vector(register) = self.held[value.index()]
            && self.known[value.index()].is_none()
        {
            return register;
        }
        let words = self.words(value);
        match words[..] {
            [Operand::Region(only)] if only.register.file == VECTOR => only.register,
            _ => self.join(VECTOR, &words),
        }
    }

    /// `value`, the same in all lanes, in registers they share.
    pub(super) fn read_shared(&mut self, value: Value) -> Register {
        if let Held::Scalar(register) | Held::Vector(register) = self.held[value.index()]
            && self.known[value.index()].is_none()
        {
            return self.first_lane(register);
        }
        let words = self.words(value);
        self.join(SCALAR, &words)
    }

    /// The lanes in which `truth` holds.
    pub(super) fn mask(&mut self, truth: Value) -> Register {
        if let Some(bits) = self.known[truth.index()] {
            let all = if bits & 1 != 0 { u16::MAX } else { 0 };
            return self.combine(Opcode::Mov, &[Operand::half(all)]);
        }
        if let Held::Mask(mask) = self.held[truth.index()] {
            return mask;
        }
        if let Some(maker) = self.makers[truth.index()]
            && let Some(mask) = self.compared_mask(maker)
        {
            return mask;
        }
        let word = self.read(truth, Type::U32);
        self.compare(Condition::NotEqual, &[word, Operand::ZERO])
    }

    pub(super) fn hold(&mut self, value: Value, held: Held) {
        self.held[value.index()] = held;
    }

    /// Notes that `value` is in `register`, moved to where other places look for it.
    pub(super) fn keep(&mut self, value: Value, register: Register) {
        let held = match self.is_scalar[value.index()] {
            true => Held::Scalar(self.first_lane(register)),
            false => Held::Vector(self.to_vector(register)),
        };
        self.hold(value, held);
    }

    /// Notes the lanes in which `value` holds.
    pub(super) fn keep_mask(&mut self, value: Value, mask: Register) {
        if !self.is_scalar[value.index()] {
            self.hold(value, Held::Mask(mask));
            return;
        }
        let word = self.select(mask, Type::U32, Operand::word(1), Operand::ZERO);
        self.keep(value, word);
    }

    /// The hardware's word `argument`, which the shader asked for.
    pub(super) fn argument(&mut self, argument: Argument) -> Register {
        match self.arguments.get(&argument) {
            Some(&register) => register,
            None => self.join(SCALAR, &[Operand::ZERO]),
        }
    }

    /// The full address of what the driver gives the low half of.
    pub(super) fn pointer(&mut self, data: Pointed) -> Register {
        match self.pointers.iter().find(|(known, _)| *known == data) {
            Some(&(_, register)) => register,
            None => {
                self.unsupported("an address the driver isn't asked for");
                self.join(SCALAR, &[Operand::ZERO; 2])
            }
        }
    }

    /// `own`, only for the lanes whose results count where others run too.
    pub(super) fn in_live_lanes(&self, own: IntelInstruction) -> IntelInstruction {
        only(own, self.live)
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
            Kind::OrderedPart { is_start } => self.ordered_part(*is_start),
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
            Kind::Own(own) => self.own(results.first, own),
            Kind::If { .. }
            | Kind::Block { .. }
            | Kind::Loop { .. }
            | Kind::Yield(_)
            | Kind::Branch { .. }
            | Kind::Return
            | Kind::Unreachable => self.flow_operation(operation),
            _ => self.unsupported("an operation written out before"),
        }
    }

    fn own(&mut self, result: Value, own: &crate::ir::Own) {
        match own.number {
            own::ARGUMENT => {
                let register = self.argument(Argument(own.detail));
                self.keep(result, register);
            }
            own::LANE => {
                let lane = self.lane_number();
                self.keep(result, lane);
            }
            own::QUAD_PLACE => self.quad_place(result, own.detail as u8),
            own::INTERPOLATE => {
                self.interpolate(result, own.detail, [own.arguments[0], own.arguments[1]]);
            }
            own::PLANE => self.plane(result, own.detail),
            own::IS_HELPER => {
                let mask = match self.live {
                    Some(live) => self.combine(Opcode::Not, &[flag_bits(live)]),
                    None => self.combine(Opcode::Mov, &[Operand::half(0)]),
                };
                self.keep_mask(result, mask);
            }
            _ => self.unsupported("an operation of another back end"),
        }
    }

    /// Each lane's own number.
    pub(super) fn lane_number(&mut self) -> Register {
        const FIRST_EIGHT: Operand = Operand::Bits(0x7654_3210, Type::U4s);
        const EIGHT: u8 = 8;
        let row = self.row_register();
        let halves = |lane: u16| Operand::at(row, lane * 4, Type::U32, Stride::every(1));
        self.push(IntelInstruction::whole(
            Opcode::Mov,
            EIGHT,
            halves(0),
            &[FIRST_EIGHT],
        ));
        if self.shape.lanes > EIGHT {
            self.push(IntelInstruction {
                is_updated: true,
                ..IntelInstruction::whole(
                    Opcode::Add,
                    EIGHT,
                    halves(EIGHT.into()),
                    &[halves(0), Operand::word(EIGHT.into())],
                )
            });
        }
        self.from_row(row)
    }

    /// The words of a [`Self::row_register`] in a register of each lane's own.
    pub(super) fn from_row(&mut self, row: Register) -> Register {
        let from = Self::row_operand(row, Type::U32);
        self.by_lane(Opcode::Mov, &[from])
    }
}
