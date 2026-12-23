//! The names of HLSL's types.

use crate::source::compile::Compiler;
use crate::source::tree::TypeArgument;
use crate::source::types::{
    BufferKind, BufferType, ImageDimension, ImageType, Numeric, Scalar, StreamKind, Type,
};
use crate::source::{Place, Result, fault};
use alloc::rc::Rc;

const MOST_CONTROL_POINTS: u32 = 32;

/// What only effect files use beside shaders: they may be declared, and mean nothing here.
const EFFECT_TYPES: [&str; 26] = [
    "string",
    "String",
    "texture",
    "Texture",
    "texture1D",
    "texture2D",
    "texture3D",
    "textureCUBE",
    "texture1d",
    "texture2d",
    "texture3d",
    "BlendState",
    "DepthStencilState",
    "RasterizerState",
    "DepthStencilView",
    "RenderTargetView",
    "PixelShader",
    "VertexShader",
    "GeometryShader",
    "HullShader",
    "DomainShader",
    "ComputeShader",
    "pixelshader",
    "vertexshader",
    "pixelfragment",
    "vertexfragment",
];

fn scalar(word: &str) -> Option<Scalar> {
    Some(match word {
        "bool" => Scalar::Bool,
        "int" | "min16int" | "min12int" | "int32_t" => Scalar::Int,
        "uint" | "dword" | "DWORD" | "unsigned" | "min16uint" | "uint32_t" => Scalar::Uint,
        "float" | "half" | "min16float" | "min10float" | "float32_t" => Scalar::Float,
        "double" | "float64_t" => Scalar::Double,
        "int16_t" => Scalar::Int16,
        "uint16_t" => Scalar::Uint16,
        "float16_t" => Scalar::Half,
        "int64_t" => Scalar::Int64,
        "uint64_t" => Scalar::Uint64,
        _ => return None,
    })
}

fn size(digit: u8) -> Option<u8> {
    digit
        .checked_sub(b'0')
        .filter(|size| (1..=4).contains(size))
}

/// `float`, `float3` and `float3x4`.
fn numeric(name: &str) -> Option<Type> {
    if let Some(of) = scalar(name) {
        return Some(Type::scalar(of));
    }
    let bytes = name.as_bytes();
    if let [.., rows, b'x', columns] = bytes
        && let Some(of) = scalar(name.get(..bytes.len() - 3)?)
    {
        return Some(Type::matrix(of, size(*rows)?, size(*columns)?));
    }
    let (count, word) = (*bytes.last()?, name.get(..bytes.len() - 1)?);
    Some(Type::vector(scalar(word)?, size(count)?.into()))
}

/// The image a texture or a typed buffer is, its texels four floats.
fn image(name: &str) -> Option<ImageType> {
    let (is_storage, rest) = match name
        .strip_prefix("RasterizerOrdered")
        .or_else(|| name.strip_prefix("RW"))
    {
        Some(rest) => (true, rest),
        None => (false, name),
    };
    let (dimension, is_arrayed, is_multisampled) = match rest {
        "Texture1D" => (ImageDimension::One, false, false),
        "Texture1DArray" => (ImageDimension::One, true, false),
        "Texture2D" => (ImageDimension::Two, false, false),
        "Texture2DArray" => (ImageDimension::Two, true, false),
        "Texture2DMS" => (ImageDimension::Two, false, true),
        "Texture2DMSArray" => (ImageDimension::Two, true, true),
        "Texture3D" => (ImageDimension::Three, false, false),
        "TextureCube" => (ImageDimension::Cube, false, false),
        "TextureCubeArray" => (ImageDimension::Cube, true, false),
        "Buffer" => (ImageDimension::Buffer, false, false),
        _ => return None,
    };
    Some(ImageType {
        of: Scalar::Float,
        components: 4,
        dimension,
        is_arrayed,
        is_multisampled,
        is_storage,
        is_shadow: false,
        has_sampler: false,
        format: 0,
    })
}

/// The image Direct3D 9 reads through a sampler of a known dimension.
pub(super) fn sampled(dimension: ImageDimension) -> ImageType {
    ImageType {
        of: Scalar::Float,
        components: 4,
        dimension,
        is_arrayed: false,
        is_multisampled: false,
        is_storage: false,
        is_shadow: false,
        has_sampler: true,
        format: 0,
    }
}

fn sampler(name: &str) -> Option<Type> {
    Some(match name {
        "SamplerState" | "sampler" | "samplerstate" => Type::Sampler { compares: false },
        "SamplerComparisonState" => Type::Sampler { compares: true },
        "sampler1D" => Type::Image(sampled(ImageDimension::One)),
        "sampler2D" => Type::Image(sampled(ImageDimension::Two)),
        "sampler3D" => Type::Image(sampled(ImageDimension::Three)),
        "samplerCUBE" => Type::Image(sampled(ImageDimension::Cube)),
        _ => return None,
    })
}

fn buffer(name: &str) -> Option<(BufferKind, bool)> {
    Some(match name {
        "ByteAddressBuffer" => (BufferKind::Raw, false),
        "RWByteAddressBuffer" | "RasterizerOrderedByteAddressBuffer" => (BufferKind::Raw, true),
        "StructuredBuffer" => (BufferKind::Structured, false),
        "RWStructuredBuffer" | "RasterizerOrderedStructuredBuffer" => {
            (BufferKind::Structured, true)
        }
        "AppendStructuredBuffer" => (BufferKind::Append, true),
        "ConsumeStructuredBuffer" => (BufferKind::Consume, true),
        "ConstantBuffer" => (BufferKind::Constants, false),
        "TextureBuffer" => (BufferKind::Texture, false),
        _ => return None,
    })
}

fn stream(name: &str) -> Option<StreamKind> {
    Some(match name {
        "PointStream" => StreamKind::Points,
        "LineStream" => StreamKind::Lines,
        "TriangleStream" => StreamKind::Triangles,
        _ => return None,
    })
}

/// Whether the language has a type called `name`.
pub(crate) fn is_type(name: &str) -> bool {
    matches!(
        name,
        "void" | "vector" | "matrix" | "InputPatch" | "OutputPatch"
    ) || numeric(name).is_some()
        || image(name).is_some()
        || sampler(name).is_some()
        || buffer(name).is_some()
        || stream(name).is_some()
        || EFFECT_TYPES.contains(&name)
}

/// The first of a type's arguments as a type.
fn first(compiler: &mut Compiler<'_>, given: &[TypeArgument], place: Place) -> Result<Type> {
    match given.first() {
        Some(TypeArgument::Type(of)) => compiler.resolve(of),
        _ => fault(place, "this type needs another in '<' and '>'"),
    }
}

fn number(
    compiler: &mut Compiler<'_>,
    given: &[TypeArgument],
    index: usize,
    place: Place,
) -> Result<u32> {
    match given.get(index) {
        Some(TypeArgument::Number(number)) => compiler.known_number(number),
        _ => fault(place, "this type needs a number in '<' and '>'"),
    }
}

fn side(number: u32, place: Place) -> Result<u8> {
    match number {
        1..=4 => Ok(number as u8),
        _ => fault(place, "vectors and matrices have sides of 1 to 4"),
    }
}

/// `vector<T, N>` and `matrix<T, R, C>`.
fn sized(
    compiler: &mut Compiler<'_>,
    name: &str,
    given: &[TypeArgument],
    place: Place,
) -> Result<Type> {
    let of = match given.is_empty() {
        true => Scalar::Float,
        false => match first(compiler, given, place)? {
            Type::Numeric(numeric) if numeric.count() == 1 => numeric.of,
            _ => return fault(place, "vectors and matrices are made of single numbers"),
        },
    };
    let mut sides = [4; 2];
    let count = if name == "vector" { 1 } else { 2 };
    if !given.is_empty() {
        for (index, own) in sides.iter_mut().take(count).enumerate() {
            let known = number(compiler, given, index + 1, place)?;
            *own = side(known, place)?;
        }
    }
    Ok(match count {
        1 => Type::vector(of, sides[0].into()),
        _ => Type::matrix(of, sides[0], sides[1]),
    })
}

/// The type `name` with its arguments; `None` when the language has none called that.
pub(crate) fn named(
    compiler: &mut Compiler<'_>,
    name: &str,
    given: &[TypeArgument],
    place: Place,
) -> Result<Option<Type>> {
    if let Some(of) = numeric(name).or_else(|| sampler(name)) {
        return Ok(Some(match of {
            Type::Image(of) if compiler.hlsl.is_old && of.dimension == ImageDimension::One => {
                Type::Image(sampled(ImageDimension::Two))
            }
            of => of,
        }));
    }
    compiler.hlsl.is_ordered |= name.starts_with("RasterizerOrdered");
    if let Some(mut of) = image(name) {
        if !given.is_empty() {
            let texel = first(compiler, given, place)?;
            let Some(Numeric { of: scalar, .. }) = texel
                .numeric()
                .filter(|texel| texel.count() <= 4 && !texel.is_matrix())
            else {
                return fault(place, "a texel is a number or a vector");
            };
            of.of = scalar;
            of.components = texel.count().unwrap_or(4) as u8;
        }
        return Ok(Some(Type::Image(of)));
    }
    if let Some((kind, is_writable)) = buffer(name) {
        let element = match kind {
            BufferKind::Raw => Type::scalar(Scalar::Uint),
            _ => first(compiler, given, place)?,
        };
        if element.count().is_none() {
            return fault(place, "a buffer holds numbers");
        }
        let by_rows = compiler.hlsl.by_rows;
        return Ok(Some(Type::Buffer(Rc::new(BufferType {
            kind,
            element,
            is_writable,
            by_rows,
        }))));
    }
    if let Some(kind) = stream(name) {
        let of = first(compiler, given, place)?;
        return Ok(Some(Type::Stream(kind, Rc::new(of))));
    }
    Ok(Some(match name {
        "void" => Type::Void,
        "vector" | "matrix" => sized(compiler, name, given, place)?,
        "InputPatch" | "OutputPatch" => {
            let of = first(compiler, given, place)?;
            let count = number(compiler, given, 1, place)?;
            if !(1..=MOST_CONTROL_POINTS).contains(&count) {
                return fault(place, "a patch has 1 to 32 control points");
            }
            Type::array(of, Some(count))
        }
        _ if EFFECT_TYPES.contains(&name) => Type::Text,
        _ => return Ok(None),
    }))
}
