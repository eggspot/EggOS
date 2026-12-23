//! Writes instructions as the 128 bits the GPU reads.

use super::instruction::{
    ADDRESS, Across, FLAG, IntelInstruction, Operand, Pipe, Region, Stride, Token, Type, Wait,
};
use super::opcodes::Opcode;
use super::{Generation, Shape};
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

const BYTES: i64 = 16;
/// Words after a shader's end, so that what is fetched ahead is its own.
const PADDING: usize = 32;
const CONSTANTS_ALIGNMENT: usize = 16;
const ADDRESS_NUMBER: u32 = 0x10;
const FLAG_NUMBER: u32 = 0x30;
const BY_LANE: u32 = 0xF;

/// An instruction isn't this generation's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Missing(pub Opcode);

/// The fields of one instruction.
#[derive(Default)]
struct Fields(u128);

impl Fields {
    /// Puts `value` into the bits from `low` to `high`.
    fn set(&mut self, high: u32, low: u32, value: u32) {
        debug_assert!(high - low >= 31 || value >> (high - low + 1) == 0);
        self.0 |= u128::from(value) << low;
    }

    fn flag(&mut self, at: u32, is_set: bool) {
        self.set(at, at, is_set.into());
    }

    /// Puts bits `from + length - 1` to `from` of `value` at `low`.
    fn scatter(&mut self, value: u32, from: u32, length: u32, low: u32) {
        self.set(
            low + length - 1,
            low,
            value >> from & (u32::MAX >> (32 - length)),
        );
    }

    fn words(self) -> [u32; 4] {
        [
            self.0 as u32,
            (self.0 >> 32) as u32,
            (self.0 >> 64) as u32,
            (self.0 >> 96) as u32,
        ]
    }
}

/// Where the hardware finds a register: whether it is one for values, its number, and the byte
/// in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Spot {
    is_general: bool,
    number: u32,
    byte: u32,
}

fn spot(register: Register, byte: u16, shape: Shape) -> Spot {
    let at = u32::from(register.at());
    let byte = u32::from(byte);
    match register.file {
        FLAG => Spot {
            is_general: false,
            number: FLAG_NUMBER + at / 2,
            byte: at % 2 * 2 + byte,
        },
        ADDRESS => Spot {
            is_general: false,
            number: ADDRESS_NUMBER,
            byte: at * 2 + byte,
        },
        _ => {
            let from = shape.byte_of(register) + byte;
            let size = u32::from(shape.generation.register_bytes());
            Spot {
                is_general: true,
                number: from / size,
                byte: from % size,
            }
        }
    }
}

const fn log2(value: u8) -> u32 {
    value.trailing_zeros()
}

/// 0, 1, 2 and 4 as 0 to 3.
const fn step_code(value: u8) -> u32 {
    match value {
        0 => 0,
        _ => log2(value) + 1,
    }
}

const fn type_code(kind: Type, generation: Generation, is_immediate: bool) -> u32 {
    if generation.is_xe() {
        return match kind {
            Type::U8 | Type::U4s => 0,
            Type::U16 => 1,
            Type::U32 => 2,
            Type::U64 => 3,
            Type::S8 | Type::S4s => 4,
            Type::S16 => 5,
            Type::S32 => 6,
            Type::S64 => 7,
            Type::F16 => 9,
            Type::F32 => 10,
            Type::F64 => 11,
        };
    }
    let is_eleven = matches!(generation, Generation::Gfx11);
    match kind {
        Type::U32 => 0,
        Type::S32 => 1,
        Type::U16 => 2,
        Type::S16 => 3,
        Type::U8 | Type::U4s => 4,
        Type::S4s if is_immediate => 6,
        Type::S8 | Type::S4s => 5,
        Type::F64 if is_immediate => 10,
        Type::F64 => 6,
        Type::F32 if is_eleven => 9,
        Type::F32 => 7,
        Type::U64 if is_eleven => 6,
        Type::U64 => 8,
        Type::S64 if is_eleven => 7,
        Type::S64 => 9,
        Type::F16 if is_eleven => 8,
        Type::F16 if is_immediate => 11,
        Type::F16 => 10,
    }
}

/// The type's code among those of the same sort, for three operands.
const fn short_code(kind: Type, generation: Generation) -> u32 {
    if generation.is_xe() {
        return match kind {
            Type::F16 => 1,
            Type::F32 => 2,
            Type::F64 => 3,
            whole => type_code(whole, generation, false),
        };
    }
    if matches!(generation, Generation::Gfx11) {
        return match kind {
            Type::F16 => 0,
            Type::F32 => 1,
            Type::F64 => 2,
            whole => type_code(whole, generation, false),
        };
    }
    match kind {
        Type::F32 => 0,
        Type::S32 => 1,
        Type::F64 => 3,
        Type::F16 => 4,
        _ => 2,
    }
}

const fn pipe_code(pipe: Pipe) -> u32 {
    match pipe {
        Pipe::None => 0,
        Pipe::All => 1 << 3,
        Pipe::Float => 2 << 3,
        Pipe::Integer => 3 << 3,
        Pipe::Long => 4 << 3,
        Pipe::Math => 5 << 3,
    }
}

/// What an instruction waits for as its field holds it.
pub(super) fn wait_code(wait: Wait, is_send: bool, generation: Generation) -> u32 {
    let distance = u32::from(wait.distance);
    let is_new = generation >= Generation::Xe2;
    match wait.token {
        None if distance == 0 => 0,
        None => pipe_code(wait.pipe) | distance,
        Some((token, number)) if distance == 0 => {
            let mode = match (token, is_new) {
                (Token::Set, false) => 0x40,
                (Token::Written, false) => 0x20,
                (Token::Read, false) => 0x30,
                (Token::Set, true) => 0xC0,
                (Token::Written, true) => 0x80,
                (Token::Read, true) => 0xA0,
            };
            mode | u32::from(number)
        }
        Some((_, number)) if !is_new => 1 << 7 | distance << 4 | u32::from(number),
        Some((token, number)) => {
            let mode = match (is_send, token, wait.pipe) {
                (true, _, Pipe::Integer) => 3,
                (true, _, Pipe::Float) => 2,
                (true, ..) => 1,
                (false, _, Pipe::All) => 3,
                (false, Token::Read, _) => 2,
                (false, ..) => 1,
            };
            mode << 8 | distance << 5 | u32::from(number)
        }
    }
}

struct Encoder<'a> {
    own: &'a IntelInstruction,
    shape: Shape,
    fields: Fields,
}

impl Encoder<'_> {
    fn generation(&self) -> Generation {
        self.shape.generation
    }

    /// The register of an operand that isn't bits.
    fn spot(&self, operand: &Operand) -> Spot {
        match *operand {
            Operand::Region(Region { register, byte, .. }) => spot(register, byte, self.shape),
            Operand::Named { number, byte, .. } => Spot {
                is_general: false,
                number: number.into(),
                byte: byte.into(),
            },
            Operand::Indirect { word, .. } => Spot {
                is_general: true,
                number: 0,
                byte: word.into(),
            },
            Operand::None | Operand::Bits(..) => Spot {
                is_general: false,
                number: 0,
                byte: 0,
            },
        }
    }

    fn stride(&self, operand: &Operand) -> Stride {
        match operand {
            Operand::Region(Region { stride, .. }) | Operand::Named { stride, .. } => {
                stride.within(self.own.lanes)
            }
            _ => Stride::ONE,
        }
    }

    /// The step between a result's values, which is never none.
    fn result_step(&self) -> u32 {
        match &self.own.result {
            Operand::Region(Region { stride, .. }) => step_code(stride.across.max(1)),
            _ => 1,
        }
    }

    fn signs(operand: &Operand) -> (bool, bool) {
        match operand {
            Operand::Region(region) => (region.is_absolute, region.is_negated),
            _ => (false, false),
        }
    }

    fn flag(&self) -> u32 {
        let of = self
            .own
            .predicate
            .map(|predicate| predicate.flag)
            .or(self.own.compared.map(|compared| compared.flag));
        of.map_or(0, |flag| flag.at().into())
    }

    /// The number put into the field for conditions.
    fn condition(&self) -> u32 {
        match self.own.opcode {
            Opcode::Math | Opcode::Sync => self.own.function.into(),
            _ => self
                .own
                .compared
                .map_or(0, |compared| compared.condition.code()),
        }
    }

    fn across(&self, across: Across) -> u32 {
        let lanes = self.own.lanes;
        match (across, lanes) {
            (Across::Each, _) => 1,
            (Across::AnyOfQuad, _) => 6,
            (Across::Any, 8) => 8,
            (Across::All, 8) => 9,
            (Across::Any, _) => 10,
            (Across::All, _) => 11,
        }
    }

    fn common(&mut self, number: u32) {
        let own = self.own;
        let (lanes, first) = (log2(own.lanes), u32::from(own.first));
        let (flag, condition) = (self.flag(), self.condition());
        self.fields.set(6, 0, number);
        let (across, is_inverted) = match own.predicate {
            Some(predicate) => (self.across(predicate.across), predicate.is_inverted),
            None => (0, false),
        };
        if self.generation() >= Generation::Xe2 {
            let wait = wait_code(own.wait, own.opcode.is_send(), self.generation());
            self.fields.set(17, 8, wait);
            self.fields.set(20, 18, lanes);
            self.fields.set(21, 21, flag % 2);
            self.fields.set(23, 22, flag / 2);
            self.fields.set(25, 24, first / 8);
            let across = match own.predicate.map(|predicate| predicate.across) {
                None => 0,
                Some(Across::Each) => 1,
                Some(Across::Any | Across::AnyOfQuad) => 2,
                Some(Across::All) => 3,
            };
            self.fields.set(27, 26, across);
            self.fields.flag(28, is_inverted);
            self.fields.flag(31, own.is_whole);
        } else if self.generation().is_xe() {
            let wait = wait_code(own.wait, own.opcode.is_send(), self.generation());
            self.fields.set(15, 8, wait);
            self.fields.set(18, 16, lanes);
            self.fields.set(21, 19, first / 4);
            self.fields.set(22, 22, flag % 2);
            self.fields.set(23, 23, flag / 2);
            self.fields.set(27, 24, across);
            self.fields.flag(28, is_inverted);
            self.fields.flag(31, own.is_whole);
        } else {
            self.fields.flag(11, first % 8 >= 4);
            self.fields.set(13, 12, first / 8);
            self.fields.set(15, 14, if own.is_switched { 2 } else { 0 });
            self.fields.set(19, 16, across);
            self.fields.flag(20, is_inverted);
            self.fields.set(23, 21, lanes);
            if !own.opcode.is_send() {
                self.fields.set(27, 24, condition);
                self.fields.flag(31, own.is_clamped);
            }
            self.fields.set(32, 32, flag % 2);
            self.fields.set(33, 33, flag / 2);
            self.fields.flag(34, own.is_whole);
        }
    }

    /// A register among the fields of generation 12 on: which sort, the byte and the number.
    fn place(&mut self, low: u32, spot: Spot, extra: Option<u32>) {
        self.fields.flag(low, spot.is_general);
        let is_new = self.generation() >= Generation::Xe2;
        let byte = match is_new && spot.is_general {
            true => spot.byte / 2,
            false => spot.byte,
        };
        if let Some(extra) = extra
            && is_new
            && spot.is_general
        {
            self.fields.flag(extra, spot.byte % 2 != 0);
        }
        self.fields.set(low + 5, low + 1, byte);
        self.fields.set(low + 13, low + 6, spot.number);
    }

    fn immediate(operand: &Operand) -> u32 {
        match *operand {
            Operand::Bits(bits, kind)
                if kind.bytes() == 2 && kind != Type::U4s && kind != Type::S4s =>
            {
                (bits & 0xFFFF) * 0x1_0001
            }
            Operand::Bits(bits, _) => bits,
            _ => 0,
        }
    }

    fn put_immediate(&mut self, operand: &Operand) {
        self.fields.set(127, 96, Self::immediate(operand));
    }

    fn two(&mut self) {
        let own = self.own;
        let generation = self.generation();
        let result = self.spot(&own.result);
        let step = self.result_step();
        let none = Operand::None;
        let first = own.operands.first().unwrap_or(&none);
        let second = own.operands.get(1).unwrap_or(&none);
        let code = |operand: &Operand| type_code(operand.kind(), generation, operand.is_bits());
        if generation.is_xe() {
            let writes_accumulator = own.opcode == Opcode::Mach && generation < Generation::Xe2;
            self.fields.flag(33, writes_accumulator);
            self.fields.flag(34, own.is_clamped);
            self.fields.set(39, 36, code(&own.result));
            self.fields.set(49, 48, step);
            self.place(50, result, Some(33));
            self.fields.set(43, 40, code(first));
            self.fields.set(95, 92, self.condition());
            let is_wide = generation >= Generation::Xe2;
            for (index, operand) in [first, second].into_iter().enumerate() {
                let is_first = index == 0;
                if *operand == Operand::None {
                    continue;
                }
                if !is_first {
                    self.fields.set(91, 88, code(operand));
                }
                if operand.is_bits() {
                    self.fields.flag(46 + index as u32, true);
                    self.put_immediate(operand);
                    continue;
                }
                let stride = self.stride(operand);
                let (is_absolute, is_negated) = Self::signs(operand);
                let at = self.spot(operand);
                let base = if is_first { 64 } else { 96 };
                self.fields.set(base + 1, base, step_code(stride.across));
                let (indirect, width, vertical) = if is_first {
                    (80, 81, 84)
                } else {
                    (112, 113, 116)
                };
                let mut steps = step_code(stride.vertical);
                if let Operand::Indirect {
                    word, is_by_lane, ..
                } = operand
                {
                    self.fields.flag(indirect, true);
                    self.fields.set(base + 15, base + 12, (*word).into());
                    if *is_by_lane {
                        steps = BY_LANE;
                    }
                } else {
                    self.place(base + 2, at, is_first.then_some(87));
                }
                self.fields.set(width + 2, width, log2(stride.width));
                match is_wide {
                    true => self.fields.set(vertical + 2, vertical, steps & 7),
                    false => self.fields.set(vertical + 3, vertical, steps),
                }
                let sign = if is_first { 44 } else { 120 };
                self.fields.flag(sign, is_absolute);
                self.fields.flag(sign + 1, is_negated);
            }
            return;
        }
        self.fields.flag(28, own.opcode == Opcode::Mach);
        self.fields.set(36, 35, result.is_general.into());
        self.fields.set(40, 37, code(&own.result));
        self.fields.set(52, 48, result.byte);
        self.fields.set(60, 53, result.number);
        self.fields.set(62, 61, step);
        for (index, operand) in [first, second].into_iter().enumerate() {
            let is_first = index == 0;
            let (file, kind, base) = if is_first { (41, 43, 64) } else { (89, 91, 96) };
            if *operand == Operand::None {
                if !is_first && first.is_bits() {
                    self.fields.set(94, 91, code(first));
                }
                continue;
            }
            self.fields.set(kind + 3, kind, code(operand));
            if operand.is_bits() {
                self.fields.set(file + 1, file, 3);
                self.put_immediate(operand);
                continue;
            }
            let at = self.spot(operand);
            let stride = self.stride(operand);
            let (is_absolute, is_negated) = Self::signs(operand);
            let mut steps = step_code(stride.vertical);
            self.fields.set(file + 1, file, at.is_general.into());
            if let Operand::Indirect {
                word, is_by_lane, ..
            } = operand
            {
                self.fields.set(base + 12, base + 9, (*word).into());
                self.fields.flag(base + 15, true);
                if *is_by_lane {
                    steps = BY_LANE;
                }
            } else {
                self.fields.set(base + 4, base, at.byte);
                self.fields.set(base + 12, base + 5, at.number);
            }
            self.fields.flag(base + 13, is_absolute);
            self.fields.flag(base + 14, is_negated);
            self.fields
                .set(base + 17, base + 16, step_code(stride.across));
            self.fields.set(base + 20, base + 18, log2(stride.width));
            self.fields.set(base + 24, base + 21, steps);
        }
    }

    /// The code of how far apart rows of a three-operand instruction are.
    fn row_code(&self, stride: Stride) -> u32 {
        match (stride.vertical, self.generation().is_xe()) {
            (0, _) => 0,
            (1, true) | (2, false) => 1,
            (4, _) => 2,
            _ => 3,
        }
    }

    fn three(&mut self) {
        let own = self.own;
        let generation = self.generation();
        let result = self.spot(&own.result);
        let is_float = own.result.kind().is_float();
        let result_code = short_code(own.result.kind(), generation);
        let codes: Vec<u32> = own
            .operands
            .iter()
            .map(|operand| short_code(operand.kind(), generation))
            .collect();
        let step = u32::from(self.result_step() == 2);
        if generation.is_xe() {
            self.fields.flag(34, own.is_clamped);
            self.fields.set(38, 36, result_code);
            self.fields.flag(39, is_float);
            self.fields.set(48, 48, step);
            self.place(50, result, Some(33));
            self.fields.set(95, 92, self.condition());
            for (index, operand) in own.operands.iter().enumerate() {
                let stride = self.stride(operand);
                let (is_absolute, is_negated) = Self::signs(operand);
                let rows = self.row_code(stride);
                let (kind, signs, step, base, extra) = match index {
                    0 => (40, 44, 64, 66, Some(87)),
                    1 => (88, 86, 96, 98, None),
                    _ => (80, 84, 112, 114, None),
                };
                self.fields.set(kind + 2, kind, codes[index]);
                self.fields.flag(signs, is_absolute);
                self.fields.flag(signs + 1, is_negated);
                match index {
                    0 => {
                        self.fields.flag(43, rows & 2 != 0);
                        self.fields.flag(35, rows & 1 != 0);
                    }
                    1 => {
                        self.fields.flag(91, rows & 2 != 0);
                        self.fields.flag(83, rows & 1 != 0);
                    }
                    _ => {}
                }
                if let Operand::Bits(bits, _) = operand {
                    self.fields.flag(if index == 0 { 46 } else { 47 }, true);
                    self.fields.set(step + 15, step, bits & 0xFFFF);
                    continue;
                }
                self.fields.set(step + 1, step, step_code(stride.across));
                let at = self.spot(operand);
                self.place(base, at, extra);
            }
            return;
        }
        for (index, operand) in own.operands.iter().enumerate() {
            let (is_absolute, is_negated) = Self::signs(operand);
            let at = 37 + 2 * index as u32;
            self.fields.flag(at, is_absolute);
            self.fields.flag(at + 1, is_negated);
        }
        self.fields.set(63, 56, result.number);
        if generation == Generation::Gfx11 {
            self.fields.flag(35, is_float);
            self.fields.set(48, 46, result_code);
            self.fields.set(49, 49, step);
            self.fields.set(55, 53, result.byte / 4);
            for (index, operand) in own.operands.iter().enumerate() {
                let stride = self.stride(operand);
                let (file, kind, rows, step, byte, number) = match index {
                    0 => (43, 64, Some(67), 69, 71, 76),
                    1 => (44, 85, Some(88), 90, 92, 97),
                    _ => (45, 106, None, 111, 113, 118),
                };
                self.fields.set(kind + 2, kind, codes[index]);
                if let Operand::Bits(bits, _) = operand {
                    self.fields.flag(file, true);
                    self.fields.set(kind + 18, kind + 3, bits & 0xFFFF);
                    continue;
                }
                if let Some(rows) = rows {
                    self.fields.set(rows + 1, rows, self.row_code(stride));
                }
                let at = self.spot(operand);
                self.fields.set(step + 1, step, step_code(stride.across));
                self.fields.set(byte + 4, byte, at.byte);
                self.fields.set(number + 7, number, at.number);
            }
            return;
        }
        self.fields.flag(8, true);
        self.fields.set(45, 43, codes[1]);
        self.fields.set(48, 46, result_code);
        self.fields.set(52, 49, 0xF);
        self.fields.set(55, 53, result.byte / 4);
        for (index, operand) in own.operands.iter().enumerate() {
            let base = 64 + 21 * index as u32;
            let at = self.spot(operand);
            let is_one = self.stride(operand) == Stride::ONE;
            self.fields.flag(base, is_one);
            self.fields
                .set(base + 8, base + 1, if is_one { 0 } else { 0xE4 });
            self.fields.set(base + 11, base + 9, at.byte / 4);
            self.fields.set(base + 19, base + 12, at.number);
        }
    }

    /// How many registers an operand of a message fills.
    fn length(&self, operand: &Operand) -> u32 {
        operand.register().map_or(0, |register| {
            self.shape
                .bytes(register)
                .div_ceil(self.generation().register_bytes().into())
        })
    }

    fn message(&mut self) {
        let own = self.own;
        let Some(message) = own.message.as_deref() else {
            return;
        };
        let generation = self.generation();
        let result = self.spot(&own.result);
        let first = self.spot(&own.operands[0]);
        let second = self.spot(&own.operands[1]);
        let lengths = self.length(&own.operands[0]) << 25
            | self.length(&own.result) << 20
            | u32::from(message.has_header) << 19;
        let descriptor = message.descriptor | lengths;
        let more = self.length(&own.operands[1]);
        if generation.is_xe() {
            self.fields.flag(34, message.is_last);
            self.fields.flag(39, message.is_surface_alone);
            self.fields.set(95, 92, message.unit.number());
            for (low, spot) in [(50, result), (66, first), (98, second)] {
                self.fields.flag(low, spot.is_general);
                self.fields.set(low + 13, low + 6, spot.number);
            }
            match message.descriptor_by {
                Some(_) => self.fields.flag(48, true),
                None => {
                    self.fields.scatter(descriptor, 30, 2, 122);
                    self.fields.scatter(descriptor, 25, 5, 67);
                    self.fields.scatter(descriptor, 20, 5, 51);
                    self.fields.scatter(descriptor, 11, 9, 113);
                    self.fields.scatter(descriptor, 0, 11, 81);
                }
            }
            let offset = (message.offset as u32) << 12;
            match message.extended_by {
                Some(by) => {
                    self.fields.flag(49, true);
                    self.fields.set(42, 40, u32::from(by.at()) / 2);
                    if generation >= Generation::Xe2 {
                        self.fields.scatter(offset, 28, 4, 124);
                        self.fields.scatter(offset, 26, 2, 96);
                        self.fields.scatter(offset, 24, 2, 64);
                        self.fields.scatter(offset, 19, 5, 43);
                        self.fields.scatter(offset, 12, 4, 36);
                    }
                    if message.is_surface_alone || generation >= Generation::Xe2 {
                        self.fields.set(103, 99, more);
                    }
                }
                None => {
                    let extended = message.extended | more << 6;
                    self.fields.scatter(extended, 28, 4, 124);
                    self.fields.scatter(extended, 26, 2, 96);
                    self.fields.scatter(extended, 24, 2, 64);
                    self.fields.scatter(extended, 11, 13, 35);
                    self.fields.scatter(extended, 6, 5, 99);
                }
            }
            return;
        }
        self.fields.set(27, 24, message.unit.number());
        self.fields.flag(35, result.is_general);
        self.fields.flag(36, second.is_general);
        self.fields.set(51, 44, second.number);
        self.fields.set(60, 53, result.number);
        self.fields.set(76, 69, first.number);
        self.fields.flag(127, message.is_last);
        match message.descriptor_by {
            Some(_) => self.fields.flag(77, true),
            None => self.fields.set(126, 96, descriptor),
        }
        match message.extended_by {
            Some(by) => {
                self.fields.flag(61, true);
                self.fields.set(82, 80, u32::from(by.at()) / 2);
            }
            None => {
                self.fields.scatter(message.extended, 16, 16, 80);
                self.fields.set(67, 64, more);
            }
        }
    }

    fn branch(&mut self, near: i32, far: i32) {
        let own = self.own;
        let result = self.spot(&own.result);
        let code = type_code(Type::S32, self.generation(), false);
        let has_far = matches!(
            own.opcode,
            Opcode::If | Opcode::Else | Opcode::Break | Opcode::Continue | Opcode::Halt
        );
        if self.generation().is_xe() {
            self.fields.flag(46, true);
            self.fields.flag(47, has_far);
        } else {
            self.fields.set(36, 35, result.is_general.into());
            self.fields.set(40, 37, code);
            self.fields.set(42, 41, 3);
            self.fields.set(46, 43, code);
            self.fields.set(62, 61, 1);
        }
        self.fields.set(127, 96, near as u32);
        if has_far {
            self.fields.set(95, 64, far as u32);
        } else if !self.generation().is_xe() {
            self.fields.set(94, 91, code);
        }
    }
}

/// The bits a message's descriptor needs that only its registers say, for one given partly in
/// a register.
pub(super) fn lengths(own: &IntelInstruction, shape: Shape) -> u32 {
    let encoder = Encoder {
        own,
        shape,
        fields: Fields::default(),
    };
    encoder.length(&own.operands[0]) << 25 | encoder.length(&own.result) << 20
}

/// The four words of `own`, whose jumps go this many bytes from it.
///
/// # Errors
/// When this generation has no such instruction.
pub(super) fn encode_one(
    own: &IntelInstruction,
    near: i32,
    far: i32,
    shape: Shape,
) -> Result<[u32; 4], Missing> {
    let number = own
        .opcode
        .number(shape.generation)
        .ok_or(Missing(own.opcode))?;
    let mut encoder = Encoder {
        own,
        shape,
        fields: Fields::default(),
    };
    encoder.common(number);
    if own.opcode.is_jump() {
        encoder.branch(near, far);
    } else if own.opcode.is_send() {
        encoder.message();
    } else if own.opcode.has_three_operands() {
        encoder.three();
    } else if own.opcode != Opcode::Nop {
        encoder.two();
    }
    Ok(encoder.fields.words())
}

/// Writes all of `program`, then `constants`, and gives back where in the words these start.
///
/// # Errors
/// When this generation has no such instruction.
pub(super) fn encode(
    program: &Program<IntelInstruction>,
    constants: &[u8],
    shape: Shape,
) -> Result<(Vec<u32>, u32), Missing> {
    let mut starts = Vec::with_capacity(program.blocks.len());
    let mut count = 0i64;
    for block in &program.blocks {
        let ahead = block
            .steps
            .iter()
            .take_while(|step| !matches!(step, Step::Own(own) if own.opcode.is_meeting()))
            .count();
        let has_meeting = ahead < block.steps.len();
        starts.push(count + if has_meeting { ahead as i64 } else { 0 });
        count += block.steps.len() as i64;
    }
    let mut words = Vec::with_capacity(count as usize * 4 + PADDING);
    let mut at = 0i64;
    for step in program.blocks.iter().flat_map(|block| &block.steps) {
        let Step::Own(own) = step else {
            continue;
        };
        let away = |block: u32| {
            let to = starts.get(block as usize).copied().unwrap_or(count);
            ((to - at) * BYTES) as i32
        };
        let (near, far) = own
            .jump
            .map_or((0, 0), |jump| (away(jump.near), away(jump.far)));
        words.extend(encode_one(own, near, far, shape)?);
        at += 1;
    }
    words.resize(words.len() + PADDING, 0);
    while words.len() % CONSTANTS_ALIGNMENT != 0 {
        words.push(0);
    }
    let first = crate::ir::number(words.len());
    words.extend(constants.chunks(4).map(|bytes| {
        let mut word = [0; 4];
        word[..bytes.len()].copy_from_slice(bytes);
        u32::from_le_bytes(word)
    }));
    Ok((words, first))
}
