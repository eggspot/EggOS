use super::number::code;
use super::{Host, Root, Unwritable, write};
use crate::builder::Builder;
use crate::evaluate::{Group, Words, read_word, run, write_word};
use crate::ir::{
    Access, Alu, AtomicOperation, BindingClass, Capture, Combine, Derivative, Dimension, Few,
    FloatRules, HitProperty, ImageAccess, ImageQuery, ImageShape, InputPlace, Interpolation, Kind,
    Label, Level, LocalArray, Number, Ordered, RayQuery, Resource, Sample, SampleKind, Sampling,
    Scope, Shader, Space, Stage, SubgroupOperation, SystemValue, Topology, TraceRay, Value,
    Varying, Width, slot,
};
use crate::passes::{Placement, layout, lower};
use crate::spirv::compile;
use alloc::collections::BTreeSet;
use core::mem::discriminant;

const HOST: Host = Host {
    root: Root::Pushed { tables: 16 },
    push_constant_bytes: 64,
    views: false,
    small_types: true,
    doubles: true,
    atomic_float_add: true,
    atomic_float_extremes: true,
    floats: FloatRules {
        keep_small_32: true,
        keep_small_others: true,
        flush_small_32: true,
        keep_special: true,
    },
};

/// The least a host has.
const PLAIN_HOST: Host = Host {
    small_types: false,
    doubles: false,
    atomic_float_add: false,
    atomic_float_extremes: false,
    floats: FloatRules {
        keep_small_32: false,
        keep_small_others: false,
        flush_small_32: false,
        keep_special: false,
    },
    ..HOST
};

fn has_no_result(opcode: u16) -> bool {
    matches!(
        opcode,
        code::EXTENSION
            | code::MEMORY_MODEL
            | code::ENTRY_POINT
            | code::EXECUTION_MODE
            | code::CAPABILITY
            | code::FUNCTION_END
            | code::STORE
            | code::DECORATE
            | code::MEMBER_DECORATE
            | code::IMAGE_WRITE
            | code::EMIT_VERTEX..=code::MEMORY_BARRIER
            | code::ATOMIC_STORE
            | code::LOOP_MERGE
            | code::SELECTION_MERGE
            | code::BRANCH..=code::UNREACHABLE
            | code::TRACE_RAY
            | code::EXECUTE_CALLABLE
            | code::IGNORE_INTERSECTION
            | code::TERMINATE_RAY
            | code::RAY_QUERY_INITIALIZE..=code::RAY_QUERY_CONFIRM_INTERSECTION
            | code::EMIT_MESH_TASKS
            | code::SET_MESH_OUTPUTS
            | code::BEGIN_INVOCATION_INTERLOCK
            | code::END_INVOCATION_INTERLOCK
            | code::DEMOTE_TO_HELPER_INVOCATION
    )
}

fn is_untyped(opcode: u16) -> bool {
    matches!(
        opcode,
        code::EXT_INST_IMPORT | code::TYPE_VOID
            ..=code::TYPE_FUNCTION
                | code::LABEL
                | code::TYPE_RAY_QUERY
                | code::TYPE_ACCELERATION_STRUCTURE
    )
}

fn ends_block(opcode: u16) -> bool {
    matches!(
        opcode,
        code::BRANCH
            ..=code::UNREACHABLE
                | code::IGNORE_INTERSECTION
                | code::TERMINATE_RAY
                | code::EMIT_MESH_TASKS
    )
}

fn instructions(words: &[u32]) -> Vec<(u16, &[u32])> {
    let mut rest = &words[5..];
    let mut all = Vec::new();
    while let Some(&first) = rest.first() {
        let count = (first >> 16) as usize;
        assert!(count > 0 && count <= rest.len());
        all.push((first as u16, &rest[1..count]));
        rest = &rest[count..];
    }
    all
}

/// Each id is defined once and below the bound, each type exists before it is used, each block
/// has one end, branches lead to blocks, and no two constructs end at the same one.
fn assert_well_formed(words: &[u32]) {
    let bound = words[3];
    let mut defined = BTreeSet::new();
    let mut merges = BTreeSet::new();
    let mut targets = Vec::new();
    let mut labels = BTreeSet::new();
    let mut is_in_block = false;
    for (opcode, operands) in instructions(words) {
        if !has_no_result(opcode) {
            let id = match is_untyped(opcode) {
                true => operands[0],
                false => {
                    assert!(
                        defined.contains(&operands[0]),
                        "{opcode} has an unknown type"
                    );
                    operands[1]
                }
            };
            assert!(id != 0 && id < bound, "{id} is past the bound");
            assert!(defined.insert(id), "{id} is defined twice");
        }
        match opcode {
            code::LABEL => {
                assert!(!is_in_block, "a block has no end");
                is_in_block = true;
                labels.insert(operands[0]);
            }
            code::SELECTION_MERGE => {
                assert!(merges.insert(operands[0]));
                targets.push(operands[0]);
            }
            code::LOOP_MERGE => {
                assert!(merges.insert(operands[0]) && merges.insert(operands[1]));
                targets.extend_from_slice(&operands[..2]);
            }
            code::BRANCH => targets.push(operands[0]),
            code::BRANCH_CONDITIONAL => targets.extend_from_slice(&operands[1..3]),
            code::SWITCH => targets.push(operands[1]),
            code::STORE | code::LOAD | code::ACCESS_CHAIN => {
                assert!(is_in_block && !operands.contains(&0) || opcode != code::STORE);
            }
            _ => {}
        }
        if ends_block(opcode) {
            assert!(is_in_block, "{opcode} is outside a block");
            is_in_block = false;
        }
    }
    assert!(!is_in_block);
    for target in targets {
        assert!(labels.contains(&target), "{target} is no block");
    }
}

fn has_capability(words: &[u32], capability: u32) -> bool {
    instructions(words)
        .iter()
        .any(|&(opcode, operands)| opcode == code::CAPABILITY && operands[0] == capability)
}

/// `shader` read back from the module it is written as.
fn read_back(shader: &Shader, host: &Host) -> Shader {
    let words = write(shader, host).unwrap();
    assert_well_formed(&words);
    let read = compile(&words, shader.stage, "main", &[]).unwrap();
    assert_eq!(crate::check::check(&read), Ok(()));
    read
}

/// `shader` with the words it is given at one address and those it hands over at another.
fn addressed(mut shader: Shader) -> Shader {
    layout(&mut shader, &|_, _, binding| {
        Some(Placement::Address {
            offset: 8 * binding,
        })
    })
    .unwrap();
    shader
}

fn words_of(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
        .collect()
}

/// The `count` words an [`addressed`] shader hands over.
fn computed(shader: &Shader, root: Root, given: &[u32], count: usize) -> Vec<u32> {
    const ROOT_BYTES: usize = 64;
    let mut memory: Vec<u8> = vec![0; ROOT_BYTES];
    memory.extend(given.iter().flat_map(|word| word.to_le_bytes()));
    let taken = memory.len();
    memory.resize(taken + 4 * count, 0);
    let mut addresses = Vec::new();
    for address in [ROOT_BYTES as u64, taken as u64, ROOT_BYTES as u64] {
        addresses.extend_from_slice(&address.to_le_bytes());
    }
    let push_constants = match root {
        Root::Pushed { .. } => addresses,
        Root::InMemory { .. } => {
            memory[..addresses.len()].copy_from_slice(&addresses);
            0u64.to_le_bytes().to_vec()
        }
    };
    let mut host = Words {
        given: Vec::new(),
        taken: memory,
        push_constants,
    };
    run(shader, Group::of(1), &[], &mut host).unwrap();
    words_of(&host.taken[taken..])
}

const IN_PUSH_CONSTANTS: Root = Root::Pushed { tables: 16 };

/// Fails unless the module of `shader` hands over what the shader itself does.
fn assert_same(shader: Shader, host: &Host, given: &[&[u32]], count: usize) {
    let shader = addressed(shader);
    let read = read_back(&shader, host);
    for given in given {
        assert_eq!(
            computed(&read, host.root, given, count),
            computed(&shader, IN_PUSH_CONSTANTS, given, count),
            "for {given:x?}"
        );
    }
}

fn given_value(builder: &mut Builder, place: u32, width: Width) -> Value {
    let low = read_word(builder, 2 * place);
    match width {
        Width::Bool => builder.is_nonzero(low),
        Width::W64 => {
            let high = read_word(builder, 2 * place + 1);
            builder.alu(Alu::Join, &[low, high])
        }
        Width::W32 => low,
        _ => builder.alu_to(Alu::UToU, &[low], width),
    }
}

fn hand_over(builder: &mut Builder, place: u32, value: Value) {
    match builder.width(value) {
        Width::W64 => {
            for (half, alu) in (0..).zip([Alu::Low, Alu::High]) {
                let half_value = builder.alu(alu, &[value]);
                write_word(builder, 2 * place + half, half_value);
            }
        }
        Width::Bool => {
            let [one, zero] = [1, 0].map(|number| builder.integer(number));
            let number = builder.select(value, one, zero);
            write_word(builder, 2 * place, number);
        }
        Width::W32 => write_word(builder, 2 * place, value),
        _ => {
            let wide = builder.alu_to(Alu::UToU, &[value], Width::W32);
            write_word(builder, 2 * place, wide);
        }
    }
}

const WHOLE: [Alu; 24] = [
    Alu::IAdd,
    Alu::ISub,
    Alu::IMul,
    Alu::UMulHigh,
    Alu::SMulHigh,
    Alu::UDiv,
    Alu::SDiv,
    Alu::URem,
    Alu::SRem,
    Alu::INeg,
    Alu::And,
    Alu::Or,
    Alu::Xor,
    Alu::Not,
    Alu::UMin,
    Alu::UMax,
    Alu::SMin,
    Alu::SMax,
    Alu::ULess,
    Alu::SLess,
    Alu::IEqual,
    Alu::INotEqual,
    Alu::BitCount,
    Alu::FindHighestSigned,
];

const SHIFTS: [Alu; 5] = [
    Alu::ShiftLeft,
    Alu::ShiftRight,
    Alu::ShiftRightSigned,
    Alu::ExtractUnsigned,
    Alu::ExtractSigned,
];

const FRACTIONAL: [Alu; 24] = [
    Alu::FAdd,
    Alu::FMul,
    Alu::FMulZero,
    Alu::FDiv,
    Alu::Fma,
    Alu::FNeg,
    Alu::FAbs,
    Alu::FSaturate,
    Alu::FMin,
    Alu::FMax,
    Alu::FFloor,
    Alu::FCeil,
    Alu::FTruncate,
    Alu::FRoundEven,
    Alu::FFraction,
    Alu::FSqrt,
    Alu::FInverseSqrt,
    Alu::FReciprocal,
    Alu::FSignificand,
    Alu::FExponent,
    Alu::FLess,
    Alu::FLessEqual,
    Alu::FEqual,
    Alu::FNotEqual,
];

/// Does all of `alus` on `width`, and hands over a value for each.
fn all_of(alus: &[Alu], width: Width) -> Shader {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let values = [0, 1, 2].map(|place| given_value(&mut builder, place, width));
    let counts = [1, 2].map(|place| given_value(&mut builder, place, Width::W32));
    for (place, &alu) in (0..).zip(alus) {
        let arguments = match SHIFTS.contains(&alu) {
            true => [values[0], counts[0], counts[1]],
            false => values,
        };
        let result = builder.alu(alu, &arguments[..alu.arity()]);
        hand_over(&mut builder, place, result);
    }
    builder.finish()
}

/// Fails unless the module of `shader` computes what the shader does once lowered for `host`.
fn assert_same_lowered(shader: Shader, host: &Host, given: &[&[u32]], count: usize) {
    let mut lowered = addressed(shader);
    lower(&mut lowered, host);
    let read = read_back(&lowered, host);
    for given in given {
        assert_eq!(
            computed(&read, host.root, given, count),
            computed(&lowered, IN_PUSH_CONSTANTS, given, count),
            "for {given:x?}"
        );
    }
}

#[test]
fn whole_numbers_of_every_width_are_computed_alike() {
    let given: [&[u32]; 4] = [
        &[7, 0, 3, 0, 5, 0],
        &[0xffff_fff9, 0xffff_ffff, 2, 0, 1, 0],
        &[0x8000_0000, 0x8000_0000, 0, 0, 0, 0],
        &[0x1234_5678, 0x9abc_def0, 0x77, 1, 9, 0],
    ];
    for host in [HOST, PLAIN_HOST] {
        for width in [Width::W8, Width::W16, Width::W32, Width::W64] {
            let alus = [&WHOLE[..], &SHIFTS].concat();
            assert_same_lowered(all_of(&alus, width), &host, &given, 2 * alus.len());
        }
    }
}

#[test]
fn floats_of_every_width_are_computed_alike() {
    let doubles: [[f64; 3]; 4] = [
        [1.5, -2.25, 0.5],
        [100.75, 3.0, -7.0],
        [0.0, 1.0, 0.0],
        [-0.375, -0.375, 2.0],
    ];
    for host in [HOST, PLAIN_HOST] {
        for width in [Width::W16, Width::W32, Width::W64] {
            let given: Vec<Vec<u32>> = doubles
                .iter()
                .map(|three| {
                    three
                        .iter()
                        .map(|&value| crate::fold::float_bits(value, width))
                        .flat_map(|bits| [bits as u32, (bits >> 32) as u32])
                        .collect()
                })
                .collect();
            let given: Vec<&[u32]> = given.iter().map(Vec::as_slice).collect();
            let count = 2 * FRACTIONAL.len();
            assert_same_lowered(all_of(&FRACTIONAL, width), &host, &given, count);
        }
    }
}

#[test]
fn numbers_change_width_alike() {
    let whole = [Width::W8, Width::W16, Width::W32, Width::W64];
    let fractional = [Width::W16, Width::W32, Width::W64];
    let mut changes = Vec::new();
    for from in whole {
        changes.extend(whole.map(|to| (Alu::UToU, from, to)));
        changes.extend(whole.map(|to| (Alu::SToS, from, to)));
        changes.extend(fractional.map(|to| (Alu::UToF, from, to)));
        changes.extend(fractional.map(|to| (Alu::SToF, from, to)));
    }
    for from in fractional {
        changes.extend(fractional.map(|to| (Alu::FToF, from, to)));
        changes.extend(whole.map(|to| (Alu::FToS, from, to)));
        changes.extend(whole.map(|to| (Alu::FToU, from, to)));
    }
    for host in [HOST, PLAIN_HOST] {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        for (place, &(alu, from, to)) in (0..).zip(&changes) {
            let value = given_value(&mut builder, 0, from);
            let changed = builder.alu_to(alu, &[value], to);
            hand_over(&mut builder, place, changed);
        }
        let given: [&[u32]; 4] = [
            &[200, 0],
            &[0xffff_ff85, 0xffff_ffff],
            &[0x4248_4248, 0x4059_0000],
            &[0xc2c8_0000, 0xc059_0000],
        ];
        assert_same_lowered(builder.finish(), &host, &given, 2 * changes.len());
    }
}

/// Goes round two loops inside a block and leaves them for each of the labels around them.
fn leaping() -> Shader {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let [zero, one, five] = [0, 1, 5].map(|number| builder.integer(number));
    let [first, second, limit] = [0, 1, 2].map(|index| read_word(&mut builder, index));
    let out = builder.begin_block();
    let (outer, carried) = builder.begin_loop(vec![zero, zero]);
    let [i, sum] = [0, 1].map(|index| carried.get(index).unwrap());
    let is_done = builder.alu(Alu::ULess, &[five, i]);
    builder.begin_if(is_done);
    builder.branch(out, vec![sum]);
    builder.end();
    let next = builder.iadd(i, one);
    let (inner, turned) = builder.begin_loop(vec![zero, sum]);
    let [j, inner_sum] = [0, 1].map(|index| turned.get(index).unwrap());
    let more = builder.iadd(inner_sum, j);
    let place = builder.alu(Alu::Xor, &[i, j]);
    let goes_out = builder.alu(Alu::IEqual, &[place, first]);
    builder.begin_if(goes_out);
    builder.branch(out, vec![more]);
    builder.end();
    let goes_on = builder.alu(Alu::IEqual, &[j, second]);
    builder.begin_if(goes_on);
    let ten = builder.iadd_constant(more, 10);
    builder.branch(outer, vec![next, ten]);
    builder.end();
    let again = builder.alu(Alu::ULess, &[j, limit]);
    let beyond = builder.iadd(j, one);
    builder.begin_if(again);
    builder.branch(inner, vec![beyond, more]);
    builder.end();
    builder.effect(Kind::Yield(vec![more]));
    let summed = builder.end_with([Width::W32]).first;
    builder.branch(outer, vec![next, summed]);
    builder.effect_unless_ended(Kind::Unreachable);
    builder.end_with([Width::W32]);
    builder.effect_unless_ended(Kind::Unreachable);
    let result = builder.end_with([Width::W32]).first;
    write_word(&mut builder, 0, result);
    builder.finish()
}

trait Endings {
    fn effect_unless_ended(&mut self, kind: Kind);
}

impl Endings for Builder {
    fn effect_unless_ended(&mut self, kind: Kind) {
        if !self.is_ended() {
            self.effect(kind);
        }
    }
}

#[test]
fn a_branch_out_of_several_loops_finds_its_way() {
    let mut given = Vec::new();
    for first in [0, 3, 6, 9] {
        for second in [0, 2, 7] {
            for limit in [0, 3] {
                given.push([first, second, limit]);
            }
        }
    }
    let given: Vec<&[u32]> = given.iter().map(<[u32; 3]>::as_slice).collect();
    assert_same(leaping(), &HOST, &given, 1);
}

#[test]
fn both_sides_of_a_choice_hand_on_values() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let value = read_word(&mut builder, 0);
    let seven = builder.integer(7);
    let is_small = builder.alu(Alu::ULess, &[value, seven]);
    builder.begin_if(is_small);
    let half = builder.alu_to(Alu::UToF, &[value], Width::W32);
    let double = builder.fadd(half, half);
    builder.effect(Kind::Yield(vec![double, is_small]));
    builder.begin_else();
    let less = builder.alu(Alu::ISub, &[value, seven]);
    let none = builder.truth(false);
    builder.effect(Kind::Yield(vec![less, none]));
    let results = builder.end_with([Width::W32, Width::Bool]);
    hand_over(&mut builder, 0, results.get(0).unwrap());
    hand_over(&mut builder, 1, results.get(1).unwrap());
    assert_same(builder.finish(), &HOST, &[&[3], &[7], &[90]], 4);
}

fn access(space: Space, address: Value) -> Kind {
    Kind::Read {
        space,
        address,
        alignment: 4,
        access: Access::default(),
    }
}

#[test]
fn a_shader_s_own_memory_keeps_what_is_put_there() {
    for host in [HOST, PLAIN_HOST] {
        for space in [Space::Shared, Space::Scratch] {
            let mut shader = Shader::new(Stage::Compute);
            shader.shared_bytes = 32;
            shader.scratch_bytes = 32;
            shader.constant_data = (0..32).collect();
            shader.locals.push(LocalArray {
                width: Width::W16,
                length: 4,
            });
            let mut builder = Builder::new(shader);
            let place = read_word(&mut builder, 0);
            let bytes = builder.imul_constant(place, 4);
            let value = read_word(&mut builder, 1);
            let wide = builder.alu(Alu::Join, &[value, place]);
            builder.effect(Kind::Write {
                space,
                address: bytes,
                values: Few::new(&[wide, value]),
                alignment: 4,
                access: Access::default(),
            });
            let back = builder.one(access(space, bytes), Width::W64);
            hand_over(&mut builder, 0, back);
            let known = builder.one(access(Space::Constants, bytes), Width::W32);
            hand_over(&mut builder, 1, known);
            let short = builder.alu_to(Alu::UToU, &[value], Width::W16);
            builder.write_local(crate::ir::Local(0), place, short);
            let short = builder.read_local(crate::ir::Local(0), place);
            hand_over(&mut builder, 2, short);
            let given: [&[u32]; 2] = [&[0, 0x1234_5678], &[3, 0xffff_0001]];
            assert_same_lowered(builder.finish(), &host, &given, 6);
        }
    }
}

#[test]
fn constants_past_their_end_are_zero() {
    let mut shader = Shader::new(Stage::Compute);
    shader.constant_data = vec![1, 2, 3, 4, 5];
    let mut builder = Builder::new(shader);
    let address = read_word(&mut builder, 0);
    let value = builder.one(access(Space::Constants, address), Width::W32);
    write_word(&mut builder, 0, value);
    assert_same(builder.finish(), &HOST, &[&[0], &[4], &[8], &[4000]], 1);
}

#[test]
fn atomic_operations_leave_and_return_the_same() {
    let operations = [
        AtomicOperation::IAdd,
        AtomicOperation::UMin,
        AtomicOperation::UMax,
        AtomicOperation::SMin,
        AtomicOperation::SMax,
        AtomicOperation::And,
        AtomicOperation::Or,
        AtomicOperation::Xor,
        AtomicOperation::Exchange,
        AtomicOperation::CompareExchange,
        AtomicOperation::FAdd,
        AtomicOperation::FMin,
        AtomicOperation::FMax,
        AtomicOperation::Load,
    ];
    for host in [HOST, PLAIN_HOST] {
        for space in [Space::Shared, Space::Global] {
            let mut shader = Shader::new(Stage::Compute);
            shader.shared_bytes = 8;
            let mut builder = Builder::new(shader);
            let zero = builder.integer(0);
            let address = match space {
                Space::Global => {
                    let at = builder.integer(16);
                    builder.one(access(Space::PushConstant, at), Width::W64)
                }
                _ => zero,
            };
            let [old, value, compare] = [0, 1, 2].map(|index| read_word(&mut builder, index));
            for (place, &operation) in (0..).zip(&operations) {
                builder.effect(Kind::Write {
                    space,
                    address,
                    values: Few::new(&[old]),
                    alignment: 4,
                    access: Access {
                        coherent: true,
                        ..Access::default()
                    },
                });
                let kind = Kind::Atomic {
                    space,
                    operation,
                    address,
                    value,
                    compare: (operation == AtomicOperation::CompareExchange).then_some(compare),
                };
                let returned = builder.one(kind, Width::W32);
                write_word(&mut builder, 2 * place, returned);
                let left = builder.one(access(space, address), Width::W32);
                write_word(&mut builder, 2 * place + 1, left);
            }
            let given: [&[u32]; 3] = [
                &[5, 9, 5],
                &[0x3f80_0000, 0x4000_0000, 1],
                &[0xffff_fff0, 3, 0],
            ];
            let count = 2 * operations.len();
            assert_same_lowered(builder.finish(), &host, &given, count);
        }
    }
}

#[test]
fn wide_and_narrow_values_share_the_workgroup_s_memory() {
    let mut shader = Shader::new(Stage::Compute);
    shader.shared_bytes = 16;
    let mut builder = Builder::new(shader);
    let value = given_value(&mut builder, 0, Width::W64);
    let address = builder.integer(8);
    builder.one(
        Kind::Atomic {
            space: Space::Shared,
            operation: AtomicOperation::Exchange,
            address,
            value,
            compare: None,
        },
        Width::W64,
    );
    let words = write(&addressed(builder.finish()), &HOST).unwrap();
    assert_well_formed(&words);
    let layouts = super::number::capability::WORKGROUP_MEMORY_EXPLICIT_LAYOUT;
    assert!(has_capability(&words, layouts));
}

#[test]
fn a_program_s_constants_are_found_behind_one_address() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let offset = builder.integer(4);
    let place = read_word(&mut builder, 0);
    let table = builder.one(access(Space::Table(0), place), Width::W32);
    write_word(&mut builder, 0, table);
    let pushed = builder.one(access(Space::PushConstant, offset), Width::W32);
    write_word(&mut builder, 1, pushed);
    let shader = addressed(builder.finish());
    for root in [Root::Pushed { tables: 16 }, Root::InMemory { tables: 16 }] {
        let host = Host { root, ..HOST };
        let read = read_back(&shader, &host);
        assert_eq!(computed(&read, root, &[4, 77, 78], 2), [77, 0]);
    }
}

fn table(class: BindingClass, offset: Value) -> Resource {
    Resource::Table {
        class,
        table: 0,
        offset,
        divergent: true,
    }
}

fn kinds_of(shader: &Shader, wanted: impl Fn(&Kind) -> bool) -> Vec<Kind> {
    let mut found = Vec::new();
    shader.body.for_each(&mut |operation| {
        if wanted(&operation.kind) {
            found.push(operation.kind.clone());
        }
    });
    found
}

const FLAT_IMAGE: ImageShape = ImageShape {
    dimension: Dimension::Two,
    arrayed: false,
    multisampled: false,
};

fn colour_shader() -> Shader {
    let mut shader = Shader::new(Stage::Fragment);
    shader.inputs.push(Varying::float(0, 0b1111));
    shader.outputs.push(Varying::float(0, 0b1111));
    shader
}

fn read_place(builder: &mut Builder, count: usize) -> Vec<Value> {
    let kind = Kind::ReadInput {
        slot: 0,
        component: 0,
        index: None,
        vertex: None,
        place: InputPlace::Declared,
    };
    builder.several(kind, Width::W32, count)
}

fn write_colour(builder: &mut Builder, values: &[Value]) {
    builder.effect(Kind::WriteOutput {
        slot: 0,
        component: 0,
        index: None,
        vertex: None,
        values: Few::new(values),
    });
}

#[test]
fn samples_keep_how_they_choose_their_level() {
    let mut builder = Builder::new(colour_shader());
    let place = read_place(&mut builder, 4);
    let offset = builder.integer(64);
    let whole = builder.integer(3);
    let coordinates = Few::new(&place[..2]);
    let levels = [
        Level::Implicit,
        Level::Bias(place[2]),
        Level::Explicit(place[3]),
        Level::Gradient(coordinates, coordinates),
        Level::Base,
    ];
    let mut sum = builder.float(0.0, Width::W32);
    for level in levels {
        let sample = Sample {
            kind: SampleKind::Filter,
            image: table(BindingClass::Sampled, offset),
            sampler: Some(table(BindingClass::Sampler, offset)),
            shape: FLAT_IMAGE,
            number: Number::Float,
            coordinates,
            level,
            compare: None,
            offset: Few::new(&[whole, whole]),
            sample: None,
            least_level: None,
            residency: false,
        };
        let texel = builder.several(Kind::Sample(Box::new(sample)), Width::W32, 4);
        sum = builder.fadd(sum, texel[1]);
    }
    write_colour(&mut builder, &[sum]);
    let read = read_back(&builder.finish(), &HOST);
    let samples = kinds_of(&read, |kind| matches!(kind, Kind::Sample(_)));
    let found: Vec<Level> = samples
        .iter()
        .map(|kind| match kind {
            Kind::Sample(sample) => {
                assert_eq!(sample.shape, FLAT_IMAGE);
                assert_eq!(sample.offset.as_slice().len(), 2);
                assert!(matches!(
                    sample.image,
                    Resource::Binding {
                        set: super::HEAP_SET,
                        binding: 0,
                        index: Some(_),
                        divergent: true,
                        ..
                    }
                ));
                sample.level
            }
            _ => unreachable!(),
        })
        .collect();
    let [implicit, bias, explicit, gradient, base] = found[..] else {
        panic!("{} samples", found.len());
    };
    assert_eq!(implicit, Level::Implicit);
    assert!(matches!(bias, Level::Bias(_)));
    assert!(matches!(explicit, Level::Explicit(_)));
    assert!(matches!(gradient, Level::Gradient(..)));
    assert!(matches!(base, Level::Explicit(_)));
}

#[test]
fn every_way_to_use_an_image_is_written() {
    let mut builder = Builder::new(colour_shader());
    let place = read_place(&mut builder, 2);
    let offset = builder.integer(8);
    let texel_place: Vec<Value> = place
        .iter()
        .map(|&axis| builder.alu_to(Alu::FToS, &[axis], Width::W32))
        .collect();
    let image = ImageAccess {
        image: table(BindingClass::Storage, offset),
        shape: FLAT_IMAGE,
        number: Number::Unsigned,
        format: None,
        coordinates: Few::new(&texel_place),
        sample: None,
        access: Access {
            coherent: true,
            ..Access::default()
        },
    };
    let read = builder.several(Kind::ReadImage(Box::new(image.clone())), Width::W32, 4);
    builder.effect(Kind::WriteImage(Box::new(image.clone()), Few::new(&read)));
    let atomic = Kind::AtomicImage {
        image: Box::new(image),
        operation: AtomicOperation::IAdd,
        value: read[0],
        compare: None,
    };
    let old = builder.one(atomic, Width::W32);
    let sizes = builder.several(
        Kind::QueryImage {
            image: table(BindingClass::Sampled, offset),
            shape: FLAT_IMAGE,
            query: ImageQuery::Size,
            level: None,
        },
        Width::W32,
        2,
    );
    let sample = |kind: SampleKind, coordinates: &[Value], compare: Option<Value>| Sample {
        kind,
        image: table(BindingClass::Sampled, offset),
        sampler: (kind != SampleKind::Fetch).then_some(table(BindingClass::Sampler, offset)),
        shape: FLAT_IMAGE,
        number: Number::Float,
        coordinates: Few::new(coordinates),
        level: Level::Base,
        compare,
        offset: Few::new(&texel_place),
        sample: None,
        least_level: None,
        residency: false,
    };
    let gather = sample(SampleKind::Gather(2), &place, None);
    let gathered = builder.several(Kind::Sample(Box::new(gather)), Width::W32, 4);
    let fetch = sample(SampleKind::Fetch, &texel_place, None);
    let fetched = builder.several(Kind::Sample(Box::new(fetch)), Width::W32, 4);
    let shadow = Sample {
        offset: Few::EMPTY,
        ..sample(SampleKind::Filter, &place, Some(place[0]))
    };
    let shadow = builder.one(Kind::Sample(Box::new(shadow)), Width::W32);
    let sum = builder.fadd(gathered[3], fetched[0]);
    let count = builder.iadd(old, sizes[1]);
    let count = builder.alu_to(Alu::UToF, &[count], Width::W32);
    write_colour(&mut builder, &[sum, shadow, count]);
    let read = read_back(&builder.finish(), &HOST);
    let is_image = |kind: &Kind| {
        matches!(
            kind,
            Kind::ReadImage(_)
                | Kind::WriteImage(..)
                | Kind::AtomicImage { .. }
                | Kind::QueryImage { .. }
                | Kind::Sample(_)
        )
    };
    let found: BTreeSet<&str> = kinds_of(&read, is_image)
        .iter()
        .map(|kind| match kind {
            Kind::ReadImage(_) => "read",
            Kind::WriteImage(..) => "write",
            Kind::AtomicImage { .. } => "atomic",
            Kind::QueryImage { .. } => "query",
            Kind::Sample(sample) => match (sample.kind, sample.compare) {
                (SampleKind::Gather(2), None) => "gather",
                (SampleKind::Fetch, None) => "fetch",
                (SampleKind::Filter, Some(_)) => "shadow",
                _ => "another",
            },
            _ => unreachable!(),
        })
        .collect();
    let wanted = [
        "atomic", "fetch", "gather", "query", "read", "shadow", "write",
    ];
    assert!(found.iter().copied().eq(wanted), "{found:?}");
}

#[test]
fn an_unplaced_resource_is_refused() {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let value = read_word(&mut builder, 0);
    write_word(&mut builder, 0, value);
    assert_eq!(write(&builder.finish(), &HOST), Err(Unwritable::Unplaced));
}

fn scalars(varyings: &[Varying]) -> BTreeSet<(u16, u8, String)> {
    let mut all = BTreeSet::new();
    for varying in varyings {
        for component in (0..4).filter(|component| varying.components >> component & 1 != 0) {
            let how = format!(
                "{:?} {:?} {} {}",
                varying.interpolation, varying.sampling, varying.float, varying.signed
            );
            all.insert((varying.slot, component, how));
        }
    }
    all
}

#[test]
fn inputs_keep_how_they_are_interpolated() {
    let mut shader = Shader::new(Stage::Fragment);
    let float = Varying::float(1, 0b0011);
    shader.inputs = vec![
        float,
        Varying {
            slot: 2,
            interpolation: Interpolation::Linear,
            sampling: Sampling::Centroid,
            ..float
        },
        Varying {
            slot: 3,
            interpolation: Interpolation::Flat,
            float: false,
            signed: true,
            ..float
        },
        Varying {
            slot: 4,
            interpolation: Interpolation::Flat,
            ..float
        },
    ];
    shader.outputs.push(Varying::float(0, 0b1111));
    let mut builder = Builder::new(shader);
    let mut sum = builder.float(0.0, Width::W32);
    for slot in 1..5 {
        let kind = Kind::ReadInput {
            slot,
            component: 0,
            index: None,
            vertex: None,
            place: match slot {
                1 => InputPlace::Centroid,
                _ => InputPlace::Declared,
            },
        };
        for value in builder.several(kind, Width::W32, 2) {
            sum = builder.fadd(sum, value);
        }
    }
    write_colour(&mut builder, &[sum, sum, sum, sum]);
    let shader = builder.finish();
    let read = read_back(&shader, &HOST);
    assert_eq!(scalars(&read.inputs), scalars(&shader.inputs));
    let places = kinds_of(&read, |kind| {
        matches!(
            kind,
            Kind::ReadInput {
                slot: 1,
                place: InputPlace::Centroid,
                ..
            }
        )
    });
    assert!(!places.is_empty());
}

fn write_slot(builder: &mut Builder, slot: u16, vertex: Option<Value>, values: &[Value]) {
    builder.effect(Kind::WriteOutput {
        slot,
        component: 0,
        index: None,
        vertex,
        values: Few::new(values),
    });
}

#[test]
fn captured_outputs_go_to_their_buffers() {
    let mut shader = Shader::new(Stage::Vertex);
    shader.outputs = vec![
        Varying::float(slot::POSITION, 0b1111),
        Varying::float(5, 0b0011),
    ];
    let capture = |slot, components, buffer, offset| Capture {
        slot,
        component: 0,
        components,
        buffer,
        offset,
        stream: 0,
    };
    shader.captures = vec![
        capture(slot::POSITION, 4, 0, 0),
        capture(5, 2, 1, 8),
        capture(5, 1, 0, 16),
    ];
    shader.capture_strides = [20, 16, 0, 0];
    let mut builder = Builder::new(shader);
    let one = builder.float(1.0, Width::W32);
    write_slot(&mut builder, slot::POSITION, None, &[one; 4]);
    write_slot(&mut builder, 5, None, &[one; 2]);
    let read = read_back(&builder.finish(), &HOST);
    let mut found: Vec<(u8, u32)> = read
        .captures
        .iter()
        .flat_map(|capture| {
            (0..u32::from(capture.components))
                .map(|further| (capture.buffer, capture.offset + 4 * further))
        })
        .collect();
    found.sort_unstable();
    let wanted = [(0, 0), (0, 4), (0, 8), (0, 12), (0, 16), (1, 8), (1, 12)];
    assert_eq!(found, wanted);
    assert_eq!(read.capture_strides, [20, 16, 0, 0]);
}

#[test]
fn each_stage_says_how_it_is_run() {
    let position = Varying::float(slot::POSITION, 0b1111);
    let mut shaders = Vec::new();
    for stage in [
        Stage::TessellationControl,
        Stage::TessellationEvaluation,
        Stage::Geometry,
        Stage::Mesh,
    ] {
        let mut shader = Shader::new(stage);
        shader.execution.vertices = 3;
        shader.execution.primitives = 1;
        shader.execution.workgroup = [4, 1, 1];
        shader.outputs.push(position);
        if stage != Stage::Mesh {
            shader.inputs.push(position);
        }
        match stage {
            Stage::TessellationControl => {
                shader
                    .outputs
                    .push(Varying::float(slot::TESS_LEVEL_OUTER, 0b0111));
                shader
                    .outputs
                    .push(Varying::float(slot::TESS_LEVEL_INNER, 0b0001));
            }
            Stage::Mesh => shader.outputs.push(Varying {
                float: false,
                per_primitive: true,
                interpolation: Interpolation::Flat,
                ..Varying::float(slot::PRIMITIVE_INDICES, 0b0111)
            }),
            Stage::Geometry => shader.execution.output = Topology::TriangleStrip,
            _ => {}
        }
        let mut builder = Builder::new(shader);
        let [zero, one, two] = [0, 1, 2].map(|number| builder.integer(number));
        let mut values = vec![builder.float(1.0, Width::W32); 4];
        if stage != Stage::Mesh {
            let kind = Kind::ReadInput {
                slot: slot::POSITION,
                component: 0,
                index: None,
                vertex: Some(zero),
                place: InputPlace::Declared,
            };
            values = builder.several(kind, Width::W32, 4);
        }
        if stage == Stage::Mesh {
            builder.effect(Kind::SetMeshOutputs {
                vertices: two,
                primitives: one,
            });
            write_slot(
                &mut builder,
                slot::PRIMITIVE_INDICES,
                Some(zero),
                &[zero, one, two],
            );
        }
        let vertex = match stage {
            Stage::TessellationControl => Some(builder.system(SystemValue::InvocationId)),
            Stage::Mesh => Some(zero),
            _ => None,
        };
        write_slot(&mut builder, slot::POSITION, vertex, &values);
        match stage {
            Stage::TessellationControl => {
                write_slot(&mut builder, slot::TESS_LEVEL_OUTER, None, &values[..3]);
                write_slot(&mut builder, slot::TESS_LEVEL_INNER, None, &values[..1]);
            }
            Stage::Geometry => {
                builder.effect(Kind::EmitVertex { stream: 0 });
                builder.effect(Kind::EndPrimitive { stream: 0 });
            }
            _ => {}
        }
        shaders.push(builder.finish());
    }
    for shader in shaders {
        let read = read_back(&shader, &HOST);
        assert_eq!(read.stage, shader.stage);
        if shader.stage != Stage::TessellationEvaluation {
            assert_eq!(read.execution.vertices, 3, "{:?}", shader.stage);
        }
        assert_eq!(
            read.outputs.iter().map(|varying| varying.slot).max(),
            shader.outputs.iter().map(|varying| varying.slot).max()
        );
    }
}

#[test]
fn invocations_meet_as_they_did() {
    let mut shader = Shader::new(Stage::Compute);
    shader.execution.workgroup = [4, 2, 1];
    let mut builder = Builder::new(shader);
    let value = read_word(&mut builder, 0);
    let is_set = builder.is_nonzero(value);
    let ask = |operation, value, index, cluster| Kind::Subgroup {
        operation,
        value,
        index,
        cluster,
    };
    let one = builder.integer(1);
    let mut place = 0;
    let kinds = [
        (ask(SubgroupOperation::Elect, None, None, 0), Width::Bool),
        (
            ask(SubgroupOperation::All, Some(is_set), None, 0),
            Width::Bool,
        ),
        (
            ask(SubgroupOperation::AllEqual, Some(value), None, 0),
            Width::Bool,
        ),
        (
            ask(SubgroupOperation::BroadcastFirst, Some(value), None, 0),
            Width::W32,
        ),
        (
            ask(SubgroupOperation::Read, Some(value), Some(one), 0),
            Width::W32,
        ),
        (
            ask(
                SubgroupOperation::Reduce(Combine::FAdd),
                Some(value),
                None,
                0,
            ),
            Width::W32,
        ),
        (
            ask(
                SubgroupOperation::Reduce(Combine::Xor),
                Some(is_set),
                None,
                4,
            ),
            Width::Bool,
        ),
        (
            ask(
                SubgroupOperation::ExclusiveScan(Combine::SMin),
                Some(value),
                None,
                0,
            ),
            Width::W32,
        ),
        (
            ask(SubgroupOperation::QuadSwapDiagonal, Some(value), None, 0),
            Width::W32,
        ),
        (
            Kind::Derivative(
                Derivative {
                    vertical: true,
                    fine: true,
                },
                value,
            ),
            Width::W32,
        ),
    ];
    let wanted: Vec<Kind> = kinds.iter().map(|(kind, _)| kind.clone()).collect();
    for (kind, width) in kinds {
        let result = builder.one(kind, width);
        hand_over(&mut builder, place, result);
        place += 1;
    }
    builder.effect(Kind::Barrier {
        execution: Some(Scope::Workgroup),
        memory: Scope::Workgroup,
        ordered: Ordered {
            shared: true,
            ..Ordered::default()
        },
    });
    let read = read_back(&addressed(builder.finish()), &HOST);
    let found = kinds_of(&read, |kind| {
        matches!(
            kind,
            Kind::Subgroup { .. } | Kind::Derivative(..) | Kind::Barrier { .. }
        )
    });
    assert_eq!(found.len(), wanted.len() + 1);
    for (found, wanted) in found.iter().zip(&wanted) {
        assert_eq!(discriminant(found), discriminant(wanted));
        if let (
            Kind::Subgroup {
                operation: found,
                cluster: found_cluster,
                ..
            },
            Kind::Subgroup {
                operation, cluster, ..
            },
        ) = (found, wanted)
        {
            assert_eq!((found, found_cluster), (operation, cluster));
        }
    }
    assert!(matches!(
        found.last(),
        Some(Kind::Barrier {
            execution: Some(Scope::Workgroup),
            memory: Scope::Workgroup,
            ordered: Ordered {
                shared: true,
                buffers: false,
                ..
            },
        })
    ));
}

#[test]
fn a_ray_is_asked_and_traced() {
    let mut shader = Shader::new(Stage::RayGeneration);
    shader.scratch_bytes = 16;
    shader.ray_queries = 1;
    let mut builder = Builder::new(shader);
    let [zero, one] = [0, 1].map(|number| builder.integer(number));
    let float = builder.float(1.0, Width::W32);
    let at = builder.integer(16);
    let address = builder.one(access(Space::PushConstant, at), Width::W64);
    let structure = Resource::At(address);
    let start = RayQuery::Start {
        query: zero,
        structure,
        flags: zero,
        mask: one,
        ray: Box::new([float; 8]),
    };
    builder.effect(Kind::RayQuery(Box::new(start)));
    builder.one(
        Kind::RayQuery(Box::new(RayQuery::Proceed { query: zero })),
        Width::Bool,
    );
    let distance = builder.one(
        Kind::RayQuery(Box::new(RayQuery::Property {
            query: zero,
            committed: true,
            property: HitProperty::Distance,
        })),
        Width::W32,
    );
    builder.effect(Kind::Write {
        space: Space::Scratch,
        address: zero,
        values: Few::new(&[distance]),
        alignment: 4,
        access: Access::default(),
    });
    builder.effect(Kind::TraceRay(Box::new(TraceRay {
        structure,
        flags: zero,
        mask: one,
        table_offset: zero,
        table_stride: zero,
        miss: zero,
        ray: [float; 8],
        payload: zero,
        payload_bytes: 8,
    })));
    let result = builder.one(access(Space::Scratch, zero), Width::W32);
    builder.effect(Kind::Write {
        space: Space::Global,
        address,
        values: Few::new(&[result]),
        alignment: 4,
        access: Access::default(),
    });
    let read = read_back(&builder.finish(), &HOST);
    let found = kinds_of(&read, |kind| {
        matches!(kind, Kind::RayQuery(_) | Kind::TraceRay(_))
    });
    assert_eq!(found.len(), 4);
    assert!(matches!(
        &found[3],
        Kind::TraceRay(trace) if trace.payload_bytes == 8
    ));
}

#[test]
fn an_unknown_label_never_meets_the_note_for_none() {
    let shader = addressed(leaping());
    let labels: Vec<Label> = kinds_of(&shader, |kind| {
        matches!(kind, Kind::Block { .. } | Kind::Loop { .. })
    })
    .iter()
    .filter_map(|kind| match kind {
        Kind::Block { label, .. } | Kind::Loop { label, .. } => Some(*label),
        _ => None,
    })
    .collect();
    assert_eq!(labels.iter().collect::<BTreeSet<_>>().len(), labels.len());
    assert!(labels.contains(&Label(0)));
}
