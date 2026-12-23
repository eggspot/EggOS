//! Compares what the chosen instructions compute with what the shader means, on every
//! generation, and the encoder with words the hardware is known to take.

mod warp;

use super::encode::encode_one;
use super::instruction::{
    Condition, Function, Meeting, Memory, Opcode, Operand, Reach, Shift, Size, Truth,
};
use super::*;
use crate::builder::Builder;
use crate::evaluate::{read_word, write_word};
use crate::ir::slot;
use crate::machine::cases::{self, CONSTANTS_AT, Case, Flat, HIGH, TABLE_AT, drawing_shaders};
use crate::machine::{Register, Step};
use warp::Warp;

const GENERATIONS: [Generation; 4] = [
    Generation::Turing,
    Generation::Ampere,
    Generation::Ada,
    Generation::Blackwell,
];

/// Constant buffer 0 as the driver fills it.
fn constant_buffer(flat: &Flat, user_data: &[UserData]) -> Vec<u8> {
    const PUSH_CONSTANT_WORDS: usize = PUSH_CONSTANT_BYTES as usize / 4;
    let mut words = flat.push_constants();
    words.truncate(PUSH_CONSTANT_WORDS);
    words.extend(user_data.iter().map(|data| match *data {
        UserData::Table {
            table: 0,
            is_high: false,
        } => TABLE_AT,
        UserData::Constants { is_high: false } => CONSTANTS_AT,
        UserData::Table { .. } | UserData::Constants { .. } => HIGH,
        other => panic!("a compute shader asks for {other:?}"),
    }));
    words.into_iter().flat_map(u32::to_le_bytes).collect()
}

/// The memory after the instructions for `shader` have run on `flat`, and the program.
fn run_as_warp(
    shader: &Shader,
    generation: Generation,
    mut flat: Flat,
) -> (Flat, Program<NvidiaInstruction>) {
    let Chosen {
        mut program,
        constants,
        compiled,
    } = choose(shader, &NvidiaOptions::new(generation)).unwrap();
    waits::put_waits(&mut program, generation);
    flat.put_constants(&constants);
    let buffer = constant_buffer(&flat, &compiled.user_data);
    let (scratch, shared) = (compiled.scratch_bytes, compiled.shared_bytes);
    Warp::new(&mut flat.0, HIGH, buffer, scratch, shared).run(&program);
    (flat, program)
}

/// Has every generation's instructions run `case`, and gives back the programs.
fn agree(case: &Case) -> Vec<Program<NvidiaInstruction>> {
    let mut programs = Vec::new();
    for generation in GENERATIONS {
        case.agree(LANES.into(), &generation, &mut |shader, flat| {
            let (flat, program) = run_as_warp(shader, generation, flat);
            let compiled = compile(shader, &NvidiaOptions::new(generation)).unwrap();
            assert!(compiled.header.is_none());
            programs.push(program);
            flat
        });
    }
    programs
}

fn counts(program: &Program<NvidiaInstruction>, is_wanted: impl Fn(Opcode) -> bool) -> usize {
    program
        .blocks
        .iter()
        .flat_map(|block| &block.steps)
        .filter(|step| matches!(step, Step::Own(own) if is_wanted(own.opcode)))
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
fn a_branch_all_lanes_take_together_needs_no_meeting_point() {
    for program in agree(&cases::shared_branch()) {
        assert_eq!(counts(&program, |one| matches!(one, Opcode::Open(_))), 0);
    }
}

#[test]
fn subgroups_combine_and_share() {
    agree(&cases::subgroups());
}

#[test]
fn more_values_than_registers_are_stored_and_loaded() {
    for program in agree(&cases::many_values()) {
        let is_store = |one: Opcode| matches!(one, Opcode::Store(Memory::Scratch, ..));
        let is_load = |one: Opcode| matches!(one, Opcode::Load(Memory::Scratch, ..));
        assert!(counts(&program, is_store) > 0);
        assert!(counts(&program, is_load) > 0);
    }
}

#[test]
fn many_shared_values_get_registers_of_each_lane() {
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

const fn lane_words(at: u16, count: u8) -> Register {
    Register::fixed(VECTOR, at, count)
}

const fn own(at: u16) -> Operand {
    Operand::of(lane_words(at, 1))
}

const fn pair(at: u16) -> Operand {
    Operand::of(lane_words(at, 2))
}

/// An instruction and its words, those that say when it runs left out.
type Known = (NvidiaInstruction, [u64; 2]);

fn known_words() -> Vec<Known> {
    const ZERO: Operand = Operand::ZERO;
    let new = |opcode, result: Register, operands: &[Operand]| {
        NvidiaInstruction::new(opcode, Some(result), operands)
    };
    let alone = |opcode| NvidiaInstruction::new(opcode, None, &[]);
    let word = |at| lane_words(at, 1);
    let double = |at| lane_words(at, 2);
    let compared = Opcode::Compare {
        condition: Condition::GreaterEqual,
        meeting: Meeting::And,
        is_signed: true,
        has_lower: false,
    };
    let left = Opcode::Shift(Shift {
        is_wide: false,
        is_signed: false,
        is_right: false,
        gives_high: false,
    });
    let sum = Opcode::Add3 { has_carry: false };
    let less = Operand::word(0x60).subtracted();
    let at_least = [own(0), Operand::constant(0x168)];
    let scaled = [own(0), own(5), Operand::constant(0x160)];
    let wide = Opcode::MultiplyAddWide { is_signed: true };
    vec![
        (
            new(Opcode::Move, word(1), &[Operand::constant(0x28)]),
            [0x0000_0A00_0001_7A02, 0x0000_0F00],
        ),
        (alone(Opcode::End), [0x794D, 0x0380_0000]),
        (alone(Opcode::Nothing), [0x7918, 0]),
        (
            NvidiaInstruction::jump(Opcode::Jump, 0, Truth::ALWAYS),
            [0xFFFF_FFF0_0000_7947, 0x0383_FFFF],
        ),
        (
            new(Opcode::ReadSystem(0x21), word(0), &[]),
            [0x7919, 0x2100],
        ),
        (
            new(
                Opcode::MultiplyAdd,
                word(1),
                &[ZERO, ZERO, Operand::constant(0x28)],
            ),
            [0x0000_0A00_FF01_7624, 0x078E_00FF],
        ),
        (
            new(wide, double(4), &scaled),
            [0x0000_5800_0004_7625, 0x078E_0205],
        ),
        (
            new(sum, word(1), &[own(1), less, ZERO]),
            [0xFFFF_FFA0_0101_7810, 0x07FF_E0FF],
        ),
        (
            NvidiaInstruction::asking(compared, Register::fixed(TRUTH, 0, 1), &at_least),
            [0x0000_5A00_0000_7A0C, 0x03F0_6270],
        ),
        (
            new(
                Opcode::Logic(glue::table::AND),
                word(0),
                &[own(0), Operand::word(1), ZERO],
            ),
            [0x0000_0001_0000_7812, 0x078E_C0FF],
        ),
        (
            new(left, word(3), &[own(2), Operand::word(2), ZERO]),
            [0x0000_0002_0203_7819, 0x0000_0EFF],
        ),
        (
            new(Opcode::FMul, word(7), &[own(0), own(7)]),
            [0x0000_0007_0007_7220, 0x0040_0000],
        ),
        (
            new(Opcode::DAdd, double(4), &[pair(4), pair(6)]),
            [0x0404_7229, 0x06],
        ),
        (
            new(Opcode::Math(Function::Reciprocal), word(0), &[own(5)]),
            [0x0000_0005_0000_7308, 0x1000],
        ),
    ]
}

#[test]
fn words_are_those_the_hardware_takes() {
    const BITS_OF_WORDS: u32 = 105;
    for (own, [low, high]) in known_words() {
        let found = encode_one(&own, -1, Generation::Turing) & ((1 << BITS_OF_WORDS) - 1);
        let known = u128::from(high) << 64 | u128::from(low);
        assert_eq!(found, known, "{own:?}: {found:x} and not {known:x}");
    }
}

#[test]
fn what_ends_when_it_likes_is_waited_for() {
    let mut program = Program::new();
    let load = Opcode::Load(Memory::Global, Size::One, Reach::Near);
    let sum = Opcode::Add3 { has_carry: false };
    let steps = [
        NvidiaInstruction::new(load, Some(lane_words(2, 1)), &[pair(0)]),
        NvidiaInstruction::new(
            sum,
            Some(lane_words(3, 1)),
            &[own(2), own(2), Operand::ZERO],
        ),
        NvidiaInstruction::new(
            sum,
            Some(lane_words(0, 1)),
            &[own(3), own(3), Operand::ZERO],
        ),
        NvidiaInstruction::new(Opcode::End, None, &[]),
    ];
    for step in steps {
        program.push(Step::Own(step));
    }
    waits::put_waits(&mut program, Generation::Ada);
    let found: Vec<_> = program.blocks[0]
        .steps
        .iter()
        .map(|step| match step {
            Step::Own(own) => own.waits,
            Step::Moves(_) => panic!("moves are left"),
        })
        .collect();
    let bit = |counter: Option<u8>| 1 << counter.expect("a load raises counters");
    let is_loaded: u8 = bit(found[0].on_written);
    let is_read: u8 = bit(found[0].on_read);
    assert_ne!(is_loaded, is_read);
    assert_eq!(found[1].needs, is_loaded);
    assert!(found[1].delay >= 6, "a sum takes its time: {found:?}");
    assert_eq!(found[2].needs, is_read);
}

#[test]
fn drawing_shaders_hand_on_what_the_next_stage_takes() {
    const STAGE_AT: u32 = 10;
    let (vertex, fragment) = drawing_shaders();
    for generation in GENERATIONS {
        let mut options = NvidiaOptions {
            attributes: &[0, 1],
            ..NvidiaOptions::new(generation)
        };
        options.targets[0] = true;
        let chosen = choose(&vertex, &options).unwrap();
        let StageFacts::Vertex(facts) = chosen.compiled.stage else {
            panic!("a vertex shader has a vertex shader's facts");
        };
        assert_eq!((facts.clip_distances, facts.cull_distances), (0, 0));
        assert!(!facts.has_point_size && !facts.has_layer);
        let is_written = |one: Opcode| one == Opcode::WriteAttribute;
        assert_eq!(counts(&chosen.program, is_written), 2, "{generation:?}");
        let header = chosen.compiled.header.expect("a header");
        assert_eq!(header[0] >> STAGE_AT & 0xF, 1);
        assert_eq!(header[6] & 0xFF, 0xFF, "both attributes are taken");
        let chosen = choose(&fragment, &options).unwrap();
        let StageFacts::Fragment(facts) = chosen.compiled.stage else {
            panic!("a fragment shader has a fragment shader's facts");
        };
        assert!(facts.gives_up && !facts.has_depth && !facts.has_effects);
        assert_eq!(facts.colours, 0xF);
        let header = chosen.compiled.header.expect("a header");
        assert_eq!(header[0] >> STAGE_AT & 0xF, 5);
        assert_eq!(header[6] & 0xFF, 0b1010_1010, "all in perspective");
        assert_eq!(header[18], 0xF, "one target");
        for shader in [&vertex, &fragment] {
            let compiled = compile(shader, &options).unwrap();
            assert_eq!(compiled.code.len(), compiled.first_constant as usize);
            assert!(compiled.code.len().is_multiple_of(4));
        }
    }
}

#[test]
fn a_colour_without_a_target_is_left_out() {
    let (_, fragment) = drawing_shaders();
    let options = NvidiaOptions::new(Generation::Ada);
    let compiled = compile(&fragment, &options).unwrap();
    let StageFacts::Fragment(facts) = compiled.stage else {
        panic!("a fragment shader has a fragment shader's facts");
    };
    assert_eq!(facts.colours, 0);
    assert!(facts.gives_up);
}

#[test]
fn distances_that_cull_are_counted_down_from_the_last() {
    let first = input_address(slot::CLIP_DISTANCE, 0);
    assert_eq!(first, Some(0x2C0));
    assert_eq!(input_address(slot::CLIP_DISTANCE + 1, 3), Some(0x2DC));
    assert_eq!(input_address(slot::CULL_DISTANCE, 0), Some(0x2DC));
    assert_eq!(input_address(slot::CULL_DISTANCE + 1, 3), first);
}

#[test]
fn what_has_no_place_is_refused() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let word = read_word(&mut builder, 0);
    write_word(&mut builder, 0, word);
    let shader = builder.finish();
    let options = NvidiaOptions::new(Generation::Ada);
    assert_eq!(compile(&shader, &options), Err(CompileError::NoLayout));
    let geometry = Shader::new(Stage::Geometry);
    assert!(matches!(
        compile(&geometry, &options),
        Err(CompileError::Unsupported(_))
    ));
}
