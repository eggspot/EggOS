//! Functions the shading languages have and GPUs don't, written with what GPUs have: angles,
//! powers, packing, geometry and matrices. Every front end uses the same ones.

use crate::builder::Builder;
use crate::ir::{Alu, Value, Width};
use alloc::vec::Vec;
use core::f64::consts::{FRAC_PI_2, FRAC_PI_4, LOG2_E, PI};

/// `-1`, `0` or `1` by the sign of the float `value`.
pub fn fsign(builder: &mut Builder, value: Value) -> Value {
    let width = builder.width(value);
    let [zero, one, minus_one] = [0.0, 1.0, -1.0].map(|bits| builder.float(bits, width));
    let is_above = builder.alu(Alu::FLess, &[zero, value]);
    let is_below = builder.alu(Alu::FLess, &[value, zero]);
    let below = builder.select(is_below, minus_one, zero);
    builder.select(is_above, one, below)
}

/// `-1`, `0` or `1` by the sign of the integer `value`.
pub fn isign(builder: &mut Builder, value: Value) -> Value {
    let width = builder.width(value);
    let [one, minus_one] = [1, u64::MAX].map(|bits| builder.constant(bits, width));
    let at_most = builder.alu(Alu::SMin, &[value, one]);
    builder.alu(Alu::SMax, &[at_most, minus_one])
}

/// The integer `value` without its sign.
pub fn iabs(builder: &mut Builder, value: Value) -> Value {
    let negated = builder.alu(Alu::INeg, &[value]);
    builder.alu(Alu::SMax, &[value, negated])
}

/// `x` to the power `y`, for `x` not below zero.
pub fn pow(builder: &mut Builder, x: Value, y: Value) -> Value {
    let logarithm = builder.alu(Alu::FLog2, &[x]);
    let product = builder.fmul(logarithm, y);
    let power = builder.alu(Alu::FExp2, &[product]);
    let width = builder.width(x);
    let [zero, one] = [0.0, 1.0].map(|bits| builder.float(bits, width));
    let is_zeroth = builder.alu(Alu::FEqual, &[y, zero]);
    builder.select(is_zeroth, one, power)
}

/// `e` to the power `x`.
pub fn exp(builder: &mut Builder, x: Value) -> Value {
    let factor = builder.float(LOG2_E, builder.width(x));
    let scaled = builder.fmul(x, factor);
    builder.alu(Alu::FExp2, &[scaled])
}

/// The natural logarithm of `x`.
pub fn log(builder: &mut Builder, x: Value) -> Value {
    let factor = builder.float(1.0 / LOG2_E, builder.width(x));
    let logarithm = builder.alu(Alu::FLog2, &[x]);
    builder.fmul(logarithm, factor)
}

/// The tangent of `x`.
pub fn tan(builder: &mut Builder, x: Value) -> Value {
    let sine = builder.alu(Alu::FSin, &[x]);
    let cosine = builder.alu(Alu::FCos, &[x]);
    builder.alu(Alu::FDiv, &[sine, cosine])
}

/// The value of the polynomial with these coefficients, the highest power's first.
fn polynomial(builder: &mut Builder, x: Value, coefficients: &[f64]) -> Value {
    let width = builder.width(x);
    let mut sum = builder.float(coefficients[0], width);
    for &coefficient in &coefficients[1..] {
        let next = builder.float(coefficient, width);
        sum = builder.alu(Alu::Fma, &[sum, x, next]);
    }
    sum
}

/// The arc tangent of `x`, by its Taylor-like minimax polynomial after folding into 0 to 1.
pub fn atan(builder: &mut Builder, x: Value) -> Value {
    let width = builder.width(x);
    let one = builder.float(1.0, width);
    let size = builder.alu(Alu::FAbs, &[x]);
    let is_large = builder.alu(Alu::FLess, &[one, size]);
    let inverse = builder.alu(Alu::FDiv, &[one, size]);
    let reduced = builder.select(is_large, inverse, size);
    let square = builder.fmul(reduced, reduced);
    let series = polynomial(
        builder,
        square,
        &[
            0.002_823_638_962_581_753_1,
            -0.015_956_902_876_496_315,
            0.042_504_988_610_744_476,
            -0.074_890_092_015_266_42,
            0.106_347_933_411_598_21,
            -0.142_027_363_181_114_2,
            0.199_926_957_488_059_98,
            -0.333_331_018_686_294_56,
            1.0,
        ],
    );
    let small = builder.fmul(series, reduced);
    let quarter = builder.float(FRAC_PI_2, width);
    let large = builder.fsub(quarter, small);
    let angle = builder.select(is_large, large, small);
    with_sign_of(builder, angle, x)
}

/// `size` with the sign bit of `sign`.
pub fn with_sign_of(builder: &mut Builder, size: Value, sign: Value) -> Value {
    let width = builder.width(size);
    let sign_bit = builder.constant(1 << (width.bits() - 1), width);
    let kept = builder.alu(Alu::And, &[sign, sign_bit]);
    let positive = builder.alu(Alu::FAbs, &[size]);
    builder.alu(Alu::Or, &[positive, kept])
}

/// The angle of the point `x`, `y`.
pub fn atan2(builder: &mut Builder, y: Value, x: Value) -> Value {
    let width = builder.width(x);
    let zero = builder.float(0.0, width);
    let half_turn = builder.float(PI, width);
    let quarter = builder.float(FRAC_PI_2, width);
    let eighth = builder.float(FRAC_PI_4, width);
    let [across, up] = [x, y].map(|value| builder.alu(Alu::FAbs, &[value]));
    let is_steep = builder.alu(Alu::FLess, &[across, up]);
    let low = builder.select(is_steep, across, up);
    let high = builder.select(is_steep, up, across);
    let ratio = builder.alu(Alu::FDiv, &[low, high]);
    let angle = atan(builder, ratio);
    let is_same = builder.alu(Alu::FEqual, &[across, up]);
    let angle = builder.select(is_same, eighth, angle);
    let is_origin = builder.alu(Alu::FEqual, &[high, zero]);
    let angle = builder.select(is_origin, zero, angle);
    let steep = builder.fsub(quarter, angle);
    let first_quadrant = builder.select(is_steep, steep, angle);
    let mirrored = builder.fsub(half_turn, first_quadrant);
    let sign_place = builder.integer(width.bits() - 1);
    let sign = builder.alu(Alu::ShiftRight, &[x, sign_place]);
    let is_left = builder.is_nonzero(sign);
    let angle = builder.select(is_left, mirrored, first_quadrant);
    with_sign_of(builder, angle, y)
}

/// The arc sine of `x`, by the arc tangent of the triangle it names.
pub fn asin(builder: &mut Builder, x: Value) -> Value {
    let other = other_side(builder, x);
    atan2(builder, x, other)
}

/// The arc cosine of `x`.
pub fn acos(builder: &mut Builder, x: Value) -> Value {
    let other = other_side(builder, x);
    atan2(builder, other, x)
}

/// `sqrt((1 - x) * (1 + x))`.
fn other_side(builder: &mut Builder, x: Value) -> Value {
    let one = builder.float(1.0, builder.width(x));
    let less = builder.fsub(one, x);
    let more = builder.fadd(one, x);
    let square = builder.fmul(less, more);
    builder.alu(Alu::FSqrt, &[square])
}

fn exponentials(builder: &mut Builder, x: Value) -> (Value, Value) {
    let grown = exp(builder, x);
    let negated = builder.alu(Alu::FNeg, &[x]);
    let shrunk = exp(builder, negated);
    (grown, shrunk)
}

/// The hyperbolic sine of `x`; near zero its series, where the exponentials cancel.
pub fn sinh(builder: &mut Builder, x: Value) -> Value {
    let width = builder.width(x);
    let (grown, shrunk) = exponentials(builder, x);
    let half = builder.float(0.5, width);
    let difference = builder.fsub(grown, shrunk);
    let large = builder.fmul(difference, half);
    let square = builder.fmul(x, x);
    let series = polynomial(
        builder,
        square,
        &[1.0 / 5040.0, 1.0 / 120.0, 1.0 / 6.0, 1.0],
    );
    let small = builder.fmul(series, x);
    let size = builder.alu(Alu::FAbs, &[x]);
    let is_small = builder.alu(Alu::FLess, &[size, half]);
    builder.select(is_small, small, large)
}

/// The hyperbolic cosine of `x`.
pub fn cosh(builder: &mut Builder, x: Value) -> Value {
    let (grown, shrunk) = exponentials(builder, x);
    let half = builder.float(0.5, builder.width(x));
    let sum = builder.fadd(grown, shrunk);
    builder.fmul(sum, half)
}

/// The hyperbolic tangent of `x`.
pub fn tanh(builder: &mut Builder, x: Value) -> Value {
    let width = builder.width(x);
    let [low, high] = [-20.0, 20.0].map(|bits| builder.float(bits, width));
    let x = builder.fclamp(x, low, high);
    let sine = sinh(builder, x);
    let cosine = cosh(builder, x);
    builder.alu(Alu::FDiv, &[sine, cosine])
}

/// The inverse hyperbolic sine of `x`.
pub fn asinh(builder: &mut Builder, x: Value) -> Value {
    let one = builder.float(1.0, builder.width(x));
    let size = builder.alu(Alu::FAbs, &[x]);
    let square = builder.alu(Alu::Fma, &[size, size, one]);
    let root = builder.alu(Alu::FSqrt, &[square]);
    let sum = builder.fadd(size, root);
    let logarithm = log(builder, sum);
    with_sign_of(builder, logarithm, x)
}

/// The inverse hyperbolic cosine of `x`.
pub fn acosh(builder: &mut Builder, x: Value) -> Value {
    let one = builder.float(1.0, builder.width(x));
    let less = builder.fsub(x, one);
    let more = builder.fadd(x, one);
    let square = builder.fmul(less, more);
    let root = builder.alu(Alu::FSqrt, &[square]);
    let sum = builder.fadd(x, root);
    log(builder, sum)
}

/// The inverse hyperbolic tangent of `x`.
pub fn atanh(builder: &mut Builder, x: Value) -> Value {
    let width = builder.width(x);
    let [one, half] = [1.0, 0.5].map(|bits| builder.float(bits, width));
    let more = builder.fadd(one, x);
    let less = builder.fsub(one, x);
    let ratio = builder.alu(Alu::FDiv, &[more, less]);
    let logarithm = log(builder, ratio);
    builder.fmul(logarithm, half)
}

/// `a` where `t` is 0, `b` where it is 1.
pub fn mix(builder: &mut Builder, a: Value, b: Value, t: Value) -> Value {
    let one = builder.float(1.0, builder.width(t));
    let rest = builder.fsub(one, t);
    let first = builder.fmul(a, rest);
    let second = builder.fmul(b, t);
    builder.fadd(first, second)
}

/// 0 where `x` is below `edge`, else 1.
pub fn step(builder: &mut Builder, edge: Value, x: Value) -> Value {
    let width = builder.width(x);
    let [zero, one] = [0.0, 1.0].map(|bits| builder.float(bits, width));
    let is_below = builder.alu(Alu::FLess, &[x, edge]);
    builder.select(is_below, zero, one)
}

/// The smooth way from 0 at `low` to 1 at `high`.
pub fn smooth_step(builder: &mut Builder, low: Value, high: Value, x: Value) -> Value {
    let width = builder.width(x);
    let distance = builder.fsub(x, low);
    let whole = builder.fsub(high, low);
    let ratio = builder.alu(Alu::FDiv, &[distance, whole]);
    let t = builder.alu(Alu::FSaturate, &[ratio]);
    let [two, three] = [2.0, 3.0].map(|bits| builder.float(bits, width));
    let doubled = builder.fmul(two, t);
    let rest = builder.fsub(three, doubled);
    let square = builder.fmul(t, t);
    builder.fmul(square, rest)
}

/// `x - y * floor(x / y)`: with the sign of `y`.
pub fn floor_modulo(builder: &mut Builder, x: Value, y: Value) -> Value {
    let quotient = builder.alu(Alu::FDiv, &[x, y]);
    let whole = builder.alu(Alu::FFloor, &[quotient]);
    let product = builder.fmul(whole, y);
    builder.fsub(x, product)
}

/// `x - y * trunc(x / y)`: with the sign of `x`.
pub fn truncated_remainder(builder: &mut Builder, x: Value, y: Value) -> Value {
    let quotient = builder.alu(Alu::FDiv, &[x, y]);
    let whole = builder.alu(Alu::FTruncate, &[quotient]);
    let product = builder.fmul(whole, y);
    builder.fsub(x, product)
}

/// The remainder of two signed integers with the sign of `y`.
pub fn signed_modulo(builder: &mut Builder, x: Value, y: Value) -> Value {
    let zero = builder.constant(0, builder.width(x));
    let remainder = builder.alu(Alu::SRem, &[x, y]);
    let moved = builder.iadd(remainder, y);
    let signs = builder.alu(Alu::Xor, &[remainder, y]);
    let differ = builder.alu(Alu::SLess, &[signs, zero]);
    let is_nonzero = builder.is_nonzero(remainder);
    let needs_move = builder.alu(Alu::And, &[differ, is_nonzero]);
    builder.select(needs_move, moved, remainder)
}

/// The length of a vector.
pub fn length(builder: &mut Builder, vector: &[Value]) -> Value {
    match vector {
        &[only] => builder.alu(Alu::FAbs, &[only]),
        _ => {
            let square = builder.dot(vector, vector);
            builder.alu(Alu::FSqrt, &[square])
        }
    }
}

/// The vector of length 1 in the same direction.
pub fn normalise(builder: &mut Builder, vector: &[Value]) -> Vec<Value> {
    if let &[only] = vector {
        return alloc::vec![fsign(builder, only)];
    }
    let square = builder.dot(vector, vector);
    let scale = builder.alu(Alu::FInverseSqrt, &[square]);
    vector
        .iter()
        .map(|&part| builder.fmul(part, scale))
        .collect()
}

/// The cross product of two vectors of three.
pub fn cross(builder: &mut Builder, a: [Value; 3], b: [Value; 3]) -> [Value; 3] {
    [(1, 2), (2, 0), (0, 1)].map(|(i, j)| {
        let first = builder.fmul(a[i], b[j]);
        let second = builder.fmul(a[j], b[i]);
        builder.fsub(first, second)
    })
}

/// `incident` mirrored by the plane `normal` stands on.
pub fn reflect(builder: &mut Builder, incident: &[Value], normal: &[Value]) -> Vec<Value> {
    let along = builder.dot(normal, incident);
    let twice = builder.fadd(along, along);
    incident
        .iter()
        .zip(normal)
        .map(|(&i, &n)| {
            let moved = builder.fmul(twice, n);
            builder.fsub(i, moved)
        })
        .collect()
}

/// `incident` bent at the plane `normal` stands on, by the ratio `eta`; zero when it is
/// mirrored whole.
pub fn refract(
    builder: &mut Builder,
    incident: &[Value],
    normal: &[Value],
    eta: Value,
) -> Vec<Value> {
    let width = builder.width(eta);
    let [zero, one] = [0.0, 1.0].map(|bits| builder.float(bits, width));
    let along = builder.dot(normal, incident);
    let along_square = builder.fmul(along, along);
    let across = builder.fsub(one, along_square);
    let eta_square = builder.fmul(eta, eta);
    let bent = builder.fmul(eta_square, across);
    let k = builder.fsub(one, bent);
    let is_mirrored = builder.alu(Alu::FLess, &[k, zero]);
    let root = builder.alu(Alu::FSqrt, &[k]);
    let part = builder.alu(Alu::Fma, &[eta, along, root]);
    incident
        .iter()
        .zip(normal)
        .map(|(&i, &n)| {
            let scaled = builder.fmul(eta, i);
            let moved = builder.fmul(part, n);
            let direction = builder.fsub(scaled, moved);
            builder.select(is_mirrored, zero, direction)
        })
        .collect()
}

/// The determinant of a square matrix, column after column.
pub fn determinant(builder: &mut Builder, matrix: &[Value], size: usize) -> Value {
    match size {
        0 | 1 => matrix[0],
        2 => {
            let first = builder.fmul(matrix[0], matrix[3]);
            let second = builder.fmul(matrix[2], matrix[1]);
            builder.fsub(first, second)
        }
        _ => {
            let parts: Vec<Value> = (0..size)
                .map(|column| {
                    let smaller = cofactor(builder, matrix, size, column, 0);
                    builder.fmul(matrix[column * size], smaller)
                })
                .collect();
            builder.sum(&parts)
        }
    }
}

/// The determinant without a column and a row, negated at odd places.
fn cofactor(
    builder: &mut Builder,
    matrix: &[Value],
    size: usize,
    column: usize,
    row: usize,
) -> Value {
    let rest: Vec<Value> = (0..size)
        .filter(|&other| other != column)
        .flat_map(|other| (0..size).map(move |place| (other, place)))
        .filter(|&(_, place)| place != row)
        .map(|(other, place)| matrix[other * size + place])
        .collect();
    let smaller = determinant(builder, &rest, size - 1);
    match (column + row) % 2 {
        0 => smaller,
        _ => builder.alu(Alu::FNeg, &[smaller]),
    }
}

/// The inverse of a square matrix, column after column.
pub fn inverse(builder: &mut Builder, matrix: &[Value], size: usize) -> Vec<Value> {
    let one = builder.float(1.0, builder.width(matrix[0]));
    if size == 1 {
        return alloc::vec![builder.alu(Alu::FDiv, &[one, matrix[0]])];
    }
    let cofactors: Vec<Value> = (0..size * size)
        .map(|place| cofactor(builder, matrix, size, place / size, place % size))
        .collect();
    let parts: Vec<Value> = (0..size)
        .map(|column| builder.fmul(matrix[column * size], cofactors[column * size]))
        .collect();
    let whole = builder.sum(&parts);
    let scale = builder.alu(Alu::FDiv, &[one, whole]);
    (0..size * size)
        .map(|place| {
            let (column, row) = (place / size, place % size);
            builder.fmul(cofactors[row * size + column], scale)
        })
        .collect()
}

/// `value`, a float from 0 (or -1 when signed) to 1, as an integer of `bits` bits in 32.
pub fn to_normalised(builder: &mut Builder, value: Value, bits: u32, is_signed: bool) -> Value {
    let width = builder.width(value);
    let steps = f64::from((1u64 << (bits - u32::from(is_signed))) as u32 - 1);
    let low = match is_signed {
        true => -1.0,
        false => 0.0,
    };
    let [low, high, steps] = [low, 1.0, steps].map(|bits| builder.float(bits, width));
    let kept = builder.fclamp(value, low, high);
    let scaled = builder.fmul(kept, steps);
    let rounded = builder.alu(Alu::FRoundEven, &[scaled]);
    match is_signed {
        true => {
            let whole = builder.alu_to(Alu::FToS, &[rounded], Width::W32);
            low_bits(builder, whole, bits)
        }
        false => builder.alu_to(Alu::FToU, &[rounded], Width::W32),
    }
}

/// The float that `bits` bits of the 32-bit `value` from bit `at` on stand for.
pub fn from_normalised(
    builder: &mut Builder,
    value: Value,
    at: u32,
    bits: u32,
    is_signed: bool,
) -> Value {
    let whole = field(builder, value, at, bits, is_signed);
    let steps = f64::from((1u64 << (bits - u32::from(is_signed))) as u32 - 1);
    let steps = builder.float(1.0 / steps, Width::W32);
    match is_signed {
        true => {
            let float = builder.alu_to(Alu::SToF, &[whole], Width::W32);
            let scaled = builder.fmul(float, steps);
            let least = builder.float(-1.0, Width::W32);
            builder.alu(Alu::FMax, &[scaled, least])
        }
        false => {
            let float = builder.alu_to(Alu::UToF, &[whole], Width::W32);
            builder.fmul(float, steps)
        }
    }
}

/// `bits` bits of `value` from bit `at` on.
pub fn field(builder: &mut Builder, value: Value, at: u32, bits: u32, is_signed: bool) -> Value {
    let [at, bits] = [at, bits].map(|number| builder.integer(number));
    let alu = match is_signed {
        true => Alu::ExtractSigned,
        false => Alu::ExtractUnsigned,
    };
    builder.alu(alu, &[value, at, bits])
}

fn low_bits(builder: &mut Builder, value: Value, bits: u32) -> Value {
    let mask = builder.constant(u64::MAX >> (64 - bits), builder.width(value));
    builder.alu(Alu::And, &[value, mask])
}

/// Integers of `bits` bits each, put into one of 32 bits, the first lowest.
pub fn pack(builder: &mut Builder, parts: &[Value], bits: u32) -> Value {
    let mut whole = builder.integer(0);
    for (place, &part) in (0..).zip(parts) {
        let shift = builder.integer(place * bits);
        let moved = builder.alu(Alu::ShiftLeft, &[part, shift]);
        whole = builder.alu(Alu::Or, &[whole, moved]);
    }
    whole
}

/// `insert`'s low `count` bits put into `base` from bit `offset` on.
pub fn insert_bits(
    builder: &mut Builder,
    base: Value,
    insert: Value,
    offset: Value,
    count: Value,
) -> Value {
    let width = builder.width(base);
    let all = builder.constant(u64::MAX, width);
    let mask = builder.alu(Alu::ExtractUnsigned, &[all, offset, count]);
    let mask = builder.alu(Alu::ShiftLeft, &[mask, offset]);
    let moved = builder.alu(Alu::ShiftLeft, &[insert, offset]);
    let new = builder.alu(Alu::And, &[moved, mask]);
    let others = builder.alu(Alu::Not, &[mask]);
    let kept = builder.alu(Alu::And, &[base, others]);
    builder.alu(Alu::Or, &[kept, new])
}

/// The 32-bit float `value` rounded to a half float, in the low half of 32 bits.
pub fn to_half_bits(builder: &mut Builder, value: Value) -> Value {
    let half = builder.alu_to(Alu::FToF, &[value], Width::W16);
    builder.alu_to(Alu::UToU, &[half], Width::W32)
}

/// The half float in `value`'s bits from `at` on, as a 32-bit float.
pub fn from_half_bits(builder: &mut Builder, value: Value, at: u32) -> Value {
    let bits = field(builder, value, at, 16, false);
    let half = builder.alu_to(Alu::UToU, &[bits], Width::W16);
    builder.alu_to(Alu::FToF, &[half], Width::W32)
}

/// Whether `value` is not a number.
pub fn is_not_a_number(builder: &mut Builder, value: Value) -> Value {
    builder.alu(Alu::FNotEqual, &[value, value])
}

/// Whether `value` is infinite.
pub fn is_infinite(builder: &mut Builder, value: Value) -> Value {
    let infinity = builder.float(f64::INFINITY, builder.width(value));
    let size = builder.alu(Alu::FAbs, &[value]);
    builder.alu(Alu::FEqual, &[size, infinity])
}

/// `index`, a signed integer of any width, as `width` bits.
pub fn as_index(builder: &mut Builder, index: Value, width: Width) -> Value {
    match builder.width(index) == width {
        true => index,
        false => builder.alu_to(Alu::SToS, &[index], width),
    }
}

/// The one of `values` at `index`; the last when it is past them.
pub fn choose(builder: &mut Builder, values: &[Value], index: Value) -> Value {
    if let Some(known) = builder.known(index) {
        let last = values.len() as u64 - 1;
        return values[known.min(last) as usize];
    }
    let index = as_index(builder, index, Width::W32);
    let mut chosen = values[values.len() - 1];
    for (place, &value) in (0..).zip(&values[..values.len() - 1]).rev() {
        let place = builder.integer(place);
        let is_this = builder.alu(Alu::IEqual, &[index, place]);
        chosen = builder.select(is_this, value, chosen);
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::{Shader, Stage};

    fn computed(
        given: &[f32],
        write: impl Fn(&mut Builder, &[Value]) -> Vec<Value>,
        count: usize,
    ) -> Vec<f32> {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let values: Vec<Value> = (0..given.len() as u32)
            .map(|index| read_word(&mut builder, index))
            .collect();
        for (index, value) in (0..).zip(write(&mut builder, &values)) {
            write_word(&mut builder, index, value);
        }
        let given: Vec<u32> = given.iter().map(|value| value.to_bits()).collect();
        compute_words(&builder.finish(), &given, count)
            .into_iter()
            .map(f32::from_bits)
            .collect()
    }

    fn assert_near(found: f32, expected: f32) {
        let error = (found - expected).abs();
        assert!(
            error <= 2e-6 * expected.abs().max(1.0),
            "{found} is not {expected}"
        );
    }

    #[test]
    fn angles_are_the_standard_library_s() {
        for x in [-0.99f32, -0.5, -0.0, 0.0, 0.3, 0.70, 0.999] {
            let found = computed(
                &[x],
                |builder, values| {
                    vec![
                        asin(builder, values[0]),
                        acos(builder, values[0]),
                        atan(builder, values[0]),
                        atanh(builder, values[0]),
                    ]
                },
                4,
            );
            assert_near(found[0], x.asin());
            assert_near(found[1], x.acos());
            assert_near(found[2], x.atan());
            assert_near(found[3], x.atanh());
        }
    }

    #[test]
    fn the_angle_of_a_point_knows_its_quadrant() {
        for (y, x) in [
            (1.0f32, 1.0f32),
            (1.0, -1.0),
            (-1.0, -1.0),
            (-3.0, 2.0),
            (0.0, -1.0),
            (0.0, 0.0),
            (5.0, 0.0),
            (1e-3, -40.0),
        ] {
            let found = computed(
                &[y, x],
                |builder, values| vec![atan2(builder, values[0], values[1])],
                1,
            );
            assert_near(found[0], y.atan2(x));
        }
    }

    #[test]
    fn a_matrix_times_its_inverse_changes_nothing() {
        let matrix = [
            2.0f32, 0.5, 0.0, 1.0, -1.0, 3.0, 0.25, 0.0, 0.0, 1.0, 4.0, 0.0, 5.0, 6.0, 7.0, 1.0,
        ];
        let found = computed(&matrix, |builder, values| inverse(builder, values, 4), 16);
        for column in 0..4 {
            for row in 0..4 {
                let sum: f32 = (0..4)
                    .map(|place| matrix[place * 4 + row] * found[column * 4 + place])
                    .sum();
                let expected = if column == row { 1.0 } else { 0.0 };
                assert!((sum - expected).abs() < 1e-5, "{column} {row}: {sum}");
            }
        }
    }

    #[test]
    fn normalised_integers_come_back_as_they_went() {
        let found = computed(
            &[-1.0, 0.5, 0.25, 2.0],
            |builder, values| {
                let parts: Vec<Value> = values
                    .iter()
                    .map(|&value| to_normalised(builder, value, 8, true))
                    .collect();
                let whole = pack(builder, &parts, 8);
                (0..4)
                    .map(|place| from_normalised(builder, whole, 8 * place, 8, true))
                    .collect()
            },
            4,
        );
        assert_eq!(found, [-1.0, 64.0 / 127.0, 32.0 / 127.0, 1.0]);
    }

    #[test]
    fn any_number_to_the_power_zero_is_one() {
        let found = computed(
            &[0.0, 3.0],
            |builder, values| {
                let zero = builder.float(0.0, Width::W32);
                vec![
                    pow(builder, values[0], zero),
                    pow(builder, values[1], values[1]),
                ]
            },
            2,
        );
        assert_eq!(found[0], 1.0);
        assert!((found[1] - 27.0).abs() < 1e-4);
    }
}
