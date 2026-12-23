//! HLSL's functions that compute with numbers, and its constructors.

use super::{interface, methods};
use crate::source::compile::Compiler;
use crate::source::tree::Name;
use crate::source::types::{Numeric, Scalar, Shape, Type};
use crate::source::value::order::{ALL_MEMORY, BUFFERS, DEVICE, IMAGES, SHARED, WORKGROUP};
use crate::source::value::{Operand, code};
use crate::source::{Place, Result, fault};
use alloc::vec::Vec;

/// Functions of the extended set that work on each number: the name, how many arguments, and
/// the numbers for floats, integers without a sign and integers with one, 0 for none.
const EACH: &[(&str, usize, [u32; 3])] = &[
    ("abs", 1, [4, 0, 5]),
    ("acos", 1, [17, 0, 0]),
    ("asin", 1, [16, 0, 0]),
    ("atan", 1, [18, 0, 0]),
    ("atan2", 2, [25, 0, 0]),
    ("ceil", 1, [9, 0, 0]),
    ("clamp", 3, [81, 44, 45]),
    ("cos", 1, [14, 0, 0]),
    ("cosh", 1, [20, 0, 0]),
    ("degrees", 1, [12, 0, 0]),
    ("exp", 1, [27, 0, 0]),
    ("exp2", 1, [29, 0, 0]),
    ("faceforward", 3, [70, 0, 0]),
    ("floor", 1, [8, 0, 0]),
    ("fma", 3, [50, 0, 0]),
    ("frac", 1, [10, 0, 0]),
    ("lerp", 3, [46, 0, 0]),
    ("log", 1, [28, 0, 0]),
    ("log2", 1, [30, 0, 0]),
    ("max", 2, [80, 41, 42]),
    ("min", 2, [79, 38, 39]),
    ("normalize", 1, [69, 0, 0]),
    ("pow", 2, [26, 0, 0]),
    ("radians", 1, [11, 0, 0]),
    ("reflect", 2, [71, 0, 0]),
    ("round", 1, [2, 0, 0]),
    ("rsqrt", 1, [32, 0, 0]),
    ("sign", 1, [6, 0, 7]),
    ("sin", 1, [13, 0, 0]),
    ("sinh", 1, [19, 0, 0]),
    ("smoothstep", 3, [49, 0, 0]),
    ("sqrt", 1, [31, 0, 0]),
    ("step", 2, [48, 0, 0]),
    ("tan", 1, [15, 0, 0]),
    ("tanh", 1, [21, 0, 0]),
    ("trunc", 1, [3, 0, 0]),
];

const DERIVATIVES: &[(&str, u16)] = &[
    ("ddx", 213),
    ("ddy", 214),
    ("fwidth", 215),
    ("ddx_coarse", 213),
    ("ddy_coarse", 214),
    ("ddx_fine", 210),
    ("ddy_fine", 211),
];

const LOG10_OF_E: f64 = core::f64::consts::LOG10_E;

impl Compiler<'_> {
    /// The arguments as numbers of one type, floats when `is_float` says so; `None` when they
    /// don't fit together.
    fn matched(
        &mut self,
        values: &[Operand],
        is_float: bool,
        place: Place,
    ) -> Result<Option<Vec<Operand>>> {
        let mut all = match values.first() {
            Some(value) => value.of.clone(),
            None => return Ok(None),
        };
        for value in values {
            match self.common(&all, &value.of) {
                Some(common) => all = common,
                None => return Ok(None),
            }
        }
        let Some(mut numeric) = all.numeric() else {
            return Ok(None);
        };
        if is_float && !numeric.of.is_float() {
            numeric.of = Scalar::Float;
        } else if numeric.of == Scalar::Bool {
            numeric.of = Scalar::Int;
        }
        let to = Type::Numeric(numeric);
        let mut converted = Vec::with_capacity(values.len());
        for value in values {
            converted.push(self.cast(value, &to, place)?);
        }
        Ok(Some(converted))
    }

    /// One truth value: whether all, or any, of the numbers are.
    fn asked(&mut self, opcode: u16, value: &Operand) -> Operand {
        let truth = self.recast(value, Scalar::Bool);
        match truth.count() {
            1 => self.part(&truth, 0),
            _ => self.emitted(opcode, Type::scalar(Scalar::Bool), &[truth.id()]),
        }
    }

    /// The sum of the products of `count` pairs, each number at the place `at` gives.
    fn sum_of_products(
        &mut self,
        a: &Operand,
        b: &Operand,
        count: u32,
        at: impl Fn(u32) -> (u32, u32),
        place: Place,
    ) -> Result<Operand> {
        let mut sum: Option<Operand> = None;
        for index in 0..count {
            let (first, second) = at(index);
            let (x, y) = (self.part(a, first), self.part(b, second));
            let product = self.binary("*", &x, &y, place)?;
            sum = Some(match sum {
                Some(sum) => self.binary("+", &sum, &product, place)?,
                None => product,
            });
        }
        match sum {
            Some(sum) => Ok(sum),
            None => fault(place, "a product needs numbers"),
        }
    }
}

fn each(
    compiler: &mut Compiler<'_>,
    name: &str,
    values: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let Some([float, unsigned, signed]) = EACH
        .iter()
        .find(|(known, count, _)| *known == name && *count == values.len())
        .map(|(.., numbers)| *numbers)
    else {
        return Ok(None);
    };
    let Some(mut given) = compiler.matched(values, signed == 0, place)? else {
        return Ok(None);
    };
    let of = given[0].numeric().of;
    let number = match of {
        of if of.is_float() => float,
        of if !of.is_signed() && unsigned != 0 => unsigned,
        of => {
            for value in &mut given {
                *value = compiler.recast(value, of.signed());
            }
            signed
        }
    };
    let arguments: Vec<&Operand> = given.iter().collect();
    let result = compiler.extended(number, given[0].of.clone(), &arguments);
    Ok(Some(match name {
        "sign" => compiler.recast(&result, Scalar::Int),
        _ => result,
    }))
}

/// How many rows and columns a side of a product has: a vector is a row on the left and a
/// column on the right.
fn sides(of: Numeric, is_left: bool) -> (u32, u32) {
    match of.shape {
        Shape::Matrix { vectors, length } => (vectors.into(), length.into()),
        _ if is_left => (1, of.count()),
        _ => (of.count(), 1),
    }
}

/// `mul`.
fn multiplied(
    compiler: &mut Compiler<'_>,
    a: &Operand,
    b: &Operand,
    place: Place,
) -> Result<Operand> {
    let (x, y) = (a.numeric(), b.numeric());
    if x.shape == Shape::Scalar || y.shape == Shape::Scalar {
        return compiler.binary("*", a, b, place);
    }
    let of = match x.of.max(y.of) {
        Scalar::Bool => Scalar::Int,
        of => of,
    };
    let ((rows, across), (down, columns)) = (sides(x, true), sides(y, false));
    let inner = across.min(down);
    let is_short = |numeric: Numeric, count: u32| !numeric.is_matrix() && count > inner;
    let is_too_long = is_short(y, across) || is_short(x, down);
    if is_too_long {
        return fault(place, "a vector is shorter than the matrix it goes with");
    }
    let shaped = |numeric: Numeric, rows: u32, columns: u32| match numeric.is_matrix() {
        true => Type::matrix(of, rows as u8, columns as u8),
        false => Type::vector(of, rows * columns),
    };
    let a = compiler.cast(a, &shaped(x, rows, inner), place)?;
    let b = compiler.cast(b, &shaped(y, inner, columns), place)?;
    let is_whole =
        |numeric: Numeric, rows: u32, columns: u32| !numeric.is_matrix() || rows > 1 && columns > 1;
    if !x.is_matrix() && !y.is_matrix() {
        return compiler.sum_of_products(&a, &b, inner, |index| (index, index), place);
    }
    let is_plain = of.is_float() && inner > 1;
    if is_plain && is_whole(x, rows, inner) && is_whole(y, inner, columns) {
        return compiler.product(&b, &a, place);
    }
    let mut cells = Vec::with_capacity((rows * columns) as usize);
    for row in 0..rows {
        for column in 0..columns {
            let at = |index| (row * inner + index, index * columns + column);
            cells.push(compiler.sum_of_products(&a, &b, inner, at, place)?);
        }
    }
    let result = match x.is_matrix() && y.is_matrix() {
        true => Type::matrix(of, rows as u8, columns as u8),
        false => Type::vector(of, rows * columns),
    };
    Ok(compiler.construct(result, &cells))
}

/// Vectors and matrices as a whole.
fn geometric(
    compiler: &mut Compiler<'_>,
    name: &str,
    values: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    Ok(match (name, values) {
        ("all", [value]) => Some(compiler.asked(code::ALL, value)),
        ("any", [value]) => Some(compiler.asked(code::ANY, value)),
        ("mul", [a, b]) => Some(multiplied(compiler, a, b, place)?),
        ("dot", [_, _]) => {
            let Some(values) = compiler.matched(values, false, place)? else {
                return Ok(None);
            };
            let numeric = values[0].numeric();
            let is_plain = numeric.of.is_float() && numeric.count() > 1;
            Some(match is_plain {
                true => {
                    let operands = [values[0].id(), values[1].id()];
                    compiler.emitted(code::DOT, Type::scalar(numeric.of), &operands)
                }
                false => {
                    let count = numeric.count();
                    let pair = |index| (index, index);
                    compiler.sum_of_products(&values[0], &values[1], count, pair, place)?
                }
            })
        }
        ("length", [_]) | ("distance", [_, _]) => {
            let Some(values) = compiler.matched(values, true, place)? else {
                return Ok(None);
            };
            let of = Type::scalar(values[0].numeric().of);
            let number = if name == "length" { 66 } else { 67 };
            let given: Vec<&Operand> = values.iter().collect();
            Some(compiler.extended(number, of, &given))
        }
        ("cross", [a, b]) => {
            let a = compiler.taken(a, Scalar::Float, 3, place)?;
            let b = compiler.taken(b, Scalar::Float, 3, place)?;
            Some(compiler.extended(68, a.of.clone(), &[&a, &b]))
        }
        ("refract", [_, _, eta]) => {
            let Some(both) = compiler.matched(&values[..2], true, place)? else {
                return Ok(None);
            };
            let eta = compiler.taken(eta, both[0].numeric().of, 1, place)?;
            Some(compiler.extended(72, both[0].of.clone(), &[&both[0], &both[1], &eta]))
        }
        ("determinant", [value]) => {
            let value = compiler.recast(value, Scalar::Float);
            match value.numeric().shape {
                Shape::Matrix { vectors, length } if vectors == length => Some(match vectors {
                    1 => compiler.part(&value, 0),
                    _ => compiler.extended(33, Type::scalar(Scalar::Float), &[&value]),
                }),
                _ => None,
            }
        }
        ("transpose", [value]) => {
            let numeric = value.numeric();
            let Shape::Matrix { vectors, length } = numeric.shape else {
                return Ok(None);
            };
            let parts: Vec<u8> = (0..length)
                .flat_map(|column| (0..vectors).map(move |row| row * length + column))
                .collect();
            let shape = Shape::Matrix {
                vectors: length,
                length: vectors,
            };
            Some(compiler.arranged(value, &parts, Numeric { shape, ..numeric }))
        }
        _ => None,
    })
}

/// What a few operations make of each number.
fn small(
    compiler: &mut Compiler<'_>,
    name: &str,
    values: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let is_float = !matches!(name, "mad" | "countbits" | "reversebits")
        && !name.starts_with("firstbit")
        && !name.starts_with("as")
        && name != "f16tof32";
    let Some(given) = compiler.matched(values, is_float, place)? else {
        return Ok(None);
    };
    let of = given[0].numeric();
    let whole = given[0].of.clone();
    let truths = of.with(Scalar::Bool);
    Ok(Some(match (name, &given[..]) {
        ("saturate", [value]) => {
            let (zero, one) = (compiler.repeated(of, 0.0), compiler.repeated(of, 1.0));
            compiler.extended(81, whole, &[value, &zero, &one])
        }
        ("rcp", [value]) => {
            let one = compiler.repeated(of, 1.0);
            compiler.operate(code::FLOAT_DIVIDE, of, &[&one, value])
        }
        ("log10", [value]) => {
            let natural = compiler.extended(28, whole, &[value]);
            let scale = compiler.repeated(of, LOG10_OF_E);
            compiler.operate(code::FLOAT_MULTIPLY, of, &[&natural, &scale])
        }
        ("fmod", [a, b]) => compiler.operate(140, of, &[a, b]),
        ("ldexp", [value, exponent]) => {
            let scale = compiler.extended(29, whole, &[exponent]);
            compiler.operate(code::FLOAT_MULTIPLY, of, &[value, &scale])
        }
        ("mad", [a, b, c]) if of.of.is_float() && compiler.hlsl.is_old => {
            let product = compiler.operate(code::FLOAT_MULTIPLY, of, &[a, b]);
            compiler.operate(code::FLOAT_ADD, of, &[&product, c])
        }
        ("mad", [a, b, c]) if of.of.is_float() => compiler.extended(50, whole, &[a, b, c]),
        ("mad", [a, b, c]) => {
            let product = compiler.operate(code::MULTIPLY, of, &[a, b]);
            compiler.operate(code::ADD, of, &[&product, c])
        }
        ("isnan", [value]) => compiler.emitted(156, Type::Numeric(truths), &[value.id()]),
        ("isinf", [value]) => compiler.emitted(157, Type::Numeric(truths), &[value.id()]),
        ("isfinite", [value]) => {
            let size = compiler.extended(4, whole, &[value]);
            let most = compiler.repeated(of, f64::INFINITY);
            compiler.operate(184, truths, &[&size, &most])
        }
        ("countbits", [value]) => {
            let value = compiler.recast(value, Scalar::Uint);
            compiler.emitted(205, value.of.clone(), &[value.id()])
        }
        ("reversebits", [value]) => {
            let value = compiler.recast(value, Scalar::Uint);
            compiler.operate(204, value.numeric(), &[&value])
        }
        ("firstbitlow", [value]) if of.of.is_integer() => compiler.extended(73, whole, &[value]),
        ("firstbithigh", [value]) if of.of.is_integer() => {
            let number = if of.of.is_signed() { 74 } else { 75 };
            compiler.extended(number, whole, &[value])
        }
        ("asfloat" | "asint" | "asuint", [value]) => {
            let to = match name {
                "asfloat" => Scalar::Float,
                "asint" => Scalar::Int,
                _ => Scalar::Uint,
            };
            if of.of.width() != to.width() {
                return Ok(None);
            }
            compiler.bitcast(value, Type::Numeric(of.with(to)))
        }
        ("asdouble", [low, high]) => {
            let low = compiler.recast(low, Scalar::Uint);
            let high = compiler.recast(high, Scalar::Uint);
            let mut parts = Vec::new();
            for index in 0..of.count() {
                let both = [compiler.part(&low, index), compiler.part(&high, index)];
                let pair = compiler.construct(Type::vector(Scalar::Uint, 2), &both);
                parts.push(compiler.bitcast(&pair, Type::scalar(Scalar::Double)));
            }
            compiler.construct(Type::Numeric(of.with(Scalar::Double)), &parts)
        }
        ("f16tof32" | "f32tof16", [value]) => {
            let (from, to, number) = match name {
                "f16tof32" => (Scalar::Uint, Scalar::Float, 62),
                _ => (Scalar::Float, Scalar::Uint, 58),
            };
            let value = compiler.recast(value, from);
            let mut parts = Vec::new();
            for index in 0..of.count() {
                let one = compiler.part(&value, index);
                parts.push(match name {
                    "f16tof32" => {
                        let both = compiler.extended(number, Type::vector(to, 2), &[&one]);
                        compiler.part(&both, 0)
                    }
                    _ => {
                        let zero = compiler.float(0.0);
                        let both = compiler.construct(Type::vector(from, 2), &[one, zero]);
                        compiler.extended(number, Type::scalar(to), &[&both])
                    }
                });
            }
            compiler.construct(Type::Numeric(of.with(to)), &parts)
        }
        ("eggos_rounded_factor", [value]) => compiler.rounded_factor(value),
        _ => match DERIVATIVES.iter().find(|(known, _)| *known == name) {
            Some((_, opcode)) if given.len() == 1 => {
                compiler.emitted(*opcode, whole, &[given[0].id()])
            }
            _ => return Ok(None),
        },
    }))
}

/// The functions that write some of their arguments.
fn with_outputs(
    compiler: &mut Compiler<'_>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let is_known = matches!(
        (name, arguments.len()),
        ("sincos" | "asuint", 3) | ("modf" | "frexp", 2)
    );
    if !is_known {
        return Ok(None);
    }
    let value = compiler.load(&arguments[0], place)?;
    let Some(given) = compiler.matched(&[value], true, place)? else {
        return Ok(None);
    };
    let value = &given[0];
    let (of, numeric) = (value.of.clone(), value.numeric());
    match name {
        "sincos" => {
            for (number, target) in [(13, &arguments[1]), (14, &arguments[2])] {
                let result = compiler.extended(number, of.clone(), &[value]);
                compiler.hand_out(target, &result, place)?;
            }
            Ok(Some(Operand::nothing()))
        }
        "asuint" => {
            let value = compiler.recast(value, Scalar::Double);
            let mut halves = [Vec::new(), Vec::new()];
            for index in 0..numeric.count() {
                let one = compiler.part(&value, index);
                let both = compiler.bitcast(&one, Type::vector(Scalar::Uint, 2));
                for (index, half) in (0..).zip(&mut halves) {
                    half.push(compiler.part(&both, index));
                }
            }
            let words = Type::Numeric(numeric.with(Scalar::Uint));
            for (half, target) in halves.iter().zip(&arguments[1..]) {
                let half = compiler.construct(words.clone(), half);
                compiler.hand_out(target, &half, place)?;
            }
            Ok(Some(Operand::nothing()))
        }
        _ => {
            let (number, second) = match name {
                "modf" => (35, numeric),
                _ => (51, numeric.with(Scalar::Int)),
            };
            let copy = compiler.temporary(&Type::Numeric(second));
            let result = compiler.extended(number, of, &[value, &copy]);
            let given = compiler.load(&copy, place)?;
            compiler.hand_out(&arguments[1], &given, place)?;
            Ok(Some(result))
        }
    }
}

/// Drops the pixel when a number is below zero.
fn clip(compiler: &mut Compiler<'_>, value: &Operand, place: Place) -> Result<Operand> {
    let zero = compiler.float(0.0);
    let is_below = compiler.binary("<", value, &zero, place)?;
    let is_out = compiler.asked(code::ANY, &is_below);
    let [dropped, after] = [(); 2].map(|()| compiler.module.id());
    compiler.branch_if(&is_out, dropped, after);
    compiler.label(dropped);
    compiler.effect(5380, &[]);
    compiler.label(after);
    Ok(Operand::nothing())
}

/// `GroupMemoryBarrier` and the others like it.
fn barrier(compiler: &mut Compiler<'_>, name: &str) -> bool {
    let (rest, waits) = match name.strip_suffix("WithGroupSync") {
        Some(rest) => (rest, true),
        None => (name, false),
    };
    let (memory, ordered) = match rest {
        "AllMemoryBarrier" => (DEVICE, ALL_MEMORY),
        "DeviceMemoryBarrier" => (DEVICE, BUFFERS | IMAGES),
        "GroupMemoryBarrier" => (WORKGROUP, SHARED),
        _ => return false,
    };
    let [group, memory, ordered] =
        [WORKGROUP, memory, ordered].map(|word| compiler.module.number(word));
    match waits {
        true => compiler.effect(224, &[group, memory, ordered]),
        false => compiler.effect(225, &[memory, ordered]),
    }
    true
}

/// Calls the language's own function `name`; `None` when none takes these arguments.
pub(crate) fn call(
    compiler: &mut Compiler<'_>,
    name: &Name,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    if arguments.is_empty() && barrier(compiler, name) {
        return Ok(Some(Operand::nothing()));
    }
    if matches!(&**name, "abort" | "printf" | "errorf") {
        return Ok(Some(Operand::nothing()));
    }
    for work in [methods::of_place, interface::of_input, with_outputs] {
        if let Some(result) = work(compiler, name, arguments, place)? {
            return Ok(Some(result));
        }
    }
    let is_all_numbers = arguments
        .iter()
        .all(|argument| argument.of.numeric().is_some());
    if is_all_numbers && !arguments.is_empty() {
        let values = compiler.loaded(arguments, place)?;
        if let ("clip", [value]) = (&**name, &values[..]) {
            return clip(compiler, value, place).map(Some);
        }
        for work in [each, geometric, small] {
            if let Some(result) = work(compiler, name, &values, place)? {
                return Ok(Some(result));
            }
        }
    }
    super::prelude::call(compiler, name, arguments, place)
}

/// `of(arguments)`: the numbers of all of them in order.
pub(crate) fn construct(
    compiler: &mut Compiler<'_>,
    of: &Type,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    let Some(numeric) = of.numeric() else {
        return fault(place, alloc::format!("'{}' can't be made", of.said()));
    };
    let mut parts = Vec::with_capacity(arguments.len());
    let mut count = 0;
    for argument in arguments {
        let argument = compiler.opened(argument);
        let value = compiler.load(&argument, place)?;
        let Some(own) = value.of.numeric() else {
            return fault(place, alloc::format!("'{}' is made of numbers", of.said()));
        };
        count += own.count();
        parts.push(compiler.recast(&value, numeric.of));
    }
    if let ([one], 1) = (&parts[..], count) {
        return Ok(compiler.spread(one, numeric));
    }
    if count != numeric.count() {
        let text = alloc::format!("{count} numbers for '{}'", of.said());
        return fault(place, text);
    }
    Ok(compiler.construct(of.clone(), &parts))
}
