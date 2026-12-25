//! Writes instructions as the hardware's words of 64 bits.

use super::Generation;
use super::instruction::{
    After, Data, From, Look, MaliInstruction, Memory, Number, One, Opcode, Operand, Part, Special,
    Spot, Texture, Two, Wide, small_constant,
};
use crate::ir::Number as Meaning;
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

/// The number of uniforms' words on a page.
const PAGE_WORDS: u16 = 64;

/// The code starts at a multiple of this many bytes, and so do the constants after it.
const CODE_ALIGNMENT: usize = 128;

/// What an instruction's fields all lanes start with depend on.
#[derive(Debug, Clone, Copy)]
pub(super) struct Form {
    pub generation: Generation,
    /// How many registers a lane has.
    pub units: u16,
}

/// The kinds of instructions, by the hardware's number.
mod class {
    pub(super) const PAUSE: u8 = 0;
    pub(super) const BRANCH: u8 = 1;
    pub(super) const ASK: u8 = 2;
    pub(super) const MESSAGE: u8 = 4;
    pub(super) const MESSAGE_ONE: u8 = 5;
    pub(super) const MESSAGE_TWO: u8 = 6;
    pub(super) const MESSAGE_THREE: u8 = 7;
    pub(super) const ONE: u8 = 9;
    pub(super) const TWO: u8 = 10;
    pub(super) const THREE: u8 = 11;
    pub(super) const FACE: u8 = 12;
    pub(super) const COMPARE: u8 = 15;
    pub(super) const IMMEDIATE: u8 = 17;
    pub(super) const MESSAGE_BOTH: u8 = 18;
    pub(super) const CHOOSE: u8 = 21;
    pub(super) const SCALED: u8 = 22;
    pub(super) const WIDE_TWO: u8 = 26;
    pub(super) const WIDE_THREE: u8 = 27;
}

const RESULT_AT: u32 = 40;
const CONTROL_AT: u32 = 46;
const OPCODE_AT: u32 = 48;
const CLASS_AT: u32 = 52;
const PAGE_AT: u32 = 57;
const AFTER_AT: u32 = 59;
const SLOT_AT: u32 = 30;
const COUNT_AT: u32 = 33;
const FORMAT_AT: u32 = 24;
const SIZE_AT: u32 = 28;

const NO_RESULT: u64 = 3 << CONTROL_AT;
const NAMED_CONSTANT: u8 = 0xC0;
const NAMED_UNIFORM: u8 = 0x80;
const NAMED_SPECIAL: u8 = 0xE0;

impl Form {
    /// The hardware's number of a register: with few, the lower ones and the ones the hardware
    /// fills are there.
    pub(super) const fn number(self, unit: u16) -> u8 {
        const FIRST_UPPER: u16 = 16;
        const MISSING: u16 = 32;
        match self.units == Generation::FEW_REGISTERS && unit >= FIRST_UPPER {
            true => (unit + MISSING) as u8,
            false => unit as u8,
        }
    }

    fn register(self, register: Register) -> u64 {
        self.number(register.at()).into()
    }

    /// An operand's byte, and the page it is on where it is on one.
    fn source(self, operand: Operand) -> (u64, Option<u8>) {
        match operand.from {
            From::Register(register) => (self.register(register), None),
            From::Bits(bits) => {
                let place = small_constant(bits);
                debug_assert!(place.is_some(), "{bits:#x} is no word of the hardware's");
                (u64::from(NAMED_CONSTANT + place.unwrap_or(0)), None)
            }
            From::Word(place) | From::Pair(place) => {
                let within = (place % PAGE_WORDS) as u8;
                let page = (place / PAGE_WORDS) as u8;
                ((NAMED_UNIFORM + within).into(), Some(page))
            }
            From::Special(special) => {
                let (page, place) = special.place();
                ((NAMED_SPECIAL + place).into(), Some(page))
            }
        }
    }
}

const fn head(class: u8, opcode: u8) -> u64 {
    (class as u64) << CLASS_AT | (opcode as u64) << OPCODE_AT
}

const fn after_bits(after: After) -> u64 {
    let number = match after {
        After::Nothing => 0,
        After::Wait(slots) => slots,
        After::WaitForTests => 8,
        After::WaitForAll => 9,
        After::Meet => 10,
        After::End => 15,
    };
    (number as u64) << AFTER_AT
}

/// How arithmetic on floats names a part of an operand.
const fn float_part(part: Part, number: Number) -> u64 {
    match (number, part) {
        (Number::Halves, Part::Low) => 0,
        (Number::Halves, Part::High) => 3,
        (Number::Halves, _) => 2,
        (_, Part::Low) => 1,
        (_, Part::High) => 2,
        _ => 0,
    }
}

/// How arithmetic on whole numbers does.
const fn whole_part(part: Part) -> u64 {
    match part {
        Part::Whole => 0,
        Part::Low => 2,
        Part::High => 3,
        Part::Byte(byte) => 4 + byte as u64,
        Part::Widened => 8,
    }
}

/// The signs of up to three operands of floats.
fn signs(operands: &[Operand]) -> u64 {
    const FIRST_AT: u32 = 38;
    (0..).zip(operands).fold(0, |bits, (place, operand)| {
        let at = FIRST_AT - 2 * place;
        bits | u64::from(operand.is_negated) << at | u64::from(operand.is_absolute) << (at + 1)
    })
}

/// The parts of up to three operands of floats.
fn float_parts(operands: &[Operand], number: Number) -> u64 {
    const FIRST_AT: u32 = 28;
    (0..).zip(operands).fold(0, |bits, (place, operand)| {
        bits | float_part(operand.part, number) << (FIRST_AT - 2 * place)
    })
}

/// The parts of two operands of whole numbers.
fn whole_parts(operands: &[Operand]) -> u64 {
    const FIRST_AT: u32 = 36;
    const SECOND_AT: u32 = 26;
    let of = |place: usize| {
        operands
            .get(place)
            .map_or(0, |operand| whole_part(operand.part))
    };
    of(0) << FIRST_AT | of(1) << SECOND_AT
}

const fn format_of(number: Meaning) -> u64 {
    match number {
        Meaning::Float => 2,
        Meaning::Signed => 4,
        Meaning::Unsigned => 6,
    }
}

fn size_of(register: Option<Register>) -> u64 {
    register.map_or(0, |register| register.size.into())
}

/// How many components a message moves, one less, and how many registers.
fn components(register: Option<Register>) -> u64 {
    let size = size_of(register);
    size.saturating_sub(1) << SIZE_AT | size << COUNT_AT
}

impl Form {
    /// The registers a message hands over, or those it fills.
    fn moved(self, own: &MaliInstruction) -> u64 {
        const HANDS_OVER: u64 = 1 << CONTROL_AT;
        const FILLS: u64 = 2 << CONTROL_AT;
        let filled = own
            .result
            .map_or(0, |result| FILLS | self.register(result) << RESULT_AT);
        let handed = own
            .handed
            .map_or(0, |handed| HANDS_OVER | self.register(handed) << RESULT_AT);
        filled | handed
    }

    fn result(self, own: &MaliInstruction) -> u64 {
        const LOWER_HALF: u64 = 1 << CONTROL_AT;
        const WHOLE: u64 = 3 << CONTROL_AT;
        let Some(result) = own.result else {
            return NO_RESULT;
        };
        let part = if own.is_half_result {
            LOWER_HALF
        } else {
            WHOLE
        };
        part | self.register(result) << RESULT_AT
    }

    fn one(one: One, operand: Operand) -> u64 {
        const CONVERT: u8 = 0;
        const MOVE: u8 = 1;
        const TAKE_APART: u8 = 9;
        const TABLE: u8 = 12;
        const NUMBER_AT: u32 = 16;
        const PART_AT: u32 = 28;
        const ROUNDING_AT: u32 = 30;
        const PURPOSE_AT: u32 = 24;
        let (kind, number, more) = match one {
            One::LeadingZeros => (MOVE, 4, 0),
            One::CountBits => (MOVE, 12, 0),
            One::ReverseBits => (MOVE, 13, 0),
            One::Widen { is_signed } => {
                let (is_byte, lane) = match operand.part {
                    Part::Byte(byte) => (true, byte.into()),
                    part => (false, u64::from(part == Part::High)),
                };
                let number = match (is_byte, is_signed) {
                    (true, true) => 0,
                    (false, true) => 4,
                    (true, false) => 16,
                    (false, false) => 20,
                };
                (CONVERT, number, lane << PART_AT)
            }
            One::FromSigned => (CONVERT, 9, 0),
            One::FromUnsigned => (CONVERT, 25, 0),
            One::ToSigned(rounding) => (CONVERT, 12, (rounding as u64) << ROUNDING_AT),
            One::ToUnsigned(rounding) => (CONVERT, 28, (rounding as u64) << ROUNDING_AT),
            One::Round(rounding) => (CONVERT, 13, (rounding as u64) << ROUNDING_AT),
            One::Fraction(purpose) => (TAKE_APART, 0, (purpose as u64) << PURPOSE_AT),
            One::Exponent(purpose) => (TAKE_APART, 2, (purpose as u64) << PURPOSE_AT),
            One::Reciprocal => (TABLE, 0, 0),
            One::InverseRoot => (TABLE, 2, 0),
            One::SineEntry => (TABLE, 4, 0),
            One::CosineEntry => (TABLE, 5, 0),
            One::LogarithmEntry => (TABLE, 8, 0),
        };
        head(class::ONE, kind) | number << NUMBER_AT | more | signs(&[operand])
    }

    fn arithmetic(own: &MaliInstruction) -> Option<u64> {
        const NUMBER_AT: u32 = 16;
        const CLAMP_AT: u32 = 32;
        let operands = &own.operands[..];
        let clamp = (own.clamp as u64) << CLAMP_AT;
        Some(match own.opcode {
            Opcode::Move => head(class::ONE, 1),
            Opcode::AddImmediate => {
                const IMMEDIATE_AT: u32 = 8;
                head(class::IMMEDIATE, 0) | u64::from(own.immediate) << IMMEDIATE_AT
            }
            Opcode::One(one) => Self::one(one, operands[0]),
            Opcode::Two(two, number) => {
                let fields = match number {
                    Number::Float | Number::Halves => {
                        float_parts(operands, number) | signs(operands) | clamp
                    }
                    _ if two == Two::JoinHalves => {
                        const FIRST_AT: u32 = 28;
                        const SECOND_AT: u32 = 26;
                        let is_high = |place: usize| u64::from(operands[place].part == Part::High);
                        is_high(0) << FIRST_AT | is_high(1) << SECOND_AT
                    }
                    _ => whole_parts(operands),
                };
                let kind = match two {
                    Two::JoinHalves => 1,
                    _ => number as u8,
                };
                head(class::TWO, kind) | (two as u64) << NUMBER_AT | fields
            }
            Opcode::Wide { wide, is_signed } => {
                let kind = if is_signed { 11 } else { 3 };
                debug_assert!(wide != Wide::Multiply || operands[0].part == Part::Widened);
                head(class::WIDE_TWO, kind) | (wide as u64) << NUMBER_AT | whole_parts(operands)
            }
            Opcode::MultiplyAdd(number) => {
                let kind = if number == Number::Halves { 3 } else { 2 };
                let fields = float_parts(operands, number) | signs(operands);
                head(class::THREE, kind) | fields | clamp
            }
            Opcode::MultiplyAddScaled { is_root } => {
                let special = if is_root { 2 } else { 0 };
                head(class::SCALED, special) | signs(&operands[..3]) | clamp
            }
            _ => return None,
        })
    }

    fn choice(own: &MaliInstruction) -> Option<u64> {
        const CONDITION_AT: u32 = 32;
        const NUMBER_AT: u32 = 16;
        let operands = &own.operands[..];
        Some(match own.opcode {
            Opcode::Logic {
                logic,
                shift,
                is_wide,
                turns_last,
                turns_result,
            } => {
                let start = match is_wide {
                    true => head(class::WIDE_THREE, 7),
                    false => head(class::THREE, 4),
                };
                start
                    | (logic as u64) << 24
                    | whole_part(operands[1].part) << 26
                    | u64::from(turns_result) << 30
                    | (shift as u64) << 32
                    | u64::from(turns_last) << 35
            }
            Opcode::Compare {
                number,
                condition,
                gives,
                joined,
            } => {
                let fields = match number {
                    Number::Float => float_parts(&operands[..2], number) | signs(&operands[..2]),
                    _ => whole_parts(&operands[..2]),
                };
                head(class::COMPARE, number as u8)
                    | fields
                    | (joined as u64) << 24
                    | (gives as u64) << 30
                    | (condition as u64) << CONDITION_AT
            }
            Opcode::Choose(number, condition) => {
                head(class::CHOOSE, number as u8) | (condition as u64) << CONDITION_AT
            }
            Opcode::ChooseBits => {
                const BY_BIT: u64 = 3;
                head(class::THREE, 8) | BY_BIT << 32
            }
            Opcode::Ballot => {
                const OF_ALL: u64 = 3;
                head(class::ONE, 5) | OF_ALL << 36
            }
            Opcode::Shuffle {
                partner,
                missing,
                order,
            } => {
                let lanes = u64::from(order.max(1)) - 1;
                head(class::TWO, 0)
                    | 15 << NUMBER_AT
                    | (missing as u64) << 22
                    | whole_part(operands[1].part) << 26
                    | (partner as u64) << 32
                    | lanes << 36
            }
            Opcode::FaceSize => head(class::FACE, 0),
            Opcode::Face => head(class::FACE, 1),
            Opcode::FacePlace { is_down } => head(class::THREE, 12) | u64::from(is_down) << 24,
            Opcode::GiveUp(condition) => {
                let fields = float_parts(operands, Number::Float) | signs(operands);
                head(class::ASK, 0) | fields | (condition as u64) << CONDITION_AT
            }
            _ => return None,
        })
    }

    fn memory(own: &MaliInstruction) -> Option<u64> {
        const OFFSET_AT: u32 = 8;
        const WIDTH_AT: u32 = 27;
        const LANE_AT: u32 = 36;
        const STREAM_AT: u32 = 24;
        let width_of = |data: Data, words: u64| match (data, words) {
            (Data::Byte, _) => 0,
            (Data::Half, _) => 1,
            (Data::Words, 1) => 3,
            (Data::Words, 2) => 5,
            (Data::Words, 3) => 6,
            _ => 7,
        };
        let offset = u64::from(own.offset as i16 as u16) << OFFSET_AT;
        let stream_of = |memory: Memory| match memory {
            Memory::Placing => 1u64 << STREAM_AT,
            Memory::Varying => 2 << STREAM_AT,
            _ => 0,
        };
        Some(match own.opcode {
            Opcode::Load(memory, data) => {
                const FILLED_ABOVE: u64 = 1 << 39;
                let words = size_of(own.result);
                let lane = match (data, words) {
                    (Data::Byte, _) => 6,
                    (Data::Half, _) => 2,
                    (Data::Words, 1) => 0,
                    (Data::Words, 3) => 6,
                    _ => 7,
                };
                head(class::MESSAGE_TWO, 0)
                    | offset
                    | stream_of(memory)
                    | width_of(data, words) << WIDTH_AT
                    | words << COUNT_AT
                    | lane << LANE_AT
                    | FILLED_ABOVE
            }
            Opcode::Store(memory, data) => {
                let words = size_of(own.handed);
                head(class::MESSAGE_TWO, 1)
                    | offset
                    | stream_of(memory)
                    | width_of(data, words) << WIDTH_AT
                    | words << COUNT_AT
            }
            _ => return None,
        })
    }

    /// The registers a message that both hands over and fills some fills.
    fn filled_too(self, own: &MaliInstruction) -> u64 {
        const FILLED_AT: u32 = 16;
        const FILLED_COUNT_AT: u32 = 36;
        let Some(result) = own.result else {
            return 0;
        };
        let count = u64::from(result.size) - 1;
        self.register(result) << FILLED_AT | count << FILLED_COUNT_AT
    }

    fn atomic(self, own: &MaliInstruction, atomic: u8, is_compared: bool) -> u64 {
        const BOTH: u64 = 3 << CONTROL_AT;
        let words = size_of(own.result);
        let width = if words == 2 { 5 } else { 3 };
        let handed = own.handed.map_or(0, |handed| self.register(handed));
        head(class::MESSAGE_BOTH, 0)
            | u64::from(atomic) << 22
            | u64::from(is_compared) << 26
            | width << 27
            | size_of(own.handed) << COUNT_AT
            | self.filled_too(own)
            | handed << RESULT_AT
            | BOTH
    }

    fn sample(self, own: &MaliInstruction, texture: Texture) -> u64 {
        const WIDE_HANDLES: u64 = 1 << 8;
        const ARRAY: u64 = 1 << 10;
        const OFFSET: u64 = 1 << 11;
        const COMPARE: u64 = 1 << 12;
        const NO_BIAS: u64 = 1 << 13;
        const NO_CLAMP: u64 = 1 << 14;
        const BY_CHANGES: u64 = 1 << 15;
        const MASK_AT: u32 = 22;
        const WHOLE_WORDS: u64 = 1 << CONTROL_AT;
        const MOST_COUNTED: u64 = 7;
        let more = [
            (texture.is_layered, ARRAY),
            (texture.has_offset, OFFSET),
            (texture.is_compared, COMPARE),
        ];
        let more = more
            .iter()
            .filter(|(has, _)| *has)
            .fold(0, |bits, (_, bit)| bits | bit);
        let (opcode, fields) = match texture.look {
            Look::Fetch => (5, more),
            Look::Filter(level) => (8, more | (level as u64) << 13),
            Look::Gather(component) => (9, more | u64::from(component) << 14),
            Look::LevelOfPlaces => (10, NO_CLAMP),
            Look::LevelOfChanges => (10, NO_BIAS | NO_CLAMP | BY_CHANGES),
        };
        let gives = match texture.gives {
            Meaning::Float => 1u64,
            Meaning::Unsigned => 2,
            Meaning::Signed => 3,
        };
        let axes = u64::from(texture.axes.wrapping_sub(1) & 3);
        let mask = (1u64 << size_of(own.result)) - 1;
        let handed = own.handed.map_or(0, |handed| self.register(handed));
        head(class::MESSAGE_BOTH, opcode)
            | WIDE_HANDLES
            | fields
            | mask << MASK_AT
            | gives << 26
            | axes << SIZE_AT
            | (size_of(own.handed) & MOST_COUNTED) << COUNT_AT
            | self.filled_too(own)
            | handed << RESULT_AT
            | WHOLE_WORDS
    }

    fn input(self, own: &MaliInstruction, is_flat: bool, spot: Spot) -> u64 {
        const SPOT_AT: u32 = 38;
        const UPDATE_AT: u32 = 36;
        const FLAT: u64 = 0;
        const FLOAT: u64 = 2;
        const KEEPS_LAST: u64 = 1;
        let offset = own.offset as u64;
        if is_flat && self.generation >= Generation::G1 {
            const FLAT_WORDS: u64 = 2;
            return head(class::MESSAGE, 0)
                | offset << 8
                | FLAT_WORDS << FORMAT_AT
                | components(own.result);
        }
        let offset_at = match self.generation >= Generation::G715 {
            true => 8,
            false => 16,
        };
        let (format, update) = match is_flat {
            true => (FLAT, KEEPS_LAST),
            false => (FLOAT, 0),
        };
        head(class::MESSAGE_ONE, 12)
            | offset << offset_at
            | format << FORMAT_AT
            | update << UPDATE_AT
            | (spot as u64) << SPOT_AT
            | components(own.result)
    }

    /// The messages that take their registers in one way only.
    fn message(self, own: &MaliInstruction) -> Option<u64> {
        const TEXTURE: u64 = 1 << 37;
        const FLOAT_WORDS: u64 = 2 << FORMAT_AT;
        let filled = components(own.result);
        let given = components(own.handed);
        Some(match own.opcode {
            Opcode::MeetWorkgroup => NO_RESULT | head(class::MESSAGE, 5),
            Opcode::Clock => {
                const CYCLES: u64 = 6;
                head(class::MESSAGE, 4) | CYCLES | size_of(own.result) << COUNT_AT
            }
            Opcode::Attribute(Some(place)) => {
                const TABLE: u64 = super::ATTRIBUTE_TABLE as u64;
                head(class::MESSAGE_TWO, 6) | TABLE << 16 | u64::from(place) << 20 | filled
            }
            Opcode::Attribute(None) => head(class::MESSAGE_THREE, 6) | filled,
            Opcode::OutputAddress(buffer) => {
                const TABLE_OF_OUTPUTS: u64 = 0xD;
                head(class::MESSAGE_ONE, 14)
                    | TABLE_OF_OUTPUTS << 8
                    | u64::from(buffer) << 12
                    | size_of(own.result) << COUNT_AT
            }
            Opcode::Input { is_flat, spot } => self.input(own, is_flat, spot),
            Opcode::MadeInput(made, spot) => {
                const FORGETS: u64 = 3 << 36;
                head(class::MESSAGE_ONE, 6)
                    | (made as u64) << 12
                    | FLOAT_WORDS
                    | FORGETS
                    | (spot as u64) << 38
                    | filled
            }
            Opcode::ReadTexel(number) => {
                head(class::MESSAGE_THREE, 6) | TEXTURE | format_of(number) << FORMAT_AT | filled
            }
            Opcode::TexelAddress => {
                head(class::MESSAGE_THREE, 7) | TEXTURE | size_of(own.result) << COUNT_AT
            }
            Opcode::ElementAddress => {
                head(class::MESSAGE_TWO, 14) | size_of(own.result) << COUNT_AT
            }
            Opcode::LoadConverted(number) => {
                head(class::MESSAGE_THREE, 0) | format_of(number) << FORMAT_AT | filled
            }
            Opcode::StoreConverted(number) => {
                head(class::MESSAGE_THREE, 1) | format_of(number) << FORMAT_AT | given
            }
            Opcode::TestCoverage => {
                let part = float_part(own.operands[1].part, Number::Float);
                head(class::MESSAGE_THREE, 13) | part << 26 | 1 << COUNT_AT
            }
            Opcode::WriteDepth {
                has_depth,
                has_stencil,
            } => {
                head(class::MESSAGE_THREE, 14)
                    | u64::from(has_stencil) << 24
                    | u64::from(has_depth) << 25
                    | 1 << COUNT_AT
            }
            _ => return None,
        })
    }

    /// Everything but the operands, the page and what comes after.
    fn fields(self, own: &MaliInstruction, distance: i64) -> u64 {
        const IS_ZERO: u64 = 1 << 36;
        const DISTANCE_AT: u32 = 8;
        const DISTANCE_BITS: u64 = (1 << 27) - 1;
        let goes = |bits: u64| {
            let distance = distance as u64 & DISTANCE_BITS;
            NO_RESULT | head(class::BRANCH, 15) | distance << DISTANCE_AT | bits
        };
        let slot = u64::from(own.slot) << SLOT_AT;
        match own.opcode {
            Opcode::Nothing => return NO_RESULT | head(class::PAUSE, 0),
            Opcode::Jump => return goes(IS_ZERO),
            Opcode::JumpWhere { is_inverted } => {
                return goes(if is_inverted { IS_ZERO } else { 0 });
            }
            Opcode::Atomic {
                atomic,
                is_compared,
                ..
            } => return self.atomic(own, atomic as u8, is_compared) | slot,
            Opcode::Sample(texture) => return self.sample(own, texture) | slot,
            _ => {}
        }
        if let Some(fields) = Self::arithmetic(own).or_else(|| Self::choice(own)) {
            return fields | self.result(own);
        }
        let fields = Self::memory(own).or_else(|| self.message(own));
        debug_assert!(fields.is_some(), "{own:?} has a word");
        fields.unwrap_or(0) | self.moved(own) | slot
    }

    /// Where each operand's byte is.
    const fn operand_places(opcode: Opcode) -> &'static [u32] {
        match opcode {
            Opcode::StoreConverted(_) | Opcode::LoadConverted(_) => &[0, 16],
            _ => &[0, 8, 16, 24],
        }
    }

    /// The word of an instruction that is one, for a jump of so many instructions after it.
    pub(super) fn word(self, own: &MaliInstruction, distance: i64) -> u64 {
        const ZERO: Operand = Operand::ZERO;
        let mut word = self.fields(own, distance) | after_bits(own.after);
        let operands = match own.opcode {
            Opcode::Jump => core::slice::from_ref(&ZERO),
            _ => &own.operands[..],
        };
        let mut page = None;
        for (operand, at) in operands.iter().zip(Self::operand_places(own.opcode)) {
            let (byte, own_page) = self.source(*operand);
            word |= byte << at;
            debug_assert!(own_page.is_none() || page.is_none() || own_page == page);
            page = page.or(own_page);
        }
        word | u64::from(page.unwrap_or(0)) << PAGE_AT
    }

    /// A blend: the hardware's own, then where it can't, a call that comes back after it.
    fn blend(self, own: &MaliInstruction, number: Meaning, target: u8, is_last: bool) -> [u64; 3] {
        const SKIPPED: u64 = 2;
        const SKIPPED_AT: u32 = 8;
        const COLOUR_WORDS: u64 = 4;
        const NAMED_COUNTER: u64 = 0xFE;
        const LAST_PAGE: u64 = 3 << PAGE_AT;
        const TO_AFTER_THE_JUMP: u64 = 8 << 8;
        const IS_ZERO: u64 = 1 << 36;
        const IS_ADDRESS: u64 = 1 << 40;
        const ZERO: u64 = NAMED_CONSTANT as u64;
        let (_, place) = Special::Blend(target).place();
        let descriptor = u64::from(NAMED_SPECIAL + place);
        let coverage = self.source(own.operands[0]).0;
        let skipped = if is_last { 0 } else { SKIPPED << SKIPPED_AT };
        let blend = head(class::MESSAGE_THREE, 15)
            | descriptor
            | skipped
            | coverage << 16
            | format_of(number) << FORMAT_AT
            | (COLOUR_WORDS - 1) << SIZE_AT
            | COLOUR_WORDS << COUNT_AT
            | self.moved(&MaliInstruction {
                result: None,
                ..own.clone()
            })
            | after_bits(own.after);
        let back = own.result.map_or(0, |link| self.register(link)) << RESULT_AT | NO_RESULT;
        let set_back = match is_last {
            true => head(class::ONE, 1) | ZERO | back,
            false => {
                head(class::IMMEDIATE, 0) | NAMED_COUNTER | TO_AFTER_THE_JUMP | LAST_PAGE | back
            }
        };
        let call =
            head(class::ASK, 15) | ZERO | (descriptor + 1) << 8 | IS_ZERO | IS_ADDRESS | NO_RESULT;
        [blend, set_back, call]
    }

    /// The words of one instruction.
    pub(super) fn words(self, own: &MaliInstruction, distance: i64) -> Vec<u64> {
        match own.opcode {
            Opcode::Blend {
                target,
                number,
                is_last,
            } => self.blend(own, number, target, is_last).to_vec(),
            _ => alloc::vec![self.word(own, distance)],
        }
    }
}

/// The code of `program` with `constants` after it, and the word they start at.
pub(super) fn encode(
    program: &Program<MaliInstruction>,
    form: Form,
    constants: &[u8],
) -> (Vec<u32>, u32) {
    const WORD_BYTES: usize = 4;
    let own_of = |step: &Step<MaliInstruction>| match step {
        Step::Own(own) => Some(own.clone()),
        Step::Moves(_) => None,
    };
    let mut starts = Vec::with_capacity(program.blocks.len());
    let mut at = 0;
    for block in &program.blocks {
        starts.push(at);
        let own = block.steps.iter().filter_map(own_of);
        at += own.map(|own| own.opcode.length()).sum::<usize>();
    }
    let mut words = Vec::with_capacity(at);
    for own in program
        .blocks
        .iter()
        .flat_map(|block| &block.steps)
        .filter_map(own_of)
    {
        let next = words.len() + own.opcode.length();
        let distance = own
            .goal
            .map_or(0, |goal| starts[goal as usize] as i64 - next as i64);
        words.extend(form.words(&own, distance));
    }
    let mut code: Vec<u32> = words
        .iter()
        .flat_map(|&word| [word as u32, (word >> 32) as u32])
        .collect();
    code.resize(code.len().next_multiple_of(CODE_ALIGNMENT / WORD_BYTES), 0);
    let first_constant = crate::ir::number(code.len());
    code.extend(constants.chunks(WORD_BYTES).map(|chunk| {
        let mut bytes = [0; WORD_BYTES];
        bytes[..chunk.len()].copy_from_slice(chunk);
        u32::from_le_bytes(bytes)
    }));
    (code, first_constant)
}
