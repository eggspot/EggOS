//! Compares what the chosen instructions compute with what the shader means, on every
//! generation, and the encoder with words the hardware is known to take.

mod wave;

use super::encode::words_of;
use super::instruction::{AmdInstruction, Details, NULL, Operand, SCALAR, VCC, VCC_LOW, VECTOR};
use super::opcodes::{Format, Opcode};
use super::*;
use crate::builder::Builder;
use crate::evaluate::{Group, Host, Memory, read_word, run};
use crate::ir::{
    Access, Alu, AtomicOperation, BindingClass, Combine, Derivative, Few, InputPlace, Ordered,
    Resource, Scope, Space, SystemValue, Value, Varying, Width,
};
use crate::machine::Step;
use crate::passes::{Bounds, Placement, layout, lower_buffers};
use wave::Wave;

const GENERATIONS: [Generation; 6] = [
    Generation::Gfx9,
    Generation::Gfx10,
    Generation::Gfx10_3,
    Generation::Gfx11,
    Generation::Gfx11_5,
    Generation::Gfx12,
];

const HIGH: u32 = 0x12;
const TABLE_AT: u32 = 0x100;
const PUSH_CONSTANTS_AT: u32 = 0x800;
const GIVEN_AT: u32 = 0x1000;
const TAKEN_AT: u32 = 0x1_0000;
const CONSTANTS_AT: u32 = 0x3_0000;
const MEMORY_BYTES: usize = 0x4_0000;
const DESCRIPTOR_BYTES: u32 = 16;
/// The bytes each value a lane hands over takes.
const PLACE_BYTES: u32 = 8;

/// The memory both the evaluator and the wave reach.
struct Flat(Vec<u8>);

impl Flat {
    fn new(given: &[u32], push_constants: &[u32]) -> Self {
        let mut flat = Self(vec![0; MEMORY_BYTES]);
        let given_bytes = 4 * crate::ir::number(given.len());
        let descriptors = [
            GIVEN_AT,
            HIGH,
            given_bytes,
            0,
            TAKEN_AT,
            HIGH,
            CONSTANTS_AT - TAKEN_AT,
            0,
        ];
        flat.fill(TABLE_AT, &descriptors);
        flat.fill(GIVEN_AT, given);
        flat.fill(PUSH_CONSTANTS_AT, push_constants);
        flat
    }

    fn fill(&mut self, at: u32, words: &[u32]) {
        for (place, word) in (at as usize..).step_by(4).zip(words) {
            self.0[place..place + 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    fn at(memory: Memory, address: u64) -> usize {
        let start = match memory {
            Memory::Table(_) => TABLE_AT,
            Memory::PushConstant => PUSH_CONSTANTS_AT,
            Memory::Global => {
                assert_eq!((address >> 32) as u32, HIGH, "{address:#x} is no memory");
                0
            }
            other => panic!("{other:?} was left"),
        };
        (start + address as u32) as usize
    }

    fn taken(&self) -> &[u8] {
        &self.0[TAKEN_AT as usize..CONSTANTS_AT as usize]
    }
}

impl Host for Flat {
    fn read(&mut self, memory: Memory, address: u64, bytes: &mut [u8]) {
        let at = Self::at(memory, address);
        bytes.copy_from_slice(&self.0[at..at + bytes.len()]);
    }

    fn write(&mut self, memory: Memory, address: u64, bytes: &[u8]) {
        let at = Self::at(memory, address);
        self.0[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
        match value {
            SystemValue::LocalInvocationIndex | SystemValue::LocalInvocationId(0) => lane as u64,
            _ => 0,
        }
    }
}

/// Puts the storage buffers in the one table.
fn place(shader: &mut Shader) {
    let find = |_: BindingClass, _: u32, binding: u32| {
        Some(Placement::Table {
            table: 0,
            offset: binding * DESCRIPTOR_BYTES,
            stride: DESCRIPTOR_BYTES,
            base: None,
        })
    };
    layout(shader, &find).unwrap();
    lower_buffers(shader, Bounds::EachValue);
    crate::check::check(shader).unwrap();
}

/// A shader whose lanes each hand over the values `body` makes.
fn shader_of(lanes: u32, body: &dyn Fn(&mut Builder, Value) -> Vec<Value>) -> Shader {
    let mut shader = Shader::new(Stage::Compute);
    shader.execution.workgroup = [lanes, 1, 1];
    let mut builder = Builder::new(shader);
    let lane = builder.system(SystemValue::LocalInvocationIndex);
    let values = body(&mut builder, lane);
    let row = builder.imul_constant(lane, PLACE_BYTES * crate::ir::number(values.len()));
    for (index, value) in (0..).zip(values) {
        let value = match builder.width(value) {
            Width::Bool => builder.alu_to(Alu::UToU, &[value], Width::W32),
            _ => value,
        };
        let address = builder.iadd_constant(row, index * PLACE_BYTES);
        builder.effect(Kind::Write {
            space: Space::Buffer(Resource::Binding {
                class: BindingClass::Storage,
                set: 0,
                binding: 1,
                index: None,
                divergent: false,
            }),
            address,
            values: Few::new(&[value]),
            alignment: PLACE_BYTES,
            access: Access::default(),
        });
    }
    let mut shader = builder.finish();
    place(&mut shader);
    shader
}

/// The memory after the instructions for `shader` have run on `flat`, and the program.
fn run_as_wave(
    shader: &Shader,
    generation: Generation,
    mut flat: Flat,
) -> (Flat, Program<AmdInstruction>) {
    let options = AmdOptions {
        address_high: HIGH,
        ..AmdOptions::new(generation)
    };
    let Chosen {
        program,
        constants,
        compiled,
    } = choose(shader, &options).unwrap();
    flat.0[CONSTANTS_AT as usize..][..constants.len()].copy_from_slice(&constants);
    let push_constants: Vec<u32> = flat.0[PUSH_CONSTANTS_AT as usize..GIVEN_AT as usize]
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
        .collect();
    let mut wave = Wave::new(
        generation,
        &mut flat.0,
        compiled.scratch_bytes,
        compiled.shared_bytes,
    );
    wave.memory_high = HIGH;
    wave.constants_at = CONSTANTS_AT;
    for (at, data) in (0..).zip(&compiled.user_data) {
        let word = match *data {
            UserData::Table(0) => TABLE_AT,
            UserData::PushConstants => PUSH_CONSTANTS_AT,
            UserData::PushConstant(index) => push_constants[index as usize],
            UserData::ScratchLow | UserData::ScratchHigh => 0,
            other => panic!("a compute shader asks for {other:?}"),
        };
        wave.set_scalar(at, word);
    }
    for lane in 0..generation.lanes() {
        wave.set_vector(0, lane as usize, lane);
        if generation < Generation::Gfx11 {
            wave.set_vector(1, lane as usize, 0);
            wave.set_vector(2, lane as usize, 0);
        }
    }
    wave.run(&program);
    (flat, program)
}

/// Has every generation's instructions and the evaluator run what `body` makes, and compares
/// what they hand over. Gives back the programs.
fn agree_with(
    given: &[u32],
    push_constants: &[u32],
    finish: &dyn Fn(&mut Shader),
    body: &dyn Fn(&mut Builder, Value) -> Vec<Value>,
) -> Vec<Program<AmdInstruction>> {
    let mut programs = Vec::new();
    for generation in GENERATIONS {
        let mut shader = shader_of(generation.lanes(), body);
        finish(&mut shader);
        let mut expected = Flat::new(given, push_constants);
        let group = Group::of(generation.lanes() as usize);
        run(&shader, group, &[], &mut expected).unwrap();
        let flat = Flat::new(given, push_constants);
        let (found, program) = run_as_wave(&shader, generation, flat);
        for (at, (found, expected)) in (0..).zip(
            found
                .taken()
                .chunks_exact(4)
                .zip(expected.taken().chunks_exact(4)),
        ) {
            assert_eq!(found, expected, "word {at} on {generation:?}");
        }
        compile(&shader, &AmdOptions::new(generation)).unwrap();
        programs.push(program);
    }
    programs
}

fn agree(
    given: &[u32],
    body: &dyn Fn(&mut Builder, Value) -> Vec<Value>,
) -> Vec<Program<AmdInstruction>> {
    agree_with(given, &[], &|_| {}, body)
}

/// The word of what is given at a place that differs by lane.
fn given_at(builder: &mut Builder, index: Value) -> Value {
    let address = builder.imul_constant(index, 4);
    let space = Space::Buffer(Resource::Binding {
        class: BindingClass::Storage,
        set: 0,
        binding: 0,
        index: None,
        divergent: false,
    });
    builder.one(
        Kind::Read {
            space,
            address,
            alignment: 4,
            access: Access::default(),
        },
        Width::W32,
    )
}

fn counts(program: &Program<AmdInstruction>, is_wanted: impl Fn(&AmdInstruction) -> bool) -> usize {
    program
        .blocks
        .iter()
        .flat_map(|block| &block.steps)
        .filter(|step| matches!(step, Step::Own(own) if is_wanted(own)))
        .count()
}

/// Sixty-four words with every kind of bits among them.
fn mixed_words() -> Vec<u32> {
    let mut word = 0x9E37_79B9u32;
    let special = [0, 1, 2, 31, 32, 0x7FFF_FFFF, 0x8000_0000, u32::MAX];
    (0..64)
        .map(|index| {
            word = word.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
            match index % 3 {
                0 => special[index / 3 % special.len()],
                1 => word,
                _ => word >> (index % 29),
            }
        })
        .collect()
}

#[test]
fn integer_arithmetic_agrees_by_lane_and_shared() {
    let two = [
        Alu::IAdd,
        Alu::ISub,
        Alu::IMul,
        Alu::UMulHigh,
        Alu::SMulHigh,
        Alu::UDiv,
        Alu::SDiv,
        Alu::URem,
        Alu::SRem,
        Alu::And,
        Alu::Or,
        Alu::Xor,
        Alu::ShiftLeft,
        Alu::ShiftRight,
        Alu::ShiftRightSigned,
        Alu::UMin,
        Alu::UMax,
        Alu::SMin,
        Alu::SMax,
        Alu::ULess,
        Alu::SLess,
        Alu::IEqual,
        Alu::INotEqual,
    ];
    let one = [
        Alu::INeg,
        Alu::Not,
        Alu::BitCount,
        Alu::BitReverse,
        Alu::FindLowest,
        Alu::FindHighest,
        Alu::FindHighestSigned,
    ];
    agree(&mixed_words(), &|builder, lane| {
        let further = builder.iadd_constant(lane, 1);
        let mine = given_at(builder, lane);
        let next = given_at(builder, further);
        let shared = [read_word(builder, 5), read_word(builder, 7)];
        let three = builder.integer(3);
        let nonzero = [next, shared[1]].map(|value| builder.alu(Alu::Or, &[value, three]));
        let mut values = Vec::new();
        for alu in two {
            for (a, b) in [
                (mine, nonzero[0]),
                (mine, nonzero[1]),
                (shared[0], nonzero[0]),
                (shared[0], nonzero[1]),
            ] {
                values.push(builder.alu(alu, &[a, b]));
            }
        }
        for alu in one {
            values.push(builder.alu(alu, &[mine]));
            values.push(builder.alu(alu, &[shared[0]]));
        }
        for alu in [Alu::ExtractUnsigned, Alu::ExtractSigned] {
            let (at, count) = (builder.integer(5), builder.integer(9));
            values.push(builder.alu(alu, &[mine, at, count]));
            values.push(builder.alu(alu, &[shared[0], at, count]));
        }
        values
    });
}

#[test]
fn wide_integers_agree() {
    agree(&mixed_words(), &|builder, lane| {
        let further = builder.iadd_constant(lane, 1);
        let mine = given_at(builder, lane);
        let next = given_at(builder, further);
        let shared = [read_word(builder, 5), read_word(builder, 7)];
        let a = builder.alu_to(Alu::Join, &[mine, next], Width::W64);
        let b = builder.alu_to(Alu::Join, &[shared[0], shared[1]], Width::W64);
        let c = builder.alu_to(Alu::Join, &[next, shared[1]], Width::W64);
        let mut values = Vec::new();
        for (one, other) in [(a, b), (b, b), (a, c)] {
            for alu in [
                Alu::IAdd,
                Alu::ISub,
                Alu::IMul,
                Alu::And,
                Alu::Xor,
                Alu::ULess,
                Alu::SLess,
                Alu::IEqual,
                Alu::UMin,
                Alu::SMax,
            ] {
                values.push(builder.alu(alu, &[one, other]));
            }
            let amount = builder.alu_to(Alu::Low, &[other], Width::W32);
            for alu in [Alu::ShiftLeft, Alu::ShiftRight, Alu::ShiftRightSigned] {
                values.push(builder.alu(alu, &[one, amount]));
            }
        }
        values
    });
}

#[test]
fn small_integers_ignore_the_bits_above_them() {
    agree(&mixed_words(), &|builder, lane| {
        let mine = given_at(builder, lane);
        let shared = read_word(builder, 4);
        let mut values = Vec::new();
        for width in [Width::W8, Width::W16] {
            let a = builder.alu_to(Alu::UToU, &[mine], width);
            let b = builder.alu_to(Alu::UToU, &[shared], width);
            for alu in [
                Alu::IAdd,
                Alu::IMul,
                Alu::UMax,
                Alu::SMin,
                Alu::ULess,
                Alu::SLess,
                Alu::IEqual,
                Alu::ShiftRight,
                Alu::ShiftRightSigned,
            ] {
                let result = builder.alu(alu, &[a, b]);
                values.push(match builder.width(result) {
                    Width::Bool => result,
                    _ => builder.alu_to(Alu::SToS, &[result], Width::W32),
                });
            }
        }
        values
    });
}

#[test]
fn floats_agree_where_the_result_is_exact() {
    let given: Vec<u32> = (0..64)
        .map(|index| (index as f32 * 0.25 - 6.0).to_bits())
        .collect();
    agree(&given, &|builder, lane| {
        let further = builder.iadd_constant(lane, 1);
        let mine = given_at(builder, lane);
        let next = given_at(builder, further);
        let shared = read_word(builder, 33);
        let mut values = Vec::new();
        for other in [next, shared] {
            for alu in [
                Alu::FAdd,
                Alu::FMul,
                Alu::FMulZero,
                Alu::FMin,
                Alu::FMax,
                Alu::FLess,
                Alu::FLessEqual,
                Alu::FEqual,
                Alu::FNotEqual,
            ] {
                values.push(builder.alu(alu, &[mine, other]));
            }
            values.push(builder.alu(Alu::Fma, &[mine, other, next]));
            let product = builder.fmul(mine, other);
            values.push(builder.fadd(product, next));
            values.push(builder.fsub(next, product));
        }
        for alu in [
            Alu::FNeg,
            Alu::FAbs,
            Alu::FSaturate,
            Alu::FFloor,
            Alu::FCeil,
            Alu::FTruncate,
            Alu::FRoundEven,
            Alu::FFraction,
        ] {
            values.push(builder.alu(alu, &[mine]));
        }
        values.push(builder.alu_to(Alu::FToS, &[mine], Width::W32));
        values.push(builder.alu_to(Alu::FToU, &[mine], Width::W32));
        values.push(builder.alu_to(Alu::SToF, &[lane], Width::W32));
        let double = builder.alu_to(Alu::FToF, &[mine], Width::W64);
        let other = builder.alu_to(Alu::FToF, &[next], Width::W64);
        values.push(builder.fmul(double, other));
        values.push(builder.fadd(double, other));
        values.push(builder.alu(Alu::FLess, &[double, other]));
        values
    });
}

/// Gives `values` as the results of the region that ends here.
fn hand_on(builder: &mut Builder, values: Vec<Value>) {
    builder.effect(Kind::Yield(values));
}

/// A loop each lane goes round as often as its number says.
fn sum_up_to(builder: &mut Builder, count: Value) -> Value {
    let zero = builder.integer(0);
    let (label, carried) = builder.begin_loop(vec![zero, zero]);
    let (index, sum) = (carried.get(0).unwrap(), carried.get(1).unwrap());
    let is_inside = builder.alu(Alu::ULess, &[index, count]);
    builder.begin_if(is_inside);
    let square = builder.alu(Alu::IMul, &[index, index]);
    let more = builder.iadd(sum, square);
    let next = builder.iadd_constant(index, 1);
    builder.branch(label, vec![next, more]);
    builder.end();
    hand_on(builder, vec![sum]);
    builder.end_with([Width::W32]).first
}

#[test]
fn lanes_go_their_own_ways() {
    agree(&mixed_words(), &|builder, lane| {
        let sum = sum_up_to(builder, lane);
        let shared_count = read_word(builder, 9);
        let shared = sum_up_to(builder, shared_count);
        let one = builder.integer(1);
        let bit = builder.alu(Alu::And, &[lane, one]);
        let is_odd = builder.is_nonzero(bit);
        builder.begin_if(is_odd);
        let tripled = builder.imul_constant(sum, 3);
        hand_on(builder, vec![tripled, is_odd]);
        builder.begin_else();
        let ten = builder.integer(10);
        let is_small = builder.alu(Alu::ULess, &[lane, ten]);
        hand_on(builder, vec![shared, is_small]);
        let met = builder.end_with([Width::W32, Width::Bool]);
        let block = builder.begin_block();
        let five = builder.integer(5);
        let is_early = builder.alu(Alu::ULess, &[lane, five]);
        builder.begin_if(is_early);
        builder.branch(block, vec![five]);
        builder.end();
        hand_on(builder, vec![met.first]);
        let left = builder.end_with([Width::W32]).first;
        vec![sum, shared, met.first, met.get(1).unwrap(), left]
    });
}

#[test]
fn a_branch_all_lanes_take_together_is_a_jump() {
    let programs = agree(&[7; 64], &|builder, lane| {
        let word = read_word(builder, 3);
        let seven = builder.integer(7);
        let is_seven = builder.alu(Alu::IEqual, &[word, seven]);
        builder.begin_if(is_seven);
        let mut value = lane;
        for index in 0..8 {
            let more = given_at(builder, value);
            value = builder.iadd_constant(more, index);
        }
        hand_on(builder, vec![value]);
        builder.begin_else();
        hand_on(builder, vec![lane]);
        vec![builder.end_with([Width::W32]).first]
    });
    for program in programs {
        let jumps = counts(&program, |own| {
            matches!(own.opcode, Opcode::SCbranchScc0 | Opcode::SCbranchScc1)
        });
        assert_eq!(jumps, 1);
        let changes = counts(&program, |own| own.opcode.changes_lanes());
        assert_eq!(changes, 0);
    }
}

#[test]
fn subgroups_combine_and_share() {
    let combines = [
        Combine::IAdd,
        Combine::IMul,
        Combine::UMin,
        Combine::SMax,
        Combine::Xor,
    ];
    agree(&mixed_words(), &|builder, lane| {
        let mine = given_at(builder, lane);
        let one = builder.integer(1);
        let bit = builder.alu(Alu::And, &[mine, one]);
        let is_some = builder.is_nonzero(bit);
        let ask = |builder: &mut Builder, operation, value, index, cluster| {
            let kind = Kind::Subgroup {
                operation,
                value: Some(value),
                index,
                cluster,
            };
            let width = builder.width(value);
            builder.one(kind, width)
        };
        let mut values = Vec::new();
        for combine in combines {
            for (operation, cluster) in [
                (SubgroupOperation::Reduce(combine), 0),
                (SubgroupOperation::Reduce(combine), 4),
                (SubgroupOperation::Reduce(combine), 16),
                (SubgroupOperation::Reduce(combine), 32),
                (SubgroupOperation::InclusiveScan(combine), 0),
                (SubgroupOperation::ExclusiveScan(combine), 0),
            ] {
                values.push(ask(builder, operation, mine, None, cluster));
            }
        }
        for operation in [
            SubgroupOperation::QuadSwapHorizontal,
            SubgroupOperation::QuadSwapVertical,
            SubgroupOperation::QuadSwapDiagonal,
            SubgroupOperation::BroadcastFirst,
        ] {
            values.push(ask(builder, operation, mine, None, 0));
        }
        let seven = builder.integer(7);
        let other = builder.alu(Alu::Xor, &[lane, seven]);
        let read = SubgroupOperation::Read;
        values.push(ask(builder, read, mine, Some(seven), 0));
        values.push(ask(builder, read, mine, Some(other), 0));
        for operation in [SubgroupOperation::Any, SubgroupOperation::All] {
            values.push(ask(builder, operation, is_some, None, 0));
        }
        builder.begin_if(is_some);
        let reduce = SubgroupOperation::Reduce(Combine::IAdd);
        let sum = ask(builder, reduce, mine, None, 0);
        let scan = SubgroupOperation::ExclusiveScan(Combine::IAdd);
        let before = ask(builder, scan, mine, None, 0);
        hand_on(builder, vec![sum, before]);
        builder.begin_else();
        hand_on(builder, vec![lane, lane]);
        let met = builder.end_with([Width::W32, Width::W32]);
        values.extend(met.iter());
        values
    });
}

#[test]
fn more_values_than_registers_are_stored_and_loaded() {
    const COUNT: u32 = 300;
    let given: Vec<u32> = (0..2 * COUNT)
        .map(|index| index.wrapping_mul(0x9E37_79B9))
        .collect();
    let programs = agree(&given, &|builder, lane| {
        let held: Vec<Value> = (0..COUNT)
            .map(|index| {
                let place = builder.iadd_constant(lane, index);
                given_at(builder, place)
            })
            .collect();
        let mut mixed = lane;
        for &value in &held {
            let turned = builder.imul_constant(mixed, 31);
            mixed = builder.alu(Alu::Xor, &[turned, value]);
        }
        for &value in held.iter().rev() {
            let turned = builder.imul_constant(mixed, 17);
            mixed = builder.iadd(turned, value);
        }
        vec![mixed]
    });
    for program in programs {
        assert!(counts(&program, |own| own.opcode.format() == Format::Scratch) > 0);
    }
}

#[test]
fn shared_values_that_do_not_fit_go_to_lanes_of_vectors() {
    const COUNT: u32 = 200;
    let given: Vec<u32> = (0..COUNT)
        .map(|index| index.wrapping_mul(0x9E37_79B9))
        .collect();
    agree(&given, &|builder, lane| {
        let held: Vec<Value> = (0..COUNT).map(|index| read_word(builder, index)).collect();
        let zero = builder.integer(0);
        let mut mixed = zero;
        for &value in held.iter().chain(held.iter().rev()) {
            let turned = builder.imul_constant(mixed, 31);
            mixed = builder.alu(Alu::Xor, &[turned, value]);
        }
        let by_lane = builder.iadd(mixed, lane);
        vec![mixed, by_lane]
    });
}

#[test]
fn arrays_and_push_constants_are_found() {
    let programs = agree_with(
        &mixed_words(),
        &[11, 22, 33, 44],
        &|_| {},
        &|builder, lane| {
            let known = builder.local(Width::W32, 4);
            let changing = builder.local(Width::W32, 4);
            for index in 0..4 {
                let place = builder.integer(index);
                let value = builder.integer(1000 + index * index);
                builder.write_local(known, place, value);
                let value = builder.imul_constant(lane, index + 1);
                builder.write_local(changing, place, value);
            }
            let three = builder.integer(3);
            let place = builder.alu(Alu::And, &[lane, three]);
            let address = builder.imul_constant(place, 4);
            let eight = builder.integer(8);
            let pushed = [eight, address].map(|address| {
                builder.one(
                    Kind::Read {
                        space: Space::PushConstant,
                        address,
                        alignment: 4,
                        access: Access {
                            constant: true,
                            ..Access::default()
                        },
                    },
                    Width::W32,
                )
            });
            vec![
                builder.read_local(known, place),
                builder.read_local(changing, place),
                pushed[0],
                pushed[1],
            ]
        },
    );
    for program in programs {
        assert_eq!(counts(&program, |own| own.opcode == Opcode::SGetpcB64), 1);
    }
}

#[test]
fn shared_memory_is_written_read_and_combined() {
    let finish = |shader: &mut Shader| shader.shared_bytes = 512;
    agree_with(&mixed_words(), &[], &finish, &|builder, lane| {
        let mine = given_at(builder, lane);
        let address = builder.imul_constant(lane, 4);
        let write = |builder: &mut Builder, address, value| {
            builder.effect(Kind::Write {
                space: Space::Shared,
                address,
                values: Few::new(&[value]),
                alignment: 4,
                access: Access::default(),
            });
        };
        write(builder, address, mine);
        let total_at = builder.integer(500);
        builder.one(
            Kind::Atomic {
                space: Space::Shared,
                operation: AtomicOperation::IAdd,
                address: total_at,
                value: mine,
                compare: None,
            },
            Width::W32,
        );
        builder.effect(Kind::Barrier {
            execution: Some(Scope::Workgroup),
            memory: Scope::Workgroup,
            ordered: Ordered {
                shared: true,
                ..Ordered::default()
            },
        });
        let read = |builder: &mut Builder, address| {
            builder.one(
                Kind::Read {
                    space: Space::Shared,
                    address,
                    alignment: 4,
                    access: Access::default(),
                },
                Width::W32,
            )
        };
        let seven = builder.integer(28);
        let other = builder.alu(Alu::Xor, &[address, seven]);
        vec![read(builder, other), read(builder, total_at)]
    });
}

fn register(file: u8, at: u16, size: u8) -> Operand {
    Operand::Register(Register::fixed(file, at, size))
}

#[test]
fn words_are_those_the_hardware_takes() {
    let scalar = |at, size| Register::fixed(SCALAR, at, size);
    let vector = |at, size| Register::fixed(VECTOR, at, size);
    let v = |at| register(VECTOR, at, 1);
    let s = |at, size| register(SCALAR, at, size);
    let load = AmdInstruction {
        details: Details::number(16),
        ..AmdInstruction::new(Opcode::SLoadDword, Some(scalar(0, 1)), &[s(2, 2)])
    };
    let global = AmdInstruction {
        details: Details::number(8),
        ..AmdInstruction::new(
            Opcode::GlobalLoadDword,
            Some(vector(1, 1)),
            &[v(0), s(2, 2), Operand::None],
        )
    };
    let shared = AmdInstruction::new(Opcode::DsWriteB32, None, &[v(0), v(1)]);
    let export = AmdInstruction {
        details: Details {
            components: 15,
            is_last: true,
            is_updated: true,
            ..Details::NONE
        },
        ..AmdInstruction::new(Opcode::Exp, None, &[v(0), v(1), v(2), v(3)])
    };
    let compare = |generation: Generation| AmdInstruction {
        mask: Some(match generation.lanes() {
            64 => VCC,
            _ => VCC_LOW,
        }),
        ..AmdInstruction::new(Opcode::VCmpLtU32, None, &[v(1), v(2)])
    };
    let new = AmdInstruction::new;
    let moved = new(Opcode::SMovB32, Some(scalar(0, 1)), &[s(1, 1)]);
    let sum = new(Opcode::SAddU32, Some(scalar(0, 1)), &[s(1, 1), s(2, 1)]);
    let copied = new(Opcode::VMovB32, Some(vector(1, 1)), &[v(2)]);
    let added = new(Opcode::VAddF32, Some(vector(0, 1)), &[v(1), v(2)]);
    let fused = new(Opcode::VFmaF32, Some(vector(0, 1)), &[v(1), v(2), v(3)]);
    let end = new(Opcode::SEndpgm, None, &[]);
    let known: [(&AmdInstruction, [&[u32]; 4]); 10] = [
        (
            &moved,
            [
                &[0xBE80_0001],
                &[0xBE80_0301],
                &[0xBE80_0001],
                &[0xBE80_0001],
            ],
        ),
        (&sum, [&[0x8000_0201]; 4]),
        (&copied, [&[0x7E02_0302]; 4]),
        (
            &added,
            [
                &[0x0200_0501],
                &[0x0600_0501],
                &[0x0600_0501],
                &[0x0600_0501],
            ],
        ),
        (
            &fused,
            [
                &[0xD1CB_0000, 0x040E_0501],
                &[0xD54B_0000, 0x040E_0501],
                &[0xD613_0000, 0x040E_0501],
                &[0xD613_0000, 0x040E_0501],
            ],
        ),
        (
            &end,
            [
                &[0xBF81_0000],
                &[0xBF81_0000],
                &[0xBFB0_0000],
                &[0xBFB0_0000],
            ],
        ),
        (
            &load,
            [
                &[0xC002_0001, 0x0000_0010],
                &[0xF400_0001, 0xFA00_0010],
                &[0xF400_0001, 0xF800_0010],
                &[0xF400_0001, 0xF800_0010],
            ],
        ),
        (
            &global,
            [
                &[0xDC50_8008, 0x0102_0000],
                &[0xDC30_8008, 0x0102_0000],
                &[0xDC52_0008, 0x0102_0000],
                &[0xEE05_0002, 0x0000_0001, 0x0000_0800],
            ],
        ),
        (
            &shared,
            [
                &[0xD81A_0000, 0x0000_0100],
                &[0xD834_0000, 0x0000_0100],
                &[0xD834_0000, 0x0000_0100],
                &[0xD834_0000, 0x0000_0100],
            ],
        ),
        (
            &export,
            [
                &[0xC400_180F, 0x0302_0100],
                &[0xF800_180F, 0x0302_0100],
                &[0xF800_080F, 0x0302_0100],
                &[0xF800_080F, 0x0302_0100],
            ],
        ),
    ];
    let kinds = [
        Generation::Gfx9,
        Generation::Gfx10,
        Generation::Gfx11,
        Generation::Gfx12,
    ];
    for (own, expected) in known {
        for (generation, words) in kinds.into_iter().zip(expected) {
            assert_eq!(
                words_of(own, generation).unwrap(),
                words,
                "{:?} on {generation:?}",
                own.opcode
            );
        }
    }
    let compared = [0x7D92_0501, 0x7D82_0501, 0x7C92_0501, 0x7C92_0501];
    for (generation, word) in kinds.into_iter().zip(compared) {
        assert_eq!(words_of(&compare(generation), generation).unwrap(), [word]);
    }
    assert_eq!(Operand::from(NULL).register(), Some(NULL));
}

/// A shader that hands an attribute on beside the place, and one that shades with it.
fn drawing_shaders() -> (Shader, Shader) {
    const COLOUR: Slot = 0;
    let read = |builder: &mut Builder, slot| {
        let kind = Kind::ReadInput {
            slot,
            component: 0,
            index: None,
            vertex: None,
            place: InputPlace::Declared,
        };
        builder.several(kind, Width::W32, 4)
    };
    let write = |builder: &mut Builder, slot, values: &[Value]| {
        builder.effect(Kind::WriteOutput {
            slot,
            component: 0,
            index: None,
            vertex: None,
            values: Few::new(values),
        });
    };
    let mut shader = Shader::new(Stage::Vertex);
    shader.inputs = vec![Varying::float(0, 4), Varying::float(1, 4)];
    shader.outputs = vec![Varying::float(slot::POSITION, 4), Varying::float(COLOUR, 4)];
    let mut builder = Builder::new(shader);
    let (place, colour) = (read(&mut builder, 0), read(&mut builder, 1));
    write(&mut builder, slot::POSITION, &place);
    write(&mut builder, COLOUR, &colour);
    let vertex = builder.finish();
    let mut shader = Shader::new(Stage::Fragment);
    shader.inputs = vec![Varying::float(COLOUR, 4)];
    shader.outputs = vec![Varying::float(0, 4)];
    let mut builder = Builder::new(shader);
    let colour = read(&mut builder, COLOUR);
    let half = builder.float(0.5, Width::W32);
    let is_clear = builder.alu(Alu::FLess, &[colour[3], half]);
    builder.effect(Kind::Demote(Some(is_clear)));
    let derivative = Derivative {
        vertical: false,
        fine: false,
    };
    let slope = builder.one(Kind::Derivative(derivative, colour[0]), Width::W32);
    let red = builder.fadd(colour[0], slope);
    write(&mut builder, 0, &[red, colour[1], colour[2], colour[3]]);
    (vertex, builder.finish())
}

#[test]
fn drawing_shaders_export_what_the_next_stage_takes() {
    let (vertex, fragment) = drawing_shaders();
    for generation in GENERATIONS {
        let attributes = [0, 1].map(|slot| Attribute {
            slot,
            rate: Rate::Vertex,
        });
        let mut options = AmdOptions {
            attributes: &attributes,
            passed: &[0],
            ..AmdOptions::new(generation)
        };
        let Chosen {
            program, compiled, ..
        } = choose(&vertex, &options).unwrap();
        assert!(compiled.user_data.contains(&UserData::Attributes));
        let StageFacts::Vertex(facts) = compiled.stage else {
            panic!("a vertex shader has a vertex shader's facts");
        };
        assert_eq!(facts.positions, 1);
        assert!(!facts.has_primitive_number);
        let is_ring = generation >= Generation::Gfx11;
        assert_eq!(
            compiled.user_data.contains(&UserData::AttributeRing),
            is_ring
        );
        let exports = counts(&program, |own| own.opcode == Opcode::Exp);
        assert_eq!(exports, 2, "{generation:?}");
        options.colours[0] = ColourExport::Half;
        let Chosen {
            program, compiled, ..
        } = choose(&fragment, &options).unwrap();
        let StageFacts::Fragment(facts) = compiled.stage else {
            panic!("a fragment shader has a fragment shader's facts");
        };
        assert!(facts.gives_up);
        assert!(!facts.has_depth);
        assert_eq!(facts.passed.len(), 1);
        assert_ne!(facts.inputs, 0);
        let last = counts(&program, |own| {
            own.opcode == Opcode::Exp && own.details.is_last
        });
        assert!(last >= 1);
        for shader in [&vertex, &fragment] {
            let compiled = compile(shader, &options).unwrap();
            let run = compiled.run_words as usize;
            assert!(run <= compiled.code.len());
            let end = words_of(&AmdInstruction::new(Opcode::SEndpgm, None, &[]), generation);
            assert!(compiled.code[..run].ends_with(&end.unwrap()));
        }
    }
}

#[test]
fn registers_stay_within_what_is_reported() {
    let shader = shader_of(32, &|builder, lane| vec![sum_up_to(builder, lane)]);
    for generation in GENERATIONS {
        let options = AmdOptions::new(generation);
        let Chosen {
            program, compiled, ..
        } = choose(&shader, &options).unwrap();
        for (file, at) in Wave::registers_of(&program) {
            let is_inside = match file {
                SCALAR => at < compiled.scalars || at >= generation.scalar_units(),
                VECTOR => at < compiled.vectors,
                _ => true,
            };
            assert!(is_inside, "register {at} of file {file} on {generation:?}");
        }
    }
}

#[test]
fn what_has_no_place_is_refused() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let word = read_word(&mut builder, 0);
    crate::evaluate::write_word(&mut builder, 0, word);
    let shader = builder.finish();
    let options = AmdOptions::new(Generation::Gfx10_3);
    assert_eq!(compile(&shader, &options), Err(CompileError::NoLayout));
    let geometry = Shader::new(Stage::Geometry);
    assert!(matches!(
        compile(&geometry, &options),
        Err(CompileError::Unsupported(_))
    ));
}
