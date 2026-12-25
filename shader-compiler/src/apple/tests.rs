//! Compares what the chosen instructions compute with what the shader means, and the encoder
//! with bytes the hardware is known to take.

mod group;

use super::encode::encode_one;
use super::instruction::{
    Atomic, BitFunction, Combination, Conversion, Field, Function, Level, Look, NAMED, NESTING,
    Operand, Part, Question, Relation, SAMPLE_BIT, SHUFFLED_LANE, Shape, Spot, Sum, Texture, fence,
    small_float, table, written,
};
use super::*;
use crate::attributes::{AttributeFormat, AttributeKind, AttributeLayout};
use crate::builder::Builder;
use crate::evaluate::{read_word, write_word};
use crate::ir::{Few, InputPlace, Interpolation, Varying, Width};
use crate::machine::Register;
use crate::machine::cases::{
    self, CONSTANTS_AT, Case, Flat, HIGH, PUSH_CONSTANTS_AT, TABLE_AT, drawing_shaders,
};
use group::Group;

const GENERATIONS: [Generation; 3] = [Generation::G13, Generation::G13Large, Generation::G14];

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
fn run_as_group(
    shader: &Shader,
    options: &AppleOptions<'_>,
    mut flat: Flat,
) -> (Flat, Program<AppleInstruction>) {
    let Chosen {
        mut program,
        constants,
        compiled,
    } = choose(shader, options).unwrap();
    waits::put_waits(&mut program);
    flow::drop_short_jumps(&mut program);
    flat.put_constants(&constants);
    let words = uniforms_of(&flat, &compiled.user_data);
    let (scratch, shared) = (compiled.scratch_bytes, compiled.shared_bytes);
    let mut group = Group::new((&mut flat.0, HIGH), words, scratch, shared);
    group.run(&program);
    (flat, program)
}

/// Has the instructions run `case`, and gives back the programs.
fn agree(case: &Case) -> Vec<Program<AppleInstruction>> {
    let mut programs = Vec::new();
    for generation in GENERATIONS {
        let options = AppleOptions::new(generation);
        case.agree(LANES.into(), &generation, &mut |shader, flat| {
            let (flat, program) = run_as_group(shader, &options, flat);
            let compiled = compile(shader, &options).unwrap();
            assert!((compiled.first_constant as usize).is_multiple_of(128));
            programs.push(program);
            flat
        });
    }
    programs
}

fn counts(program: &Program<AppleInstruction>, is_wanted: impl Fn(Opcode) -> bool) -> usize {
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
        let stores = counts(&program, |one| matches!(one, Opcode::StoreStack(_)));
        let loads = counts(&program, |one| matches!(one, Opcode::LoadStack(_)));
        let takes = counts(&program, |one| one == Opcode::TakeStack);
        assert_eq!(stores > 0, loads > 0);
        assert_eq!(takes, usize::from(stores > 0));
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
fn small_floats_are_eight_bits() {
    let known = [
        (0.0, 0x00),
        (-0.0, 0x80),
        (1.0 / 64.0, 0x01),
        (0.234_375, 0x0F),
        (0.25, 0x10),
        (1.0, 0x30),
        (2.0, 0x40),
        (31.0, 0x7F),
        (-1.0, 0xB0),
    ];
    for (float, bits) in known {
        assert_eq!(small_float(f32::to_bits(float)), Some(bits), "{float}");
    }
    for float in [0.1, 32.0, 1.0 / 128.0, 3.07, f32::NAN, f32::INFINITY] {
        assert_eq!(small_float(float.to_bits()), None, "{float}");
    }
}

/// The registers from the one with the hardware's number `first` on.
fn several(first: u16, count: u8) -> Register {
    Register::fixed(VECTOR, first - 2, count)
}

fn r(number: u16) -> Operand {
    Operand::of(several(number, 1))
}

fn d(number: u16) -> Operand {
    Operand::of(several(number, 2))
}

fn low(number: u16) -> Operand {
    r(number).part(Part::Low)
}

fn high(number: u16) -> Operand {
    r(number).part(Part::High)
}

/// The register after the first, by the half that has a name.
fn second_register() -> Operand {
    Operand::of(SAMPLE_BIT)
}

/// An instruction, how far it jumps, and its bytes as they are printed.
type Known = (AppleInstruction, i64, &'static str);

fn new(opcode: Opcode, to: Register, operands: &[Operand]) -> AppleInstruction {
    AppleInstruction::new(opcode, Some(to), operands)
}

fn effect(opcode: Opcode, operands: &[Operand]) -> AppleInstruction {
    AppleInstruction::new(opcode, None, operands)
}

fn to(number: u16) -> Register {
    several(number, 1)
}

fn known_floats() -> Vec<Known> {
    let sum = Opcode::Sum;
    let minus_zero = Operand::MINUS_ZERO;
    let choose = Opcode::Choose;
    vec![
        (
            new(Opcode::Function(Function::Reciprocal), to(2), &[high(2)]).halved(),
            0,
            "0a084580",
        ),
        (
            new(sum(Sum::Add), to(7), &[r(5).negated(), minus_zero]),
            0,
            "2a9d4a0a0002",
        ),
        (
            new(sum(Sum::Add), to(11), &[r(8), minus_zero]).clamped(),
            0,
            "6aad50020002",
        ),
        (
            new(sum(Sum::Multiply), to(4), &[r(11), r(9)]),
            0,
            "1a9156222500",
        ),
        (
            new(sum(Sum::Multiply), to(2), &[low(2), high(2)]).halved(),
            0,
            "168844500400",
        ),
        (
            new(
                sum(Sum::MultiplyAdd),
                to(4),
                &[r(3), Operand::uniform(8), Operand::uniform(6)],
            ),
            0,
            "3a914602198c0100",
        ),
        (
            new(
                sum(Sum::MultiplyAdd),
                to(2),
                &[low(5).negated(), high(3), low(2)],
            )
            .halved(),
            0,
            "36084a740444",
        ),
        (
            new(
                choose(Relation::FloatLeast),
                to(6),
                &[r(6), r(7), r(6), r(7)],
            ),
            0,
            "02194ce2244ce064",
        ),
        (
            new(Opcode::Convert(Conversion::ToUnsigned), to(2), &[r(2)]),
            0,
            "3e8908402400",
        ),
        (
            new(Opcode::Convert(Conversion::FromUnsigned), to(3), &[r(2)]),
            0,
            "3e8d0a442400",
        ),
    ]
}

fn known_integers() -> Vec<Known> {
    let s = |operand: Operand| operand.signed(true);
    let one = Operand::word(1);
    let zero = Operand::ZERO;
    let extract = |count| Opcode::Field(Field::Extract(count));
    let choose = Opcode::Choose;
    vec![
        (
            new(Opcode::Add(0), to(6), &[s(r(7)), s(r(6))]),
            0,
            "0e194ec664000000",
        ),
        (
            new(Opcode::Add(4), to(10), &[s(r(10)), s(r(8))]),
            0,
            "0e29540665002000",
        ),
        (
            new(Opcode::Add(0), several(6, 2), &[d(6), d(10)]),
            0,
            "0e1b4c4335000000",
        ),
        (
            new(Opcode::Add(0), to(12), &[s(r(6)), one]),
            0,
            "0e314c1600000000",
        ),
        (
            new(Opcode::Add(0), to(2), &[s(r(2)), s(Operand::uniform(65))]),
            0,
            "0e09442658020000",
        ),
        (
            new(
                Opcode::MultiplyAdd(0),
                to(2),
                &[s(r(4)), s(Operand::uniform(72)), s(r(2))],
            ),
            0,
            "1e09480659440602",
        ),
        (
            new(Opcode::MultiplyAdd(0), to(3), &[s(r(3)), s(r(3)), zero]),
            0,
            "1e0d466664000000",
        ),
        (
            new(
                Opcode::Field(Field::Insert),
                to(4),
                &[zero, r(2), Operand::word(7)],
            ),
            0,
            "2e11004024070000",
        ),
        (
            new(extract(0), to(6), &[zero, r(4), Operand::word(2)]),
            0,
            "2e99008024020000",
        ),
        (
            new(extract(1), to(4), &[zero, r(4), Operand::word(9)]),
            0,
            "2e91008064090000",
        ),
        (
            new(choose(Relation::Above), to(6), &[r(7), one, r(7), one]),
            0,
            "12194e12004e1050",
        ),
        (
            new(choose(Relation::Equal), to(6), &[r(4), zero, r(6), zero]),
            0,
            "12194802004c0010",
        ),
        (
            new(
                choose(Relation::Above),
                to(13),
                &[r(10), r(12), r(10), r(12)],
            ),
            0,
            "1235548225548045",
        ),
        (
            new(Opcode::Bits(BitFunction::Highest), to(10), &[r(10)]),
            0,
            "3e29540e0000",
        ),
        (
            new(Opcode::Interleave, to(2), &[low(2), high(2)]),
            0,
            "3e0944500400",
        ),
        (
            new(Opcode::Logic(table::AND), to(2), &[r(2), r(3)]),
            0,
            "7e094462a400",
        ),
        (
            new(Opcode::Logic(table::FIRST), to(6), &[r(4), zero]),
            0,
            "7e19480a8000",
        ),
        (
            new(
                Opcode::Logic(table::FIRST),
                to(2),
                &[Operand::uniform(54), zero],
            ),
            0,
            "7e09ac098004",
        ),
        (
            new(Opcode::Logic(table::AND), to(8), &[r(8), Operand::word(31)]),
            0,
            "7e2150f28100",
        ),
        (
            new(Opcode::MoveImmediate, to(4), &[]).with(u32::MAX),
            0,
            "6211ffffffff",
        ),
    ]
}

fn known_ways() -> Vec<Known> {
    let zero = Operand::ZERO;
    let equal = Question::is(Relation::Equal);
    let jump = |opcode| AppleInstruction::jump(opcode, 0);
    let is_not_zero = equal.inverted();
    let combine = Opcode::Combine {
        combination: Combination::Add,
        is_quad: false,
        is_before: true,
    };
    let shuffle = Opcode::Shuffle {
        is_quad: false,
        is_apart: false,
    };
    let half = Operand::uniform(12).part(Part::Low);
    vec![
        (
            effect(Opcode::If(equal), &[r(6), Operand::word(1)]),
            0,
            "52084c120000",
        ),
        (
            effect(Opcode::If(Question::is(Relation::Below)), &[r(6), r(4)]),
            0,
            "52284c822400",
        ),
        (
            effect(Opcode::If(is_not_zero), &[Operand::of(SHUFFLED_LANE), zero]),
            0,
            "520941000000",
        ),
        (
            effect(
                Opcode::If(Question::is(Relation::FloatLess)),
                &[low(2), half],
            ),
            0,
            "422844801100",
        ),
        (effect(Opcode::Else, &[]), 0, "420a00000000"),
        (effect(Opcode::Pop(1), &[]), 0, "520e00000000"),
        (new(Opcode::SetNesting(0), NESTING, &[]), 0, "62000000"),
        (jump(Opcode::JumpWhenAny), -634, "00c086fdffff"),
        (jump(Opcode::JumpWhenNone), 284, "20c01c010000"),
        (effect(Opcode::Wait(1), &[]), 0, "3801"),
        (effect(Opcode::Stop, &[]), 0, "8800"),
        (effect(Opcode::MeetWorkgroup, &[]), 0, "6800"),
        (effect(Opcode::Fence(fence::MEMORY), &[]), 0, "f596"),
        (effect(Opcode::Fence(fence::IMAGES[0]), &[]), 0, "f5aa"),
        (effect(Opcode::Fence(fence::TO_TEXTURES), &[]), 0, "f540"),
        (effect(Opcode::WaitForPixels(12), &[]), 0, "480c0000"),
        (
            effect(Opcode::TakeStack, &[]).with(56),
            0,
            "b500810523800000",
        ),
        (
            new(
                Opcode::Ballot(is_not_zero),
                to(6),
                &[Operand::word(1), zero],
            ),
            0,
            "3219010000800100",
        ),
        (
            new(Opcode::Ballot(equal), to(54), &[r(17), r(21)]),
            0,
            "325962a226100100",
        ),
        (new(combine, to(7), &[r(6)]), 0, "6f9d4c620080"),
        (
            new(shuffle, to(6), &[r(6), Operand::of(SHUFFLED_LANE)]),
            0,
            "6f194c160400",
        ),
        (new(Opcode::Special(48), to(3), &[]), 0, "720d3000"),
    ]
}

fn known_accesses() -> Vec<Known> {
    const WORDS: MemoryFormat = MemoryFormat::Whole32;
    let zero = Operand::ZERO;
    let pair = Operand::uniform_pair;
    let in_second_slot = |own: AppleInstruction| AppleInstruction { slot: 1, ..own };
    let load = |by| Opcode::Load(WORDS, by);
    let store = |by| Opcode::Store(WORDS, by);
    let shared = Opcode::AtomicShared;
    vec![
        (
            new(load(0), several(8, 2), &[d(8), zero]),
            0,
            "0541000510c03200",
        ),
        (
            in_second_slot(new(load(0), to(12), &[d(10), r(7)])),
            0,
            "0561e44610c01200",
        ),
        (
            new(load(0), several(6, 2), &[pair(54), r(6)]),
            0,
            "0531cc0e60c03200",
        ),
        (
            effect(store(0), &[r(6), d(8), Operand::word(4)]),
            0,
            "4531400510c01200",
        ),
        (
            effect(store(2), &[Operand::of(several(8, 4)), pair(0), r(4)]),
            0,
            "4541800e00c8f200",
        ),
        (
            new(
                Opcode::Atomic(Atomic::Add),
                to(6),
                &[r(6), pair(22), Operand::word(2)],
            ),
            0,
            "15302c8d20d00c00",
        ),
        (
            new(shared(Atomic::Xor), to(4), &[r(4), zero]),
            0,
            "1991800a548000000800",
        ),
        (
            new(shared(Atomic::ExchangeIf), to(6), &[d(6), zero]),
            0,
            "19998003548000000c00",
        ),
        (
            new(Opcode::LoadShared(WORDS), several(4, 2), &[zero]),
            0,
            "6991800234000000",
        ),
        (
            new(Opcode::LoadShared(WORDS), to(2), &[Operand::of(NESTING)]),
            0,
            "6989000214000000",
        ),
        (
            effect(
                Opcode::StoreShared(WORDS),
                &[Operand::of(several(4, 3)), zero],
            ),
            0,
            "2991800274000000",
        ),
        (
            new(Opcode::LoadStack(WORDS), to(6), &[Operand::word(40)]),
            0,
            "3532800502c01200",
        ),
        (
            effect(Opcode::StoreStack(WORDS), &[r(10), Operand::word(20)]),
            0,
            "b552400501c01200",
        ),
    ]
}

fn known_stages() -> Vec<Known> {
    let zero = Operand::ZERO;
    let all = Operand::word(0xFF);
    let heap = Operand::uniform_pair(54);
    let input = |spot, is_perspective| Opcode::Interpolate {
        spot,
        is_perspective,
    };
    let sampler = Operand::of(SHUFFLED_LANE);
    let texture = |look, level| {
        Opcode::Sample(Texture {
            look,
            shape: Shape::Two,
            level,
            is_compared: false,
            has_offset: false,
        })
    };
    let bytes = Opcode::StoreTile {
        format: MemoryFormat::Unorm8,
        mask: 0xF,
    };
    vec![
        (
            new(input(Spot::Centre, false), to(6), &[zero]).at(1),
            0,
            "2199014000000000",
        ),
        (
            new(input(Spot::Sample, true), several(4, 2), &[low(3)]).at(1),
            0,
            "6191018006000300",
        ),
        (
            new(Opcode::Coefficients, several(4, 3), &[]).at(2),
            0,
            "a191024000000000",
        ),
        (
            effect(Opcode::HandOn { is_last: false }, &[r(11)]).at(3),
            0,
            "112c8380",
        ),
        (effect(Opcode::TestSamples, &[all, zero]), 0, "c17f8003"),
        (
            effect(Opcode::WriteDepth(written::DEPTH), &[all, r(2)]),
            0,
            "417f0423",
        ),
        (
            effect(bytes, &[d(4).part(Part::Low), all]),
            0,
            "09100004f0fc0003",
        ),
        (
            new(
                texture(Look::Gather(1), Level::Computed),
                several(8, 4),
                &[r(2), zero, heap, second_register(), sampler],
            ),
            0,
            "31a10400c2620f411b008001",
        ),
        (
            new(
                texture(Look::Filter, Level::BiasedFromLeast),
                to(8),
                &[r(2), Operand::uniform(67), heap, second_register(), sampler],
            ),
            0,
            "31a10406c26291411b200000",
        ),
        (
            effect(
                Opcode::WriteTexel(Shape::Two),
                &[Operand::of(several(8, 4)), r(6), heap, second_register()],
            ),
            0,
            "f1a18c80c24a1b00",
        ),
    ]
}

#[test]
fn bytes_are_those_the_hardware_takes() {
    for (own, distance, known) in known_floats()
        .into_iter()
        .chain(known_integers())
        .chain(known_ways())
        .chain(known_accesses())
        .chain(known_stages())
    {
        let found = encode_one(&own, distance, Generation::G13).bytes();
        let found: String = found.iter().map(|byte| format!("{byte:02x}")).collect();
        let found = found.trim_end_matches('0');
        assert_eq!(found, known.trim_end_matches('0'), "{own:?}");
    }
}

#[test]
fn the_large_ones_reach_the_far_caches() {
    let atomic = Opcode::Atomic(Atomic::Add);
    let operands = [r(6), Operand::uniform_pair(22), Operand::word(2)];
    let own = new(atomic, to(6), &operands);
    let [near, far] = [Generation::G13, Generation::G13Large]
        .map(|generation| encode_one(&own, 0, generation).bytes());
    assert_eq!(near[5] | 0x20, far[5]);
    assert_ne!(near, far);
}

fn drawing_options(generation: Generation) -> AppleOptions<'static> {
    const FOUR_FLOATS: AttributeFormat = AttributeFormat {
        kind: AttributeKind::Float,
        layout: AttributeLayout::ThirtyTwo,
        components: 4,
        is_reversed: false,
    };
    const fn attribute(slot: Slot, offset: u32) -> Attribute {
        Attribute {
            slot,
            format: FOUR_FLOATS,
            buffer: 0,
            offset,
            stride: 32,
            instances: None,
        }
    }
    const ATTRIBUTES: &[Attribute] = &[attribute(0, 0), attribute(1, 16)];
    const COLOUR: Linked = Linked {
        slot: 0,
        interpolation: Interpolation::Smooth,
        components: 4,
    };
    let mut options = AppleOptions {
        attributes: ATTRIBUTES,
        varyings: &[COLOUR],
        ..AppleOptions::new(generation)
    };
    options.targets[0] = Some(TARGET);
    options
}

const TARGET: Target = Target {
    format: MemoryFormat::Unorm8,
    numbers: TargetNumbers::Normalised {
        is_signed: false,
        bits: 8,
    },
    components: 4,
    offset: 0,
    mask: 0xF,
    blend: None,
    logic: None,
};

const fn is_tile_store(one: Opcode) -> bool {
    matches!(one, Opcode::StoreTile { .. })
}

const fn is_tile_load(one: Opcode) -> bool {
    matches!(one, Opcode::LoadTile { .. })
}

const fn is_test(one: Opcode) -> bool {
    matches!(one, Opcode::TestSamples | Opcode::WriteDepth(_))
}

#[test]
fn a_vertex_fetches_its_attributes_and_hands_on_each_word() {
    let (vertex, _) = drawing_shaders();
    for generation in GENERATIONS {
        let options = drawing_options(generation);
        let Chosen {
            program, compiled, ..
        } = choose(&vertex, &options).unwrap();
        let loads = counts(&program, |one| {
            matches!(one, Opcode::Load(MemoryFormat::Whole32, _))
        });
        assert_eq!(loads, 2, "one for each attribute");
        let handed = counts(&program, |one| matches!(one, Opcode::HandOn { .. }));
        assert_eq!(handed, 8);
        let last = counts(&program, |one| one == Opcode::HandOn { is_last: true });
        assert_eq!(last, 1);
        assert_eq!(compiled.handed.len(), 1);
        assert_eq!(compiled.handed[0].first, 4);
        let StageFacts::Vertex(facts) = compiled.stage else {
            panic!("a vertex shader has a vertex shader's facts");
        };
        assert_eq!(facts.words, 8);
        assert!(!facts.has_point_size && !facts.has_layer);
        for data in [
            UserData::LastElement(0),
            UserData::LastElement(1),
            UserData::VertexBuffer {
                buffer: 0,
                is_high: true,
            },
        ] {
            assert!(compiled.user_data.contains(&data), "{data:?}");
        }
        compile(&vertex, &options).unwrap();
    }
}

#[test]
fn a_fragment_tests_its_samples_once_and_writes_its_colour() {
    let (_, fragment) = drawing_shaders();
    for generation in GENERATIONS {
        let options = drawing_options(generation);
        let Chosen {
            program, compiled, ..
        } = choose(&fragment, &options).unwrap();
        assert_eq!(counts(&program, is_test), 2, "one gives up, one tests");
        assert_eq!(counts(&program, is_tile_store), 1);
        assert_eq!(counts(&program, is_tile_load), 0);
        let inputs = counts(&program, |one| matches!(one, Opcode::Interpolate { .. }));
        assert_eq!(inputs, 1, "one for the vector");
        let taken: Vec<(Slot, u8)> = compiled
            .coefficients
            .iter()
            .map(|one| (one.slot, one.count))
            .collect();
        assert_eq!(taken, [(0, 4), (slot::POSITION, 1)]);
        let StageFacts::Fragment(facts) = compiled.stage else {
            panic!("a fragment shader has a fragment shader's facts");
        };
        assert!(facts.tests_samples && !facts.has_effects && !facts.reads_tile);
        compile(&fragment, &options).unwrap();
    }
}

/// A fragment shader with one colour out of its input.
fn plain_fragment() -> Shader {
    let mut shader = Shader::new(Stage::Fragment);
    shader.outputs = vec![Varying::float(0, 0xF)];
    shader.inputs = vec![Varying::float(0, 0xF)];
    let mut builder = Builder::new(shader);
    let colour = [0, 1, 2, 3].map(|component| {
        let read = Kind::ReadInput {
            slot: 0,
            component,
            index: None,
            vertex: None,
            place: InputPlace::Declared,
        };
        builder.one(read, Width::W32)
    });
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
fn a_colour_is_mixed_with_what_is_in_the_tile() {
    const OVER: BlendEquation = BlendEquation {
        combination: BlendCombination::Add,
        source: BlendFactor::SourceAlpha,
        target: BlendFactor::OneMinusSourceAlpha,
    };
    const FIXED: BlendEquation = BlendEquation {
        source: BlendFactor::ConstantColour,
        ..OVER
    };
    let mixed = Target {
        blend: Some(Blend {
            colour: OVER,
            alpha: FIXED,
        }),
        ..TARGET
    };
    let combined = Target {
        logic: Some(LogicOperation(0b0110)),
        ..TARGET
    };
    let packed = Target {
        format: MemoryFormat::Rgb10A2,
        mask: 0b0111,
        ..TARGET
    };
    let partly = Target {
        mask: 0b0101,
        ..TARGET
    };
    let unseen = Target { mask: 0, ..TARGET };
    let shader = plain_fragment();
    for (name, target, loads, stores) in [
        ("as it is", TARGET, 0, 1),
        ("mixed", mixed, 1, 1),
        ("bit by bit", combined, 1, 1),
        ("whole words", packed, 1, 1),
        ("some of it", partly, 0, 1),
        ("none of it", unseen, 0, 0),
    ] {
        let mut options = drawing_options(Generation::G14);
        options.targets[0] = Some(target);
        let Chosen {
            program, compiled, ..
        } = choose(&shader, &options).unwrap();
        assert_eq!(counts(&program, is_tile_load), loads, "{name}");
        assert_eq!(counts(&program, is_tile_store), stores, "{name}");
        assert_eq!(counts(&program, is_test), 0, "{name}");
        let has_constant = compiled.user_data.contains(&UserData::BlendConstant(3));
        assert_eq!(has_constant, name == "mixed");
    }
}

#[test]
fn a_shader_by_sample_goes_round_for_each() {
    let mut shader = plain_fragment();
    shader.execution.per_sample = true;
    let mut options = drawing_options(Generation::G13);
    let is_round = |one: Opcode| one == Opcode::JumpWhenAny;
    let once = choose(&shader, &options).unwrap();
    assert_eq!(counts(&once.program, is_round), 0);
    options.samples = 4;
    let Chosen { program, .. } = choose(&shader, &options).unwrap();
    assert_eq!(counts(&program, is_round), 1);
    let own = program.blocks.iter().flat_map(|block| &block.steps);
    let names_sample = own.filter(|step| {
        matches!(step, Step::Own(own) if is_tile_store(own.opcode)
            && own.operands[1].register() == Some(SAMPLE_BIT))
    });
    assert_eq!(names_sample.count(), 1);
}

#[test]
fn messages_are_waited_for_by_slot() {
    let load = Opcode::Load(MemoryFormat::Whole32, 0);
    let sum = |number: u16, from: u16| new(Opcode::Add(0), to(number), &[r(from), r(from)]);
    let mut program = Program::new();
    for own in [
        new(load, to(6), &[d(2), Operand::ZERO]),
        new(load, to(7), &[d(2), Operand::ZERO]),
        sum(8, 8),
        sum(9, 7),
        sum(10, 6),
        effect(Opcode::Stop, &[]),
    ] {
        program.push(Step::Own(own));
    }
    waits::put_waits(&mut program);
    let waits: Vec<u8> = program.blocks[0]
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Own(own) => match own.opcode {
                Opcode::Wait(slot) => Some(slot),
                _ => None,
            },
            Step::Moves(_) => None,
        })
        .collect();
    assert_eq!(waits, [1, 0], "the second before the first");
}

#[test]
fn registers_with_names_are_no_ones_value() {
    for register in [NESTING, SHUFFLED_LANE, SAMPLE_BIT] {
        assert_eq!(register.file, NAMED);
        assert!(encode::half_of(register) < encode::half_of(several(2, 1)));
    }
}

#[test]
fn what_has_no_place_is_refused() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let word = read_word(&mut builder, 0);
    write_word(&mut builder, 0, word);
    let shader = builder.finish();
    let options = AppleOptions::new(Generation::G13);
    assert_eq!(compile(&shader, &options), Err(CompileError::NoLayout));
    let geometry = compile(&Shader::new(Stage::Geometry), &options);
    assert!(matches!(geometry, Err(CompileError::Unsupported(_))));
}
