//! Writes instructions as the hardware's code, two to twelve bytes each.

use super::Generation;
use super::instruction::{
    AppleInstruction, Field, From, Level, Look, MemoryFormat, NAMED, Opcode, Operand, Part,
    Question, Relation, Sum, Texture, VECTOR, small_float,
};
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

/// The registers before the first one values have.
const NAMED_REGISTERS: u16 = 2;
/// The code starts at a multiple of this many bytes, and so do the constants after it.
const CODE_ALIGNMENT: usize = 128;
/// Marks an instruction that is longer than it could be.
const IS_LONG: u128 = 1 << 15;
const LOW_BITS: u32 = 6;
const LOW: u16 = (1 << LOW_BITS) - 1;

/// An instruction's bits and how many bytes it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Code {
    bits: u128,
    length: usize,
}

impl Code {
    const fn new(bits: u128, length: usize) -> Self {
        Self { bits, length }
    }

    #[cfg(test)]
    pub(super) fn bytes(self) -> Vec<u8> {
        self.bits.to_le_bytes()[..self.length].to_vec()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Size {
    Half,
    Word,
    Pair,
}

/// The half a register starts at.
pub(super) fn half_of(register: Register) -> u16 {
    match register.file {
        NAMED => register.at(),
        _ => (register.at() + NAMED_REGISTERS) * 2,
    }
}

fn is_named(register: Register) -> bool {
    debug_assert!(matches!(register.file, VECTOR | NAMED));
    register.file == NAMED
}

/// The first half of an operand in registers or uniforms, and its size.
fn place_of(operand: Operand) -> (u16, Size) {
    let more = u16::from(operand.part == Part::High);
    let (place, size) = match operand.from {
        From::Register(register) if is_named(register) => (half_of(register), Size::Half),
        From::Register(register) if register.size == 2 && operand.part == Part::Whole => {
            (half_of(register), Size::Pair)
        }
        From::Register(register) => (half_of(register), Size::Word),
        From::Word(place) => (place * 2, Size::Word),
        From::Pair(place) => (place * 2, Size::Pair),
        From::Bits(_) | From::Float(_) => (0, Size::Half),
    };
    match operand.part {
        Part::Whole => (place, size),
        _ => (place + more, Size::Half),
    }
}

/// The eight bits of a number an instruction has in itself.
fn number_of(operand: Operand) -> Option<u16> {
    let number = match operand.from {
        From::Bits(bits) => u8::try_from(bits).ok(),
        From::Float(bits) => small_float(bits),
        _ => return None,
    };
    debug_assert!(number.is_some(), "{operand:?} is too much for eight bits");
    Some(number.unwrap_or(0).into())
}

/// The bits of a place as instructions have them: the lowest six, and the two above.
const fn parted(place: u16) -> (u64, u64) {
    ((place & LOW) as u64, (place >> LOW_BITS & 3) as u64)
}

/// An operand of arithmetic: ten bits, and two for elsewhere.
fn source(operand: Operand) -> (u64, u64) {
    const IS_UNIFORM: u64 = 1 << 8;
    const UNIFORM_IS_WORD: u64 = 1 << 7;
    const UNIFORM_IS_UPPER: u64 = 1 << 6;
    const IS_REGISTER: u64 = 1 << 6;
    const SIZE_AT: u32 = 8;
    const LAST_LOWER: u16 = 255;
    if let Some(number) = number_of(operand) {
        return parted(number);
    }
    let (place, size) = place_of(operand);
    let (low, above) = parted(place);
    if matches!(operand.from, From::Word(_)) {
        let is_word = if size == Size::Word {
            UNIFORM_IS_WORD
        } else {
            0
        };
        let is_upper = if place > LAST_LOWER {
            UNIFORM_IS_UPPER
        } else {
            0
        };
        return (low | IS_UNIFORM | is_word | is_upper, above);
    }
    let size = match size {
        Size::Half => 0,
        Size::Word => 2,
        Size::Pair => 3,
    };
    (low | IS_REGISTER | size << SIZE_AT, above)
}

/// One of the two operands a choice is between.
fn choice(operand: Operand) -> (u64, u64) {
    const IS_NUMBER: u64 = 4 << 6;
    const IS_REGISTER: u64 = 1 << 6;
    const IS_UNIFORM: u64 = 3 << 7;
    if let Some(number) = number_of(operand) {
        let (low, above) = parted(number);
        return (low | IS_NUMBER, above);
    }
    let (place, _) = place_of(operand);
    let (low, above) = parted(place);
    match operand.from {
        From::Word(_) => (low | IS_UNIFORM | u64::from(place >> 8) << 6, above),
        _ => (low | IS_REGISTER, above),
    }
}

/// A result of arithmetic: eight bits, and two for elsewhere.
fn result_of(own: &AppleInstruction) -> (u64, u64) {
    const IS_WORD: u64 = 1 << 1;
    const IS_PAIR: u64 = 1 << 2;
    let Some(result) = own.result else {
        return (0, 0);
    };
    let place = u64::from(half_of(result)) << 2;
    let size = match (own.is_half_result || is_named(result), result.size) {
        (true, _) => 0,
        (false, 2) => IS_WORD | IS_PAIR,
        (false, _) => IS_WORD,
    };
    let bits = place | size;
    (bits & 0xFF, bits >> 8)
}

/// How an instruction of arithmetic is laid out.
struct Layout {
    exact: u64,
    /// How many bytes it has, and whether it can have two or four more.
    length: usize,
    is_extensible: bool,
    /// Whether what is extended is before the last two bytes.
    extends_early: bool,
    are_floats: bool,
}

impl Layout {
    const fn floats(exact: u64, length: usize) -> Self {
        Self {
            exact,
            length,
            is_extensible: true,
            extends_early: false,
            are_floats: true,
        }
    }

    const fn whole(exact: u64, length: usize) -> Self {
        Self {
            exact,
            length,
            is_extensible: false,
            extends_early: false,
            are_floats: false,
        }
    }
}

const RESULT_AT: u32 = 7;
const FIRST_SOURCE_AT: u32 = 16;
const SOURCE_BITS: u32 = 12;

/// The bits of `own` that all arithmetic has, over what `more` adds.
fn arithmetic(own: &AppleInstruction, layout: &Layout, more: u64) -> Code {
    const CLAMPS: u64 = 1 << 6;
    const EXTENDED_RESULT_AT: u32 = 12;
    const EXTENDED_FIRST_AT: u32 = 10;
    let (result, above) = result_of(own);
    let mut bits = layout.exact | more | result << RESULT_AT;
    let mut extended = above << EXTENDED_RESULT_AT;
    if own.is_clamped {
        bits |= CLAMPS;
    }
    let is_of_halves = matches!(own.opcode, Opcode::Sum(_)) && own.is_of_halves();
    for (place, &operand) in (0..).zip(&own.operands) {
        let is_chosen = place >= 2 && matches!(own.opcode, Opcode::Choose(_));
        let (mut low, above) = match is_chosen {
            true => choice(operand),
            false => source(operand),
        };
        if layout.are_floats && !is_chosen {
            let signs = u64::from(operand.is_absolute) | u64::from(operand.is_negated) << 1;
            low |= signs << if is_of_halves { 9 } else { 10 };
        }
        if matches!(own.opcode, Opcode::Add(_) | Opcode::MultiplyAdd(_)) {
            const IS_SIGNED: u64 = 1 << 10;
            let is_narrow = place_of(operand).1 != Size::Pair;
            if operand.is_signed && is_narrow && number_of(operand).is_none() {
                low |= IS_SIGNED;
            }
        }
        bits |= low << (FIRST_SOURCE_AT + SOURCE_BITS * place);
        extended |= above << (EXTENDED_FIRST_AT - 2 * place);
    }
    let mut length = layout.length;
    let has_more = extended != 0 || length < 8 && bits >> (length * 8) != 0;
    let mut bits = u128::from(bits);
    if layout.is_extensible && has_more {
        bits |= IS_LONG;
        length += 2;
    }
    let end = if layout.extends_early {
        length - 2
    } else {
        length
    };
    bits |= u128::from(extended) << ((end - 2) * 8);
    Code::new(bits, length)
}

const fn sum_layout(sum: Sum, is_of_halves: bool) -> Layout {
    let (exact, length) = match (sum, is_of_halves) {
        (Sum::Add, false) => (0x2A, 4),
        (Sum::Add, true) => (0x26, 4),
        (Sum::Multiply, false) => (0x1A, 4),
        (Sum::Multiply, true) => (0x16, 4),
        (Sum::MultiplyAdd, false) => (0x3A, 6),
        (Sum::MultiplyAdd, true) => (0x36, 6),
    };
    Layout::floats(exact, length)
}

/// What an operand of an addition that is taken away adds.
fn takes_away(own: &AppleInstruction) -> u64 {
    const TAKES_AWAY: u64 = 1 << 27;
    match own.operands.last() {
        Some(last) if last.is_negated => TAKES_AWAY,
        _ => 0,
    }
}

const fn moved_up(by: u8) -> u64 {
    (by as u64 & 1) << 39 | (by as u64 >> 1) << 52
}

/// An instruction of arithmetic; none for any other.
fn computed(own: &AppleInstruction) -> Option<Code> {
    const FUNCTION: u64 = 0x0A;
    const FUNCTION_AT: u32 = 28;
    const BITS: u64 = 0x3E;
    const BIT_FUNCTION_AT: u32 = 26;
    const FIELD: u64 = 0x2E;
    const FROM_ABOVE: u64 = 1 << 15;
    const RELATION_AT: u32 = 61;
    Some(match own.opcode {
        Opcode::MoveImmediate => {
            const IMMEDIATE_AT: u32 = 16;
            let is_named = own.result.is_some_and(is_named);
            let length = if own.is_half_result || is_named { 4 } else { 6 };
            let bits = u64::from(own.immediate) << IMMEDIATE_AT;
            let mut layout = Layout::whole(0x62, length);
            layout.is_extensible = true;
            arithmetic(own, &layout, bits)
        }
        Opcode::Logic(table) => {
            let bits = u64::from(table & 3) << 26 | u64::from(table >> 2) << 38;
            arithmetic(own, &Layout::whole(0x7E, 6), bits)
        }
        Opcode::Sum(sum) => arithmetic(own, &sum_layout(sum, own.is_of_halves()), 0),
        Opcode::Function(function) => {
            let layout = Layout::floats(FUNCTION, 4);
            arithmetic(own, &layout, (function as u64) << FUNCTION_AT)
        }
        Opcode::Add(by) => {
            let mut layout = Layout::whole(0x0E, 8);
            layout.extends_early = true;
            arithmetic(own, &layout, moved_up(by) | takes_away(own))
        }
        Opcode::MultiplyAdd(by) => {
            let layout = Layout::whole(0x1E, 8);
            arithmetic(own, &layout, moved_up(by) | takes_away(own))
        }
        Opcode::Field(field) => {
            let (exact, mask) = match field {
                Field::Insert => (FIELD, 0),
                Field::Extract(count) => (FIELD | FROM_ABOVE, u64::from(count)),
                Field::ShiftSigned => (FIELD | FROM_ABOVE | 1 << 26, 0),
            };
            let mask = (mask & 3) << 38 | (mask >> 2 & 3) << 50 | (mask >> 4 & 1) << 63;
            arithmetic(own, &Layout::whole(exact, 8), mask)
        }
        Opcode::Choose(relation) => {
            let mut layout = Layout::floats(if relation.is_float() { 0x02 } else { 0x12 }, 8);
            layout.are_floats = relation.is_float();
            arithmetic(own, &layout, u64::from(relation.number()) << RELATION_AT)
        }
        Opcode::Bits(function) => {
            let bits = (function as u64) << BIT_FUNCTION_AT;
            arithmetic(own, &Layout::whole(BITS, 6), bits)
        }
        Opcode::Interleave => arithmetic(own, &Layout::whole(BITS, 6), 0),
        Opcode::Convert(conversion) => {
            const NEAREST: u64 = 1 << 26;
            let is_from_whole = matches!(
                conversion,
                super::instruction::Conversion::FromSigned
                    | super::instruction::Conversion::FromUnsigned
            );
            let rounding = if is_from_whole { NEAREST } else { 0 };
            let named = AppleInstruction {
                operands: alloc::vec![Operand::word(conversion as u32), own.operands[0]],
                ..own.clone()
            };
            arithmetic(&named, &Layout::whole(BITS | FROM_ABOVE, 6), rounding)
        }
        Opcode::Ballot(question) => {
            const OF_ALL: u64 = 1 << 48;
            const IS_INVERTED: u64 = 1 << 47;
            let is_float = question.relation.is_float();
            let mut layout = Layout::whole(if is_float { 0x22 } else { 0x32 }, 8);
            layout.are_floats = is_float;
            layout.extends_early = true;
            let inverted = if question.is_inverted { IS_INVERTED } else { 0 };
            let relation = u64::from(question.relation.number()) << RELATION_AT;
            arithmetic(own, &layout, OF_ALL | inverted | relation)
        }
        Opcode::Combine {
            combination,
            is_quad,
            is_before,
        } => {
            const EXACT: u64 = 0x6F | FROM_ABOVE;
            let kind = u64::from(!is_quad) | u64::from(is_before) << 1;
            let number = combination as u64;
            let bits =
                kind << 29 | (number & 1) << 28 | (number >> 1 & 7) << 38 | (number >> 4 & 1) << 47;
            arithmetic(own, &Layout::whole(EXACT, 6), bits)
        }
        Opcode::Shuffle { is_quad, is_apart } => {
            let bits = u64::from(!is_quad) << 26 | u64::from(is_apart) << 38;
            arithmetic(own, &Layout::whole(0x6F, 6), bits)
        }
        Opcode::Special(special) => {
            let number = u64::from(special);
            let bits = (number & 0x3F) << 16 | (number >> 6) << 26;
            arithmetic(own, &Layout::whole(0x72, 4), bits)
        }
        _ => return None,
    })
}

/// What an instruction that says which lanes run is written as.
fn flowing(own: &AppleInstruction, distance: i64) -> Option<Code> {
    const FLOW: u64 = 0x42;
    const OF_WHOLE: u64 = 0x10;
    const ALWAYS: Question = Question::is(Relation::FloatEqual);
    const GOAL_AT: u32 = 16;
    let asked = |kind: u64, nesting: u64, question: Question, operands: &[Operand]| {
        let is_float = question.relation.is_float();
        let mut layout = Layout::whole(FLOW | if is_float { 0 } else { OF_WHOLE }, 6);
        layout.are_floats = is_float;
        let bits = kind << 9
            | nesting << 11
            | u64::from(question.is_inverted) << 8
            | u64::from(question.relation.number()) << 13;
        let own = AppleInstruction::new(own.opcode, None, operands);
        arithmetic(&own, &layout, bits)
    };
    let jump = |exact: u64| {
        let distance = u128::from(distance as i32 as u32);
        Code::new(u128::from(exact) | distance << GOAL_AT, 6)
    };
    Some(match own.opcode {
        Opcode::If(question) => asked(0, 1, question, &own.operands),
        Opcode::Else => asked(1, 1, ALWAYS, &[Operand::ZERO; 2]),
        Opcode::While(question) => asked(2, 1, question, &own.operands),
        Opcode::Pop(levels) => {
            const POP: u64 = FLOW | OF_WHOLE | 3 << 9;
            Code::new(u128::from(POP | u64::from(levels) << 11), 6)
        }
        Opcode::SetNesting(levels) => {
            let set = AppleInstruction::new(
                Opcode::MoveImmediate,
                Some(super::instruction::NESTING),
                &[],
            );
            return computed(&set.with(levels.into()));
        }
        Opcode::JumpWhenAny => jump(0xC000),
        Opcode::JumpWhenNone => jump(0xC020),
        Opcode::Stop => Code::new(0x88, 2),
        Opcode::Wait(slot) => Code::new(0x38 | u128::from(slot) << 8, 2),
        Opcode::MeetWorkgroup => Code::new(0x68, 2),
        Opcode::Fence(fence) => {
            let bits =
                u128::from(fence.0) << 10 | u128::from(fence.1) << 8 | u128::from(fence.2) << 12;
            Code::new(0xF5 | bits, 2)
        }
        Opcode::WaitForPixels(kinds) => Code::new(0x48 | u128::from(kinds) << 8, 4),
        Opcode::TakeStack => {
            const EXACT: u64 = 0x0101_00B5;
            const ALSO_SET: u64 = 1 << 26 | 2 << 36 | 1 << 47;
            let words = u64::from(own.immediate);
            let bits = (words & 0xF) << 20 | (words >> 4 & 0xF) << 32 | (words >> 8 & 0xFF) << 56;
            Code::new((EXACT | ALSO_SET | bits).into(), 8)
        }
        _ => return None,
    })
}

/// A place in memory's base or index, and whether it isn't in registers.
fn addressed(operand: Operand) -> (u64, bool) {
    match operand.from {
        From::Bits(bits) => {
            debug_assert!(bits < 1 << 16);
            (bits.into(), true)
        }
        _ => {
            let is_uniform = matches!(operand.from, From::Pair(_) | From::Word(_));
            (place_of(operand).0.into(), is_uniform)
        }
    }
}

const fn components(register: Option<Register>) -> u64 {
    match register {
        Some(register) => (1 << register.size) - 1,
        None => 0,
    }
}

/// The register a message moves to or from, and whether as whole words.
fn moved(own: &AppleInstruction) -> (Register, bool) {
    match (own.result, own.operands.first()) {
        (Some(result), _) => (result, !own.is_half_result),
        (
            None,
            Some(Operand {
                from: From::Register(register),
                part,
                ..
            }),
        ) => (*register, *part == Part::Whole),
        _ => (super::instruction::NESTING, false),
    }
}

/// Loads, stores and atomic operations.
fn touching(own: &AppleInstruction, generation: Generation) -> Option<Code> {
    let is_store = matches!(
        own.opcode,
        Opcode::Store(..)
            | Opcode::StoreShared(_)
            | Opcode::StoreStack(_)
            | Opcode::Atomic(_)
            | Opcode::AtomicShared(_)
    );
    let from = usize::from(is_store);
    let (register, is_word) = moved(own);
    let mask = match own.immediate {
        0 => components(Some(register)),
        given => given.into(),
    };
    let place = u64::from(half_of(register));
    let slot = u64::from(own.slot) << 30;
    let spread = |bits: u64| (bits & 0xF) << 20 | (bits >> 4 & 0xF) << 32 | bits >> 8 << 56;
    let is_signed = |operand: Operand| u64::from(operand.is_signed && operand.register().is_some());
    Some(match own.opcode {
        Opcode::Load(format, by) | Opcode::Store(format, by) => {
            const LOAD: u64 = 0x05;
            const STORE: u64 = 0x45;
            const ALSO_SET: u64 = 1 << 26 | 4 << 44 | 1 << 47;
            let format = format as u64;
            let (base, is_uniform) = addressed(own.operands[from]);
            let index = own.operands[from + 1];
            let (number, is_number) = addressed(index);
            let bits = if is_store { STORE } else { LOAD }
                | ALSO_SET
                | (format & 7) << 7
                | (place & 0x3F) << 10
                | (base & 0xF) << 16
                | spread(number)
                | u64::from(is_number) << 24
                | (1 - is_signed(index)) << 25
                | u64::from(is_uniform) << 27
                | slot
                | (base >> 4 & 0xF) << 36
                | (place >> 6) << 40
                | u64::from(by) << 42
                | (format >> 3) << 48
                | u64::from(is_word) << 49
                | mask << 52;
            let without_sign = if is_number { !(1 << 25) } else { u64::MAX };
            Code::new((bits & without_sign).into(), 8)
        }
        Opcode::Atomic(atomic) => {
            const EXACT: u64 = 0x15 | 1 << 26 | 1 << 31 | 5 << 44;
            const SHARED_CACHES: u64 = 1 << 45;
            let (base, is_uniform) = addressed(own.operands[1]);
            let index = own.operands[2];
            let (number, is_number) = addressed(index);
            let result = own.result.map_or(0, |result| u64::from(half_of(result)));
            let data = own.operands[0].register().map_or(0, half_of);
            let coherent = match generation.has_far_caches() {
                true => SHARED_CACHES,
                false => 0,
            };
            let is_unsigned = !is_number && !index.is_signed;
            let bits = EXACT
                | coherent
                | (atomic as u64) << 6
                | (result & 0x3F) << 10
                | (base & 0xF) << 16
                | spread(number)
                | u64::from(is_number) << 24
                | u64::from(is_unsigned) << 25
                | u64::from(is_uniform) << 27
                | slot
                | (base >> 4 & 0xF) << 36
                | (result >> 6) << 40
                | u64::from(own.result.is_some()) << 47
                | u64::from(data) << 48;
            Code::new(bits.into(), 8)
        }
        Opcode::LoadShared(format) | Opcode::StoreShared(format) => {
            const LOAD: u64 = 0x69;
            const STORE: u64 = 0x29;
            let bits = if is_store { STORE } else { LOAD }
                | u64::from(is_word) << 8
                | shared_place(place, own.operands[from])
                | (format as u64) << 24
                | mask << 36;
            Code::new(bits.into(), 8)
        }
        Opcode::AtomicShared(atomic) => {
            const EXACT: u64 = 0x19 | 1 << 36 | 1 << 47;
            let result = own.result.map_or(0, |result| u64::from(half_of(result)));
            let data = own.operands[0].register().map_or(0, half_of);
            let bits = EXACT
                | u64::from(own.result.is_some()) << 8
                | shared_place(result, own.operands[1])
                | (atomic as u64) << 24
                | u64::from(own.result.is_some()) << 38;
            Code::new(u128::from(bits) | u128::from(data) << 64, 10)
        }
        Opcode::LoadStack(format) | Opcode::StoreStack(format) => {
            const LOAD: u64 = 0x35;
            const STORE: u64 = 0xB5;
            const ALSO_SET: u64 = 1 << 26 | 4 << 44 | 1 << 47;
            let (number, is_number) = addressed(own.operands[from]);
            let bits = if is_store { STORE } else { LOAD }
                | ALSO_SET
                | (format as u64 & 3) << 8
                | (place & 0x3F) << 10
                | spread(number)
                | u64::from(is_number) << 24
                | slot
                | (place >> 6) << 40
                | u64::from(is_word) << 49
                | mask << 52;
            Code::new(bits.into(), 8)
        }
        _ => return None,
    })
}

/// The register an access to the workgroup's memory moves and where it starts there, with
/// nothing added.
fn shared_place(register: u64, base: Operand) -> u64 {
    const IS_LONG: u64 = 1 << 15;
    const NOTHING_ADDED: u64 = 1 << 34;
    const IS_ZERO: u64 = 2;
    let (base, kind) = match base.from {
        From::Bits(_) => (0, IS_ZERO),
        From::Word(_) => {
            let place = u64::from(place_of(base).0);
            (place & 0xFF, 1 | place >> 8 << 1)
        }
        _ => (place_of(base).0.into(), 0),
    };
    IS_LONG
        | NOTHING_ADDED
        | (register & 0x3F) << 9
        | (base & 0x3F) << 16
        | kind << 22
        | base >> 6 << 58
        | register >> 6 << 60
}

fn sampled(own: &AppleInstruction, texture: Texture) -> Code {
    const EXACT: u64 = 0x31 | 1 << 8;
    const IN_HEAP: u64 = 3;
    let place = |at: usize| {
        own.operands
            .get(at)
            .map_or(0, |&one| u64::from(place_of(one).0))
    };
    let is_register = |at: usize| {
        let operand = own.operands.get(at);
        u64::from(operand.is_some_and(|operand| operand.register().is_some()))
    };
    let result = own.result.map_or(0, |result| u64::from(half_of(result)));
    let (coordinates, level) = (place(0), place(1));
    let heap = place(2) >> 2;
    let index = place(3);
    let sampler = match own.operands[4].from {
        From::Bits(number) => number.into(),
        _ => place(4),
    };
    let extra = place(5);
    let (gather, asks_level, control, is_fetch) = match texture.look {
        Look::Filter => (0, 0, 0xC, 0),
        Look::Gather(component) => (u64::from(component) << 1 | 1, 0, 0xC, 0),
        Look::LevelQuery => (0, 2, 0xC, 0),
        Look::Fetch { is_image } => (0, 0, 0xC | u64::from(is_image), 1),
    };
    let level_mode = match (texture.level, is_register(1)) {
        (Level::Computed, _) => 0,
        (mode, 1) => mode as u64,
        (mode, _) => mode as u64 & !4,
    };
    let shape = texture.shape as u64;
    let extended = heap & 0x1F
        | shape >> 3 << 7
        | result >> 6 << 8
        | coordinates >> 6 << 10
        | (level >> 6 & 3) << 12
        | index >> 6 << 14
        | (extra & 0x3F) << 16
        | gather << 23
        | u64::from(texture.has_offset) << 27
        | sampler >> 6 << 28
        | extra >> 6 << 30;
    let bits = EXACT
        | is_fetch << 6
        | (result & 0x3F) << 9
        | (coordinates & 0x3F) << 16
        | u64::from(texture.is_compared) << 23
        | (level & 0x3F) << 24
        | asks_level << 30
        | (index & 0x3F) << 32
        | IN_HEAP << 38
        | (shape & 7) << 40
        | control << 43
        | components(own.result) << 48
        | level_mode << 52
        | (sampler & 0x3F) << 56
        | is_register(4) << 62
        | u64::from(own.slot) << 63;
    let bits = u128::from(bits);
    match extended {
        0 => Code::new(bits, 8),
        _ => Code::new(bits | IS_LONG | u128::from(extended) << 64, 12),
    }
}

/// What only fragments, vertices and images have.
fn staged(own: &AppleInstruction) -> Option<Code> {
    let half = |operand: Operand| u64::from(place_of(operand).0);
    let result = own.result.map_or(0, |result| u64::from(half_of(result)));
    Some(match own.opcode {
        Opcode::Sample(texture) => sampled(own, texture),
        Opcode::WriteTexel(shape) => {
            const EXACT: u64 = 0xF1 | 1 << 23 | 1 << 8 | 1 << 31;
            const IN_HEAP: u64 = 3;
            const COHERENCE: u64 = 9;
            let [data, place, heap, index] = own.operands[..] else {
                return None;
            };
            let (data, place, index) = (half(data), half(place), half(index));
            let bits = EXACT
                | (data & 0x3F) << 9
                | (place & 0x3F) << 16
                | (index & 0x3F) << 32
                | IN_HEAP << 38
                | (shape as u64 & 7) << 40
                | COHERENCE << 43
                | (half(heap) >> 2) << 48
                | data >> 6 << 56
                | place >> 6 << 58
                | index >> 6 << 62;
            match bits >> 48 {
                0 => Code::new(bits.into(), 6),
                _ => Code::new(u128::from(bits) | IS_LONG, 8),
            }
        }
        Opcode::Interpolate {
            spot,
            is_perspective,
        } => {
            const EXACT: u64 = 0x21 | 1 << 15;
            const NUMBER_IS_HELD: u64 = 3;
            let sample = own.operands[0];
            let is_held = sample.register().is_some();
            let (sample, spot) = match (spot, sample.from) {
                (super::instruction::Spot::Sample, From::Bits(number)) => {
                    (number.into(), spot as u64)
                }
                (super::instruction::Spot::Sample, _) if is_held => (half(sample), NUMBER_IS_HELD),
                _ => (0, spot as u64),
            };
            let over = if is_perspective {
                own.immediate.into()
            } else {
                0
            };
            let count = own.result.map_or(1, |result| u64::from(result.size));
            let bits = EXACT
                | u64::from(is_perspective) << 6
                | input_bits(result, own.place.into(), over)
                | (count & 3) << 30
                | sample << 32
                | spot << 48;
            Code::new(bits.into(), 8)
        }
        Opcode::Coefficients => {
            const EXACT: u64 = 0xA1 | 1 << 15;
            const ONE_INPUT: u64 = 1 << 30;
            let bits = EXACT | ONE_INPUT | input_bits(result, own.place.into(), 0);
            Code::new(bits.into(), 8)
        }
        Opcode::HandOn { is_last } => {
            const EXACT: u64 = 0x11 | 8 << 28 | 1 << 23;
            let value = half(own.operands[0]);
            let place = u64::from(own.place);
            let bits = EXACT
                | u64::from(is_last) << 7
                | (value & 0x3F) << 9
                | (place & 0x3F) << 16
                | value >> 6 << 24
                | place >> 6 << 26;
            Code::new(bits.into(), 4)
        }
        Opcode::TestSamples => {
            const EXACT: u64 = 0xC1;
            let part = |operand: Operand| match number_of(operand) {
                Some(number) => (u64::from(number), true),
                None => (half(operand), false),
            };
            let (tested, is_number) = part(own.operands[0]);
            let (live, live_is_number) = part(own.operands[1]);
            let bits = EXACT
                | u64::from(is_number) << 8
                | (tested & 0x3F) << 9
                | (live & 0x3F) << 16
                | u64::from(live_is_number) << 23
                | tested >> 6 << 24
                | live >> 6 << 26;
            Code::new(bits.into(), 4)
        }
        Opcode::WriteDepth(kinds) => {
            const EXACT: u64 = 0x41;
            let samples = own.operands[0];
            let number = number_of(samples).map(u64::from);
            let place = number.unwrap_or_else(|| half(samples));
            let depth = half(own.operands[1]);
            let bits = EXACT
                | u64::from(number.is_some()) << 8
                | (place & 0x3F) << 9
                | (depth & 0x3F) << 16
                | place >> 6 << 24
                | depth >> 6 << 26
                | u64::from(kinds) << 29;
            Code::new(bits.into(), 4)
        }
        Opcode::LoadTile { format, mask } => tile(own, 0x49 | 1 << 35, format, mask),
        Opcode::StoreTile { format, mask } => tile(own, 0x09, format, mask),
        _ => return None,
    })
}

const fn input_bits(result: u64, place: u64, over: u64) -> u64 {
    const IS_WORD: u64 = 1 << 8;
    IS_WORD
        | (result & 0x3F) << 9
        | (place & 0x3F) << 16
        | (over & 0x3F) << 24
        | result >> 6 << 56
        | place >> 6 << 58
        | over >> 6 << 60
}

/// An access to the tile's memory at [`AppleInstruction::place`], for the samples in the last
/// operand.
fn tile(own: &AppleInstruction, exact: u64, format: MemoryFormat, mask: u8) -> Code {
    let (register, is_word) = moved(own);
    let register = u64::from(half_of(register));
    let samples = own.operands[own.operands.len() - 1];
    let is_held = number_of(samples).is_none();
    let samples = number_of(samples).unwrap_or_else(|| place_of(samples).0);
    let samples = u64::from(samples);
    let place = u64::from(own.place);
    let bits = exact
        | u64::from(is_word) << 8
        | (register & 0x3F) << 9
        | u64::from(is_held) << 22
        | (format as u64) << 24
        | (place & 0x7F) << 28
        | u64::from(mask) << 36
        | place >> 7 << 40
        | (samples & 0x3F) << 42
        | samples >> 6 << 56
        | register >> 6 << 60;
    Code::new(bits.into(), 8)
}

/// The code of one instruction, for a jump of so many bytes from its start.
pub(super) fn encode_one(own: &AppleInstruction, distance: i64, generation: Generation) -> Code {
    let code = flowing(own, distance)
        .or_else(|| computed(own))
        .or_else(|| touching(own, generation))
        .or_else(|| staged(own));
    debug_assert!(code.is_some(), "{own:?} has a code");
    code.unwrap_or(Code::new(0, 2))
}

/// The code of `program` with `constants` after it, and the byte they start at.
pub(super) fn encode(
    program: &Program<AppleInstruction>,
    generation: Generation,
    constants: &[u8],
) -> (Vec<u8>, u32) {
    const TRAP: [u8; 2] = [0x08, 0x00];
    const TRAPS: usize = 8;
    let steps = |block: &crate::machine::Block<AppleInstruction>| {
        let own = |step: &Step<AppleInstruction>| match step {
            Step::Own(own) => Some(own.clone()),
            Step::Moves(_) => None,
        };
        block.steps.iter().filter_map(own).collect::<Vec<_>>()
    };
    let mut starts = Vec::with_capacity(program.blocks.len());
    let mut at = 0;
    for block in &program.blocks {
        starts.push(at);
        let lengths = steps(block)
            .into_iter()
            .map(|own| encode_one(&own, 0, generation).length);
        at += lengths.sum::<usize>();
    }
    let mut code: Vec<u8> = Vec::with_capacity(at);
    for own in program.blocks.iter().flat_map(steps) {
        let distance = own
            .goal
            .map_or(0, |goal| starts[goal as usize] as i64 - code.len() as i64);
        let one = encode_one(&own, distance, generation);
        code.extend_from_slice(&one.bits.to_le_bytes()[..one.length]);
    }
    for _ in 0..TRAPS {
        code.extend(TRAP);
    }
    code.resize(code.len().next_multiple_of(CODE_ALIGNMENT), 0);
    let first_constant = crate::ir::number(code.len());
    code.extend_from_slice(constants);
    (code, first_constant)
}
