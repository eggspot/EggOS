//! Writes instructions as the words the hardware reads.

use super::instruction::{
    ADDRESS, AdrenoInstruction, Compared, From, Memory, Opcode, Operand, PREDICATE, SHARED, Texel,
    Texture, Type, VECTOR,
};
use crate::fold::float_bits;
use crate::ir::Width;
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

const RESULT_AT: u32 = 32;
const REPEAT_AT: u32 = 40;
const CLAMP_AT: u32 = 42;
const WAITS_FOR_SLOW: u64 = 1 << 44;
const IS_MET: u64 = 1 << 59;
const WAITS_FOR_FAR: u64 = 1 << 60;
const CATEGORY_AT: u32 = 61;

/// The floats an instruction can hold, by their number.
const FLOATS: [f64; 12] = [
    0.0,
    0.5,
    1.0,
    2.0,
    core::f64::consts::E,
    core::f64::consts::PI,
    core::f64::consts::FRAC_1_PI,
    core::f64::consts::LN_2,
    core::f64::consts::LOG2_E,
    core::f64::consts::LOG10_2,
    core::f64::consts::LOG2_10,
    4.0,
];

/// The number of the float with these bits, if an instruction can hold it.
pub(super) fn float_number(bits: u32, is_half: bool) -> Option<u32> {
    let width = if is_half { Width::W16 } else { Width::W32 };
    let place = FLOATS
        .iter()
        .position(|&float| float_bits(float, width) == u64::from(bits))?;
    Some(crate::ir::number(place))
}

/// Whether an instruction on whole numbers can hold this one.
pub(super) const fn holds_whole(bits: u32, is_half: bool) -> bool {
    const MOST: i32 = 511;
    let number = if is_half {
        bits as u16 as i16 as i32
    } else {
        bits as i32
    };
    number >= -MOST && number <= MOST
}

fn number_of(register: Register, is_half: bool) -> u64 {
    const SHARED_FIRST: u16 = 0xC0;
    const ADDRESS_FIRST: u16 = 0xF4;
    const PREDICATE_FIRST: u16 = 0xF8;
    let at = register.at();
    u64::from(match register.file {
        VECTOR if is_half => at * 2,
        VECTOR => at,
        SHARED => SHARED_FIRST + at,
        ADDRESS => ADDRESS_FIRST + at,
        PREDICATE => PREDICATE_FIRST + at,
        other => unreachable!("no register file {other}"),
    })
}

fn result_of(own: &AdrenoInstruction) -> u64 {
    own.result
        .map_or(0, |result| number_of(result, own.is_half_result))
}

/// The register of an operand that can be nothing else.
fn place(own: &AdrenoInstruction, index: usize) -> u64 {
    own.operands.get(index).map_or(0, |operand| {
        operand
            .register()
            .map_or(0, |register| number_of(register, operand.is_half))
    })
}

/// An operand of sixteen bits with its sign and its kind.
fn source(operand: Operand, is_float: bool) -> u64 {
    const IS_CONSTANT: u64 = 1 << 12;
    const IS_WHOLE: u64 = 0b100 << 11;
    const IS_FLOAT: u64 = 0b101 << 11;
    const IS_HALF_FLOAT: u64 = 1 << 10;
    const WHOLE_BITS: u32 = 0x7FF;
    let signs = u64::from(operand.is_negated) << 14 | u64::from(operand.is_absolute) << 15;
    signs
        | match operand.from {
            From::Register(register) => number_of(register, operand.is_half),
            From::Word(word) => IS_CONSTANT | u64::from(word),
            From::Bits(bits) if is_float => {
                let number = float_number(bits, operand.is_half).unwrap_or(0);
                let size = if operand.is_half { IS_HALF_FLOAT } else { 0 };
                IS_FLOAT | size | u64::from(number)
            }
            From::Bits(bits) => IS_WHOLE | u64::from(bits & WHOLE_BITS),
        }
}

fn control(number: u64, variant: u64) -> u64 {
    number << 55 | variant << 49
}

fn control_flow(own: &AdrenoInstruction, distance: i64) -> u64 {
    let goal = u64::from(distance as i32 as u32);
    match own.opcode {
        Opcode::Nothing(more) => u64::from(more) << REPEAT_AT,
        Opcode::JumpWhere {
            voters,
            is_inverted,
        } => {
            const VOTERS_AT: u32 = 37;
            const INVERTED_AT: u32 = 52;
            control(1, 0)
                | u64::from(is_inverted) << INVERTED_AT
                | (voters as u64) << VOTERS_AT
                | goal
        }
        Opcode::Jump => control(2, 0) | goal,
        Opcode::GiveUp => control(5, 0),
        Opcode::End => control(6, 0),
        Opcode::LeaveOne => control(5, 1) | goal,
        Opcode::StartOnce => control(7, 1) | goal,
        Opcode::EndOnce => control(8, 1),
        _ => 0,
    }
}

fn moving(own: &AdrenoInstruction) -> u64 {
    const TO_AT: u32 = 46;
    const FROM_AT: u32 = 50;
    const KIND_AT: u32 = 53;
    const ROUNDING_AT: u32 = 55;
    const GROUP_AT: u32 = 57;
    let types = |from: Type, to: Type| (from as u64) << FROM_AT | (to as u64) << TO_AT;
    let given = || {
        own.operands
            .first()
            .map_or(0, |operand| match operand.from {
                From::Register(register) => number_of(register, operand.is_half),
                From::Word(word) => 1 << KIND_AT | u64::from(word),
                From::Bits(bits) => 2 << KIND_AT | u64::from(bits),
            })
    };
    let category = 1 << CATEGORY_AT;
    let to = result_of(own) << RESULT_AT;
    category
        | match own.opcode {
            Opcode::Convert { from, to, rounding } => {
                types(from, to) | (rounding as u64) << ROUNDING_AT | given()
            }
            Opcode::SetIndex => types(Type::S16, Type::S16) | given(),
            Opcode::ReadConstant => {
                const FROM_INDEX: u64 = 0b11 << 10;
                types(Type::U32, Type::U32) | FROM_INDEX | own.offset as u64 & 0x3FF
            }
            Opcode::RunningLanes => {
                let words = own.result.map_or(1, |result| u64::from(result.size));
                3 << GROUP_AT | types(Type::U32, Type::U32) | (words - 1) << REPEAT_AT
            }
            Opcode::Swap => {
                let [a, b] = [place(own, 0), place(own, 1)];
                let exchanged = b | a << 8 | b << 16 | a << RESULT_AT;
                2 << GROUP_AT | types(Type::U32, Type::U32) | exchanged
            }
            _ => types(Type::U32, Type::U32) | given(),
        }
        | to
}

fn of_two(own: &AdrenoInstruction) -> u64 {
    const SECOND_AT: u32 = 16;
    const FIRST_REST: u32 = 43;
    const CONVERTS: u32 = 46;
    const LAST_INPUT: u32 = 47;
    const CONDITION_AT: u32 = 48;
    const IS_FLAT: u64 = 1 << 50;
    const SECOND_REST: u32 = 51;
    const IS_WHOLE_WORD: u32 = 52;
    const NUMBER_AT: u32 = 53;
    const INPUT: u64 = 57;
    let is_half = own.operands.first().is_some_and(|operand| operand.is_half);
    let (number, is_float, more) = match own.opcode {
        Opcode::Two(two) => (two as u64, two.is_float(), 0),
        Opcode::Compare(compared, condition) => (
            compared as u64,
            compared == Compared::Float,
            (condition as u64) << CONDITION_AT,
        ),
        Opcode::Flat => (INPUT, false, IS_FLAT),
        _ => (INPUT, false, 0),
    };
    let inlined = Operand::word(own.offset as u32);
    let given = match own.opcode {
        Opcode::Interpolate => [Some(inlined), own.operands.first().copied()],
        Opcode::Flat => [Some(inlined), Some(inlined)],
        _ => [own.operands.first().copied(), own.operands.get(1).copied()],
    };
    let [first, second] = given.map(|one| one.map_or(0, |operand| source(operand, is_float)));
    let is_named = own
        .result
        .is_some_and(|result| matches!(result.file, PREDICATE | ADDRESS));
    let converts = own.is_half_result != is_half && !is_named;
    let rest = u64::from(own.waits.rest);
    2 << CATEGORY_AT
        | first
        | second << SECOND_AT
        | result_of(own) << RESULT_AT
        | u64::from(own.is_clamped) << CLAMP_AT
        | (rest & 1) << FIRST_REST
        | (rest >> 1) << SECOND_REST
        | u64::from(converts) << CONVERTS
        | u64::from(own.is_last_input) << LAST_INPUT
        | u64::from(!is_half) << IS_WHOLE_WORD
        | number << NUMBER_AT
        | more
}

fn of_three(own: &AdrenoInstruction) -> u64 {
    const IS_OTHER: u64 = 1 << 12;
    const TAKES_SMALL: u32 = 13;
    const FIRST_SIGN: u32 = 14;
    const SECOND_REST: u32 = 15;
    const THIRD_AT: u32 = 16;
    const SECOND_SIGN: u32 = 30;
    const THIRD_SIGN: u32 = 31;
    const FIRST_REST: u32 = 43;
    const SECOND_AT: u32 = 47;
    const NUMBER_AT: u32 = 55;
    let Opcode::Three(three) = own.opcode else {
        return 0;
    };
    let (number, takes_small) = three.number();
    let outer = |operand: Operand| match operand.from {
        From::Register(register) => number_of(register, operand.is_half),
        From::Word(word) => IS_OTHER | u64::from(word),
        From::Bits(bits) => IS_OTHER | u64::from(bits),
    };
    let [first, second, third] = [own.operands[0], own.operands[1], own.operands[2]];
    let rest = u64::from(own.waits.rest);
    3 << CATEGORY_AT
        | outer(first)
        | u64::from(takes_small) << TAKES_SMALL
        | u64::from(first.is_negated) << FIRST_SIGN
        | (rest >> 1) << SECOND_REST
        | outer(third) << THIRD_AT
        | u64::from(second.is_negated) << SECOND_SIGN
        | u64::from(third.is_negated) << THIRD_SIGN
        | result_of(own) << RESULT_AT
        | u64::from(own.is_clamped || takes_small) << CLAMP_AT
        | (rest & 1) << FIRST_REST
        | place(own, 1) << SECOND_AT
        | u64::from(number) << NUMBER_AT
}

const fn answer_type(texture: &Texture) -> u64 {
    const IS_THERE: u64 = 7;
    match texture.gives {
        Some(kind) => kind as u64,
        None => IS_THERE,
    }
}

fn texture(own: &AdrenoInstruction) -> Vec<u64> {
    const IS_WHOLE_WORD: u64 = 1;
    const FIRST_AT: u32 = 1;
    const SECOND_AT: u32 = 9;
    const MASK_AT: u32 = 40;
    const TYPE_AT: u32 = 44;
    const NUMBER_AT: u32 = 54;
    let start = 5 << CATEGORY_AT
        | IS_WHOLE_WORD
        | place(own, 0) << FIRST_AT
        | place(own, 1) << SECOND_AT
        | result_of(own) << RESULT_AT;
    let one = |kind: Type| 1 << MASK_AT | (kind as u64) << TYPE_AT;
    match &own.opcode {
        Opcode::Sample(texture) => {
            const LEAST_LEVEL: u32 = 18;
            const TABLE_AT: u32 = 21;
            const MODE_AT: u32 = 29;
            const UNIFORM: u64 = 5;
            const DIVERGENT: u64 = 2;
            const IS_DEEP: u32 = 48;
            const IS_LAYERED: u32 = 49;
            const IS_COMPARED: u32 = 50;
            const HAS_TABLE: u64 = 1 << 51;
            const HAS_OFFSET: u32 = 52;
            let mode = if texture.is_divergent {
                DIVERGENT
            } else {
                UNIFORM
            };
            let word = start
                | u64::from(texture.has_least_level) << LEAST_LEVEL
                | place(own, 2) << TABLE_AT
                | mode << MODE_AT
                | u64::from(texture.mask) << MASK_AT
                | answer_type(texture) << TYPE_AT
                | u64::from(texture.is_deep) << IS_DEEP
                | u64::from(texture.is_layered) << IS_LAYERED
                | u64::from(texture.is_compared) << IS_COMPARED
                | HAS_TABLE
                | u64::from(texture.has_offset) << HAS_OFFSET
                | u64::from(texture.look.number()) << NUMBER_AT;
            alloc::vec![word]
        }
        Opcode::Change {
            is_vertical,
            is_fine,
        } => {
            const COARSE: u64 = 14;
            const FINE: u64 = 24;
            const IS_SECOND_HALF: u64 = 1 << 53;
            let number = if *is_fine { FINE } else { COARSE } + u64::from(*is_vertical);
            let word = start | one(Type::F32) | number << NUMBER_AT;
            match is_fine {
                true => alloc::vec![word, word | IS_SECOND_HALF],
                false => alloc::vec![word],
            }
        }
        Opcode::Shuffle(partner) => {
            const SHUFFLE: u64 = 0b11_1111 << 53;
            const PARTNER_AT: u32 = 19;
            alloc::vec![start | one(Type::U32) | (*partner as u64) << PARTNER_AT | SHUFFLE]
        }
        _ => Vec::new(),
    }
}

const TYPE_AT: u32 = 49;
const MESSAGE_AT: u32 = 54;
const IS_MESSAGE: u64 = 1 << 23;
const SIZE_AT: u32 = 24;

fn load(own: &AdrenoInstruction, memory: Memory, kind: Type) -> u64 {
    const OFFSET_AT: u32 = 1;
    const OFFSET_BITS: u64 = 0x1FFF;
    const ADDRESS_AT: u32 = 14;
    let number = match memory {
        Memory::Global => 0,
        Memory::Shared => 1,
        Memory::Scratch => 2,
    };
    let count = own.result.map_or(1, |result| u64::from(result.size));
    1 | (own.offset as u64 & OFFSET_BITS) << OFFSET_AT
        | place(own, 0) << ADDRESS_AT
        | IS_MESSAGE
        | count << SIZE_AT
        | result_of(own) << RESULT_AT
        | (kind as u64) << TYPE_AT
        | number << MESSAGE_AT
}

fn store(own: &AdrenoInstruction, memory: Memory, kind: Type) -> u64 {
    const DATA_AT: u32 = 1;
    const OFFSET_HIGH: u32 = 9;
    const OFFSET_LOW: u32 = 32;
    const HAS_OFFSET: u64 = 1 << 40;
    const ADDRESS_AT: u32 = 41;
    let number = match memory {
        Memory::Global => 3,
        Memory::Shared => 4,
        Memory::Scratch => 5,
    };
    let offset = own.offset as u64;
    let data = own.operands[1].register();
    place(own, 1) << DATA_AT
        | (offset >> 8 & 0x1F) << OFFSET_HIGH
        | IS_MESSAGE
        | data.map_or(1, |data| u64::from(data.size)) << SIZE_AT
        | (offset & 0xFF) << OFFSET_LOW
        | HAS_OFFSET
        | place(own, 0) << ADDRESS_AT
        | (kind as u64) << TYPE_AT
        | number << MESSAGE_AT
}

fn atomic(own: &AdrenoInstruction, memory: Memory, number: u64, kind: Type) -> u64 {
    const ADDRESS_AT: u32 = 14;
    const DATA_AT: u32 = 24;
    const IS_GLOBAL: u32 = 52;
    1 | place(own, 0) << ADDRESS_AT
        | place(own, 1) << DATA_AT
        | result_of(own) << RESULT_AT
        | (kind as u64) << TYPE_AT
        | u64::from(memory == Memory::Global) << IS_GLOBAL
        | number << MESSAGE_AT
}

/// A message on a single texel: the hardware's number of what to do, the register with the
/// data and the bits that say how it is moved.
fn texel(own: &AdrenoInstruction, texel: Texel, number: u64, data: u64, how: u64) -> u64 {
    const MODE_AT: u32 = 6;
    const FROM_HEAP: u64 = 1 << 8;
    const AXES_AT: u32 = 9;
    const IS_TYPED: u64 = 1 << 11;
    const COMPONENTS_AT: u32 = 12;
    const NUMBER_AT: u32 = 14;
    const GROUP: u64 = 0b110 << 20;
    const PLACE_AT: u32 = 24;
    const IMAGE_AT: u32 = 41;
    const HOW_AT: u32 = 52;
    let mode = if texel.is_divergent { 2 } else { 1 };
    mode << MODE_AT
        | FROM_HEAP
        | u64::from(texel.axes - 1) << AXES_AT
        | IS_TYPED
        | u64::from(texel.components - 1) << COMPONENTS_AT
        | number << NUMBER_AT
        | GROUP
        | place(own, 1) << PLACE_AT
        | data << RESULT_AT
        | place(own, 0) << IMAGE_AT
        | (texel.kind as u64) << TYPE_AT
        | how << HOW_AT
}

fn message(own: &AdrenoInstruction) -> u64 {
    const READS: u64 = 0b10;
    const CHANGES: u64 = 0b11;
    6 << CATEGORY_AT
        | match own.opcode {
            Opcode::Load(memory, kind) => load(own, memory, kind),
            Opcode::Store(memory, kind) => store(own, memory, kind),
            Opcode::StoreConstant => {
                const NUMBER: u64 = 28;
                let count = own.operands[0].register().map_or(1, |data| data.size);
                place(own, 0) << 1
                    | IS_MESSAGE
                    | u64::from(count) << SIZE_AT
                    | (own.offset as u64 & 0xFF) << RESULT_AT
                    | (Type::U32 as u64) << TYPE_AT
                    | NUMBER << MESSAGE_AT
            }
            Opcode::Atomic(memory, change, kind) => atomic(own, memory, change as u64, kind),
            Opcode::ReadTexel(one) => texel(own, one, 6, result_of(own), READS),
            Opcode::WriteTexel(one) => texel(own, one, 29, place(own, 2), READS),
            Opcode::ChangeTexel(change, one) => {
                texel(own, one, change as u64, place(own, 2), CHANGES)
            }
            Opcode::ImageSize(one) => texel(own, one, 15, result_of(own), READS),
            _ => {
                const LANE_NUMBER: u64 = 0b1100_1001_1000 << 12;
                LANE_NUMBER
                    | result_of(own) << RESULT_AT
                    | (Type::U32 as u64) << TYPE_AT
                    | READS << 52
            }
        }
}

fn barrier(own: &AdrenoInstruction) -> u64 {
    const FENCE: u64 = 1 << 55;
    const KINDS_AT: u32 = 51;
    const ALWAYS: u64 = 1 << 49;
    const DROP: u64 = 0x02D2 << 48;
    7 << CATEGORY_AT
        | match own.opcode {
            Opcode::Fence(kinds) => FENCE | u64::from(kinds) << KINDS_AT | ALWAYS,
            Opcode::DropCached => DROP,
            _ => {
                const WHOLE_WORKGROUP: u64 = 1 << 54;
                WHOLE_WORKGROUP | ALWAYS
            }
        }
}

/// The words of one instruction; `distance` is how many instructions its goal is away.
pub(super) fn encode_one(own: &AdrenoInstruction, distance: i64) -> Vec<u64> {
    let mut words = match own.opcode {
        Opcode::Move
        | Opcode::Convert { .. }
        | Opcode::SetIndex
        | Opcode::ReadConstant
        | Opcode::RunningLanes
        | Opcode::Swap => alloc::vec![moving(own)],
        Opcode::Two(_) | Opcode::Compare(..) | Opcode::Interpolate | Opcode::Flat => {
            alloc::vec![of_two(own)]
        }
        Opcode::Three(_) => alloc::vec![of_three(own)],
        Opcode::Math(function) => {
            const IS_WHOLE_WORD: u64 = 1 << 52;
            const NUMBER_AT: u32 = 53;
            alloc::vec![
                4 << CATEGORY_AT
                    | place(own, 0)
                    | result_of(own) << RESULT_AT
                    | IS_WHOLE_WORD
                    | (function as u64) << NUMBER_AT
            ]
        }
        Opcode::Sample(_) | Opcode::Change { .. } | Opcode::Shuffle(_) => texture(own),
        Opcode::Fence(_) | Opcode::DropCached | Opcode::MeetWorkgroup => {
            alloc::vec![barrier(own)]
        }
        opcode if opcode.is_message() => alloc::vec![message(own)],
        _ => alloc::vec![control_flow(own, distance)],
    };
    let waits = own.waits;
    let is_for = |is: bool, bit: u64| if is { bit } else { 0 };
    if let Some(first) = words.first_mut() {
        *first |= is_for(waits.for_far, WAITS_FOR_FAR)
            | is_for(waits.is_met, IS_MET)
            | is_for(waits.for_slow && !own.opcode.is_message(), WAITS_FOR_SLOW);
    }
    words
}

/// How many instructions the hardware sees one as.
const fn length(own: &AdrenoInstruction) -> i64 {
    match own.opcode {
        Opcode::Change { is_fine: true, .. } => 2,
        _ => 1,
    }
}

/// The code of `program` with `constants` after it, and the word they start at.
pub(super) fn encode(program: &Program<AdrenoInstruction>, constants: &[u8]) -> (Vec<u32>, u32) {
    const LINE_WORDS: usize = 32;
    const READ_AHEAD_WORDS: usize = 8;
    let mut starts = Vec::with_capacity(program.blocks.len());
    let mut at = 0;
    let instructions = |block: usize| {
        program.blocks[block]
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Own(own) => Some(own),
                Step::Moves(_) => None,
            })
    };
    for block in 0..program.blocks.len() {
        starts.push(at);
        at += instructions(block).map(length).sum::<i64>();
    }
    let mut code: Vec<u32> = Vec::new();
    let mut at = 0;
    for block in 0..program.blocks.len() {
        for own in instructions(block) {
            let goal = own.goal.map_or(at, |goal| starts[goal as usize]);
            for word in encode_one(own, goal - at) {
                code.extend([word as u32, (word >> 32) as u32]);
            }
            at += length(own);
        }
    }
    let end = (code.len() + READ_AHEAD_WORDS).next_multiple_of(LINE_WORDS);
    code.resize(end, 0);
    let first = crate::ir::number(code.len());
    code.extend(constants.chunks(4).map(|bytes| {
        let mut word = [0; 4];
        word[..bytes.len()].copy_from_slice(bytes);
        u32::from_le_bytes(word)
    }));
    (code, first)
}
