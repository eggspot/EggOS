//! Compares what the chosen instructions compute with what the shader means, on every
//! generation and with 64 and 128 lanes, and the encoder with words the hardware is known to
//! take.

mod wave;

use super::encode::encode_one;
use super::instruction::{
    Atomic, Compared, Condition, Function, Look, Memory, Opcode, Operand, Partner, Rounding,
    SHARED, Texel, Three, Two, Type, Voters, fence,
};
use super::*;
use crate::builder::Builder;
use crate::evaluate::{read_word, write_word};
use crate::ir::{Width, slot};
use crate::machine::cases::{self, CONSTANTS_AT, Case, Flat, HIGH, TABLE_AT, drawing_shaders};
use crate::machine::{Register, Step};
use wave::Wave;

const GENERATIONS: [Generation; 5] = [
    Generation::Adreno6,
    Generation::Adreno6Late,
    Generation::Adreno7,
    Generation::Adreno7Late,
    Generation::Adreno8,
];

/// The constants as the driver fills them.
fn constants_of(flat: &Flat, user_data: &[UserData]) -> Vec<u32> {
    let mut words = flat.push_constants();
    words.resize(PUSH_CONSTANT_WORDS.into(), 0);
    words.extend(user_data.iter().map(|data| match *data {
        UserData::Computed => 0xDEAD_BEEF,
        UserData::Literal(bits) => bits,
        UserData::Table {
            table: 0,
            is_high: false,
        } => TABLE_AT,
        UserData::Constants { is_high: false } => CONSTANTS_AT,
        UserData::Table { .. } | UserData::Constants { .. } => HIGH,
        other => panic!("a compute shader asks for {other:?}"),
    }));
    words
}

/// The memory after the instructions for `shader` have run on `flat`, and the program.
fn run_as_wave(
    shader: &Shader,
    options: &AdrenoOptions<'_>,
    mut flat: Flat,
) -> (Flat, Program<AdrenoInstruction>) {
    let Chosen {
        mut program,
        constants,
        compiled,
    } = choose(shader, options).unwrap();
    waits::put_waits(&mut program, options.generation);
    flat.put_constants(&constants);
    let words = constants_of(&flat, &compiled.user_data);
    let kind = (options.generation, usize::from(compiled.lanes));
    let (scratch, shared) = (compiled.scratch_bytes, compiled.shared_bytes);
    let mut wave = Wave::new((&mut flat.0, HIGH), kind, words, scratch, shared);
    for (one, first) in &compiled.preloaded {
        assert_eq!(*one, Preloaded::LocalPlace);
        wave.put_places(*first);
    }
    wave.run(&program);
    (flat, program)
}

/// Has the instructions of every generation run `case` with as many lanes as it can, and gives
/// back the programs.
fn agree(case: &Case) -> Vec<Program<AdrenoInstruction>> {
    let mut programs = Vec::new();
    for generation in GENERATIONS {
        for lanes in [NARROW_LANES, WIDE_LANES] {
            if lanes == WIDE_LANES && !generation.has_wide_waves() {
                continue;
            }
            let options = AdrenoOptions {
                lanes: Some(lanes),
                ..AdrenoOptions::new(generation)
            };
            case.agree(lanes.into(), &(generation, lanes), &mut |shader, flat| {
                let (flat, program) = run_as_wave(shader, &options, flat);
                let compiled = compile(shader, &options).unwrap();
                assert!((compiled.first_constant as usize).is_multiple_of(32));
                assert!(compiled.registers <= glue::words_for(lanes));
                programs.push(program);
                flat
            });
        }
    }
    programs
}

fn counts(program: &Program<AdrenoInstruction>, is_wanted: impl Fn(Opcode) -> bool) -> usize {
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
fn addresses_in_tables_are_loaded_once_before_the_lanes_start() {
    for program in agree(&cases::integer_arithmetic()) {
        assert_eq!(counts(&program, |one| one == Opcode::StartOnce), 1);
        assert_eq!(counts(&program, |one| one == Opcode::EndOnce), 1);
        assert!(counts(&program, |one| one == Opcode::StoreConstant) > 0);
    }
}

const fn words(at: u16, count: u8) -> Register {
    Register::fixed(VECTOR, at, count)
}

const fn own(at: u16) -> Operand {
    Operand::of(words(at, 1))
}

const fn several(at: u16, count: u8) -> Operand {
    Operand::of(words(at, count))
}

/// An instruction, how far it jumps, and its word.
type Known = (AdrenoInstruction, i64, u64);

fn waiting_for_far(mut own: AdrenoInstruction) -> AdrenoInstruction {
    own.waits.for_far = true;
    own
}

fn known_ways() -> Vec<Known> {
    let alone = |opcode| AdrenoInstruction::new(opcode, None, &[]);
    let jump = |opcode| AdrenoInstruction::jump(opcode, 0);
    let where_so = |is_inverted| {
        jump(Opcode::JumpWhere {
            voters: Voters::Each,
            is_inverted,
        })
    };
    let mut end_once = alone(Opcode::EndOnce);
    end_once.waits.for_slow = true;
    let all = fence::GLOBAL | fence::SHARED | fence::READS | fence::WRITES;
    vec![
        (alone(Opcode::Nothing(2)), 0, 0x0000_0200_0000_0000),
        (alone(Opcode::End), 0, 0x0300_0000_0000_0000),
        (where_so(false), 4, 0x0080_0000_0000_0004),
        (where_so(true), 3, 0x0090_0000_0000_0003),
        (jump(Opcode::StartOnce), 21, 0x0382_0000_0000_0015),
        (end_once, 0, 0x0402_1000_0000_0000),
        (jump(Opcode::LeaveOne), 20, 0x0282_0000_0000_0014),
        (alone(Opcode::Fence(all)), 0, 0xE0FA_0000_0000_0000),
        (alone(Opcode::DropCached), 0, 0xE2D2_0000_0000_0000),
        (
            waiting_for_far(alone(Opcode::MeetWorkgroup)),
            0,
            0xF042_0000_0000_0000,
        ),
    ]
}

fn known_arithmetic() -> Vec<Known> {
    let new = |opcode, result: Register, operands: &[Operand]| {
        AdrenoInstruction::new(opcode, Some(result), operands)
    };
    let word = |at| words(at, 1);
    let shared = |at, count| Register::fixed(SHARED, at, count);
    let to_half = Opcode::Convert {
        from: Type::S32,
        to: Type::S16,
        rounding: Rounding::ToZero,
    };
    let is_less = Opcode::Compare(Compared::Float, Condition::Less);
    let mut compared = new(
        is_less,
        word(4),
        &[own(4).absolute(), Operand::constant(64)],
    );
    compared.waits.rest = 3;
    let mut input = new(Opcode::Interpolate, word(2), &[several(0, 2)]);
    input.waits.rest = 1;
    input.is_last_input = true;
    let change = |is_fine| Opcode::Change {
        is_vertical: false,
        is_fine,
    };
    let sum = [
        Operand::constant(48).negated(),
        own(4),
        Operand::constant(49),
    ];
    let upper = [Operand::constant(51), own(5), own(8)];
    let field = [
        Operand::word(10),
        Operand::of(shared(1, 1)),
        Operand::word(4095),
    ];
    let named = new(Opcode::Shuffle(Partner::Named), word(7), &[own(0), own(2)]);
    let turned = [own(9), own(6).negated()];
    let given = [
        (
            new(to_half, word(0), &[own(0)]).halved(),
            0x2015_0000_0000_0000,
        ),
        (
            new(Opcode::SetIndex, instruction::INDEX, &[own(0).half()]),
            0x2011_00F4_0000_0000,
        ),
        (
            new(Opcode::RunningLanes, shared(0, 4), &[]),
            0x260C_C3C0_0000_0000,
        ),
        (compared, 0x40B8_0804_1040_8004),
        (input, 0x4730_8802_0000_2000),
        (
            new(Opcode::Two(Two::ReverseBits), word(9), &[own(9)]),
            0x4670_0009_0000_0009,
        ),
        (
            new(Opcode::Two(Two::ShiftLeft), word(9), &turned),
            0x46D0_0009_4006_0009,
        ),
        (
            new(Opcode::Three(Three::MultiplyAdd), word(5), &sum),
            0x6382_0005_1031_5030,
        ),
        (
            new(Opcode::Three(Three::AddUpperProduct), word(8), &upper),
            0x6182_8008_0008_1033,
        ),
        (
            new(Opcode::Three(Three::ShiftRightAnd), shared(3, 1), &field),
            0x6460_84C3_1FFF_300A,
        ),
        (
            new(Opcode::Math(Function::Reciprocal), word(10), &[own(3)]),
            0x8010_000A_0000_0003,
        ),
        (
            new(change(false), word(2), &[own(0)]),
            0xA380_1102_0000_0001,
        ),
        (new(change(true), word(5), &[own(0)]), 0xA600_1105_0000_0001),
        (waiting_for_far(named), 0xB7E0_3107_0000_0401),
    ];
    given
        .into_iter()
        .map(|(own, word)| (own, 0, word))
        .collect()
}

fn known_messages() -> Vec<Known> {
    const IS_TYPED: u64 = 1 << 11;
    let new = |opcode, result: Register, operands: &[Operand]| {
        AdrenoInstruction::new(opcode, Some(result), operands)
    };
    let effect = |opcode, operands: &[Operand]| AdrenoInstruction::new(opcode, None, operands);
    let load = |memory| Opcode::Load(memory, Type::U32);
    let store = |memory, kind| Opcode::Store(memory, kind);
    let change = |memory, atomic| Opcode::Atomic(memory, atomic, Type::U32);
    let texel = |axes, components| Texel {
        kind: Type::U32,
        axes,
        components,
        is_divergent: true,
    };
    let most = new(
        change(Memory::Shared, Atomic::Most),
        words(3, 1),
        &[own(2), own(3)],
    );
    let written = [own(7), own(9), several(10, 4)];
    let added = [own(6), several(2, 2), several(4, 2)];
    let given = [
        (
            new(load(Memory::Global), words(6, 1), &[several(6, 2)]).at(7),
            0xC006_0006_0181_800F,
        ),
        (
            new(load(Memory::Global), words(3, 1), &[several(3, 2)]).at(308),
            0xC006_0003_0180_C269,
        ),
        (
            effect(
                store(Memory::Global, Type::S32),
                &[several(2, 2), several(33, 3)],
            )
            .at(305),
            0xC0CA_0531_0380_0242,
        ),
        (
            effect(store(Memory::Shared, Type::U32), &[own(2), own(4)]),
            0xC106_0500_0180_0008,
        ),
        (
            new(load(Memory::Shared), words(1, 1), &[own(1)]),
            0xC046_0001_0180_4001,
        ),
        (
            new(load(Memory::Scratch), words(24, 3), &[own(8)]),
            0xC086_0018_0382_0001,
        ),
        (
            effect(store(Memory::Scratch, Type::U32), &[own(45), own(21)]).at(256),
            0xC146_5B00_0180_022A,
        ),
        (
            effect(Opcode::StoreConstant, &[several(0, 3)]).at(32),
            0xC706_0020_0380_0000,
        ),
        (waiting_for_far(most), 0xD5C6_0003_0300_8001),
        (
            new(
                change(Memory::Global, Atomic::Add),
                words(2, 1),
                &[several(0, 2), own(2)],
            ),
            0xC416_0002_0200_0001,
        ),
        (
            new(
                change(Memory::Global, Atomic::ExchangeIf),
                words(2, 1),
                &[several(0, 2), several(2, 2)],
            ),
            0xC556_0002_0200_0001,
        ),
        (
            new(
                Opcode::ReadTexel(texel(1, 4)),
                words(10, 4),
                &[own(6), own(10)],
            ),
            0xC026_0C0A_0A61_B180 | IS_TYPED,
        ),
        (
            waiting_for_far(effect(Opcode::WriteTexel(texel(1, 4)), &written)),
            0xD026_0E0A_0967_7180 | IS_TYPED,
        ),
        (
            waiting_for_far(effect(
                Opcode::ChangeTexel(Atomic::Add, texel(2, 1)),
                &added,
            )),
            0xD036_0C04_0264_0B80,
        ),
        (
            new(Opcode::LaneNumber, words(1, 1), &[]),
            0xC026_0001_00C9_8000,
        ),
    ];
    given
        .into_iter()
        .map(|(own, word)| (own, 0, word))
        .collect()
}

#[test]
fn words_are_those_the_hardware_takes() {
    for (own, distance, known) in known_ways()
        .into_iter()
        .chain(known_arithmetic())
        .chain(known_messages())
    {
        let found = encode_one(&own, distance)[0];
        assert_eq!(found, known, "{own:?}: {found:x} and not {known:x}");
    }
}

#[test]
fn a_fine_change_is_two_instructions() {
    let change = Opcode::Change {
        is_vertical: false,
        is_fine: true,
    };
    let fine = AdrenoInstruction::new(change, Some(words(5, 1)), &[own(0)]);
    assert_eq!(
        encode_one(&fine, 0),
        [0xA600_1105_0000_0001, 0xA620_1105_0000_0001]
    );
}

#[test]
fn what_ends_when_it_likes_is_waited_for() {
    let sum = |to, from| {
        let operands = [own(from), own(from)];
        AdrenoInstruction::new(Opcode::Two(Two::Add), Some(words(to, 1)), &operands)
    };
    let load = Opcode::Load(Memory::Global, Type::U32);
    let part = Opcode::Math(Function::Reciprocal);
    let mut program = Program::new();
    let steps = [
        AdrenoInstruction::new(load, Some(words(2, 1)), &[several(0, 2)]),
        sum(3, 2),
        sum(4, 3),
        AdrenoInstruction::new(part, Some(words(5, 1)), &[own(4)]),
        sum(6, 5),
        AdrenoInstruction::new(Opcode::End, None, &[own(6)]),
    ];
    for step in steps {
        program.push(Step::Own(step));
    }
    waits::put_waits(&mut program, Generation::Adreno7);
    let found: Vec<&AdrenoInstruction> = program.blocks[0]
        .steps
        .iter()
        .map(|step| match step {
            Step::Own(own) => own,
            Step::Moves(_) => panic!("moves are left"),
        })
        .collect();
    let of = |to: u16| {
        let result = Some(words(to, 1));
        let own = found.iter().find(|own| own.result == result);
        own.expect("every instruction is kept").waits
    };
    assert!(of(3).for_far && !of(3).for_slow);
    assert_eq!(of(3).rest, 2, "a sum takes its time: {found:?}");
    assert!(of(6).for_slow && !of(6).for_far);
}

#[test]
fn drawing_shaders_hand_on_what_the_next_stage_takes() {
    const ALL: u8 = 0xF;
    let (vertex, fragment) = drawing_shaders();
    for generation in GENERATIONS {
        let mut options = AdrenoOptions {
            attributes: &[0, 1],
            ..AdrenoOptions::new(generation)
        };
        options.targets[0] = true;
        let compiled = compile(&vertex, &options).unwrap();
        let attribute = |place| Preloaded::Attribute {
            place,
            components: 4,
        };
        let taken = [(attribute(0), 0), (attribute(1), 4)];
        assert_eq!(compiled.preloaded, taken, "{generation:?}");
        assert_eq!(compiled.lanes, NARROW_LANES);
        assert_eq!(compiled.stage, StageFacts::Vertex);
        let output = |slot, register| Output {
            slot,
            register,
            components: ALL,
        };
        assert_eq!(compiled.outputs, [output(0, 0), output(slot::POSITION, 4)]);
        let compiled = compile(&fragment, &options).unwrap();
        let StageFacts::Fragment(facts) = compiled.stage else {
            panic!("a fragment shader has a fragment shader's facts");
        };
        assert!(facts.gives_up && facts.needs_quads && !facts.has_effects);
        assert_eq!(compiled.lanes == WIDE_LANES, generation.has_wide_waves());
        let weights = Preloaded::Weights {
            is_linear: false,
            place: 0,
        };
        assert_eq!(compiled.preloaded, [(weights, 0)]);
        assert_eq!(compiled.inputs.len(), 4);
        assert!(compiled.inputs.iter().all(|input| !input.is_flat));
        assert_eq!(compiled.outputs, [output(0, 0)]);
    }
}

#[test]
fn a_colour_without_a_target_is_left_out() {
    let (_, fragment) = drawing_shaders();
    let options = AdrenoOptions::new(Generation::Adreno7);
    let compiled = compile(&fragment, &options).unwrap();
    assert!(compiled.outputs.is_empty());
    let StageFacts::Fragment(facts) = compiled.stage else {
        panic!("a fragment shader has a fragment shader's facts");
    };
    assert!(facts.gives_up);
}

#[test]
fn what_looks_across_a_quad_is_known() {
    use crate::ir::{
        BindingClass, Dimension, Few, ImageShape, Level, Number, Resource, Sample, SampleKind,
    };
    let resource = |class, offset| Resource::Table {
        class,
        table: 0,
        offset,
        divergent: false,
    };
    let mut builder = Builder::new(Shader::new(Stage::Fragment));
    let place = builder.integer(0);
    let sample = |level| Sample {
        kind: SampleKind::Filter,
        image: resource(BindingClass::Sampled, place),
        sampler: Some(resource(BindingClass::Sampler, place)),
        shape: ImageShape {
            dimension: Dimension::Two,
            arrayed: false,
            multisampled: false,
        },
        number: Number::Float,
        coordinates: Few::new(&[place, place]),
        level,
        compare: None,
        offset: Few::EMPTY,
        sample: None,
        least_level: None,
        residency: false,
    };
    assert!(images::looks_across(&sample(Level::Implicit)));
    assert!(images::looks_across(&sample(Level::Bias(place))));
    assert!(!images::looks_across(&sample(Level::Explicit(place))));
    for (level, look) in [
        (Level::Implicit, Look::Filter),
        (Level::Explicit(place), Look::Level),
    ] {
        let mut shader = Shader::new(Stage::Fragment);
        shader.outputs = vec![crate::ir::Varying::float(0, 0xF)];
        let mut builder = Builder::new(shader);
        let place = builder.float(0.25, Width::W32);
        let table = builder.integer(0);
        let mut asked = sample(level);
        asked.image = resource(BindingClass::Sampled, table);
        asked.sampler = Some(resource(BindingClass::Sampler, table));
        asked.coordinates = Few::new(&[place, place]);
        if let Level::Explicit(_) = level {
            asked.level = Level::Explicit(place);
        }
        let colour = builder.several(Kind::Sample(Box::new(asked)), Width::W32, 4);
        builder.effect(Kind::WriteOutput {
            slot: 0,
            component: 0,
            index: None,
            vertex: None,
            values: Few::new(&colour),
        });
        let mut options = AdrenoOptions::new(Generation::Adreno7);
        options.targets[0] = true;
        let chosen = choose(&builder.finish(), &options).unwrap();
        let is_asked = |one: Opcode| matches!(one, Opcode::Sample(texture) if texture.look == look);
        assert_eq!(counts(&chosen.program, is_asked), 1, "{level:?}");
        assert!(chosen.compiled.has_preamble, "the table is read once");
    }
}

#[test]
fn what_has_no_place_is_refused() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let word = read_word(&mut builder, 0);
    write_word(&mut builder, 0, word);
    let shader = builder.finish();
    let options = AdrenoOptions::new(Generation::Adreno7);
    assert_eq!(compile(&shader, &options), Err(CompileError::NoLayout));
    let few = AdrenoOptions {
        lanes: Some(32),
        ..options
    };
    let refused = |shader: &Shader, options: &AdrenoOptions<'_>| {
        matches!(compile(shader, options), Err(CompileError::Unsupported(_)))
    };
    assert!(refused(&shader, &few));
    assert!(refused(&Shader::new(Stage::Geometry), &options));
}
