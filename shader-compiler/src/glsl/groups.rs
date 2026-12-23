//! GLSL's functions between invocations: atomic operations, barriers, subgroups, and the
//! vertices a geometry shader makes.

use crate::ir::Stage;
use crate::source::compile::Compiler;
use crate::source::types::{Scalar, Type};
use crate::source::value::order::{
    ALL_MEMORY, BUFFERS, DEVICE, IMAGES, OUTPUTS, SHARED, SUBGROUP, WORKGROUP,
};
use crate::source::value::{Operand, code};
use crate::source::{Place, Result, fault};
use alloc::vec::Vec;

/// Votes and exchanges with a scope before their arguments, or without for the older ones.
const ASKED: &[(&str, u16, bool)] = &[
    ("subgroupAll", 334, true),
    ("subgroupAny", 335, true),
    ("subgroupAllEqual", 336, true),
    ("allInvocationsARB", 4428, false),
    ("allInvocations", 4428, false),
    ("anyInvocationARB", 4429, false),
    ("anyInvocation", 4429, false),
    ("allInvocationsEqualARB", 4430, false),
    ("allInvocationsEqual", 4430, false),
    ("subgroupBroadcastFirst", 338, true),
    ("readFirstInvocationARB", 4422, false),
    ("subgroupInverseBallot", 340, true),
    ("subgroupBallotFindLSB", 343, true),
    ("subgroupBallotFindMSB", 344, true),
];

/// The same with the number of an invocation or a distance after the value.
const ASKED_AT: &[(&str, u16, bool)] = &[
    ("subgroupBroadcast", 337, true),
    ("readInvocationARB", 4432, false),
    ("subgroupBallotBitExtract", 341, true),
    ("subgroupShuffle", 345, true),
    ("subgroupShuffleXor", 346, true),
    ("subgroupShuffleUp", 347, true),
    ("subgroupShuffleDown", 348, true),
    ("subgroupQuadBroadcast", 365, true),
    ("subgroupRotate", 4431, true),
];

/// The instruction of a reduction, for floats, integers without and with a sign, and truth
/// values.
fn reduction(work: &str, of: Scalar) -> Option<u16> {
    let [float, unsigned, signed, truth] = match work {
        "Add" => [350, 349, 349, 0],
        "Mul" => [352, 351, 351, 0],
        "Min" => [355, 354, 353, 0],
        "Max" => [358, 357, 356, 0],
        "And" => [0, 359, 359, 362],
        "Or" => [0, 360, 360, 363],
        "Xor" => [0, 361, 361, 364],
        _ => return None,
    };
    let opcode = match of {
        Scalar::Bool => truth,
        of if of.is_float() => float,
        of if of.is_signed() => signed,
        _ => unsigned,
    };
    (opcode != 0).then_some(opcode)
}

fn barrier(compiler: &mut Compiler<'_>, name: &str) -> bool {
    let is_control = compiler.stage == Stage::TessellationControl;
    let (execution, memory, semantics) = match name {
        "barrier" if is_control => (Some(WORKGROUP), WORKGROUP, OUTPUTS),
        "barrier" => (Some(WORKGROUP), WORKGROUP, SHARED),
        "memoryBarrier" => (None, DEVICE, ALL_MEMORY),
        "memoryBarrierBuffer" | "memoryBarrierAtomicCounter" => (None, DEVICE, BUFFERS),
        "memoryBarrierShared" => (None, DEVICE, SHARED),
        "memoryBarrierImage" => (None, DEVICE, IMAGES),
        "groupMemoryBarrier" => (None, WORKGROUP, ALL_MEMORY),
        "subgroupBarrier" => (Some(SUBGROUP), SUBGROUP, ALL_MEMORY),
        "subgroupMemoryBarrier" => (None, SUBGROUP, ALL_MEMORY),
        "subgroupMemoryBarrierBuffer" => (None, SUBGROUP, BUFFERS),
        "subgroupMemoryBarrierShared" => (None, SUBGROUP, SHARED),
        "subgroupMemoryBarrierImage" => (None, SUBGROUP, IMAGES),
        _ => return false,
    };
    let [memory, semantics] = [memory, semantics].map(|word| compiler.module.number(word));
    match execution {
        Some(execution) => {
            let execution = compiler.module.number(execution);
            compiler.effect(224, &[execution, memory, semantics]);
        }
        None => compiler.effect(225, &[memory, semantics]),
    }
    true
}

/// Operations on atomic counters and on the numbers of buffers and shared memory.
fn atomic(
    compiler: &mut Compiler<'_>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let Some((target, values)) = arguments.split_first() else {
        return Ok(None);
    };
    let is_counter = target.of == Type::Counter;
    let work = match name.strip_prefix("atomicCounter") {
        Some(work) if is_counter => work.strip_suffix("ARB").unwrap_or(work),
        _ => match name.strip_prefix("atomic") {
            Some(work) if !is_counter => work,
            _ => return Ok(None),
        },
    };
    if is_counter {
        compiler.use_operand(target);
    }
    let of = match is_counter {
        true => Scalar::Uint,
        false => match target.of.numeric() {
            Some(numeric) if numeric.count() == 1 => numeric.of,
            _ => return Ok(None),
        },
    };
    let single = Type::scalar(of);
    if is_counter && values.is_empty() {
        return Ok(Some(match work {
            "" => compiler.emitted(code::LOAD, single, &[target.id()]),
            "Increment" => compiler.atomic(232, of, target.id(), &[]),
            "Decrement" => {
                let before = compiler.atomic(233, of, target.id(), &[]);
                let one = compiler.number(1);
                compiler.binary("-", &before, &one, place)?
            }
            _ => return Ok(None),
        }));
    }
    let name = match work {
        "CompSwap" => "CompareExchange",
        "Subtract" => "Add",
        work => work,
    };
    let Some(opcode) = Compiler::atomic_opcode(name, of) else {
        return Ok(None);
    };
    let pointer = compiler.pointer_to(target, place)?;
    let mut given: Vec<Operand> = Vec::with_capacity(values.len());
    for value in values {
        given.push(compiler.convert(value, &single, place)?);
    }
    if work == "Subtract" {
        given[0] = compiler.unary("-", &given[0], place)?;
    }
    let ids: Vec<u32> = match (&given[..], opcode) {
        ([compare, value], 230) => alloc::vec![value.id(), compare.id()],
        ([value], opcode) if opcode != 230 => alloc::vec![value.id()],
        _ => return Ok(None),
    };
    Ok(Some(compiler.atomic(opcode, of, pointer, &ids)))
}

fn geometry(
    compiler: &mut Compiler<'_>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<bool> {
    let opcode = match (name, arguments.len()) {
        ("EmitVertex", 0) => 218,
        ("EndPrimitive", 0) => 219,
        ("EmitStreamVertex", 1) => 220,
        ("EndStreamPrimitive", 1) => 221,
        _ => return Ok(false),
    };
    if compiler.stage != Stage::Geometry {
        return fault(
            place,
            alloc::format!("'{name}' belongs to geometry shaders"),
        );
    }
    if name.starts_with("Emit") {
        compiler.finish_vertex(place)?;
    }
    let mut operands = Vec::new();
    if let [stream] = arguments {
        let stream = compiler.taken(stream, Scalar::Int, 1, place)?;
        operands.push(stream.id());
    }
    compiler.effect(opcode, &operands);
    Ok(true)
}

fn subgroup(
    compiler: &mut Compiler<'_>,
    name: &str,
    values: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let scope = compiler.module.number(SUBGROUP);
    let truth = Type::scalar(Scalar::Bool);
    let one = Type::scalar(Scalar::Uint);
    let four = Type::vector(Scalar::Uint, 4);
    if let ("subgroupElect", []) = (name, values) {
        return Ok(Some(compiler.emitted(333, truth, &[scope])));
    }
    let Some(value) = values.first() else {
        return Ok(None);
    };
    match (name, values.len()) {
        ("subgroupBallot", 1) => {
            return Ok(Some(compiler.emitted(339, four, &[scope, value.id()])));
        }
        ("ballotARB", 1) => {
            let whole = compiler.emitted(339, four, &[scope, value.id()]);
            let half = compiler.shuffled(&whole, &[0, 1]);
            return Ok(Some(compiler.bitcast(&half, Type::scalar(Scalar::Uint64))));
        }
        (
            "subgroupBallotBitCount"
            | "subgroupBallotInclusiveBitCount"
            | "subgroupBallotExclusiveBitCount",
            1,
        ) => {
            let group = match name {
                "subgroupBallotBitCount" => 0,
                "subgroupBallotInclusiveBitCount" => 1,
                _ => 2,
            };
            return Ok(Some(compiler.emitted(
                342,
                one,
                &[scope, group, value.id()],
            )));
        }
        (
            "subgroupQuadSwapHorizontal" | "subgroupQuadSwapVertical" | "subgroupQuadSwapDiagonal",
            1,
        ) => {
            let direction = match name {
                "subgroupQuadSwapHorizontal" => 0,
                "subgroupQuadSwapVertical" => 1,
                _ => 2,
            };
            let direction = compiler.module.number(direction);
            let operands = [scope, value.id(), direction];
            return Ok(Some(compiler.emitted(366, value.of.clone(), &operands)));
        }
        ("subgroupClusteredRotate", 3) => {
            let by = compiler.taken(&values[1], Scalar::Uint, 1, place)?;
            let size = compiler.taken(&values[2], Scalar::Uint, 1, place)?;
            let operands = [scope, value.id(), by.id(), size.id()];
            return Ok(Some(compiler.emitted(4431, value.of.clone(), &operands)));
        }
        _ => {}
    }
    if let (Some((_, opcode, has_scope)), 1) = (
        ASKED.iter().find(|(known, ..)| *known == name),
        values.len(),
    ) {
        let of = match opcode {
            334..=336 | 340 | 4428..=4430 => truth,
            343 | 344 => one,
            _ => value.of.clone(),
        };
        let mut operands = Vec::new();
        operands.extend(has_scope.then_some(scope));
        operands.push(value.id());
        return Ok(Some(compiler.emitted(*opcode, of, &operands)));
    }
    if let (Some((_, opcode, has_scope)), [_, at]) =
        (ASKED_AT.iter().find(|(known, ..)| *known == name), values)
    {
        let at = compiler.taken(at, Scalar::Uint, 1, place)?;
        let of = match opcode {
            341 => truth,
            _ => value.of.clone(),
        };
        let mut operands = Vec::new();
        operands.extend(has_scope.then_some(scope));
        operands.extend([value.id(), at.id()]);
        return Ok(Some(compiler.emitted(*opcode, of, &operands)));
    }
    let Some(work) = name.strip_prefix("subgroup") else {
        return Ok(None);
    };
    let groups = [
        ("Inclusive", 1),
        ("Exclusive", 2),
        ("Clustered", 3),
        ("", 0),
    ];
    let Some((work, group)) = groups
        .iter()
        .find_map(|(word, group)| Some((work.strip_prefix(word)?, *group)))
    else {
        return Ok(None);
    };
    let Some(numeric) = value.of.numeric() else {
        return Ok(None);
    };
    let Some(opcode) = reduction(work, numeric.of) else {
        return Ok(None);
    };
    let mut operands = alloc::vec![scope, group, value.id()];
    match (group, values) {
        (3, [_, size]) => {
            let size = compiler.taken(size, Scalar::Uint, 1, place)?;
            operands.push(size.id());
        }
        (0..=2, [_]) => {}
        _ => return Ok(None),
    }
    Ok(Some(compiler.emitted(opcode, value.of.clone(), &operands)))
}

/// Calls a function that works between invocations; `None` when `name` is none.
pub(super) fn call(
    compiler: &mut Compiler<'_>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    if arguments.is_empty() && barrier(compiler, name)
        || geometry(compiler, name, arguments, place)?
    {
        return Ok(Some(Operand::nothing()));
    }
    match (name, arguments) {
        ("beginInvocationInterlockARB" | "beginFragmentShaderOrderingINTEL", []) => {
            compiler.effect(5364, &[]);
            return Ok(Some(Operand::nothing()));
        }
        ("endInvocationInterlockARB", []) => {
            compiler.effect(5365, &[]);
            return Ok(Some(Operand::nothing()));
        }
        ("helperInvocationEXT", []) => {
            return Ok(Some(compiler.emitted(
                5381,
                Type::scalar(Scalar::Bool),
                &[],
            )));
        }
        ("clock2x32ARB" | "clockARB", []) => {
            let scope = compiler.module.number(SUBGROUP);
            let of = match name {
                "clockARB" => Type::scalar(Scalar::Uint64),
                _ => Type::vector(Scalar::Uint, 2),
            };
            return Ok(Some(compiler.emitted(5056, of, &[scope])));
        }
        _ => {}
    }
    if name.starts_with("atomic") {
        return atomic(compiler, name, arguments, place);
    }
    let is_of_group =
        name.starts_with("subgroup") || name.contains("Invocation") || name == "ballotARB";
    if !is_of_group || name.starts_with("interpolate") {
        return Ok(None);
    }
    let values = compiler.loaded(arguments, place)?;
    if values.iter().any(|value| value.of.numeric().is_none()) {
        return Ok(None);
    }
    subgroup(compiler, name, &values, place)
}
