//! The names of GLSL's own types and of its texel formats.

use crate::source::types::{ImageDimension, ImageType, Scalar, Type};

/// The words before `vec` with what the numbers are.
const VECTORS: [(&str, Scalar); 16] = [
    ("vec", Scalar::Float),
    ("ivec", Scalar::Int),
    ("uvec", Scalar::Uint),
    ("bvec", Scalar::Bool),
    ("dvec", Scalar::Double),
    ("i8vec", Scalar::Int8),
    ("u8vec", Scalar::Uint8),
    ("i16vec", Scalar::Int16),
    ("u16vec", Scalar::Uint16),
    ("i32vec", Scalar::Int),
    ("u32vec", Scalar::Uint),
    ("i64vec", Scalar::Int64),
    ("u64vec", Scalar::Uint64),
    ("f16vec", Scalar::Half),
    ("f32vec", Scalar::Float),
    ("f64vec", Scalar::Double),
];

const MATRICES: [(&str, Scalar); 5] = [
    ("mat", Scalar::Float),
    ("dmat", Scalar::Double),
    ("f16mat", Scalar::Half),
    ("f32mat", Scalar::Float),
    ("f64mat", Scalar::Double),
];

/// The layout words of the texel formats, at the numbers SPIR-V gives them.
const FORMATS: [&str; 39] = [
    "rgba32f",
    "rgba16f",
    "r32f",
    "rgba8",
    "rgba8_snorm",
    "rg32f",
    "rg16f",
    "r11f_g11f_b10f",
    "r16f",
    "rgba16",
    "rgb10_a2",
    "rg16",
    "rg8",
    "r16",
    "r8",
    "rgba16_snorm",
    "rg16_snorm",
    "rg8_snorm",
    "r16_snorm",
    "r8_snorm",
    "rgba32i",
    "rgba16i",
    "rgba8i",
    "r32i",
    "rg32i",
    "rg16i",
    "rg8i",
    "r16i",
    "r8i",
    "rgba32ui",
    "rgba16ui",
    "rgba8ui",
    "r32ui",
    "rgb10_a2ui",
    "rg32ui",
    "rg16ui",
    "rg8ui",
    "r16ui",
    "r8ui",
];

/// The number of the texel format a layout word names.
pub(crate) fn format(word: &str) -> Option<u32> {
    let at = FORMATS.iter().position(|format| *format == word)?;
    Some(crate::ir::number(at) + 1)
}

fn single(name: &str) -> Option<Scalar> {
    Some(match name {
        "bool" => Scalar::Bool,
        "int" | "int32_t" => Scalar::Int,
        "uint" | "uint32_t" => Scalar::Uint,
        "float" | "float32_t" => Scalar::Float,
        "double" | "float64_t" => Scalar::Double,
        "float16_t" => Scalar::Half,
        "int8_t" => Scalar::Int8,
        "uint8_t" => Scalar::Uint8,
        "int16_t" => Scalar::Int16,
        "uint16_t" => Scalar::Uint16,
        "int64_t" => Scalar::Int64,
        "uint64_t" => Scalar::Uint64,
        _ => return None,
    })
}

fn size(digit: u8) -> Option<u8> {
    let size = digit.checked_sub(b'0')?;
    (2..=4).contains(&size).then_some(size)
}

fn image(name: &str) -> Option<Type> {
    let (of, rest) = match name.as_bytes().first()? {
        b'i' if !name.starts_with("image") => (Scalar::Int, &name[1..]),
        b'u' => (Scalar::Uint, &name[1..]),
        _ => (Scalar::Float, name),
    };
    let (has_sampler, rest) = match rest.strip_prefix("sampler") {
        Some(rest) => (true, rest),
        None => (false, rest.strip_prefix("image")?),
    };
    let rest = match rest {
        "ExternalOES" => "2D",
        rest => rest,
    };
    let without =
        |rest: &'_ str, end: &str| rest.len() - rest.strip_suffix(end).map_or(0, |_| end.len());
    let plain = without(rest, "Shadow");
    let (is_shadow, rest) = (plain < rest.len(), &rest[..plain]);
    let plain = without(rest, "Array");
    let (is_arrayed, rest) = (plain < rest.len(), &rest[..plain]);
    let plain = without(rest, "MS");
    let (is_multisampled, rest) = (plain < rest.len(), &rest[..plain]);
    let dimension = match rest {
        "1D" => ImageDimension::One,
        "2D" => ImageDimension::Two,
        "3D" => ImageDimension::Three,
        "Cube" => ImageDimension::Cube,
        "2DRect" => ImageDimension::Rectangle,
        "Buffer" => ImageDimension::Buffer,
        _ => return None,
    };
    Some(Type::Image(ImageType {
        of,
        components: 4,
        dimension,
        is_arrayed,
        is_multisampled,
        is_storage: !has_sampler,
        is_shadow,
        has_sampler,
        format: 0,
    }))
}

/// The type a name of the language's own stands for.
pub(crate) fn named(name: &str) -> Option<Type> {
    match name {
        "void" => return Some(Type::Void),
        "atomic_uint" => return Some(Type::Counter),
        _ => {}
    }
    if let Some(of) = single(name) {
        return Some(Type::scalar(of));
    }
    for (word, of) in VECTORS {
        if let Some(&[digit]) = name.strip_prefix(word).map(str::as_bytes) {
            return Some(Type::vector(of, size(digit)?.into()));
        }
    }
    for (word, of) in MATRICES {
        match name.strip_prefix(word).map(str::as_bytes) {
            Some(&[digit]) => return Some(Type::matrix(of, size(digit)?, size(digit)?)),
            Some(&[columns, b'x', rows]) => {
                return Some(Type::matrix(of, size(columns)?, size(rows)?));
            }
            _ => {}
        }
    }
    image(name)
}
