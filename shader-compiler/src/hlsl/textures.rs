//! Reads of textures by HLSL's methods, and by Direct3D 9's functions.

use super::combined;
use super::types::sampled;
use crate::dxbc::declare::SAMPLE_PLACES;
use crate::source::assemble::Id;
use crate::source::compile::Compiler;
use crate::source::image::{Arguments, Read, ReadKind};
use crate::source::tree::Expression;
use crate::source::types::{ImageDimension, ImageType, Numeric, Scalar, Type};
use crate::source::value::{Operand, code};
use crate::source::{Place, Result, fault};
use alloc::vec::Vec;

const SPARSE_READ: u16 = 320;

/// What comes after the sampler and the coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extra {
    Nothing,
    Bias,
    Level,
    Gradient,
    Compare,
    CompareAtZero,
}

fn read_kind(name: &str) -> Option<(ReadKind, Extra)> {
    let gathered = |rest: &str| {
        Some(ReadKind::Gather(match rest {
            "" | "Red" => 0,
            "Green" => 1,
            "Blue" => 2,
            "Alpha" => 3,
            _ => return None,
        }))
    };
    Some(match name {
        "Sample" => (ReadKind::Filter, Extra::Nothing),
        "SampleBias" => (ReadKind::Filter, Extra::Bias),
        "SampleLevel" => (ReadKind::Filter, Extra::Level),
        "SampleGrad" => (ReadKind::Filter, Extra::Gradient),
        "SampleCmp" => (ReadKind::Filter, Extra::Compare),
        "SampleCmpLevelZero" => (ReadKind::Filter, Extra::CompareAtZero),
        _ => match name.strip_prefix("GatherCmp") {
            Some("" | "Red") => (ReadKind::Gather(0), Extra::Compare),
            Some(_) => return None,
            None => (gathered(name.strip_prefix("Gather")?)?, Extra::Nothing),
        },
    })
}

/// The first `count` numbers of what a texture gives.
fn cut(compiler: &mut Compiler<'_>, value: &Operand, count: u8) -> Operand {
    let parts: Vec<u8> = (0..count).collect();
    compiler.shuffled(value, &parts)
}

/// Puts a texture and a sampler together.
fn joined(
    compiler: &mut Compiler<'_>,
    texture: &Operand,
    of: ImageType,
    sampler: &Operand,
    place: Place,
) -> Result<Id> {
    if !matches!(sampler.of, Type::Sampler { .. }) {
        return fault(place, "a texture is read with a sampler");
    }
    let both = combined(of);
    if compiler.hlsl.is_old {
        let pair = compiler.paired(texture, of, sampler, place)?;
        return Ok(compiler.loaded_image(&Operand::fixed(Type::Image(both), pair), both));
    }
    let image = compiler.loaded_image(texture, of);
    let sampler = compiler.emit(code::LOAD, &sampler.of, &[sampler.id()]);
    Ok(compiler.emit(86, &Type::Image(both), &[image, sampler]))
}

fn sample(
    compiler: &mut Compiler<'_>,
    texture: &Operand,
    of: ImageType,
    (kind, extra): (ReadKind, Extra),
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let is_unreadable =
        of.is_storage || of.is_multisampled || of.dimension == ImageDimension::Buffer;
    if is_unreadable {
        return fault(place, "this can't be read with a sampler");
    }
    let mut arguments = Arguments {
        left: arguments.iter(),
        place,
    };
    let sampler = arguments.next()?;
    let image = joined(compiler, texture, of, sampler, place)?;
    let coordinates = arguments.take(compiler, Scalar::Float, of.coordinates())?;
    let mut read = Read::new(image, combined(of), kind, coordinates);
    let axes = of.directions();
    match extra {
        Extra::Nothing => {}
        Extra::Bias => read.bias = Some(arguments.take(compiler, Scalar::Float, 1)?),
        Extra::Level => read.level = Some(arguments.take(compiler, Scalar::Float, 1)?),
        Extra::Gradient => {
            let across = arguments.take(compiler, Scalar::Float, axes)?;
            let down = arguments.take(compiler, Scalar::Float, axes)?;
            read.gradient = Some((across, down));
        }
        Extra::Compare => read.compare = Some(arguments.take(compiler, Scalar::Float, 1)?),
        Extra::CompareAtZero => {
            read.compare = Some(arguments.take(compiler, Scalar::Float, 1)?);
            read.level = Some(compiler.float(0.0));
        }
    }
    let is_gather = matches!(kind, ReadKind::Gather(_));
    let has_clamp = !is_gather && !matches!(extra, Extra::Level | Extra::CompareAtZero);
    if is_gather && arguments.left.len() >= 4 {
        let mut offsets = Vec::with_capacity(4);
        for _ in 0..4 {
            offsets.push(arguments.take(compiler, Scalar::Int, 2)?);
        }
        let of = Type::array(Type::vector(Scalar::Int, 2), Some(4));
        read.offsets = Some(compiler.construct(of, &offsets));
    } else if of.dimension != ImageDimension::Cube && arguments.has_more() {
        read.offset = Some(arguments.take(compiler, Scalar::Int, axes)?);
    }
    if has_clamp && arguments.has_more() {
        read.least_level = Some(arguments.take(compiler, Scalar::Float, 1)?);
    }
    let status = match arguments.has_more() {
        true => Some(arguments.next()?),
        false => None,
    };
    arguments.end()?;
    read.is_sparse = status.is_some();
    let (texel, there) = compiler.read_texture(&read);
    if let (Some(status), Some(there)) = (status, there) {
        compiler.hand_out(status, &there, place)?;
    }
    let is_whole = is_gather || read.compare.is_some();
    Ok(match is_whole {
        true => texel,
        false => cut(compiler, &texel, of.components),
    })
}

/// `Load`: the texel at whole coordinates.
fn load(
    compiler: &mut Compiler<'_>,
    texture: &Operand,
    of: ImageType,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let mut arguments = Arguments {
        left: arguments.iter(),
        place,
    };
    let count = of.coordinates();
    let is_buffer = of.dimension == ImageDimension::Buffer;
    let has_level = !of.is_storage && !of.is_multisampled && !is_buffer;
    let given = arguments.take(compiler, Scalar::Int, count + u32::from(has_level))?;
    let coordinates = cut(compiler, &given, count as u8);
    let image = compiler.loaded_image(texture, of);
    if of.is_storage {
        let four = Type::vector(of.of, 4);
        let operands = [image, coordinates.id()];
        let texel = match arguments.has_more() {
            false => compiler.emitted(98, four, &operands),
            true => {
                let status = arguments.next()?;
                let word = Type::scalar(Scalar::Int);
                let both = compiler.pair(word.clone(), four.clone());
                let found = compiler.emitted(SPARSE_READ, both, &operands);
                let there = compiler.extracted(&found, 0, &word);
                compiler.hand_out(status, &there, place)?;
                compiler.extracted(&found, 1, &four)
            }
        };
        arguments.end()?;
        return Ok(cut(compiler, &texel, of.components));
    }
    let mut read = Read::new(image, of, ReadKind::Fetch, coordinates);
    if of.is_multisampled {
        read.sample = Some(arguments.take(compiler, Scalar::Int, 1)?);
    } else if has_level {
        read.level = Some(compiler.part(&given, count));
    }
    let has_offset = !is_buffer && arguments.has_more();
    if has_offset {
        read.offset = Some(arguments.take(compiler, Scalar::Int, of.directions())?);
    }
    let status = match arguments.has_more() {
        true => Some(arguments.next()?),
        false => None,
    };
    arguments.end()?;
    read.is_sparse = status.is_some();
    let (texel, there) = compiler.read_texture(&read);
    if let (Some(status), Some(there)) = (status, there) {
        compiler.hand_out(status, &there, place)?;
    }
    Ok(cut(compiler, &texel, of.components))
}

/// `GetDimensions`, with or without a level before what it writes.
fn dimensions(
    compiler: &mut Compiler<'_>,
    texture: &Operand,
    of: ImageType,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let image = compiler.loaded_image(texture, of);
    let sizes = of.sizes() as usize;
    let has_levels =
        !of.is_storage && !of.is_multisampled && of.dimension != ImageDimension::Buffer;
    let word = Type::scalar(Scalar::Int);
    let (level, targets) = match arguments.split_first() {
        Some((level, rest)) if has_levels && rest.len() == sizes + 1 => {
            (Some(compiler.taken(level, Scalar::Int, 1, place)?), rest)
        }
        _ => (None, arguments),
    };
    let (outer, last) = targets.split_at(sizes.min(targets.len()));
    let more = match (last, level.is_some(), of.is_multisampled) {
        ([], false, false) => None,
        ([target], true, _) => Some((target, 106)),
        ([target], _, true) => Some((target, 107)),
        _ => return fault(place, "GetDimensions has no such arguments here"),
    };
    if outer.len() != sizes {
        return fault(place, "GetDimensions needs a place for each size");
    }
    let level = match (level, has_levels) {
        (Some(level), _) => Some(level),
        (None, true) => Some(compiler.integer(0)),
        (None, false) => None,
    };
    let size = compiler.image_size(image, of, level.as_ref());
    for (index, target) in (0..).zip(outer) {
        let one = compiler.part(&size, index);
        compiler.hand_out(target, &one, place)?;
    }
    if let Some((target, opcode)) = more {
        let value = compiler.emitted(opcode, word, &[image]);
        compiler.hand_out(target, &value, place)?;
    }
    Ok(Operand::nothing())
}

/// Where a sample lies in its pixel, from the middle; zero for one that isn't there.
pub(super) fn sample_place(
    compiler: &mut Compiler<'_>,
    count: &Operand,
    index: &Operand,
    place: Place,
) -> Result<Operand> {
    let places = match compiler.hlsl.sample_places.clone() {
        Some(places) => places,
        None => {
            let of = Type::array(Type::vector(Scalar::Float, 2), Some(31));
            let bits: Vec<u64> = SAMPLE_PLACES
                .iter()
                .flatten()
                .map(|&at| crate::dxbc::sixteenths(at).into())
                .collect();
            let value = compiler.constant(of, bits);
            let places = compiler.constant_operand(&value);
            compiler.hlsl.sample_places = Some(places.clone());
            places
        }
    };
    let count = compiler.recast(count, Scalar::Uint);
    let index = compiler.taken(index, Scalar::Uint, 1, place)?;
    let (zero, one) = (compiler.number(0), compiler.number(1));
    let first = compiler.binary("-", &count, &one, place)?;
    let own = compiler.binary("+", &first, &index, place)?;
    let is_there = compiler.binary("<", &index, &count, place)?;
    let single = Numeric::vector(Scalar::Uint, 1);
    let own = compiler.operate(code::SELECT, single, &[&is_there, &own, &zero]);
    let most = compiler.number(crate::ir::number(SAMPLE_PLACES.len()) - 1);
    let own = compiler.extended(38, Type::scalar(Scalar::Uint), &[&own, &most]);
    let found = compiler.element(&places, &own, place)?;
    compiler.load(&found, place)
}

/// Calls a method of a texture or a typed buffer.
pub(super) fn call(
    compiler: &mut Compiler<'_>,
    texture: &Operand,
    of: ImageType,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    if of.has_sampler {
        return fault(place, "a sampler has no methods");
    }
    if let Some(kind) = read_kind(name) {
        return sample(compiler, texture, of, kind, arguments, place);
    }
    match (name, arguments) {
        ("Load", _) => load(compiler, texture, of, arguments, place),
        ("GetDimensions", _) => dimensions(compiler, texture, of, arguments, place),
        ("GetSamplePosition", [index]) if of.is_multisampled => {
            let image = compiler.loaded_image(texture, of);
            let count = compiler.emitted(107, Type::scalar(Scalar::Int), &[image]);
            sample_place(compiler, &count, index, place)
        }
        ("CalculateLevelOfDetail" | "CalculateLevelOfDetailUnclamped", [sampler, coordinates]) => {
            let image = joined(compiler, texture, of, sampler, place)?;
            let given = compiler.taken(coordinates, Scalar::Float, of.directions(), place)?;
            let two = Type::vector(Scalar::Float, 2);
            let both = compiler.emitted(105, two, &[image, given.id()]);
            let part = u32::from(name.ends_with("Unclamped"));
            Ok(compiler.part(&both, part))
        }
        _ => fault(place, alloc::format!("a texture has no '{name}' like this")),
    }
}

/// `texture.mips[level][coordinates]` and `texture.sample[index][coordinates]`.
pub(super) fn of_level(
    compiler: &mut Compiler<'_>,
    (texture, of): (&Operand, ImageType),
    level: &Expression,
    coordinates: &Expression,
) -> Result<Operand> {
    let place = coordinates.place;
    let level = compiler.value(level)?;
    let level = compiler.taken(&level, Scalar::Int, 1, place)?;
    let coordinates = compiler.value(coordinates)?;
    if of.is_multisampled {
        return compiler.texel(texture, of, &coordinates, Some(level.id()), place);
    }
    let coordinates = compiler.taken(&coordinates, Scalar::Int, of.coordinates(), place)?;
    let image = compiler.loaded_image(texture, of);
    let read = Read {
        level: Some(level),
        ..Read::new(image, of, ReadKind::Fetch, coordinates)
    };
    let (texel, _) = compiler.read_texture(&read);
    Ok(cut(compiler, &texel, of.components))
}

/// Direct3D 9's functions, `tex2D` and the others: the dimension and the rest of the name.
fn old_name(name: &str) -> Option<(ImageDimension, &str)> {
    [
        ("tex1D", ImageDimension::One),
        ("tex2D", ImageDimension::Two),
        ("tex3D", ImageDimension::Three),
        ("texCUBE", ImageDimension::Cube),
    ]
    .into_iter()
    .find_map(|(word, dimension)| Some((dimension, name.strip_prefix(word)?)))
}

/// Calls one of Direct3D 9's functions for textures; `None` when `name` is none.
pub(super) fn by_sampler(
    compiler: &mut Compiler<'_>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let Some((dimension, way)) = old_name(name) else {
        return Ok(None);
    };
    let Some((sampler, rest)) = arguments.split_first() else {
        return Ok(None);
    };
    let is_line = dimension == ImageDimension::One;
    let dimension = match is_line && compiler.hlsl.is_old {
        true => ImageDimension::Two,
        false => dimension,
    };
    match sampler.of {
        Type::Sampler { .. } => {}
        Type::Image(image) if image.has_sampler && image.dimension == dimension => {}
        _ => {
            return fault(
                place,
                alloc::format!("'{name}' needs a sampler of its kind"),
            );
        }
    }
    let is_shadow = compiler.sample_with(sampler, dimension, place)?;
    let of = sampled(dimension);
    let image = compiler.loaded_image(sampler, of);
    let given_count = if is_line { 1 } else { of.directions() };
    let flat = |compiler: &mut Compiler<'_>, value: &Operand| {
        let value = compiler.load(value, place)?;
        if value.of.numeric().is_none() {
            return fault(place, "coordinates are numbers");
        }
        let mut value = compiler.taken(&value, Scalar::Float, given_count, place)?;
        if of.directions() > given_count {
            let zero = compiler.float(0.0);
            value = compiler.construct(Type::vector(Scalar::Float, 2), &[value, zero]);
        }
        Ok(value)
    };
    let (coordinates, gradient) = match (way, rest) {
        ("" | "bias" | "lod" | "proj", [coordinates]) => (coordinates, None),
        ("" | "grad", [coordinates, across, down]) => {
            let across = flat(compiler, across)?;
            let down = flat(compiler, down)?;
            (coordinates, Some((across, down)))
        }
        _ => return Ok(None),
    };
    let has_fourth = matches!(way, "bias" | "lod" | "proj");
    let given = match has_fourth {
        true => compiler.taken(coordinates, Scalar::Float, 4, place)?,
        false => compiler.load(coordinates, place)?,
    };
    let mut place_of = flat(compiler, &given)?;
    let mut depth = match (is_shadow, given.count() >= 3) {
        (true, true) => {
            let depth = compiler.part(&given, 2);
            Some(compiler.recast(&depth, Scalar::Float))
        }
        (true, false) => Some(compiler.float(0.0)),
        _ => None,
    };
    let fourth = has_fourth.then(|| compiler.part(&given, 3));
    if let ("proj", Some(divisor)) = (way, &fourth) {
        place_of = compiler.binary("/", &place_of, divisor, place)?;
        depth = match depth {
            Some(depth) => Some(compiler.binary("/", &depth, divisor, place)?),
            None => None,
        };
    }
    let mut read = Read {
        gradient,
        compare: depth,
        ..Read::new(image, of, ReadKind::Filter, place_of)
    };
    match way {
        "bias" => read.bias = fourth,
        "lod" => read.level = fourth,
        _ => {}
    }
    let (texel, _) = compiler.read_texture(&read);
    Ok(Some(match is_shadow {
        true => compiler.spread(&texel, Numeric::vector(Scalar::Float, 4)),
        false => texel,
    }))
}
