//! Compares what the chosen instructions compute with what the shader means, on every
//! generation and with few and many registers, and the encoder with words the hardware is known
//! to take.

mod warp;

use super::encode::Form;
use super::instruction::{
    After, Atomic, Clamp, Condition, Data, Joined, Level, Logic, Look, Made, Memory, Missing,
    Number, One, Opcode, Operand, Part, Partner, Purpose, Rounding, Shift, Special, Spot, Truth,
    Two,
};
use super::*;
use crate::builder::Builder;
use crate::evaluate::{read_word, write_word};
use crate::ir::{
    BindingClass, Dimension, Few, ImageShape, Number as Meaning, Resource, Sample, SampleKind,
    Varying, Width,
};
use crate::machine::cases::{
    self, CONSTANTS_AT, Case, Flat, HIGH, PUSH_CONSTANTS_AT, TABLE_AT, drawing_shaders,
};
use crate::machine::{Register, Step};
use warp::Warp;

const GENERATIONS: [Generation; 6] = [
    Generation::G57,
    Generation::G610,
    Generation::G715,
    Generation::G720,
    Generation::G725,
    Generation::G1,
];

/// The uniforms as the driver fills them.
fn uniforms_of(flat: &Flat, user_data: &[UserData]) -> Vec<u32> {
    let mut words = flat.push_constants();
    words.resize(PUSH_CONSTANT_WORDS.into(), 0);
    words.extend(user_data.iter().map(|data| match *data {
        UserData::Literal(bits) => bits,
        UserData::Table {
            table: 0,
            is_high: false,
        } => TABLE_AT,
        UserData::Constants { is_high: false } => CONSTANTS_AT,
        UserData::PushConstants { is_high: false } => PUSH_CONSTANTS_AT,
        UserData::Table { .. } | UserData::Constants { .. } | UserData::PushConstants { .. } => {
            HIGH
        }
        other => panic!("a compute shader asks for {other:?}"),
    }));
    words
}

/// The memory after the instructions for `shader` have run on `flat`, and the program.
fn run_as_warp(
    shader: &Shader,
    options: &MaliOptions<'_>,
    mut flat: Flat,
) -> (Flat, Program<MaliInstruction>) {
    let Chosen {
        mut program,
        constants,
        compiled,
    } = choose(shader, options).unwrap();
    waits::put_waits(&mut program);
    flat.put_constants(&constants);
    let words = uniforms_of(&flat, &compiled.user_data);
    let form = Form {
        generation: options.generation,
        units: compiled.registers,
    };
    let (scratch, shared) = (compiled.scratch_bytes, compiled.shared_bytes);
    let mut warp = Warp::new((&mut flat.0, HIGH), form, words, scratch, shared);
    warp.fill(prepare::filled::LOCAL_PLACE.into(), |lane| lane as u32);
    warp.fill(usize::from(prepare::filled::LOCAL_PLACE) + 1, |_| 0);
    for axis in 0..3 {
        warp.fill(usize::from(prepare::filled::WORKGROUP) + axis, |_| 0);
    }
    warp.run(&program);
    (flat, program)
}

/// Has the instructions of every generation run `case` with few and with many registers, and
/// gives back the programs.
fn agree(case: &Case) -> Vec<Program<MaliInstruction>> {
    let mut programs = Vec::new();
    for generation in GENERATIONS {
        for registers in [Generation::FEW_REGISTERS, Generation::MOST_REGISTERS] {
            let options = MaliOptions {
                registers: Some(registers),
                ..MaliOptions::new(generation)
            };
            let name = (generation, registers);
            case.agree(LANES.into(), &name, &mut |shader, flat| {
                let (flat, program) = run_as_warp(shader, &options, flat);
                let compiled = compile(shader, &options).unwrap();
                assert!((compiled.first_constant as usize).is_multiple_of(32));
                assert_eq!(compiled.registers, registers);
                programs.push(program);
                flat
            });
        }
    }
    programs
}

fn steps_of(program: &Program<MaliInstruction>) -> impl Iterator<Item = &MaliInstruction> {
    program
        .blocks
        .iter()
        .flat_map(|block| &block.steps)
        .filter_map(|step| match step {
            Step::Own(own) => Some(own),
            Step::Moves(_) => None,
        })
}

fn counts(program: &Program<MaliInstruction>, is_wanted: impl Fn(Opcode) -> bool) -> usize {
    steps_of(program)
        .filter(|own| is_wanted(own.opcode))
        .count()
}

#[test]
fn integer_arithmetic_agrees_by_lane_and_shared() {
    agree(&cases::integer_arithmetic());
}

#[test]
fn wide_integers_agree() {
    agree(&cases::wide_integers());
}

#[test]
fn small_integers_ignore_the_bits_above_them() {
    agree(&cases::small_integers());
}

#[test]
fn floats_agree_where_the_result_is_exact() {
    agree(&cases::exact_floats());
}

#[test]
fn lanes_go_their_own_ways() {
    agree(&cases::parting_lanes());
}

#[test]
fn a_branch_all_lanes_take_together_agrees() {
    agree(&cases::shared_branch());
}

#[test]
fn subgroups_combine_and_share() {
    agree(&cases::subgroups());
}

#[test]
fn more_values_than_registers_are_stored_and_loaded() {
    for program in agree(&cases::many_values()) {
        let is_store = |one: Opcode| matches!(one, Opcode::Store(Memory::Scratch, _));
        let is_load = |one: Opcode| matches!(one, Opcode::Load(Memory::Scratch, _));
        assert!(counts(&program, is_store) > 0);
        assert!(counts(&program, is_load) > 0);
    }
}

#[test]
fn many_shared_values_agree() {
    agree(&cases::many_shared_values());
}

#[test]
fn arrays_and_push_constants_are_found() {
    agree(&cases::arrays_and_push_constants());
}

#[test]
fn shared_memory_is_written_read_and_combined() {
    agree(&cases::shared_memory());
}

#[test]
fn few_registers_are_taken_where_nothing_must_be_stored() {
    let options = MaliOptions::new(Generation::G720);
    let case = cases::integer_arithmetic();
    case.agree(LANES.into(), &"as it likes", &mut |shader, flat| {
        let (flat, _) = run_as_warp(shader, &options, flat);
        flat
    });
    let case = cases::many_values();
    case.agree(LANES.into(), &"as it likes", &mut |shader, flat| {
        let compiled = compile(shader, &options).unwrap();
        assert_eq!(compiled.registers, Generation::MOST_REGISTERS);
        run_as_warp(shader, &options, flat).0
    });
}

const fn words(at: u16, count: u8) -> Register {
    Register::fixed(VECTOR, at, count)
}

const fn own(at: u16) -> Operand {
    Operand::of(words(at, 1))
}

const fn pair(at: u16) -> Operand {
    Operand::of(words(at, 2))
}

/// An instruction, how far it jumps, and the bytes of its word.
type Known = (MaliInstruction, i64, [u8; 8]);

fn new(opcode: Opcode, to: u16, operands: &[Operand]) -> MaliInstruction {
    MaliInstruction::new(opcode, Some(words(to, 1)), operands)
}

fn then(own: MaliInstruction, after: After) -> MaliInstruction {
    MaliInstruction { after, ..own }
}

fn in_slot(own: MaliInstruction, slot: u8) -> MaliInstruction {
    MaliInstruction { slot, ..own }
}

const fn logic(logic: Logic, shift: Shift, turns_result: bool) -> Opcode {
    Opcode::Logic {
        logic,
        shift,
        is_wide: false,
        turns_last: false,
        turns_result,
    }
}

fn known_sums() -> Vec<Known> {
    let float = Opcode::Two(Two::Add, Number::Float);
    let whole = Opcode::Two(Two::Add, Number::Unsigned);
    let turned = own(2).absolute().negated();
    let less = Opcode::Two(Two::Subtract, Number::Signed);
    let given = [
        (
            new(float, 0, &[own(1), own(2)]),
            [0x01, 0x02, 0x00, 0x00, 0x00, 0xC0, 0xA4, 0x00],
        ),
        (
            new(float, 0, &[own(1), own(2).negated()]),
            [0x01, 0x02, 0x00, 0x00, 0x10, 0xC0, 0xA4, 0x00],
        ),
        (
            new(float, 0, &[own(1), own(2).absolute()]),
            [0x01, 0x02, 0x00, 0x00, 0x20, 0xC0, 0xA4, 0x00],
        ),
        (
            new(float, 0, &[own(1), turned]).clamped(Clamp::BetweenMinusOneAndOne),
            [0x01, 0x02, 0x00, 0x00, 0x32, 0xC0, 0xA4, 0x00],
        ),
        (
            new(float, 0, &[own(1), own(0).part(Part::High)]),
            [0x01, 0x00, 0x00, 0x08, 0x00, 0xC0, 0xA4, 0x00],
        ),
        (
            new(whole, 0, &[own(1), Operand::word(0x0706_0504)]),
            [0x01, 0xC9, 0x00, 0x00, 0x00, 0xC0, 0xA0, 0x00],
        ),
        (
            new(whole, 0, &[own(1), own(2).part(Part::Low)]),
            [0x01, 0x02, 0x00, 0x08, 0x00, 0xC0, 0xA0, 0x00],
        ),
        (
            new(Opcode::AddImmediate, 2, &[own(2)]).with(0x4BAB),
            [0x02, 0xAB, 0x4B, 0x00, 0x00, 0xC2, 0x10, 0x01],
        ),
        (
            new(less, 2, &[Operand::ZERO, own(55).part(Part::Low)]),
            [0xC0, 0x37, 0x01, 0x08, 0x00, 0xC2, 0xA8, 0x00],
        ),
        (
            new(
                Opcode::MultiplyAdd(Number::Float),
                1,
                &[own(1), Operand::uniform(8), Operand::MINUS_ZERO],
            ),
            [0x01, 0x88, 0xC0, 0x00, 0x04, 0xC1, 0xB2, 0x00],
        ),
        (
            then(
                new(
                    Opcode::MultiplyAddScaled { is_root: true },
                    0,
                    &[own(1), own(2), Operand::MINUS_ZERO, own(0)],
                ),
                After::WaitForTests,
            ),
            [0x01, 0x02, 0xC0, 0x00, 0x04, 0xC0, 0x62, 0x41],
        ),
    ];
    given
        .into_iter()
        .map(|(own, word)| (own, 0, word))
        .collect()
}

fn known_choices() -> Vec<Known> {
    let less = |number| Opcode::Choose(number, Condition::Less);
    let chosen = [own(2), own(3), Operand::uniform(4), Operand::uniform(5)];
    let compare = |condition, gives, joined| Opcode::Compare {
        number: Number::Unsigned,
        condition,
        gives,
        joined,
    };
    let is_other = compare(Condition::NotEqual, Truth::AllOnes, Joined::Or);
    let is_above = |gives| compare(Condition::Greater, gives, Joined::Below);
    let shuffle = Opcode::Shuffle {
        partner: Partner::Named,
        missing: Missing::FloatOne,
        order: 4,
    };
    let given = [
        (
            new(less(Number::Unsigned), 1, &chosen),
            [0x02, 0x03, 0x84, 0x85, 0x04, 0xC1, 0x50, 0x01],
        ),
        (
            new(less(Number::Signed), 1, &chosen),
            [0x02, 0x03, 0x84, 0x85, 0x04, 0xC1, 0x58, 0x01],
        ),
        (
            new(is_other, 1, &[own(0), Operand::uniform(2), Operand::ZERO]),
            [0x00, 0x82, 0xC0, 0x80, 0x03, 0xC1, 0xF0, 0x00],
        ),
        (
            new(
                is_above(Truth::Carried),
                2,
                &[own(4), own(6), Operand::ZERO],
            ),
            [0x04, 0x06, 0xC0, 0xC2, 0x01, 0xC2, 0xF0, 0x00],
        ),
        (
            new(is_above(Truth::AllOnes), 2, &[own(5), own(7), own(2)]),
            [0x05, 0x07, 0x02, 0x82, 0x01, 0xC2, 0xF0, 0x00],
        ),
        (
            then(
                new(
                    logic(Logic::And, Shift::Left, false),
                    11,
                    &[own(11), Operand::count(0), own(12)],
                ),
                After::Wait(1),
            ),
            [0x0B, 0xC0, 0x0C, 0x10, 0x01, 0xCB, 0xB4, 0x08],
        ),
        (
            new(
                logic(Logic::Or, Shift::RightSigned, false),
                3,
                &[own(2), Operand::count(31), Operand::ZERO],
            ),
            [0x02, 0xCF, 0xC0, 0x1D, 0x04, 0xC3, 0xB4, 0x00],
        ),
        (
            new(
                logic(Logic::Xor, Shift::Right, true),
                12,
                &[
                    Operand::uniform(2),
                    own(12).part(Part::Byte(0)),
                    Operand::ZERO,
                ],
            ),
            [0x82, 0x0C, 0xC0, 0x52, 0x00, 0xCC, 0xB4, 0x00],
        ),
        (
            new(
                Opcode::ChooseBits,
                0,
                &[own(0), own(4), Operand::uniform(0)],
            ),
            [0x00, 0x04, 0x80, 0x00, 0x03, 0xC0, 0xB8, 0x00],
        ),
        (
            new(shuffle, 0, &[own(0), Operand::count(4)]),
            [0x00, 0xC9, 0x8F, 0x12, 0x30, 0xC0, 0xA0, 0x00],
        ),
    ];
    given
        .into_iter()
        .map(|(own, word)| (own, 0, word))
        .collect()
}

fn known_conversions() -> Vec<Known> {
    let one = |one, to, operand: Operand| new(Opcode::One(one), to, &[operand]);
    let widen = |is_signed| One::Widen { is_signed };
    let half = Operand::word(0x3C00_0000).part(Part::High);
    let join = Opcode::Two(Two::JoinHalves, Number::Unsigned);
    let given = [
        (
            new(Opcode::Move, 1, &[own(2)]),
            [0x02, 0x00, 0x00, 0x00, 0x00, 0xC1, 0x91, 0x00],
        ),
        (
            new(Opcode::Move, 1, &[Operand::special(Special::Lane)]),
            [0xE2, 0x00, 0x00, 0x00, 0x00, 0xC1, 0x91, 0x06],
        ),
        (
            new(Opcode::Move, 1, &[Operand::uniform(74)]),
            [0x8A, 0x00, 0x00, 0x00, 0x00, 0xC1, 0x91, 0x02],
        ),
        (
            one(One::LeadingZeros, 12, own(11)),
            [0x0B, 0x00, 0x04, 0x00, 0x00, 0xCC, 0x91, 0x00],
        ),
        (
            one(One::CountBits, 62, own(10)),
            [0x0A, 0x00, 0x0C, 0x00, 0x00, 0xFE, 0x91, 0x00],
        ),
        (
            one(One::FromUnsigned, 62, own(62)),
            [0x3E, 0x00, 0x19, 0x00, 0x00, 0xFE, 0x90, 0x00],
        ),
        (
            one(One::ToSigned(Rounding::ToZero), 2, own(2).negated()),
            [0x02, 0x00, 0x0C, 0xC0, 0x40, 0xC2, 0x90, 0x00],
        ),
        (
            one(One::Round(Rounding::Down), 2, own(2).negated()),
            [0x02, 0x00, 0x0D, 0x80, 0x40, 0xC2, 0x90, 0x00],
        ),
        (
            one(widen(false), 2, own(55).part(Part::High)),
            [0x37, 0x00, 0x14, 0x10, 0x00, 0xC2, 0x90, 0x00],
        ),
        (
            one(widen(true), 7, own(0).part(Part::Byte(3))),
            [0x00, 0x00, 0x00, 0x30, 0x00, 0xC7, 0x90, 0x00],
        ),
        (
            one(One::Exponent(Purpose::Root), 0, own(0)),
            [0x00, 0x00, 0x02, 0x01, 0x00, 0xC0, 0x99, 0x00],
        ),
        (
            one(One::InverseRoot, 2, own(1)),
            [0x01, 0x00, 0x02, 0x00, 0x00, 0xC2, 0x9C, 0x00],
        ),
        (
            then(
                one(One::Reciprocal, 0, own(0).absolute().negated()),
                After::WaitForTests,
            ),
            [0x00, 0x00, 0x00, 0x00, 0xC0, 0xC0, 0x9C, 0x40],
        ),
        (
            new(join, 1, &[own(0).part(Part::Low), half]),
            [0x00, 0xDB, 0x05, 0x04, 0x00, 0xC1, 0xA1, 0x00],
        ),
    ];
    given
        .into_iter()
        .map(|(own, word)| (own, 0, word))
        .collect()
}

fn known_ways() -> Vec<Known> {
    let pause = MaliInstruction::pause;
    let where_so = Opcode::JumpWhere { is_inverted: false };
    let jump = |from| {
        then(
            MaliInstruction::jump(where_so, 0, &[own(from)]),
            After::Meet,
        )
    };
    vec![
        (
            pause(After::End),
            0,
            [0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x78],
        ),
        (
            pause(After::WaitForAll),
            0,
            [0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x48],
        ),
        (
            pause(After::WaitForTests),
            0,
            [0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x40],
        ),
        (jump(1), 3, [0x01, 0x03, 0x00, 0x00, 0x00, 0xC0, 0x1F, 0x50]),
        (
            jump(11),
            -8,
            [0x0B, 0xF8, 0xFF, 0xFF, 0x07, 0xC0, 0x1F, 0x50],
        ),
    ]
}

fn known_messages() -> Vec<Known> {
    let effect = |opcode, operands: &[Operand]| MaliInstruction::new(opcode, None, operands);
    let load = Opcode::Load(Memory::Global, Data::Words);
    let store = Opcode::Store(Memory::Placing, Data::Words);
    let exchange = Opcode::Atomic {
        memory: Memory::Global,
        atomic: Atomic::Exchange,
        is_compared: false,
    };
    let several = |opcode, to: Register, operands: &[Operand]| {
        MaliInstruction::new(opcode, Some(to), operands)
    };
    let test = [
        own(60),
        Operand::float(1.0),
        Operand::special(Special::CoverageTest),
    ];
    let input = Opcode::Input {
        is_flat: false,
        spot: Spot::Sample,
    };
    let point = Opcode::MadeInput(Made::PlaceInPoint, Spot::Sample);
    let given = [
        (
            then(new(load, 0, &[pair(0)]), After::Wait(1)),
            [0x00, 0x00, 0x00, 0x18, 0x82, 0x80, 0x60, 0x08],
        ),
        (
            then(effect(store, &[pair(4)]).handing(words(8, 4)), After::End),
            [0x04, 0x00, 0x00, 0x39, 0x08, 0x48, 0x61, 0x78],
        ),
        (
            then(
                new(exchange, 55, &[pair(48)]).handing(words(12, 1)),
                After::Wait(1),
            ),
            [0x30, 0x00, 0xF7, 0x1B, 0x02, 0xCC, 0x20, 0x09],
        ),
        (
            then(
                in_slot(
                    several(Opcode::OutputAddress(0), words(4, 2), &[own(59)]),
                    1,
                ),
                After::Wait(1),
            ),
            [0x3B, 0x0D, 0x00, 0x40, 0x04, 0x84, 0x5E, 0x08],
        ),
        (
            new(Opcode::TestCoverage, 60, &test),
            [0x3C, 0xD0, 0xEA, 0x00, 0x02, 0xBC, 0x7D, 0x00],
        ),
        (
            in_slot(several(input, words(0, 4), &[own(61)]), 2),
            [0x3D, 0x00, 0x00, 0xB2, 0x88, 0x80, 0x5C, 0x00],
        ),
        (
            then(several(point, words(2, 2), &[own(61)]), After::Wait(1)),
            [0x3D, 0x00, 0x00, 0x12, 0xB4, 0x82, 0x56, 0x08],
        ),
        (
            then(
                in_slot(effect(Opcode::MeetWorkgroup, &[]), 7),
                After::WaitForAll,
            ),
            [0x00, 0x00, 0x00, 0xC0, 0x01, 0xC0, 0x45, 0x48],
        ),
    ];
    given
        .into_iter()
        .map(|(own, word)| (own, 0, word))
        .collect()
}

const FORM: Form = Form {
    generation: Generation::G57,
    units: Generation::MOST_REGISTERS,
};

#[test]
fn words_are_those_the_hardware_takes() {
    for (own, distance, known) in known_sums()
        .into_iter()
        .chain(known_choices())
        .chain(known_conversions())
        .chain(known_ways())
        .chain(known_messages())
    {
        let found = FORM.words(&own, distance);
        let found = found[0].to_le_bytes();
        assert_eq!(found, known, "{own:?}: {found:x?} and not {known:x?}");
    }
}

#[test]
fn a_blend_calls_the_drivers_code_where_the_hardware_cannot() {
    let blend = |is_last| Opcode::Blend {
        target: 0,
        number: Meaning::Float,
        is_last,
    };
    let colour = |opcode| new(opcode, 48, &[own(60)]).handing(words(0, 4));
    let last = FORM.words(&then(colour(blend(true)), After::End), 0);
    let known = [0xF0, 0x00, 0x3C, 0x32, 0x08, 0x40, 0x7F, 0x78];
    assert_eq!(last[0].to_le_bytes(), known);
    let link = new(Opcode::Move, 48, &[Operand::ZERO]);
    assert_eq!(last[1], FORM.words(&link, 0)[0], "it goes back to nothing");
    let earlier = FORM.words(&colour(blend(false)), 0);
    assert_eq!(earlier.len(), last.len());
    assert_ne!(earlier[1], last[1], "it goes back to what follows");
    assert_eq!(earlier[2], last[2]);
}

#[test]
fn few_registers_are_the_first_and_the_last_of_the_many() {
    let few = Form {
        units: Generation::FEW_REGISTERS,
        ..FORM
    };
    assert_eq!(
        [0, 15, 16, 31].map(|unit| few.number(unit)),
        [0, 15, 48, 63]
    );
    assert_eq!([0, 16, 63].map(|unit| FORM.number(unit)), [0, 16, 63]);
}

#[test]
fn what_ends_when_it_likes_is_waited_for() {
    let sum = |to, from| new(Opcode::Two(Two::Add, Number::Unsigned), to, &[own(from); 2]);
    let load = Opcode::Load(Memory::Global, Data::Words);
    let mut program = Program::new();
    for own in [
        new(load, 2, &[pair(0)]),
        new(load, 3, &[pair(0)]),
        sum(4, 4),
        sum(5, 3),
        sum(6, 2),
    ] {
        program.push(Step::Own(own));
    }
    waits::put_waits(&mut program);
    let found: Vec<(u8, After)> = steps_of(&program)
        .map(|own| (own.slot, own.after))
        .collect();
    assert_eq!(
        found,
        [
            (0, After::Nothing),
            (1, After::Nothing),
            (0, After::Wait(2)),
            (0, After::Wait(1)),
            (0, After::End),
        ]
    );
}

#[test]
fn a_store_waits_for_the_loads_before_it_but_not_for_those_of_other_memory() {
    let load = |memory, to| new(Opcode::Load(memory, Data::Words), to, &[pair(0)]);
    let store = Opcode::Store(Memory::Global, Data::Words);
    let store = MaliInstruction::new(store, None, &[pair(0)]).handing(words(8, 1));
    for (memory, waits) in [(Memory::Global, true), (Memory::Shared, false)] {
        let mut program = Program::new();
        program.push(Step::Own(load(memory, 2)));
        program.push(Step::Own(store.clone()));
        waits::put_waits(&mut program);
        let first = steps_of(&program).next().map(|own| own.after);
        let known = if waits {
            After::Wait(1)
        } else {
            After::Nothing
        };
        assert_eq!(first, Some(known), "{memory:?}");
    }
}

fn drawing_options(generation: Generation, part: VertexPart) -> MaliOptions<'static> {
    const COLOUR: Linked = Linked {
        slot: 0,
        is_linear: false,
    };
    let mut options = MaliOptions {
        attributes: &[0, 1],
        varyings: &[COLOUR],
        part,
        ..MaliOptions::new(generation)
    };
    options.targets[0] = true;
    options
}

#[test]
fn a_vertex_is_written_to_memory_in_the_parts_the_hardware_asks_for() {
    use prepare::filled;
    let (vertex, _) = drawing_shaders();
    let is_store = |memory| move |one: Opcode| one == Opcode::Store(memory, Data::Words);
    for generation in GENERATIONS {
        for part in [VertexPart::All, VertexPart::Positions, VertexPart::Varyings] {
            let options = drawing_options(generation, part);
            if part == VertexPart::All && !generation.has_whole_vertices() {
                let refused = compile(&vertex, &options);
                assert!(matches!(refused, Err(CompileError::Unsupported(_))));
                continue;
            }
            let Chosen {
                program, compiled, ..
            } = choose(&vertex, &options).unwrap();
            let has_place = part != VertexPart::Varyings;
            let has_colour = part != VertexPart::Positions;
            let name = format!("{generation:?} {part:?}");
            let places = counts(&program, is_store(Memory::Placing));
            let colours = counts(&program, is_store(Memory::Varying));
            assert_eq!(places, usize::from(has_place), "{name}");
            assert_eq!(colours, usize::from(has_colour), "{name}");
            let taken = [filled::OUTPUT_PLACE, filled::VERTEX, filled::INSTANCE];
            let taken = taken.iter().fold(0, |all, register| all | 1 << register);
            assert_eq!(compiled.preloaded, taken, "{name}");
            let scale = compiled.user_data.contains(&UserData::ViewportScale(0));
            assert_eq!(scale, has_place, "{name}");
            assert_eq!(compiled.registers, Generation::FEW_REGISTERS, "{name}");
            compile(&vertex, &options).unwrap();
        }
    }
}

#[test]
fn a_fragment_ends_with_its_tests_and_blends() {
    let (_, fragment) = drawing_shaders();
    for generation in GENERATIONS {
        let options = drawing_options(generation, VertexPart::All);
        let Chosen {
            program, compiled, ..
        } = choose(&fragment, &options).unwrap();
        let StageFacts::Fragment(facts) = compiled.stage else {
            panic!("a fragment shader has a fragment shader's facts");
        };
        assert!(facts.gives_up && facts.needs_quads && !facts.has_effects);
        assert_eq!(compiled.preloaded, 1 << prepare::filled::COVERAGE);
        let is_blend = |one: Opcode| matches!(one, Opcode::Blend { .. });
        assert_eq!(counts(&program, is_blend), 1);
        assert_eq!(counts(&program, |one| one == Opcode::TestCoverage), 1);
        assert!(counts(&program, |one| matches!(one, Opcode::GiveUp(_))) > 0);
        assert_eq!(counts(&program, Opcode::is_input), 1, "one for the vector");
        compile(&fragment, &options).unwrap();
    }
}

#[test]
fn a_colour_without_a_target_is_left_out_but_not_the_tests() {
    let (_, fragment) = drawing_shaders();
    let options = MaliOptions::new(Generation::G610);
    let Chosen { program, .. } = choose(&fragment, &options).unwrap();
    let is_blend = |one: Opcode| matches!(one, Opcode::Blend { .. });
    assert_eq!(counts(&program, is_blend), 0);
    assert_eq!(counts(&program, |one| one == Opcode::TestCoverage), 1);
}

#[test]
fn fragments_beyond_a_distance_are_given_up() {
    let mut shader = Shader::new(Stage::Fragment);
    shader.outputs = vec![Varying::float(0, 0xF)];
    let distances = [0, 1].map(|more| Linked {
        slot: slot::CLIP_DISTANCE + more,
        is_linear: false,
    });
    let options = MaliOptions {
        clip_distances: 5,
        varyings: &distances,
        ..drawing_options(Generation::G610, VertexPart::All)
    };
    let shader = Builder::new(shader).finish();
    let Chosen { program, .. } = choose(&shader, &options).unwrap();
    assert_eq!(counts(&program, |one| matches!(one, Opcode::GiveUp(_))), 5);
}

/// A fragment shader that shows what it finds at one place of a texture.
fn looking(level: impl Fn(&mut Builder) -> crate::ir::Level, is_divergent: bool) -> Shader {
    let mut shader = Shader::new(Stage::Fragment);
    shader.outputs = vec![Varying::float(0, 0xF)];
    shader.inputs = vec![Varying::float(0, 0x3)];
    let mut builder = Builder::new(shader);
    let place = [0, 1].map(|component| {
        let read = Kind::ReadInput {
            slot: 0,
            component,
            index: None,
            vertex: None,
            place: crate::ir::InputPlace::Declared,
        };
        builder.one(read, Width::W32)
    });
    let offset = match is_divergent {
        false => builder.integer(16),
        true => {
            let entry = builder.alu_to(crate::ir::Alu::FToU, &[place[0]], Width::W32);
            builder.imul_constant(entry, 16)
        }
    };
    let resource = |class| Resource::Table {
        class,
        table: 0,
        offset,
        divergent: is_divergent,
    };
    let sample = Sample {
        kind: SampleKind::Filter,
        image: resource(BindingClass::Sampled),
        sampler: Some(resource(BindingClass::Sampler)),
        shape: ImageShape {
            dimension: Dimension::Two,
            arrayed: false,
            multisampled: false,
        },
        number: Meaning::Float,
        coordinates: Few::new(&place),
        level: level(&mut builder),
        compare: None,
        offset: Few::EMPTY,
        sample: None,
        least_level: None,
        residency: false,
    };
    let colour = builder.several(Kind::Sample(Box::new(sample)), Width::W32, 4);
    builder.effect(Kind::WriteOutput {
        slot: 0,
        component: 0,
        index: None,
        vertex: None,
        values: Few::new(&colour),
    });
    builder.finish()
}

#[test]
fn a_texture_is_asked_for_the_level_the_shader_names() {
    use crate::ir::Level as Named;
    let implicit = |_: &mut Builder| Named::Implicit;
    let given = |builder: &mut Builder| Named::Explicit(builder.float(1.5, Width::W32));
    let options = drawing_options(Generation::G720, VertexPart::All);
    let looks = |program: &Program<MaliInstruction>| -> Vec<Look> {
        steps_of(program)
            .filter_map(|own| match own.opcode {
                Opcode::Sample(texture) => Some(texture.look),
                _ => None,
            })
            .collect()
    };
    let chosen = choose(&looking(implicit, false), &options).unwrap();
    assert_eq!(looks(&chosen.program), [Look::Filter(Level::Computed)]);
    let chosen = choose(&looking(given, false), &options).unwrap();
    assert_eq!(looks(&chosen.program), [Look::Filter(Level::Given)]);
    let chosen = choose(&looking(implicit, true), &options).unwrap();
    let apart = [Look::LevelOfChanges, Look::Filter(Level::ByChanges)];
    assert_eq!(looks(&chosen.program), apart, "changes are found before");
    let is_ballot = |one: Opcode| one == Opcode::Ballot;
    assert!(counts(&chosen.program, is_ballot) > 0, "one after another");
}

#[test]
fn what_has_no_place_is_refused() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let word = read_word(&mut builder, 0);
    write_word(&mut builder, 0, word);
    let shader = builder.finish();
    let options = MaliOptions::new(Generation::G610);
    assert_eq!(compile(&shader, &options), Err(CompileError::NoLayout));
    let odd = MaliOptions {
        registers: Some(48),
        ..options
    };
    let refused = |shader: &Shader, options: &MaliOptions<'_>| {
        matches!(compile(shader, options), Err(CompileError::Unsupported(_)))
    };
    assert!(refused(&shader, &odd));
    assert!(refused(&Shader::new(Stage::Geometry), &options));
}
