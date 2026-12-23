//! Compares what the chosen instructions compute with what the shader means, on every
//! generation, and the encoder with words the hardware is known to take.

mod thread;
mod watch;

use super::encode::{encode_one, wait_code};
use super::instruction::{Message, Operand, Pipe, Predicate, Stride, Token, Type, Wait};
use super::memory::STATELESS;
use super::opcodes::{Condition, Opcode, Unit, function};
use super::*;
use crate::builder::Builder;
use crate::evaluate::{read_word, write_word};
use crate::machine::Step;
use crate::machine::cases::{
    self, CONSTANTS_AT, Case, Flat, HIGH, PUSH_CONSTANTS_AT, TABLE_AT, drawing_shaders,
};
use thread::{SCRATCH_AT, Thread};

const GENERATIONS: [Generation; 7] = [
    Generation::Gfx9Small,
    Generation::Gfx9,
    Generation::Gfx11,
    Generation::Gfx12,
    Generation::Gfx12Half,
    Generation::Xe2,
    Generation::Xe3,
];
const LANES: u32 = 16;
/// Where the driver's words are when they don't fit in registers.
const WORDS_AT: u32 = 0x400;

/// The memory after the instructions for `shader` have run on `flat`, and the program.
fn run_as_thread(
    shader: &Shader,
    generation: Generation,
    mut flat: Flat,
) -> (Flat, Program<IntelInstruction>) {
    let options = IntelOptions {
        address_high: HIGH,
        ..IntelOptions::new(generation)
    };
    let Chosen {
        mut program,
        shape,
        constants,
        compiled,
    } = choose(shader, &options).unwrap();
    expand::expand(&mut program, shape);
    scoreboard::put_waits(&mut program, shape);
    flat.put_constants(&constants);
    let push_constants = flat.push_constants();
    let words: Vec<u32> = compiled
        .user_data
        .iter()
        .map(|data| match *data {
            UserData::Table(0) => TABLE_AT,
            UserData::PushConstants => PUSH_CONSTANTS_AT,
            UserData::PushConstant(index) => push_constants[index as usize],
            UserData::Constants => CONSTANTS_AT,
            other => panic!("a compute shader asks for {other:?}"),
        })
        .collect();
    let StageFacts::Compute(facts) = &compiled.stage else {
        panic!("a compute shader has a compute shader's facts");
    };
    assert_eq!(u32::from(compiled.lanes), LANES);
    if facts.is_in_memory {
        flat.fill(WORDS_AT, &words);
    }
    let mut thread = Thread::new(
        shape,
        &mut flat.0,
        HIGH,
        compiled.scratch_bytes,
        compiled.shared_bytes,
    );
    thread.give(0, &[0, 0, 1 << 24, 0, 0, SCRATCH_AT, 0, 0]);
    match facts.is_in_memory {
        true => thread.give(compiled.first_words, &[WORDS_AT, HIGH]),
        false => thread.give(compiled.first_words, &words),
    }
    if facts.has_thread_number {
        let bytes = words.len() * 4;
        let registers = bytes.div_ceil(generation.register_bytes().into());
        thread.give(compiled.first_words + registers as u16, &[0]);
    }
    thread.run(&program);
    (flat, program)
}

/// Has every generation's instructions run `case`, and gives back the programs.
fn agree(case: &Case) -> Vec<Program<IntelInstruction>> {
    let mut programs = Vec::new();
    for generation in GENERATIONS {
        case.agree(LANES, &generation, &mut |shader, flat| {
            let (flat, program) = run_as_thread(shader, generation, flat);
            compile(shader, &IntelOptions::new(generation)).unwrap();
            programs.push(program);
            flat
        });
    }
    programs
}

fn counts(
    program: &Program<IntelInstruction>,
    is_wanted: impl Fn(&IntelInstruction) -> bool,
) -> usize {
    program
        .blocks
        .iter()
        .flat_map(|block| &block.steps)
        .filter(|step| matches!(step, Step::Own(own) if is_wanted(own)))
        .count()
}

/// Whether it reads or writes the thread's scratch memory.
fn is_scratch(own: &IntelInstruction) -> bool {
    own.message
        .as_ref()
        .is_some_and(|message| match message.unit {
            Unit::Memory => message.extended_by.is_some(),
            Unit::Data1 => message.descriptor & 0xFF == STATELESS && !message.is_last,
            _ => false,
        })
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
fn a_branch_all_lanes_take_together_is_one_branch() {
    for program in agree(&cases::shared_branch()) {
        assert_eq!(counts(&program, |own| own.opcode == Opcode::If), 1);
    }
}

#[test]
fn subgroups_combine_and_share() {
    agree(&cases::subgroups());
}

#[test]
fn more_values_than_registers_are_stored_and_loaded() {
    for program in agree(&cases::many_values()) {
        let is_store = |own: &IntelInstruction| is_scratch(own) && own.is_effect();
        let is_load = |own: &IntelInstruction| is_scratch(own) && !own.is_effect();
        assert!(counts(&program, is_store) > 0);
        assert!(counts(&program, is_load) > 0);
    }
}

#[test]
fn many_shared_values_get_more_registers() {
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

/// A shape whose registers are all named by [`general`].
const fn plain_shape(lanes: u8) -> Shape {
    Shape {
        generation: Generation::Gfx9,
        lanes,
        shared: 16,
    }
}

/// The hardware's register `number`, and the ones after it for `lanes` words.
fn general(number: u16, lanes: u8) -> Register {
    const WORDS: u16 = 8;
    match number.checked_sub(plain_shape(8).shared) {
        Some(unit) => Register::fixed(VECTOR, unit, lanes / 8),
        None => Register::fixed(SCALAR, number * WORDS, lanes),
    }
}

fn row(number: u16, lanes: u8, kind: Type) -> Operand {
    Operand::at(general(number, lanes), 0, kind, Stride::every(1))
}

fn one(number: u16, element: u16, kind: Type) -> Operand {
    Operand::at(
        general(number, 8),
        element * kind.bytes(),
        kind,
        Stride::ONE,
    )
}

/// An instruction, and its bytes with its jumps' ways.
type Known = (IntelInstruction, [i32; 2], [u32; 4]);

fn known_moves_and_sums() -> Vec<Known> {
    let new = IntelInstruction::new;
    let whole = IntelInstruction::whole;
    let none = [0, 0];
    let f = Type::F32;
    let u = Type::U32;
    let clamped = IntelInstruction {
        is_clamped: true,
        ..new(Opcode::Mov, 8, row(124, 8, f), &[row(8, 8, f)])
    };
    let apart = Stride::of(1, 4, 0);
    vec![
        (
            whole(Opcode::Mov, 8, row(123, 8, u), &[row(1, 8, u)]),
            none,
            [0x0060_0001, 0x2F60_020C, 0x008D_0020, 0],
        ),
        (
            new(
                Opcode::Mov,
                8,
                row(124, 8, f),
                &[Operand::Bits(0x40C0_0000, f)],
            ),
            none,
            [0x0060_0001, 0x2F80_3EE8, 0x3800_0000, 0x40C0_0000],
        ),
        (clamped, none, [0x8060_0001, 0x2F80_3AE8, 0x008D_0100, 0]),
        (
            new(
                Opcode::Add,
                16,
                row(4, 16, f),
                &[one(1, 0, f), one(1, 4, f).negated()],
            ),
            none,
            [0x0080_0040, 0x2080_3AE8, 0x3A00_0020, 0x0000_4030],
        ),
        (
            whole(
                Opcode::Add,
                8,
                Operand::at(general(3, 8), 16, Type::U16, Stride::every(1)),
                &[row(3, 8, Type::U16), Operand::half(8)],
            ),
            none,
            [0x0060_0040, 0x2070_124C, 0x168D_0060, 0x0008_0008],
        ),
        (
            whole(
                Opcode::Add,
                16,
                row(6, 16, Type::U16),
                &[
                    Operand::at(general(1, 8), 8, Type::U16, apart),
                    Operand::Bits(0x1100_1010, Type::S4s),
                ],
            ),
            none,
            [0x0080_0040, 0x20C0_124C, 0x3628_0028, 0x1100_1010],
        ),
        (
            new(
                Opcode::Cmp,
                8,
                Operand::null(f),
                &[row(20, 8, f), Operand::Bits(0xBF80_0000, f)],
            )
            .comparing(Condition::Equal, Register::fixed(FLAG, 0, 1)),
            none,
            [0x0160_0010, 0x2000_3AE0, 0x3E8D_0280, 0xBF80_0000],
        ),
    ]
}

fn known_others() -> Vec<Known> {
    let new = IntelInstruction::new;
    let none = [0, 0];
    let f = Type::F32;
    let flag = |unit| Register::fixed(FLAG, unit, 1);
    let send = |descriptor, result: Option<u16>, first, second, (one, two)| {
        IntelInstruction::send(
            8,
            Message::new(Unit::Data1, descriptor),
            result.map(|number| general(number, 8)),
            general(first, one),
            Some(general(second, two)),
        )
    };
    vec![
        (
            new(
                Opcode::Mad,
                8,
                row(26, 8, f),
                &[row(22, 8, f), one(2, 4, f), row(5, 8, f)],
            ),
            none,
            [0x0060_015B, 0x1A1E_0000, 0x0021_61C8, 0x0147_2005],
        ),
        (
            new(
                Opcode::Mad,
                16,
                row(14, 16, f),
                &[row(12, 16, f), row(4, 16, f), row(4, 16, f)],
            ),
            none,
            [0x0080_015B, 0x0E1E_0000, 0x3900_C1C8, 0x0107_2008],
        ),
        (
            IntelInstruction::math(function::SQUARE_ROOT, 16, row(20, 16, f), row(18, 16, f)),
            none,
            [0x0480_0038, 0x2280_3AE8, 0x388D_0240, 0x008D_0000],
        ),
        (
            IntelInstruction::math(function::RECIPROCAL, 8, row(95, 8, f), row(94, 8, f)),
            none,
            [0x0160_0038, 0x2BE0_3AE8, 0x388D_0BC0, 0x008D_0000],
        ),
        (
            IntelInstruction::jump(Opcode::If, 8, 0, 0).with(Predicate::on(flag(0))),
            [0x20, 0x50],
            [0x0061_0022, 0x2000_0E20, 0x0000_0050, 0x0000_0020],
        ),
        (
            IntelInstruction::jump(Opcode::If, 8, 0, 0).with(Predicate::off(flag(0))),
            [0x10, 0x40],
            [0x0071_0022, 0x2000_0E20, 0x0000_0040, 0x0000_0010],
        ),
        (
            IntelInstruction::jump(Opcode::While, 16, 0, 0),
            [-16, 0],
            [0x0080_0027, 0x2000_0E20, 0x0800_0000, 0xFFFF_FFF0],
        ),
        (
            send(0x0003_5001, None, 34, 36, (16, 32)),
            none,
            [0x0C60_0033, 0x0002_4010, 0x0000_0444, 0x0403_5001],
        ),
        (
            send(0x0000_B201, Some(9), 2, 3, (8, 8)).with(Predicate::on(flag(2))),
            none,
            [0x0C61_0033, 0x0120_301A, 0x0000_0041, 0x0210_B201],
        ),
    ]
}

#[test]
fn words_are_those_the_hardware_takes() {
    for (own, [near, far], words) in known_moves_and_sums().into_iter().chain(known_others()) {
        let shape = plain_shape(own.lanes);
        let found = encode_one(&own, near, far, shape).unwrap();
        assert_eq!(found, words, "{own:?}: {found:x?} and not {words:x?}");
    }
}

#[test]
fn waits_are_written_as_the_hardware_reads_them() {
    let wait = |distance, pipe, token| Wait {
        distance,
        pipe,
        token,
    };
    let set = |number| Some((Token::Set, number));
    let written = |number| Some((Token::Written, number));
    let read = |number| Some((Token::Read, number));
    let known = [
        (Generation::Gfx12, false, wait(1, Pipe::None, None), 0x01),
        (
            Generation::Gfx12,
            false,
            wait(3, Pipe::None, written(5)),
            0xB5,
        ),
        (Generation::Gfx12, true, wait(4, Pipe::None, set(7)), 0xC7),
        (
            Generation::Gfx12,
            false,
            wait(0, Pipe::None, written(2)),
            0x22,
        ),
        (Generation::Gfx12, false, wait(0, Pipe::None, read(3)), 0x33),
        (Generation::Gfx12, true, wait(0, Pipe::None, set(4)), 0x44),
        (
            Generation::Gfx12Half,
            false,
            wait(2, Pipe::Float, None),
            0x12,
        ),
        (
            Generation::Gfx12Half,
            false,
            wait(3, Pipe::Integer, None),
            0x1B,
        ),
        (Generation::Gfx12Half, false, wait(4, Pipe::All, None), 0x0C),
        (Generation::Xe2, false, wait(5, Pipe::Long, None), 0x25),
        (Generation::Xe2, false, wait(6, Pipe::Math, None), 0x2E),
        (
            Generation::Xe2,
            true,
            wait(1, Pipe::Integer, set(11)),
            0x32B,
        ),
        (Generation::Xe2, true, wait(2, Pipe::Float, set(10)), 0x24A),
        (Generation::Xe2, true, wait(3, Pipe::All, set(9)), 0x169),
        (
            Generation::Xe2,
            false,
            wait(1, Pipe::All, written(17)),
            0x331,
        ),
        (
            Generation::Xe2,
            false,
            wait(2, Pipe::None, written(16)),
            0x150,
        ),
        (Generation::Xe2, false, wait(3, Pipe::None, read(15)), 0x26F),
        (
            Generation::Xe2,
            false,
            wait(0, Pipe::None, written(18)),
            0x92,
        ),
        (Generation::Xe2, false, wait(0, Pipe::None, read(19)), 0xB3),
        (Generation::Xe2, true, wait(0, Pipe::None, set(20)), 0xD4),
    ];
    for (generation, is_send, wait, code) in known {
        let found = wait_code(wait, is_send, generation);
        assert_eq!(found, code, "{wait:?} on {generation:?}");
    }
}

#[test]
fn drawing_shaders_hand_on_what_the_next_stage_takes() {
    let (vertex, fragment) = drawing_shaders();
    let is_last = |own: &IntelInstruction| own.message.as_ref().is_some_and(|one| one.is_last);
    for generation in GENERATIONS {
        let mut options = IntelOptions {
            attributes: &[0, 1],
            passed: &[0],
            ..IntelOptions::new(generation)
        };
        options.targets[0] = true;
        let chosen = choose(&vertex, &options).unwrap();
        let StageFacts::Vertex(facts) = &chosen.compiled.stage else {
            panic!("a vertex shader has a vertex shader's facts");
        };
        assert_eq!(facts.components, [0xF, 0xF]);
        assert!(!facts.is_pulled && !facts.has_point_size && !facts.has_vertex_number);
        assert_eq!((facts.first_passed, facts.slots), (2, 3));
        assert_eq!(counts(&chosen.program, is_last), 1, "{generation:?}");
        let chosen = choose(&fragment, &options).unwrap();
        let StageFacts::Fragment(facts) = &chosen.compiled.stage else {
            panic!("a fragment shader has a fragment shader's facts");
        };
        assert!(facts.gives_up && !facts.has_depth && !facts.has_effects);
        assert_eq!(facts.passed.len(), 1);
        assert_ne!(facts.ways, 0);
        assert_eq!(counts(&chosen.program, is_last), 1, "{generation:?}");
        for shader in [&vertex, &fragment] {
            let compiled = compile(shader, &options).unwrap();
            assert_eq!(compiled.code.len(), compiled.first_constant as usize);
            assert!(compiled.code.len().is_multiple_of(4));
        }
    }
}

#[test]
fn what_has_no_place_is_refused() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let word = read_word(&mut builder, 0);
    write_word(&mut builder, 0, word);
    let shader = builder.finish();
    let options = IntelOptions::new(Generation::Xe2);
    assert_eq!(compile(&shader, &options), Err(CompileError::NoLayout));
    let geometry = Shader::new(Stage::Geometry);
    assert!(matches!(
        compile(&geometry, &options),
        Err(CompileError::Unsupported(_))
    ));
}
