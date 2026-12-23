//! GLSL's functions for textures and images, by their old names and their new ones.

use crate::source::compile::Compiler;
use crate::source::image::{Arguments, Read, ReadKind};
use crate::source::types::{ImageDimension, ImageType, Numeric, Scalar, Type};
use crate::source::value::{Operand, code};
use crate::source::{Place, Result, fault};
use alloc::vec::Vec;

/// What the name of a function that reads a texture asks for.
#[derive(Debug, Clone, Copy, Default)]
struct Asked {
    /// `shadow2D`: the comparison's result as a colour.
    is_shadow_colour: bool,
    /// The name says the dimension, so a bias may follow and the texture was of a kind.
    is_old: bool,
    is_projected: bool,
    has_level: bool,
    has_gradient: bool,
    has_offset: bool,
    has_offsets: bool,
    is_gather: bool,
    is_fetch: bool,
    has_least_level: bool,
    is_sparse: bool,
}

const DIMENSIONS: [&str; 11] = [
    "2DRect",
    "2DMSArray",
    "2DMS",
    "1DArray",
    "2DArray",
    "CubeArray",
    "1D",
    "2D",
    "3D",
    "Cube",
    "Buffer",
];

fn asked(name: &str) -> Option<Asked> {
    let mut asked = Asked::default();
    let mut rest = ["ARB", "EXT", "OES", "NV", "AMD"]
        .iter()
        .find_map(|end| name.strip_suffix(end))
        .unwrap_or(name);
    if let Some(inner) = rest.strip_prefix("sparse") {
        asked.is_sparse = true;
        rest = inner;
    }
    rest = match rest {
        _ if rest.starts_with("texelFetch") => {
            asked.is_fetch = true;
            &rest["texelFetch".len()..]
        }
        _ if rest.starts_with("TexelFetch") => {
            asked.is_fetch = true;
            &rest["TexelFetch".len()..]
        }
        _ if rest.starts_with("texture") || rest.starts_with("Texture") => &rest["texture".len()..],
        _ if rest.starts_with("shadow") => {
            asked.is_shadow_colour = true;
            &rest["shadow".len()..]
        }
        _ => return None,
    };
    if let Some(inner) = DIMENSIONS.iter().find_map(|word| rest.strip_prefix(word)) {
        asked.is_old = true;
        rest = inner;
    } else if asked.is_shadow_colour {
        return None;
    }
    let words = [
        ("Proj", 0),
        ("Gather", 1),
        ("Lod", 2),
        ("Grad", 3),
        ("Offsets", 4),
        ("Offset", 5),
        ("Clamp", 6),
    ];
    while !rest.is_empty() {
        let (word, kind) = words.iter().find(|(word, _)| rest.starts_with(word))?;
        rest = &rest[word.len()..];
        match kind {
            0 => asked.is_projected = true,
            1 => asked.is_gather = true,
            2 => asked.has_level = true,
            3 => asked.has_gradient = true,
            4 => asked.has_offsets = true,
            5 => asked.has_offset = true,
            _ => asked.has_least_level = true,
        }
    }
    Some(asked)
}

/// The coordinates and what to compare with, from the vector that has both.
fn split_place(
    compiler: &mut Compiler<'_>,
    given: &Operand,
    of: ImageType,
    asked: Asked,
    place: Place,
) -> Result<(Operand, Option<Operand>)> {
    let float = compiler.recast(given, Scalar::Float);
    let count = of.coordinates();
    let has_compare_inside = of.is_shadow && !asked.is_gather && count < 4;
    let compare_at = count.max(2);
    let mut least = count;
    if has_compare_inside {
        least = compare_at + 1;
    }
    if asked.is_projected {
        least += 1;
    }
    if float.count() < least {
        return fault(place, "the coordinates have too few numbers");
    }
    let parts: Vec<u8> = (0..count as u8).collect();
    let mut coordinates = compiler.shuffled(&float, &parts);
    let mut compare = has_compare_inside.then(|| compiler.part(&float, compare_at));
    if asked.is_projected {
        let divisor = compiler.part(&float, float.count() - 1);
        let one = Numeric::vector(Scalar::Float, 1);
        let all = compiler.spread(&divisor, coordinates.numeric());
        let numeric = coordinates.numeric();
        coordinates = compiler.operate(code::FLOAT_DIVIDE, numeric, &[&coordinates, &all]);
        compare =
            compare.map(|compare| compiler.operate(code::FLOAT_DIVIDE, one, &[&compare, &divisor]));
    }
    Ok((coordinates, compare))
}

fn read(
    compiler: &mut Compiler<'_>,
    image: &Operand,
    of: ImageType,
    asked: Asked,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let id = compiler.loaded_image(image, of);
    let mut arguments = Arguments {
        left: arguments.iter(),
        place,
    };
    let axes = of.directions();
    let mut request = match asked.is_fetch {
        true => {
            let coordinates = arguments.take(compiler, Scalar::Int, of.coordinates())?;
            Read::new(id, of, ReadKind::Fetch, coordinates)
        }
        false => {
            let given = arguments.next()?;
            let given = compiler.load(given, place)?;
            if given.of.numeric().is_none() {
                return fault(place, "coordinates are numbers");
            }
            let (coordinates, compare) = split_place(compiler, &given, of, asked, place)?;
            let kind = match asked.is_gather {
                true => ReadKind::Gather(0),
                false => ReadKind::Filter,
            };
            Read {
                compare,
                ..Read::new(id, of, kind, coordinates)
            }
        }
    };
    if of.is_shadow && request.compare.is_none() {
        request.compare = Some(arguments.take(compiler, Scalar::Float, 1)?);
    }
    if asked.is_fetch {
        let is_flat = matches!(
            of.dimension,
            ImageDimension::Buffer | ImageDimension::Rectangle
        );
        match of.is_multisampled {
            true => request.sample = Some(arguments.take(compiler, Scalar::Int, 1)?),
            false if is_flat => {}
            false => request.level = Some(arguments.take(compiler, Scalar::Int, 1)?),
        }
    } else if asked.has_level {
        request.level = Some(arguments.take(compiler, Scalar::Float, 1)?);
    }
    if asked.has_gradient {
        let across = arguments.take(compiler, Scalar::Float, axes)?;
        let down = arguments.take(compiler, Scalar::Float, axes)?;
        request.gradient = Some((across, down));
    }
    if asked.has_offset {
        request.offset = Some(arguments.take(compiler, Scalar::Int, axes)?);
    }
    if asked.has_offsets {
        let of = Type::array(Type::vector(Scalar::Int, 2), Some(4));
        let given = arguments.next()?;
        request.offsets = Some(compiler.convert(given, &of, place)?);
    }
    if asked.has_least_level {
        request.least_level = Some(arguments.take(compiler, Scalar::Float, 1)?);
    }
    let code_target = match asked.is_sparse {
        true => Some(arguments.next()?),
        false => None,
    };
    request.is_sparse = asked.is_sparse;
    if arguments.has_more() && !asked.is_fetch {
        if asked.is_gather {
            let component = arguments.take(compiler, Scalar::Int, 1)?;
            let Some(known) = component.known().map(|bits| bits[0] as u32) else {
                return fault(place, "the component to gather is a constant");
            };
            request.kind = ReadKind::Gather(known & 3);
        } else if request.level.is_none() && request.gradient.is_none() {
            request.bias = Some(arguments.take(compiler, Scalar::Float, 1)?);
        }
    }
    arguments.end()?;
    let (texel, code) = compiler.read_texture(&request);
    if let (Some(target), Some(code)) = (code_target, code) {
        compiler.hand_out(target, &texel, place)?;
        return Ok(code);
    }
    if !asked.is_shadow_colour {
        return Ok(texel);
    }
    let one = compiler.float(1.0);
    let parts = [texel.clone(), texel.clone(), texel, one];
    Ok(compiler.construct(Type::vector(Scalar::Float, 4), &parts))
}

/// What a texture says about itself.
fn question(
    compiler: &mut Compiler<'_>,
    name: &str,
    image: &Operand,
    of: ImageType,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let int = Type::scalar(Scalar::Int);
    let has_levels = !of.is_multisampled
        && !of.is_storage
        && !matches!(
            of.dimension,
            ImageDimension::Buffer | ImageDimension::Rectangle
        );
    Ok(Some(match (name, arguments) {
        ("textureSize" | "imageSize", _) => {
            let id = compiler.loaded_image(image, of);
            let level = match (has_levels, arguments) {
                (true, [level]) => Some(compiler.taken(level, Scalar::Int, 1, place)?),
                (true, []) => return fault(place, "textureSize needs a level here"),
                _ => None,
            };
            compiler.image_size(id, of, level.as_ref())
        }
        ("textureQueryLevels", []) => {
            let id = compiler.loaded_image(image, of);
            compiler.emitted(106, int, &[id])
        }
        ("textureSamples" | "imageSamples", []) => {
            let id = compiler.loaded_image(image, of);
            compiler.emitted(107, int, &[id])
        }
        ("textureQueryLod" | "textureQueryLOD", [coordinates]) => {
            let id = compiler.loaded_image(image, of);
            let given = compiler.taken(coordinates, Scalar::Float, of.directions(), place)?;
            let of = Type::vector(Scalar::Float, 2);
            compiler.emitted(105, of, &[id, given.id()])
        }
        _ => return Ok(None),
    }))
}

/// The coordinates of a storage image's texel, and its sample.
fn texel_place(
    compiler: &mut Compiler<'_>,
    of: ImageType,
    arguments: &mut Arguments<'_>,
) -> Result<(Operand, Option<Operand>)> {
    let is_cube_array = of.dimension == ImageDimension::Cube && of.is_arrayed;
    let given = match is_cube_array {
        true => {
            let given = arguments.take(compiler, Scalar::Int, 3)?;
            let six = compiler.integer(6);
            let layer = compiler.part(&given, 2);
            let one = Numeric::vector(Scalar::Int, 1);
            let face = compiler.operate(138, one, &[&layer, &six]);
            let cube = compiler.operate(code::SIGNED_DIVIDE, one, &[&layer, &six]);
            let place = compiler.shuffled(&given, &[0, 1]);
            compiler.construct(Type::vector(Scalar::Int, 4), &[place, face, cube])
        }
        false => arguments.take(compiler, Scalar::Int, of.coordinates())?,
    };
    let sample = match of.is_multisampled {
        true => Some(arguments.take(compiler, Scalar::Int, 1)?),
        false => None,
    };
    Ok((given, sample))
}

fn of_image(
    compiler: &mut Compiler<'_>,
    name: &str,
    image: &Operand,
    of: ImageType,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let Some(work) = name.strip_prefix("image") else {
        return Ok(None);
    };
    let mut arguments = Arguments {
        left: arguments.iter(),
        place,
    };
    let texel = Type::vector(of.of, 4);
    match work {
        "Load" => {
            let (coordinates, sample) = texel_place(compiler, of, &mut arguments)?;
            arguments.end()?;
            let id = compiler.loaded_image(image, of);
            let mut operands = alloc::vec![id, coordinates.id()];
            if let Some(sample) = &sample {
                operands.extend([0x40, sample.id()]);
            }
            Ok(Some(compiler.emitted(98, texel, &operands)))
        }
        "Store" => {
            let (coordinates, sample) = texel_place(compiler, of, &mut arguments)?;
            let value = arguments.take(compiler, of.of, 4)?;
            arguments.end()?;
            let id = compiler.loaded_image(image, of);
            let mut operands = alloc::vec![id, coordinates.id(), value.id()];
            if let Some(sample) = &sample {
                operands.extend([0x40, sample.id()]);
            }
            compiler.effect(99, &operands);
            Ok(Some(Operand::nothing()))
        }
        _ => {
            let Some(work) = work.strip_prefix("Atomic") else {
                return Ok(None);
            };
            let work = match work {
                "CompSwap" => "CompareExchange",
                work => work,
            };
            let Some(opcode) = Compiler::atomic_opcode(work, of.of) else {
                return Ok(None);
            };
            let (coordinates, sample) = texel_place(compiler, of, &mut arguments)?;
            let mut values = alloc::vec![arguments.take(compiler, of.of, 1)?.id()];
            if opcode == 230 {
                values.insert(0, arguments.take(compiler, of.of, 1)?.id());
            }
            arguments.end()?;
            let sample = sample.as_ref().map(Operand::id);
            let pointer = compiler.texel_pointer(image.id(), coordinates.id(), sample);
            Ok(Some(compiler.atomic(opcode, of.of, pointer, &values)))
        }
    }
}

/// Calls a function whose first argument is a texture or an image.
pub(super) fn call(
    compiler: &mut Compiler<'_>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    if name == "sparseTexelsResidentARB"
        && let [code] = arguments
    {
        let code = compiler.taken(code, Scalar::Int, 1, place)?;
        let of = Type::scalar(Scalar::Bool);
        return Ok(Some(compiler.emitted(316, of, &[code.id()])));
    }
    let Some((image, rest)) = arguments.split_first() else {
        return Ok(None);
    };
    let Type::Image(of) = image.of else {
        return Ok(None);
    };
    if let Some(answer) = question(compiler, name, image, of, rest, place)? {
        return Ok(Some(answer));
    }
    if of.is_storage {
        return of_image(compiler, name, image, of, rest, place);
    }
    match asked(name) {
        Some(asked) => read(compiler, image, of, asked, rest, place).map(Some),
        None => Ok(None),
    }
}
