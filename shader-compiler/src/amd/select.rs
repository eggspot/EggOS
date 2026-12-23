//! Chooses the GPU's instructions for a shader.

use super::arguments::Argument;
use super::glue::{copy, word};
use super::instruction::{AmdInstruction, Details, EXEC, FLAGS, Operand, SCALAR, VECTOR};
use super::opcodes::{Format, Opcode};
use super::prepare::Prepared;
use super::{AmdOptions, CompileError, Generation, Pointed, own};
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
    /// A truth as a bit for each lane, any at all for the ones not active.
    Mask(Register),
}

/// The arithmetic a value came from.
#[derive(Debug, Clone, Copy)]
pub(super) struct Maker {
    pub alu: Alu,
    pub arguments: Few,
    pub is_exact: bool,
}

/// What was loaded from a descriptor table: its number, the offset and the words.
pub(super) type Loaded = (u8, Value, u8);

pub(super) struct Selector<'a> {
    pub shader: &'a Shader,
    pub options: &'a AmdOptions<'a>,
    pub prepared: &'a Prepared,
    pub divergence: &'a Divergence,
    pub is_scalar: Vec<bool>,
    pub known: Vec<Option<u64>>,
    pub uses: Vec<u32>,
    pub makers: Vec<Option<Maker>>,
    pub held: Vec<Held>,
    pub program: Program<AmdInstruction>,
    /// The hardware's words, copied out of the way.
    pub arguments: BTreeMap<Argument, Register>,
    /// The full addresses of what the driver names by their low halves.
    pub pointers: Vec<(Pointed, Register)>,
    pub loaded: Vec<(Loaded, Register)>,
    pub flow: super::flow::Flow,
    /// The lanes whose fragments still count.
    pub live: Option<Register>,
    /// Whether the lanes that only help their quad run too.
    pub is_whole_quad: bool,
    pub outputs: BTreeMap<(Slot, u8), Value>,
    pub error: Option<CompileError>,
}

const FIRST_FLOAT: u16 = 240;
const LAST_FLOAT: u16 = FIRST_FLOAT + FLOATS.len() as u16 - 1;
/// The floats the encoding has codes for.
const FLOATS: [f64; 9] = [
    0.5,
    -0.5,
    1.0,
    -1.0,
    2.0,
    -2.0,
    4.0,
    -4.0,
    core::f64::consts::FRAC_1_PI / 2.0,
];

/// The operand for a number of `width` the encoding has a code for.
pub(super) fn inline(bits: u64, width: Width) -> Option<Operand> {
    let shift = 64 - width.bits().min(64);
    let signed = (bits << shift) as i64 >> shift;
    if (-16..=64).contains(&signed) {
        return Some(Operand::small(signed as i16));
    }
    if !matches!(width, Width::W16 | Width::W32 | Width::W64) {
        return None;
    }
    let place = FLOATS
        .iter()
        .position(|&float| crate::fold::float_bits(float, width) == bits)?;
    Some(Operand::Code(FIRST_FLOAT + place as u16))
}

/// How many units a value of `width` takes.
pub(super) const fn units(width: Width) -> u8 {
    match width {
        Width::W64 => 2,
        _ => 1,
    }
}

/// How many masks of lanes an instruction ends its operands with.
const fn masks_read(opcode: Opcode) -> usize {
    matches!(
        opcode,
        Opcode::VCndmaskB32 | Opcode::VAddcCoU32 | Opcode::VSubbCoU32
    ) as usize
}

const fn is_wide_shift(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::VLshlrevB64 | Opcode::VLshrrevB64 | Opcode::VAshrrevI64
    )
}

impl<'a> Selector<'a> {
    pub(super) const fn generation(&self) -> Generation {
        self.options.generation
    }

    pub(super) fn lanes(&self) -> u32 {
        self.generation().lanes()
    }

    /// How many units a mask of lanes takes.
    pub(super) fn mask_units(&self) -> u8 {
        (self.lanes() / 32) as u8
    }

    /// The first for 32 lanes, the second for 64.
    pub(super) fn by_lanes(&self, narrow: Opcode, wide: Opcode) -> Opcode {
        match self.mask_units() {
            1 => narrow,
            _ => wide,
        }
    }

    /// The mask of the lanes that run.
    pub(super) fn exec(&self) -> Register {
        EXEC.part(0, self.mask_units())
    }

    pub(super) fn width(&self, value: Value) -> Width {
        self.shader.width(value)
    }

    pub(super) fn unsupported(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    pub(super) fn scalar_register(&mut self, size: u8) -> Register {
        let align = match size {
            1 => 1,
            2 => 2,
            _ => 4,
        };
        self.program.define(SCALAR, size, align)
    }

    pub(super) fn vector_register(&mut self, size: u8) -> Register {
        self.program.define(VECTOR, size, 1)
    }

    pub(super) fn mask_register(&mut self) -> Register {
        self.scalar_register(self.mask_units())
    }

    /// Adds an instruction as it is.
    pub(super) fn push(&mut self, own: AmdInstruction) {
        self.program.push(Step::Own(own));
    }

    /// Adds an instruction, with the operands its encoding can't take moved to registers first.
    pub(super) fn emit(&mut self, mut own: AmdInstruction) {
        match own.opcode.format() {
            Format::Sop1 | Format::Sop2 | Format::Sopc => self.fit_scalar(&mut own),
            Format::Vop1 | Format::Vop2 | Format::Vop3 | Format::Vopc => self.fit_vector(&mut own),
            _ => {}
        }
        self.push(own);
    }

    fn fit_scalar(&mut self, own: &mut AmdInstruction) {
        for operand in &mut own.operands {
            if operand.is_vector() {
                *operand = self.first_lane(*operand).into();
            }
        }
        if let [Operand::Literal(first), Operand::Literal(second)] = own.operands[..]
            && first != second
        {
            own.operands[1] = self
                .scalar(Opcode::SMovB32, 1, &[Operand::Literal(second)])
                .into();
        }
    }

    fn fit_vector(&mut self, own: &mut AmdInstruction) {
        if matches!(own.opcode, Opcode::VReadlaneB32 | Opcode::VWritelaneB32) {
            return;
        }
        let is_first = self.generation() == Generation::Gfx9;
        let most = match is_first || is_wide_shift(own.opcode) {
            true => 1,
            false => 2,
        };
        let format = own.opcode.format();
        let is_short = !own.details.has_modifiers()
            && own.mask.is_none()
            && (format == Format::Vop1 || format == Format::Vop2 && own.operands.len() == 2);
        let takes_literal = !is_first || is_short;
        let count = own.operands.len() - masks_read(own.opcode);
        let mut taken: Vec<Operand> = own.operands[count..].to_vec();
        for place in 0..count {
            let operand = own.operands[place];
            let is_literal = matches!(operand, Operand::Literal(_));
            let is_shared = operand
                .register()
                .is_some_and(|register| matches!(register.file, SCALAR | FLAGS));
            if !is_literal && !is_shared || taken.contains(&operand) {
                continue;
            }
            let has_literal = taken.iter().any(|one| matches!(one, Operand::Literal(_)));
            if taken.len() < most && !(is_literal && (has_literal || !takes_literal)) {
                taken.push(operand);
                continue;
            }
            own.operands[place] = self.to_vector(operand).into();
        }
        if is_first && format == Format::Vop2 && own.operands.len() == 2 {
            let can_swap = super::encode::is_commutative(own.opcode);
            let [first, second] = [own.operands[0], own.operands[1]];
            let is_encoded = match (first, second) {
                (Operand::Literal(_), _) => second.is_vector(),
                (_, Operand::Literal(_)) => can_swap && first.is_vector(),
                _ => true,
            };
            if !is_encoded {
                own.operands[1] = self.to_vector(second).into();
            }
        }
        if own.opcode == Opcode::VReadfirstlaneB32 && !own.operands[0].is_vector() {
            own.opcode = Opcode::SMovB32;
        }
    }

    /// An instruction's result in a new register of `file`.
    pub(super) fn compute(
        &mut self,
        opcode: Opcode,
        file: u8,
        size: u8,
        operands: &[Operand],
        details: Details,
    ) -> Register {
        let result = match file {
            SCALAR => self.scalar_register(size),
            _ => self.program.define(file, size, 1),
        };
        self.emit(AmdInstruction {
            details,
            ..AmdInstruction::new(opcode, Some(result), operands)
        });
        result
    }

    pub(super) fn scalar(&mut self, opcode: Opcode, size: u8, operands: &[Operand]) -> Register {
        self.compute(opcode, SCALAR, size, operands, Details::NONE)
    }

    pub(super) fn vector(&mut self, opcode: Opcode, size: u8, operands: &[Operand]) -> Register {
        self.compute(opcode, VECTOR, size, operands, Details::NONE)
    }

    /// The lanes for which a comparison holds.
    pub(super) fn compare(
        &mut self,
        opcode: Opcode,
        operands: &[Operand],
        details: Details,
    ) -> Register {
        let mask = self.mask_register();
        self.emit(AmdInstruction {
            mask: Some(mask),
            details,
            ..AmdInstruction::new(opcode, None, operands)
        });
        mask
    }

    /// Has the scalar condition say how two numbers compare.
    pub(super) fn test(&mut self, opcode: Opcode, operands: &[Operand]) {
        self.emit(AmdInstruction::new(opcode, None, operands));
    }

    /// Adds moves made at the same time.
    pub(super) fn moves(&mut self, moves: Vec<Move>) {
        if !moves.is_empty() {
            self.program.push(Step::Moves(moves));
        }
    }

    /// The moves of one word.
    pub(super) fn move_word(&mut self, to: Register, from: Operand) -> Move {
        let from = match from {
            Operand::Register(register) => Source::Register(register),
            Operand::Literal(bits) => Source::Bits(bits),
            Operand::Code(code @ 128..=192) => Source::Bits(u32::from(code) - 128),
            Operand::Code(code @ 193..=208) => Source::Bits((192 - i32::from(code)) as u32),
            Operand::Code(code @ FIRST_FLOAT..=LAST_FLOAT) => {
                let float = FLOATS[usize::from(code - FIRST_FLOAT)];
                Source::Bits(crate::fold::float_bits(float, Width::W32) as u32)
            }
            other => {
                let register = match to.file {
                    SCALAR => self.scalar(Opcode::SMovB32, 1, &[other]),
                    _ => self.vector(Opcode::VMovB32, 1, &[other]),
                };
                Source::Register(register)
            }
        };
        Move { to, from }
    }

    /// The words side by side in a new register of `file`.
    pub(super) fn join(&mut self, file: u8, words: &[Operand]) -> Register {
        let size = words.len() as u8;
        let to = match file {
            SCALAR => self.scalar_register(size),
            _ => self.program.define(file, size, 1),
        };
        let moves = (0..)
            .zip(words)
            .map(|(unit, &word)| self.move_word(to.part(unit, 1), word))
            .collect();
        self.moves(moves);
        to
    }

    /// `operand` in registers with a word for each lane.
    pub(super) fn to_vector(&mut self, operand: Operand) -> Register {
        match operand {
            Operand::Register(register) if register.file == VECTOR => register,
            Operand::Register(register) => {
                let words: Vec<Operand> = (0..register.size)
                    .map(|unit| register.part(unit, 1).into())
                    .collect();
                self.join(VECTOR, &words)
            }
            other => self.join(VECTOR, &[other]),
        }
    }

    /// `operand` in one register for all lanes, which all have the same.
    pub(super) fn first_lane(&mut self, operand: Operand) -> Register {
        match operand {
            Operand::Register(register) if operand.is_vector() => {
                let words: Vec<Operand> = (0..register.size)
                    .map(|unit| {
                        let part = register.part(unit, 1).into();
                        self.scalar(Opcode::VReadfirstlaneB32, 1, &[part]).into()
                    })
                    .collect();
                match words[..] {
                    [Operand::Register(only)] => only,
                    _ => self.join(SCALAR, &words),
                }
            }
            Operand::Register(register) if register.file == SCALAR => register,
            other => self.scalar(Opcode::SMovB32, 1, &[other]),
        }
    }

    /// `value` as an instruction reads it, a truth as 0 or 1.
    pub(super) fn read(&mut self, value: Value) -> Operand {
        self.read_as(value, false)
    }

    /// The same, for an instruction of 16-bit floats when `is_half` says so.
    pub(super) fn read_as(&mut self, value: Value, is_half: bool) -> Operand {
        let width = self.width(value);
        if let Some(bits) = self.known[value.index()] {
            let taken = match width {
                Width::W64 => Width::W64,
                _ if is_half => Width::W16,
                _ => Width::W32,
            };
            return match inline(bits, taken) {
                Some(operand) => operand,
                None if width == Width::W64 => {
                    let halves = [bits as u32, (bits >> 32) as u32].map(word);
                    self.join(SCALAR, &halves).into()
                }
                None => Operand::Literal(bits as u32),
            };
        }
        match self.held[value.index()] {
            Held::None => Operand::small(0),
            Held::Scalar(register) | Held::Vector(register) => register.into(),
            Held::Mask(mask) => {
                let choices = [Operand::small(0), Operand::small(1), mask.into()];
                self.vector(Opcode::VCndmaskB32, 1, &choices).into()
            }
        }
    }

    /// The words of `value`, the lowest first.
    pub(super) fn words(&mut self, value: Value) -> Vec<Operand> {
        let size = units(self.width(value));
        if let Some(bits) = self.known[value.index()] {
            return (0..size)
                .map(|unit| {
                    let bits = bits >> (32 * u32::from(unit));
                    let bits = bits & u64::from(u32::MAX);
                    inline(bits, Width::W32).unwrap_or(Operand::Literal(bits as u32))
                })
                .collect();
        }
        let whole = self.read(value);
        (0..size).map(|unit| whole.part(unit)).collect()
    }

    /// `value` in registers with a word for each lane.
    pub(super) fn read_vector(&mut self, value: Value) -> Register {
        let words = self.words(value);
        match self.held[value.index()] {
            Held::Vector(register) if self.known[value.index()].is_none() => register,
            _ => match words[..] {
                [only] => self.to_vector(only),
                _ => self.join(VECTOR, &words),
            },
        }
    }

    /// `value`, the same in all lanes, for the scalar unit.
    pub(super) fn read_shared(&mut self, value: Value) -> Operand {
        let operand = self.read(value);
        match operand.is_vector() {
            true => self.first_lane(operand).into(),
            false => operand,
        }
    }

    /// The lanes in which `truth` holds.
    pub(super) fn mask(&mut self, truth: Value) -> Register {
        let mov = self.by_lanes(Opcode::SMovB32, Opcode::SMovB64);
        let size = self.mask_units();
        if let Some(bits) = self.known[truth.index()] {
            return self.scalar(mov, size, &[Operand::small(-i16::from(bits & 1 != 0))]);
        }
        match self.held[truth.index()] {
            Held::Mask(mask) => mask,
            Held::Scalar(_) => {
                self.condition(truth);
                let select = self.by_lanes(Opcode::SCselectB32, Opcode::SCselectB64);
                self.scalar(select, size, &[Operand::small(-1), Operand::small(0)])
            }
            Held::Vector(register) => {
                let operands = [Operand::small(0), register.into()];
                self.compare(Opcode::VCmpNeU32, &operands, Details::NONE)
            }
            Held::None => self.scalar(mov, size, &[Operand::small(0)]),
        }
    }

    /// Has the scalar condition say whether `truth`, the same in all lanes, holds.
    pub(super) fn condition(&mut self, truth: Value) {
        if let Some(maker) = self.makers[truth.index()]
            && self.is_scalar[truth.index()]
            && maker
                .arguments
                .as_slice()
                .iter()
                .all(|&value| self.width(value) != Width::Bool)
            && let Some(opcode) =
                super::alu::scalar_test(maker.alu, self.width(maker.arguments.as_slice()[0]))
        {
            let operands: Vec<Operand> = maker
                .arguments
                .as_slice()
                .iter()
                .map(|&value| self.read_shared(value))
                .collect();
            self.test(opcode, &operands);
            return;
        }
        if let Held::Mask(mask) = self.held[truth.index()]
            && self.known[truth.index()].is_none()
        {
            let and = self.by_lanes(Opcode::SAndB32, Opcode::SAndB64);
            let size = self.mask_units();
            let exec = self.exec();
            self.scalar(and, size, &[mask.into(), exec.into()]);
            return;
        }
        let word = self.read_shared(truth);
        self.test(Opcode::SCmpLgU32, &[word, Operand::small(0)]);
    }

    /// Two numbers by the scalar condition.
    pub(super) fn chosen(&mut self, when: Operand, otherwise: Operand) -> Register {
        self.scalar(Opcode::SCselectB32, 1, &[when, otherwise])
    }

    pub(super) fn hold(&mut self, value: Value, held: Held) {
        self.held[value.index()] = held;
    }

    /// Notes that `value` is in `register`, moved to where other places look for it.
    pub(super) fn keep(&mut self, value: Value, register: Register) {
        let is_shared = register.file == SCALAR;
        let held = match (self.is_scalar[value.index()], is_shared) {
            (true, true) => Held::Scalar(register),
            (true, false) => Held::Scalar(self.first_lane(register.into())),
            (false, _) => Held::Vector(self.to_vector(register.into())),
        };
        self.hold(value, held);
    }

    /// The hardware's word `argument`, which the shader asked for.
    pub(super) fn argument(&self, argument: Argument) -> Operand {
        match self.arguments.get(&argument) {
            Some(&register) => register.into(),
            None => Operand::small(0),
        }
    }

    /// The full address of what the driver gives the low half of.
    pub(super) fn pointer(&mut self, data: Pointed) -> Register {
        match self.pointers.iter().find(|(known, _)| *known == data) {
            Some(&(_, register)) => register,
            None => {
                self.unsupported("an address the driver isn't asked for");
                self.join(SCALAR, &[Operand::small(0); 2])
            }
        }
    }

    /// Sets which lanes run.
    pub(super) fn set_exec(&mut self, from: Operand) {
        let opcode = self.by_lanes(Opcode::SMovB32, Opcode::SMovB64);
        let exec = self.exec();
        self.push(AmdInstruction::new(opcode, Some(exec), &[from]));
    }

    /// A register that holds what `from` does now.
    pub(super) fn saved(&mut self, from: Register) -> Register {
        let opcode = self.by_lanes(Opcode::SMovB32, Opcode::SMovB64);
        let size = self.mask_units();
        self.scalar(opcode, size, &[from.into()])
    }

    /// Runs `body` with only the lanes whose results count, where others run too.
    pub(super) fn in_live_lanes(&mut self, body: impl FnOnce(&mut Self)) {
        let Some(live) = self.live else {
            body(self);
            return;
        };
        let opcode = self.by_lanes(Opcode::SAndSaveexecB32, Opcode::SAndSaveexecB64);
        let size = self.mask_units();
        let saved = self.scalar(opcode, size, &[live.into()]);
        body(self);
        self.set_exec(saved.into());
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
            } => {
                self.in_live_lanes(|this| {
                    this.write_memory(space, *address, values.as_slice(), *alignment, *access);
                });
            }
            Kind::Atomic {
                space,
                operation,
                address,
                value,
                compare,
            } => self.in_live_lanes(|this| {
                let result = results.iter().next();
                this.atomic(result, space, *operation, *address, *value, *compare);
            }),
            Kind::BufferSize(resource) => self.buffer_size(results.first, resource),
            Kind::Sample(sample) => self.sample(results, sample),
            Kind::ReadImage(access) => self.read_image(results, access),
            Kind::WriteImage(access, values) => {
                self.in_live_lanes(|this| this.write_image(access, values.as_slice()));
            }
            Kind::AtomicImage {
                image,
                operation,
                value,
                compare,
            } => self.in_live_lanes(|this| {
                let result = results.iter().next();
                this.atomic_image(result, image, *operation, *value, *compare);
            }),
            Kind::QueryImage {
                image,
                shape,
                query,
                level,
            } => self.query_image(results, image, *shape, *query, *level),
            Kind::Own(own) => self.own(results, own),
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

    fn own(&mut self, results: crate::ir::Results, own: &crate::ir::Own) {
        let result = results.first;
        match own.number {
            own::ARGUMENT => match self.arguments.get(&Argument(own.detail)) {
                Some(&register) => self.keep(result, register),
                None => self.hold(result, Held::None),
            },
            own::FETCH => self.fetch(results, own.detail, own.arguments[0]),
            own::CUBE_FACE | own::CUBE_ACROSS | own::CUBE_DOWN | own::CUBE_AXIS => {
                let opcode = match own.number {
                    own::CUBE_FACE => Opcode::VCubeidF32,
                    own::CUBE_ACROSS => Opcode::VCubescF32,
                    own::CUBE_DOWN => Opcode::VCubetcF32,
                    _ => Opcode::VCubemaF32,
                };
                self.float(result, opcode, &own.arguments);
            }
            own::INTERPOLATE => {
                self.interpolate(result, own.detail, [own.arguments[0], own.arguments[1]]);
            }
            own::PLANE => self.plane(result, own.detail),
            own::LANE => {
                let lane = self.lane_number();
                self.keep(result, lane);
            }
            own::IS_HELPER => {
                let held = match self.live {
                    None => self.scalar(
                        self.by_lanes(Opcode::SMovB32, Opcode::SMovB64),
                        self.mask_units(),
                        &[Operand::small(0)],
                    ),
                    Some(live) => self.scalar(
                        self.by_lanes(Opcode::SNotB32, Opcode::SNotB64),
                        self.mask_units(),
                        &[live.into()],
                    ),
                };
                self.hold(result, Held::Mask(held));
            }
            _ => self.unsupported("an operation of another back end"),
        }
    }

    /// Each lane's own number.
    pub(super) fn lane_number(&mut self) -> Register {
        let all = Operand::small(-1);
        let low = self.vector(Opcode::VMbcntLoU32B32, 1, &[all, Operand::small(0)]);
        match self.mask_units() {
            1 => low,
            _ => self.vector(Opcode::VMbcntHiU32B32, 1, &[all, low.into()]),
        }
    }

    pub(super) const fn is_fragment(&self) -> bool {
        matches!(self.shader.stage, Stage::Fragment)
    }

    /// Copies one word to a named register.
    pub(super) fn set_flag(&mut self, to: Register, from: Operand) {
        let from = match from.is_vector() {
            true => self.first_lane(from).into(),
            false => from,
        };
        self.push(copy(to, from));
    }
}
