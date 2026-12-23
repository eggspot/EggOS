//! The functions of GLSL that compute with numbers, and its constructors.

use super::{groups, prelude, textures};
use crate::source::compile::{Compiler, Symbol};
use crate::source::tree::Name;
use crate::source::types::{Numeric, Scalar, Shape, Type};
use crate::source::value::{Operand, code};
use crate::source::{Place, Result, fault};
use alloc::rc::Rc;
use alloc::vec::Vec;

/// Functions of the extended set that work on each number: the name, how many arguments, and
/// the numbers for floats, integers without a sign and integers with one, 0 for none.
const EACH: &[(&str, usize, [u32; 3])] = &[
    ("radians", 1, [11, 0, 0]),
    ("degrees", 1, [12, 0, 0]),
    ("sin", 1, [13, 0, 0]),
    ("cos", 1, [14, 0, 0]),
    ("tan", 1, [15, 0, 0]),
    ("asin", 1, [16, 0, 0]),
    ("acos", 1, [17, 0, 0]),
    ("atan", 1, [18, 0, 0]),
    ("atan", 2, [25, 0, 0]),
    ("sinh", 1, [19, 0, 0]),
    ("cosh", 1, [20, 0, 0]),
    ("tanh", 1, [21, 0, 0]),
    ("asinh", 1, [22, 0, 0]),
    ("acosh", 1, [23, 0, 0]),
    ("atanh", 1, [24, 0, 0]),
    ("pow", 2, [26, 0, 0]),
    ("exp", 1, [27, 0, 0]),
    ("log", 1, [28, 0, 0]),
    ("exp2", 1, [29, 0, 0]),
    ("log2", 1, [30, 0, 0]),
    ("sqrt", 1, [31, 0, 0]),
    ("inversesqrt", 1, [32, 0, 0]),
    ("abs", 1, [4, 0, 5]),
    ("sign", 1, [6, 0, 7]),
    ("floor", 1, [8, 0, 0]),
    ("trunc", 1, [3, 0, 0]),
    ("round", 1, [1, 0, 0]),
    ("roundEven", 1, [2, 0, 0]),
    ("ceil", 1, [9, 0, 0]),
    ("fract", 1, [10, 0, 0]),
    ("min", 2, [37, 38, 39]),
    ("max", 2, [40, 41, 42]),
    ("clamp", 3, [43, 44, 45]),
    ("mix", 3, [46, 0, 0]),
    ("step", 2, [48, 0, 0]),
    ("smoothstep", 3, [49, 0, 0]),
    ("fma", 3, [50, 0, 0]),
    ("normalize", 1, [69, 0, 0]),
    ("faceforward", 3, [70, 0, 0]),
    ("reflect", 2, [71, 0, 0]),
];

/// Functions that pack numbers into one, and the other way: what goes in and what comes out.
const PACKS: &[(&str, u32, (Scalar, u32), (Scalar, u32))] = &[
    ("packSnorm4x8", 54, (Scalar::Float, 4), (Scalar::Uint, 1)),
    ("packUnorm4x8", 55, (Scalar::Float, 4), (Scalar::Uint, 1)),
    ("packSnorm2x16", 56, (Scalar::Float, 2), (Scalar::Uint, 1)),
    ("packUnorm2x16", 57, (Scalar::Float, 2), (Scalar::Uint, 1)),
    ("packHalf2x16", 58, (Scalar::Float, 2), (Scalar::Uint, 1)),
    ("packDouble2x32", 59, (Scalar::Uint, 2), (Scalar::Double, 1)),
    ("unpackSnorm2x16", 60, (Scalar::Uint, 1), (Scalar::Float, 2)),
    ("unpackUnorm2x16", 61, (Scalar::Uint, 1), (Scalar::Float, 2)),
    ("unpackHalf2x16", 62, (Scalar::Uint, 1), (Scalar::Float, 2)),
    ("unpackSnorm4x8", 63, (Scalar::Uint, 1), (Scalar::Float, 4)),
    ("unpackUnorm4x8", 64, (Scalar::Uint, 1), (Scalar::Float, 4)),
    (
        "unpackDouble2x32",
        65,
        (Scalar::Double, 1),
        (Scalar::Uint, 2),
    ),
];

/// The same bits as other numbers, as many times as there are numbers.
const BITS_OF_EACH: &[(&str, Scalar, Scalar)] = &[
    ("floatBitsToInt", Scalar::Float, Scalar::Int),
    ("floatBitsToUint", Scalar::Float, Scalar::Uint),
    ("intBitsToFloat", Scalar::Int, Scalar::Float),
    ("uintBitsToFloat", Scalar::Uint, Scalar::Float),
    ("doubleBitsToInt64", Scalar::Double, Scalar::Int64),
    ("doubleBitsToUint64", Scalar::Double, Scalar::Uint64),
    ("int64BitsToDouble", Scalar::Int64, Scalar::Double),
    ("uint64BitsToDouble", Scalar::Uint64, Scalar::Double),
    ("float16BitsToInt16", Scalar::Half, Scalar::Int16),
    ("float16BitsToUint16", Scalar::Half, Scalar::Uint16),
    ("int16BitsToFloat16", Scalar::Int16, Scalar::Half),
    ("uint16BitsToFloat16", Scalar::Uint16, Scalar::Half),
];

/// The same bits cut into another number of parts.
const BITS_OF_ALL: &[(&str, (Scalar, u32), (Scalar, u32))] = &[
    ("packInt2x32", (Scalar::Int, 2), (Scalar::Int64, 1)),
    ("packUint2x32", (Scalar::Uint, 2), (Scalar::Uint64, 1)),
    ("unpackInt2x32", (Scalar::Int64, 1), (Scalar::Int, 2)),
    ("unpackUint2x32", (Scalar::Uint64, 1), (Scalar::Uint, 2)),
    ("packFloat2x16", (Scalar::Half, 2), (Scalar::Uint, 1)),
    ("unpackFloat2x16", (Scalar::Uint, 1), (Scalar::Half, 2)),
    ("packInt2x16", (Scalar::Int16, 2), (Scalar::Int, 1)),
    ("unpackInt2x16", (Scalar::Int, 1), (Scalar::Int16, 2)),
    ("packUint2x16", (Scalar::Uint16, 2), (Scalar::Uint, 1)),
    ("unpackUint2x16", (Scalar::Uint, 1), (Scalar::Uint16, 2)),
    ("packInt4x16", (Scalar::Int16, 4), (Scalar::Int64, 1)),
    ("unpackInt4x16", (Scalar::Int64, 1), (Scalar::Int16, 4)),
    ("packUint4x16", (Scalar::Uint16, 4), (Scalar::Uint64, 1)),
    ("unpackUint4x16", (Scalar::Uint64, 1), (Scalar::Uint16, 4)),
];

const RELATIONS: &[(&str, &str)] = &[
    ("lessThan", "<"),
    ("lessThanEqual", "<="),
    ("greaterThan", ">"),
    ("greaterThanEqual", ">="),
    ("equal", "=="),
    ("notEqual", "!="),
];

const DERIVATIVES: &[(&str, u16)] = &[
    ("dFdx", 207),
    ("dFdy", 208),
    ("fwidth", 209),
    ("dFdxFine", 210),
    ("dFdyFine", 211),
    ("fwidthFine", 212),
    ("dFdxCoarse", 213),
    ("dFdyCoarse", 214),
    ("fwidthCoarse", 215),
];

fn truth() -> Type {
    Type::scalar(Scalar::Bool)
}

impl Compiler<'_> {
    /// The arguments of a function that works on each number: all as floats when `is_float`
    /// says so, all of one kind, and single ones as many times as the others have numbers.
    /// `None` when they don't fit together.
    fn alike_all(&mut self, values: &[Operand], is_float: bool) -> Option<Vec<Operand>> {
        let numerics: Vec<Numeric> = values
            .iter()
            .map(|value| value.of.numeric())
            .collect::<Option<_>>()?;
        let mut of = numerics.iter().map(|numeric| numeric.of).max()?;
        if is_float && !of.is_float() {
            of = Scalar::Float;
        }
        if numerics.iter().any(|numeric| numeric.of == Scalar::Bool) {
            return None;
        }
        let mut shape = Shape::Scalar;
        for numeric in &numerics {
            match (shape, numeric.shape) {
                (_, Shape::Scalar) => {}
                (Shape::Scalar, Shape::Vector(_)) => shape = numeric.shape,
                (before, own) if before == own => {}
                _ => return None,
            }
        }
        Some(
            values
                .iter()
                .map(|value| {
                    let value = self.recast(value, of);
                    self.spread(&value, Numeric { of, shape })
                })
                .collect(),
        )
    }

    /// `value` turned over when the window's y goes the other way.
    pub(super) fn along_window(&mut self, value: &Operand, place: Place) -> Result<Operand> {
        let scale = self.window(0, place)?;
        self.binary("*", value, &scale, place)
    }
}

fn each(compiler: &mut Compiler<'_>, name: &str, values: &[Operand]) -> Option<Operand> {
    let numbers = EACH
        .iter()
        .find(|(known, count, _)| *known == name && *count == values.len())
        .map(|(.., numbers)| *numbers)?;
    let kinds = values
        .iter()
        .map(|value| value.of.numeric().map(|numeric| numeric.of))
        .collect::<Option<Vec<_>>>()?;
    let of = kinds.into_iter().max()?;
    let [float, unsigned, signed] = numbers;
    let own = match of {
        of if of.is_float() => float,
        of if of.is_signed() => signed,
        _ => unsigned,
    };
    let arguments = compiler.alike_all(values, own == 0)?;
    let number = if own == 0 { float } else { own };
    let given: Vec<&Operand> = arguments.iter().collect();
    Some(compiler.extended(number, arguments[0].of.clone(), &given))
}

/// `mix` with truth values that pick.
fn picked(compiler: &mut Compiler<'_>, values: &[Operand]) -> Option<Operand> {
    let [no, yes, chosen] = values else {
        return None;
    };
    let wanted = chosen.of.numeric()?;
    if wanted.of != Scalar::Bool {
        return None;
    }
    let of = compiler.common(&no.of, &yes.of)?;
    let numeric = of.numeric()?;
    if numeric.shape != wanted.shape {
        return None;
    }
    let (no, yes) = (
        compiler.recast(no, numeric.of),
        compiler.recast(yes, numeric.of),
    );
    Some(compiler.operate(code::SELECT, numeric, &[chosen, &yes, &no]))
}

fn geometric(compiler: &mut Compiler<'_>, name: &str, values: &[Operand]) -> Option<Operand> {
    match (name, values.len()) {
        ("length", 1) | ("distance" | "dot", 2) => {
            let values = compiler.alike_all(values, true)?;
            let given: Vec<&Operand> = values.iter().collect();
            let numeric = values[0].numeric();
            let of = Type::scalar(numeric.of);
            Some(match name {
                "length" => compiler.extended(66, of, &given),
                "distance" => compiler.extended(67, of, &given),
                _ if numeric.count() == 1 => {
                    compiler.operate(code::FLOAT_MULTIPLY, numeric, &given)
                }
                _ => compiler.emitted(code::DOT, of, &[values[0].id(), values[1].id()]),
            })
        }
        ("cross", 2) => {
            let values = compiler.alike_all(values, true)?;
            if values[0].count() != 3 {
                return None;
            }
            Some(compiler.extended(68, values[0].of.clone(), &[&values[0], &values[1]]))
        }
        ("refract", 3) => {
            let both = compiler.alike_all(&values[..2], true)?;
            let eta = compiler.recast(&values[2], both[0].numeric().of);
            Some(compiler.extended(72, both[0].of.clone(), &[&both[0], &both[1], &eta]))
        }
        ("mod", 2) => {
            let values = compiler.alike_all(values, true)?;
            Some(compiler.operate(141, values[0].numeric(), &[&values[0], &values[1]]))
        }
        _ => None,
    }
}

fn relation(compiler: &mut Compiler<'_>, name: &str, values: &[Operand]) -> Option<Operand> {
    if let ("not" | "any" | "all", [value]) = (name, values) {
        let numeric = value.of.numeric().filter(|of| of.of == Scalar::Bool)?;
        return Some(match name {
            "not" => compiler.operate(code::LOGICAL_NOT, numeric, &[value]),
            _ if numeric.count() == 1 => value.clone(),
            "any" => compiler.emitted(code::ANY, truth(), &[value.id()]),
            _ => compiler.emitted(code::ALL, truth(), &[value.id()]),
        });
    }
    let (_, mark) = RELATIONS.iter().find(|(known, _)| *known == name)?;
    let [a, b] = values else {
        return None;
    };
    let of = compiler.common(&a.of, &b.of)?.numeric()?;
    let (a, b) = (compiler.recast(a, of.of), compiler.recast(b, of.of));
    if a.numeric().shape != b.numeric().shape {
        return None;
    }
    let opcode = crate::source::expression::operation(mark, of.of)?;
    Some(compiler.operate(opcode, of.with(Scalar::Bool), &[&a, &b]))
}

fn matrix(compiler: &mut Compiler<'_>, name: &str, values: &[Operand]) -> Option<Operand> {
    let first = values.first()?.of.numeric()?;
    match (name, values, first.shape) {
        ("matrixCompMult", [a, b], Shape::Matrix { .. }) if a.of == b.of => {
            Some(compiler.operate(code::FLOAT_MULTIPLY, first, &[a, b]))
        }
        ("outerProduct", [column, row], _) => {
            let (Shape::Vector(length), Shape::Vector(vectors)) =
                (first.shape, row.of.numeric()?.shape)
            else {
                return None;
            };
            let of = first.of.max(row.numeric().of).max(Scalar::Half);
            let of = match of {
                of if of.is_float() => of,
                _ => Scalar::Float,
            };
            let (column, row) = (compiler.recast(column, of), compiler.recast(row, of));
            let result = Type::matrix(of, vectors, length);
            Some(compiler.emitted(147, result, &[column.id(), row.id()]))
        }
        ("transpose", [value], Shape::Matrix { vectors, length }) => {
            let result = Type::matrix(first.of, length, vectors);
            Some(compiler.emitted(84, result, &[value.id()]))
        }
        ("determinant", [value], Shape::Matrix { .. }) => {
            Some(compiler.extended(33, Type::scalar(first.of), &[value]))
        }
        ("inverse", [value], Shape::Matrix { .. }) => {
            Some(compiler.extended(34, value.of.clone(), &[value]))
        }
        _ => None,
    }
}

fn bits(
    compiler: &mut Compiler<'_>,
    name: &str,
    values: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    if let [value] = values
        && let Some(numeric) = value.of.numeric()
    {
        if let Some((_, from, to)) = BITS_OF_EACH.iter().find(|(known, ..)| *known == name) {
            let value = compiler.convert(value, &Type::Numeric(numeric.with(*from)), place)?;
            return Ok(Some(
                compiler.bitcast(&value, Type::Numeric(numeric.with(*to))),
            ));
        }
        if let Some((_, from, to)) = BITS_OF_ALL.iter().find(|(known, ..)| *known == name) {
            let value = compiler.taken(value, from.0, from.1, place)?;
            return Ok(Some(compiler.bitcast(&value, Type::vector(to.0, to.1))));
        }
        if let Some((_, number, from, to)) = PACKS.iter().find(|(known, ..)| *known == name) {
            let value = compiler.taken(value, from.0, from.1, place)?;
            return Ok(Some(compiler.extended(
                *number,
                Type::vector(to.0, to.1),
                &[&value],
            )));
        }
        let is_integer = numeric.of.is_integer();
        let as_int = numeric.with(Scalar::Int);
        return Ok(match name {
            "isnan" | "isinf" => {
                let value = match numeric.of.is_float() {
                    true => value.clone(),
                    false => compiler.recast(value, Scalar::Float),
                };
                let opcode = if name == "isnan" { 156 } else { 157 };
                let of = Type::Numeric(numeric.with(Scalar::Bool));
                Some(compiler.emitted(opcode, of, &[value.id()]))
            }
            "bitfieldReverse" if is_integer => Some(compiler.operate(204, numeric, &[value])),
            "bitCount" if is_integer => {
                Some(compiler.emitted(205, Type::Numeric(as_int), &[value.id()]))
            }
            "findLSB" if is_integer => Some(compiler.extended(73, Type::Numeric(as_int), &[value])),
            "findMSB" if is_integer => {
                let number = if numeric.of.is_signed() { 74 } else { 75 };
                Some(compiler.extended(number, Type::Numeric(as_int), &[value]))
            }
            _ => None,
        });
    }
    match (name, values) {
        ("bitfieldExtract", [value, first, count]) => {
            let first = compiler.taken(first, Scalar::Int, 1, place)?;
            let count = compiler.taken(count, Scalar::Int, 1, place)?;
            let opcode = match value.numeric().of.is_signed() {
                true => 202,
                false => 203,
            };
            let operands = [value.id(), first.id(), count.id()];
            Ok(Some(compiler.emitted(opcode, value.of.clone(), &operands)))
        }
        ("bitfieldInsert", [base, insert, first, count]) => {
            let insert = compiler.convert(insert, &base.of, place)?;
            let first = compiler.taken(first, Scalar::Int, 1, place)?;
            let count = compiler.taken(count, Scalar::Int, 1, place)?;
            let operands = [base.id(), insert.id(), first.id(), count.id()];
            Ok(Some(compiler.emitted(201, base.of.clone(), &operands)))
        }
        _ => Ok(None),
    }
}

/// The functions that write some of their arguments.
fn with_outputs(
    compiler: &mut Compiler<'_>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let is_integer = |value: &Operand, of: Scalar| {
        value
            .of
            .numeric()
            .is_some_and(|numeric| numeric.of == of || numeric.of.is_integer())
    };
    match (name, arguments) {
        ("modf" | "frexp", [value, target]) => {
            let value = compiler.load(value, place)?;
            let Some(numeric) = value.of.numeric() else {
                return Ok(None);
            };
            let value = match numeric.of.is_float() {
                true => value,
                false => compiler.recast(&value, Scalar::Float),
            };
            let numeric = value.numeric();
            let (number, second) = match name {
                "modf" => (35, numeric),
                _ => (51, numeric.with(Scalar::Int)),
            };
            let copy = compiler.temporary(&Type::Numeric(second));
            let result = compiler.extended(number, value.of.clone(), &[&value, &copy]);
            let given = compiler.load(&copy, place)?;
            compiler.hand_out(target, &given, place)?;
            Ok(Some(result))
        }
        ("ldexp", [value, exponent]) => {
            let values = compiler.loaded(&[value.clone(), exponent.clone()], place)?;
            let Some(first) = compiler.alike_all(&values[..1], true) else {
                return Ok(None);
            };
            let of = first[0].numeric().with(Scalar::Int);
            let exponent = compiler.convert(&values[1], &Type::Numeric(of), place)?;
            Ok(Some(compiler.extended(
                53,
                first[0].of.clone(),
                &[&first[0], &exponent],
            )))
        }
        ("uaddCarry" | "usubBorrow", [a, b, target]) => {
            let a = compiler.load(a, place)?;
            if !is_integer(&a, Scalar::Uint) {
                return Ok(None);
            }
            let of = a.numeric().with(Scalar::Uint);
            let a = compiler.convert(&a, &Type::Numeric(of), place)?;
            let b = compiler.convert(b, &Type::Numeric(of), place)?;
            let is_sum = name == "uaddCarry";
            let opcode = if is_sum { code::ADD } else { code::SUBTRACT };
            let result = compiler.operate(opcode, of, &[&a, &b]);
            let (low, high) = if is_sum { (&result, &a) } else { (&a, &b) };
            let is_over = compiler.operate(176, of.with(Scalar::Bool), &[low, high]);
            let over = compiler.recast(&is_over, Scalar::Uint);
            compiler.hand_out(target, &over, place)?;
            Ok(Some(result))
        }
        ("umulExtended" | "imulExtended", [a, b, high, low]) => {
            let a = compiler.load(a, place)?;
            let (opcode, of) = match name {
                "umulExtended" => (151, a.numeric().with(Scalar::Uint)),
                _ => (152, a.numeric().with(Scalar::Int)),
            };
            let of = Type::Numeric(of);
            let a = compiler.convert(&a, &of, place)?;
            let b = compiler.convert(b, &of, place)?;
            let both = Type::array(of.clone(), Some(2));
            let product = compiler.emitted(opcode, both, &[a.id(), b.id()]);
            for (index, target) in [(1, high), (0, low)] {
                let half = compiler.extracted(&product, index, &of);
                compiler.hand_out(target, &half, place)?;
            }
            Ok(Some(Operand::nothing()))
        }
        _ => Ok(None),
    }
}

/// How a value changes from pixel to pixel, and inputs taken elsewhere in the pixel.
fn of_fragment(
    compiler: &mut Compiler<'_>,
    name: &str,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    if let Some((_, opcode)) = DERIVATIVES.iter().find(|(known, _)| *known == name) {
        let values = compiler.loaded(arguments, place)?;
        let Some(values) = compiler
            .alike_all(&values, true)
            .filter(|all| all.len() == 1)
        else {
            return Ok(None);
        };
        let change = compiler.emitted(*opcode, values[0].of.clone(), &[values[0].id()]);
        return match name.starts_with("dFdy") {
            true => compiler.along_window(&change, place).map(Some),
            false => Ok(Some(change)),
        };
    }
    let (number, extra) = match (name, arguments) {
        ("interpolateAtCentroid", [_]) => (76, None),
        ("interpolateAtSample", [_, sample]) => {
            (77, Some(compiler.taken(sample, Scalar::Int, 1, place)?))
        }
        ("interpolateAtOffset", [_, offset]) => {
            let offset = compiler.taken(offset, Scalar::Float, 2, place)?;
            let (x, y) = (compiler.part(&offset, 0), compiler.part(&offset, 1));
            let y = compiler.along_window(&y, place)?;
            let of = Type::vector(Scalar::Float, 2);
            (78, Some(compiler.construct(of, &[x, y])))
        }
        _ => return Ok(None),
    };
    let input = &arguments[0];
    let pointer = compiler.pointer_to(input, place)?;
    let mut operands = alloc::vec![compiler.module.functions_set, number, pointer];
    operands.extend(extra.as_ref().map(Operand::id));
    Ok(Some(compiler.emitted(
        code::EXTENDED,
        input.of.clone(),
        &operands,
    )))
}

/// A call of what a subroutine uniform picks: each function it may be, one after another.
fn of_subroutine(
    compiler: &mut Compiler<'_>,
    name: &Name,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    let (kind, chosen) = match compiler.symbol(name) {
        Some(Symbol::Operand(operand)) => match &operand.of {
            Type::Subroutine(kind) => (kind.clone(), operand.clone()),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    compiler.use_operand(&chosen);
    let one = Type::scalar(Scalar::Uint);
    let chosen = compiler.emitted(code::LOAD, one.clone(), &[chosen.id()]);
    let candidates = compiler
        .glsl
        .subroutines
        .get(&kind)
        .cloned()
        .unwrap_or_default();
    let after = compiler.module.id();
    let mut result: Option<Operand> = None;
    for (index, syntax) in candidates {
        let known = compiler.functions.get(&syntax.name).and_then(|functions| {
            functions
                .iter()
                .find(|function| Rc::ptr_eq(&function.syntax, &syntax))
                .cloned()
        });
        let function = match known {
            Some(function) => function,
            None => {
                let function = compiler.outside(|compiler| compiler.signature(&syntax, None))?;
                let function = Rc::new(function);
                compiler
                    .functions
                    .entry(syntax.name.clone())
                    .or_default()
                    .push(function.clone());
                function
            }
        };
        if function.parameters.len() != arguments.len() {
            return fault(place, alloc::format!("'{name}' takes other arguments"));
        }
        let index = compiler.number(index);
        let single = Numeric::vector(Scalar::Bool, 1);
        let is_this = compiler.operate(code::EQUAL, single, &[&chosen, &index]);
        let [own, next] = [(); 2].map(|()| compiler.module.id());
        compiler.branch_if(&is_this, own, next);
        compiler.label(own);
        let given = compiler.call(&function, None, arguments.to_vec(), place)?;
        if function.result != Type::Void {
            let target = match &result {
                Some(target) => target.clone(),
                None => compiler.temporary(&function.result),
            };
            compiler.store(&target, &given, place)?;
            result = Some(target);
        }
        compiler.branch(after);
        compiler.label(next);
    }
    compiler.label(after);
    match result {
        Some(target) => compiler.load(&target, place).map(Some),
        None => Ok(Some(Operand::nothing())),
    }
}

/// Calls the language's own function `name`; `None` when none takes these arguments.
pub(crate) fn call(
    compiler: &mut Compiler<'_>,
    name: &Name,
    arguments: &[Operand],
    place: Place,
) -> Result<Option<Operand>> {
    if let Some(result) = of_subroutine(compiler, name, arguments, place)? {
        return Ok(Some(result));
    }
    if &**name == "ftransform" && prelude::declare(compiler, name)? {
        let function = compiler
            .functions
            .get(name)
            .and_then(|functions| functions.first())
            .cloned();
        if let Some(function) = function {
            return compiler.call(&function, None, Vec::new(), place).map(Some);
        }
    }
    if let Some(result) = textures::call(compiler, name, arguments, place)? {
        return Ok(Some(result));
    }
    if let Some(result) = groups::call(compiler, name, arguments, place)? {
        return Ok(Some(result));
    }
    if let Some(result) = of_fragment(compiler, name, arguments, place)? {
        return Ok(Some(result));
    }
    if let Some(result) = with_outputs(compiler, name, arguments, place)? {
        return Ok(Some(result));
    }
    let is_all_numbers = arguments
        .iter()
        .all(|argument| argument.of.numeric().is_some());
    if !is_all_numbers {
        return Ok(None);
    }
    let values = compiler.loaded(arguments, place)?;
    if &**name == "mix"
        && let Some(result) = picked(compiler, &values)
    {
        return Ok(Some(result));
    }
    for work in [each, geometric, relation, matrix] {
        if let Some(result) = work(compiler, name, &values) {
            return Ok(Some(result));
        }
    }
    if let Some(result) = bits(compiler, name, &values, place)? {
        return Ok(Some(result));
    }
    let noise = match &**name {
        "noise1" => 1,
        "noise2" => 2,
        "noise3" => 3,
        "noise4" => 4,
        _ => return Ok(None),
    };
    Ok(Some(compiler.zero(&Type::vector(Scalar::Float, noise))))
}

/// A matrix from one number along its middle, or from another matrix over the unit matrix.
fn construct_matrix(compiler: &mut Compiler<'_>, of: Numeric, value: &Operand) -> Operand {
    let Shape::Matrix { vectors, length } = of.shape else {
        return value.clone();
    };
    let value = compiler.recast(value, of.of);
    let zero = compiler.repeated(Numeric::vector(of.of, 1), 0.0);
    let one = compiler.repeated(Numeric::vector(of.of, 1), 1.0);
    let given = value.numeric().shape;
    let mut parts = Vec::with_capacity(of.count() as usize);
    for vector in 0..vectors {
        for place in 0..length {
            parts.push(match given {
                Shape::Matrix {
                    vectors: from_vectors,
                    length: from_length,
                } if vector < from_vectors && place < from_length => compiler.part(
                    &value,
                    u32::from(vector) * u32::from(from_length) + u32::from(place),
                ),
                Shape::Scalar if vector == place => value.clone(),
                Shape::Matrix { .. } if vector == place => one.clone(),
                _ => zero.clone(),
            });
        }
    }
    compiler.construct(Type::Numeric(of), &parts)
}

/// `of(arguments)`.
pub(crate) fn construct(
    compiler: &mut Compiler<'_>,
    of: Type,
    arguments: &[Operand],
    place: Place,
) -> Result<Operand> {
    match &of {
        Type::Array(element, length) => {
            let count = crate::ir::number(arguments.len());
            if length.is_some_and(|length| length != count) || count == 0 {
                return fault(place, "an array needs a value for each element");
            }
            let mut parts = Vec::with_capacity(arguments.len());
            let mut inner = (**element).clone();
            for argument in arguments {
                if let (Type::Array(_, None), Type::Array(..)) = (&inner, &argument.of) {
                    inner = argument.of.clone();
                }
                parts.push(compiler.convert(argument, &inner, place)?);
            }
            Ok(compiler.construct(Type::array(inner, Some(count)), &parts))
        }
        Type::Struct(inner) => {
            if inner.members.len() != arguments.len() {
                return fault(
                    place,
                    alloc::format!("'{}' needs a value for each member", inner.name),
                );
            }
            let mut parts = Vec::with_capacity(arguments.len());
            for (member, argument) in inner.members.iter().zip(arguments) {
                parts.push(compiler.convert(argument, &member.of, place)?);
            }
            Ok(compiler.construct(of.clone(), &parts))
        }
        Type::Numeric(numeric) => {
            let values = compiler.loaded(arguments, place)?;
            if values.is_empty() || values.iter().any(|value| value.of.numeric().is_none()) {
                return fault(place, alloc::format!("'{}' is made of numbers", of.said()));
            }
            if let [one] = &values[..] {
                let given = one.numeric();
                if numeric.is_matrix() && (given.count() == 1 || given.is_matrix()) {
                    return Ok(construct_matrix(compiler, *numeric, one));
                }
                if given.count() == 1 {
                    let value = compiler.recast(one, numeric.of);
                    return Ok(compiler.spread(&value, *numeric));
                }
            }
            let mut left = numeric.count();
            let mut parts = Vec::with_capacity(values.len());
            for value in &values {
                if left == 0 {
                    return fault(place, alloc::format!("too many values for '{}'", of.said()));
                }
                let count = value.count();
                let value = match count > left {
                    true => {
                        let first: Vec<u8> = (0..left as u8).collect();
                        compiler.shuffled(value, &first)
                    }
                    false => value.clone(),
                };
                left -= value.count();
                parts.push(compiler.recast(&value, numeric.of));
            }
            match left {
                0 => Ok(compiler.construct(of.clone(), &parts)),
                _ => fault(place, alloc::format!("too few values for '{}'", of.said())),
            }
        }
        _ => fault(place, alloc::format!("'{}' can't be made", of.said())),
    }
}
