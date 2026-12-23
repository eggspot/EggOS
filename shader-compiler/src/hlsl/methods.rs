//! The methods of HLSL's buffers, textures and streams, and the functions that work on places
//! in them.

use super::{interface, textures};
use crate::source::assemble::Id;
use crate::source::compile::Compiler;
use crate::source::tree::{Expression, ExpressionKind, Name};
use crate::source::types::{BufferKind, BufferType, Scalar, Type};
use crate::source::value::{Held, Operand, code};
use crate::source::{Dialect, Place, Result, fault};
use alloc::rc::Rc;
use alloc::vec::Vec;

const COMPARE_EXCHANGE: u16 = 230;
const INCREMENT: u16 = 232;
const DECREMENT: u16 = 233;
const ARRAY_LENGTH: u16 = 68;
const COPY: u16 = 83;

/// What one of the `Interlocked` functions does, and whether it compares first.
fn interlocked(name: &str) -> Option<(&str, bool)> {
    let work = name.strip_prefix("Interlocked")?;
    Some(match work {
        "CompareExchange" | "CompareStore" => ("CompareExchange", true),
        work => (work, false),
    })
}

/// Runs an atomic operation, and hands out what was there before when that is asked for.
fn exchange(
    compiler: &mut Compiler<'_>,
    name: &str,
    of: Scalar,
    pointer: Id,
    given: &[Operand],
    place: Place,
) -> Result<Operand> {
    let wrong = || alloc::format!("'{name}' takes no such arguments");
    let Some((work, compares)) = interlocked(name) else {
        return fault(place, wrong());
    };
    let work = match Compiler::atomic_opcode(work, of) {
        Some(opcode) => opcode,
        None => return fault(place, wrong()),
    };
    let count = 1 + usize::from(compares);
    let (values, target) = match given.len() {
        length if length == count => (given, None),
        length if length == count + 1 => (&given[..count], given.last()),
        _ => return fault(place, wrong()),
    };
    let mut ids = Vec::with_capacity(count);
    for value in values {
        ids.push(compiler.taken(value, of, 1, place)?.id());
    }
    if work == COMPARE_EXCHANGE {
        ids.reverse();
    }
    let before = compiler.atomic(work, of, pointer, &ids);
    if let Some(target) = target {
        compiler.hand_out(target, &before, place)?;
    }
    Ok(Operand::nothing())
}

/// Calls a function whose first argument is a place, a sampler or an index; `None` when `name`
/// is none of them.
pub(super) fn of_place(
    compiler: &mut Compiler<'_>,
    name: &Name,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    if interlocked(name).is_some() {
        let Some((target, rest)) = arguments.split_first() else {
            return Ok(None);
        };
        let Some(numeric) = target.of.numeric().filter(|of| of.count() == 1) else {
            return fault(place, "an atomic operation works on a single number");
        };
        if !target.is_writable() {
            return fault(place, "an atomic operation needs a place it can write");
        }
        let pointer = match &target.held {
            Held::Texel(texel) => {
                compiler.texel_pointer(texel.image, texel.coordinates, texel.sample)
            }
            _ => compiler.pointer_to(target, place)?,
        };
        return exchange(compiler, name, numeric.of, pointer, rest, place).map(Some);
    }
    if name.starts_with("tex") {
        return textures::by_sampler(compiler, name, arguments, place);
    }
    let samples = compiler.hlsl.target_samples;
    Ok(Some(match (&**name, arguments) {
        ("CheckAccessFullyMapped", [status]) => {
            let status = compiler.taken(status, Scalar::Uint, 1, place)?;
            compiler.emitted(316, Type::scalar(Scalar::Bool), &[status.id()])
        }
        ("GetRenderTargetSampleCount", []) => compiler.number(samples),
        ("GetRenderTargetSamplePosition", [index]) => {
            let count = compiler.number(samples);
            textures::sample_place(compiler, &count, index, place)?
        }
        ("NonUniformResourceIndex", [index]) => {
            let index = compiler.taken(index, Scalar::Uint, 1, place)?;
            let own = compiler.emitted(COPY, index.of.clone(), &[index.id()]);
            compiler.hlsl.varied.insert(own.id());
            own
        }
        _ => return Ok(None),
    }))
}

/// The pointer to the word `index` words after the one at `address`.
fn word_at(
    compiler: &mut Compiler<'_>,
    buffer: Id,
    first: &Operand,
    index: u32,
    place: Place,
) -> Result<Id> {
    let index = compiler.number(index);
    let word = compiler.binary("+", first, &index, place)?;
    let zero = compiler.module.number(0);
    Ok(compiler.chain(buffer, &[zero, word.id()]))
}

/// A buffer whose bytes are counted, its words read and written.
fn raw(
    compiler: &mut Compiler<'_>,
    (buffer, is_writable): (Id, bool),
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let wrong = || alloc::format!("a buffer has no '{name}' like this");
    let word = Type::scalar(Scalar::Uint);
    let two = compiler.number(2);
    if let ("GetDimensions", [target]) = (name, arguments) {
        let words = compiler.emitted(ARRAY_LENGTH, word, &[buffer, 0]);
        let bytes = compiler.binary("<<", &words, &two, place)?;
        compiler.hand_out(target, &bytes, place)?;
        return Ok(Operand::nothing());
    }
    let Some((address, rest)) = arguments.split_first() else {
        return fault(place, wrong());
    };
    let address = compiler.taken(address, Scalar::Uint, 1, place)?;
    let first = compiler.binary(">>", &address, &two, place)?;
    let count = |rest: &str| match rest {
        "" => Some(1),
        "2" => Some(2),
        "3" => Some(3),
        "4" => Some(4),
        _ => None,
    };
    if let Some(count) = name.strip_prefix("Load").and_then(count) {
        let mut words = Vec::new();
        for index in 0..count {
            let pointer = word_at(compiler, buffer, &first, index, place)?;
            words.push(compiler.emitted(code::LOAD, word.clone(), &[pointer]));
        }
        match rest {
            [] => {}
            [status] => all_there(compiler, status, place)?,
            _ => return fault(place, wrong()),
        }
        return Ok(compiler.construct(Type::vector(Scalar::Uint, count), &words));
    }
    if !is_writable {
        return fault(place, wrong());
    }
    if let (Some(count), [value]) = (name.strip_prefix("Store").and_then(count), rest) {
        let value = compiler.taken(value, Scalar::Uint, count, place)?;
        for index in 0..count {
            let pointer = word_at(compiler, buffer, &first, index, place)?;
            let one = compiler.part(&value, index);
            compiler.effect(code::STORE, &[pointer, one.id()]);
        }
        return Ok(Operand::nothing());
    }
    if interlocked(name).is_some() {
        let pointer = word_at(compiler, buffer, &first, 0, place)?;
        return exchange(compiler, name, Scalar::Uint, pointer, rest, place);
    }
    fault(place, wrong())
}

/// Says that what a buffer gave was all there.
fn all_there(compiler: &mut Compiler<'_>, status: &Operand, place: Place) -> Result<()> {
    let there = compiler.number(1);
    compiler.hand_out(status, &there, place)
}

/// The value of a view's hidden counter before it goes up, or after it goes down.
fn counted(
    compiler: &mut Compiler<'_>,
    view: &Operand,
    is_up: bool,
    place: Place,
) -> Result<Operand> {
    let counter = compiler.counter_of(view, place)?;
    if is_up {
        return Ok(compiler.atomic(INCREMENT, Scalar::Uint, counter, &[]));
    }
    let before = compiler.atomic(DECREMENT, Scalar::Uint, counter, &[]);
    let one = compiler.number(1);
    compiler.binary("-", &before, &one, place)
}

/// A buffer of structs.
fn structured(
    compiler: &mut Compiler<'_>,
    view: &Operand,
    buffer: &Rc<BufferType>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let is_plain = buffer.kind == BufferKind::Structured;
    match (name, arguments) {
        ("Load", [index] | [index, _]) if is_plain => {
            let index = compiler.taken(index, Scalar::Uint, 1, place)?;
            let element = compiler.element(view, &index, place)?;
            let value = compiler.load(&element, place)?;
            if let [_, status] = arguments {
                all_there(compiler, status, place)?;
            }
            Ok(value)
        }
        ("GetDimensions", [count, stride]) => {
            let word = Type::scalar(Scalar::Uint);
            let length = compiler.emitted(ARRAY_LENGTH, word, &[view.id(), 0]);
            compiler.hand_out(count, &length, place)?;
            let (_, layout) = buffer.content();
            let bytes = compiler.number(layout.stride(&buffer.element));
            compiler.hand_out(stride, &bytes, place)?;
            Ok(Operand::nothing())
        }
        ("IncrementCounter", []) if is_plain && buffer.is_writable => {
            counted(compiler, view, true, place)
        }
        ("DecrementCounter", []) if is_plain && buffer.is_writable => {
            counted(compiler, view, false, place)
        }
        ("Append", [value]) if buffer.kind == BufferKind::Append => {
            let value = compiler.opened(value);
            let value = compiler.convert(&value, &buffer.element, place)?;
            let index = counted(compiler, view, true, place)?;
            let element = compiler.element(view, &index, place)?;
            compiler.store(&element, &value, place)?;
            Ok(Operand::nothing())
        }
        ("Consume", []) if buffer.kind == BufferKind::Consume => {
            let index = counted(compiler, view, false, place)?;
            let element = compiler.element(view, &index, place)?;
            compiler.load(&element, place)
        }
        _ => fault(place, alloc::format!("a buffer has no '{name}' like this")),
    }
}

/// Calls the method `name` of a resource or a stream.
pub(crate) fn call(
    compiler: &mut Compiler<'_>,
    object: &Operand,
    name: &Name,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let arguments: Vec<Operand> = arguments
        .iter()
        .map(|argument| compiler.opened(argument))
        .collect();
    match &object.of {
        Type::Image(of) => textures::call(compiler, object, *of, name, &arguments, place),
        Type::Buffer(buffer) => match buffer.kind {
            BufferKind::Raw => {
                let view = (object.id(), buffer.is_writable);
                raw(compiler, view, name, &arguments, place)
            }
            _ => structured(compiler, object, buffer, name, &arguments, place),
        },
        Type::Stream(..) => interface::of_stream(compiler, object, name, &arguments, place),
        of => {
            let text = alloc::format!("'{}' has no method '{name}'", of.said());
            fault(place, text)
        }
    }
}

/// `texture.mips[level][coordinates]` or `texture.sample[index][coordinates]`, where `whole` is
/// what stands before the last index; `None` when it is neither.
pub(crate) fn texel_of_level(
    compiler: &mut Compiler<'_>,
    whole: &Expression,
    index: &Expression,
) -> Result<Option<Operand>> {
    if compiler.dialect != Dialect::Hlsl {
        return Ok(None);
    }
    let ExpressionKind::Index(levels, level) = &whole.kind else {
        return Ok(None);
    };
    let ExpressionKind::Member(texture, name) = &levels.kind else {
        return Ok(None);
    };
    if !matches!(&**name, "mips" | "sample") {
        return Ok(None);
    }
    let texture = compiler.expression(texture)?;
    let Type::Image(of) = texture.of else {
        return Ok(None);
    };
    if of.is_multisampled != (&**name == "sample") || of.has_sampler {
        return fault(whole.place, alloc::format!("this texture has no '{name}'"));
    }
    textures::of_level(compiler, (&texture, of), level, index).map(Some)
}
