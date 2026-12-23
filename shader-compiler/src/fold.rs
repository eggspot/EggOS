//! What each arithmetic operation gives for known bits: the one definition of their meaning,
//! used to fold constants and by the evaluator.

use crate::ir::{Alu, Width};
use eggos_math as math;

const HALF_FRACTION_BITS: i32 = 10;
const HALF_LEAST_EXPONENT: i32 = -14;
const HALF_GREATEST_EXPONENT: i32 = 15;
const HALF_SIGN: u16 = 0x8000;
const HALF_INFINITY: u16 = 0x7c00;
const HALF_NOT_A_NUMBER: u16 = 0x7e00;

/// The half float `bits` as a double, exactly.
pub fn half_to_double(bits: u16) -> f64 {
    let fraction = f64::from(bits & 0x3ff);
    let exponent = i32::from(bits >> 10 & 0x1f);
    let magnitude = match (exponent, bits & 0x3ff) {
        (0, _) => math::scalbn(fraction, HALF_LEAST_EXPONENT - HALF_FRACTION_BITS),
        (0x1f, 0) => f64::INFINITY,
        (0x1f, _) => f64::NAN,
        _ => math::scalbn(1024.0 + fraction, exponent - 15 - HALF_FRACTION_BITS),
    };
    match bits & HALF_SIGN {
        0 => magnitude,
        _ => -magnitude,
    }
}

/// `value` as the nearest half float, ties to even.
pub fn double_to_half(value: f64) -> u16 {
    let sign = match value.is_sign_negative() {
        true => HALF_SIGN,
        false => 0,
    };
    if value.is_nan() {
        return sign | HALF_NOT_A_NUMBER;
    }
    let magnitude = value.abs();
    if magnitude == 0.0 {
        return sign;
    }
    if magnitude.is_infinite() {
        return sign | HALF_INFINITY;
    }
    let exponent = math::ilogb(magnitude).max(HALF_LEAST_EXPONENT);
    if exponent > HALF_GREATEST_EXPONENT {
        return sign | HALF_INFINITY;
    }
    let steps = math::rint(math::scalbn(magnitude, HALF_FRACTION_BITS - exponent)) as u32;
    let biased = (exponent - HALF_LEAST_EXPONENT) as u32;
    let bits = (biased << HALF_FRACTION_BITS) + steps;
    sign | u16::try_from(bits)
        .unwrap_or(HALF_INFINITY)
        .min(HALF_INFINITY)
}

/// The float of `width` whose bits these are.
pub fn float_value(bits: u64, width: Width) -> f64 {
    match width {
        Width::W64 => f64::from_bits(bits),
        Width::W32 => f64::from(f32::from_bits(bits as u32)),
        _ => half_to_double(bits as u16),
    }
}

/// The bits of `value` as a float of `width`, rounded to the nearest.
pub fn float_bits(value: f64, width: Width) -> u64 {
    match width {
        Width::W64 => value.to_bits(),
        Width::W32 => u64::from((value as f32).to_bits()),
        _ => u64::from(double_to_half(value)),
    }
}

/// The integer of `width` whose bits these are, with its sign.
pub fn signed_value(bits: u64, width: Width) -> i64 {
    let unused = 64 - width.bits();
    ((bits << unused) as i64) >> unused
}

fn unary_float(alu: Alu, value: f64) -> f64 {
    match alu {
        Alu::FNeg => -value,
        Alu::FAbs => value.abs(),
        Alu::FSaturate => math::fmin(math::fmax(value, 0.0), 1.0),
        Alu::FFloor => math::floor(value),
        Alu::FCeil => math::ceil(value),
        Alu::FTruncate => math::trunc(value),
        Alu::FRoundEven => math::rint(value),
        Alu::FFraction => value - math::floor(value),
        Alu::FSqrt => math::sqrt(value),
        Alu::FInverseSqrt => 1.0 / math::sqrt(value),
        Alu::FReciprocal => 1.0 / value,
        Alu::FExp2 => math::exp2(value),
        Alu::FLog2 => math::log2(value),
        Alu::FSin => math::sin(value),
        Alu::FCos => math::cos(value),
        Alu::FSignificand => math::frexp(value).0,
        _ => value,
    }
}

fn is_unary_float(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::FNeg
            | Alu::FAbs
            | Alu::FSaturate
            | Alu::FFloor
            | Alu::FCeil
            | Alu::FTruncate
            | Alu::FRoundEven
            | Alu::FFraction
            | Alu::FSqrt
            | Alu::FInverseSqrt
            | Alu::FReciprocal
            | Alu::FExp2
            | Alu::FLog2
            | Alu::FSin
            | Alu::FCos
            | Alu::FSignificand
            | Alu::FToF
    )
}

fn fused(a: u64, b: u64, c: u64, width: Width) -> u64 {
    match width {
        Width::W32 => {
            let [a, b, c] = [a, b, c].map(|bits| f32::from_bits(bits as u32));
            u64::from(math::fmaf(a, b, c).to_bits())
        }
        _ => {
            let [a, b, c] = [a, b, c].map(|bits| float_value(bits, width));
            float_bits(math::fma(a, b, c), width)
        }
    }
}

fn float_to_signed(value: f64, width: Width) -> u64 {
    let greatest = (width.mask() >> 1) as i64;
    let whole = value as i64;
    whole.clamp(-greatest - 1, greatest) as u64
}

fn float_to_unsigned(value: f64, width: Width) -> u64 {
    (value as u64).min(width.mask())
}

fn upper_half_unsigned(a: u64, b: u64, width: Width) -> u64 {
    ((u128::from(a) * u128::from(b)) >> width.bits()) as u64
}

fn upper_half_signed(a: u64, b: u64, width: Width) -> u64 {
    let product = i128::from(signed_value(a, width)) * i128::from(signed_value(b, width));
    (product >> width.bits()) as u64
}

fn extract(bits: u64, offset: u64, count: u64, width: Width) -> (u64, u64) {
    let all = u64::from(width.bits());
    let offset = offset.min(all - 1);
    let count = count.min(all - offset);
    match count {
        0 => (0, 0),
        _ => (bits >> offset & u64::MAX >> (64 - count), count),
    }
}

fn place_or_all_ones(place: Option<u32>) -> u64 {
    u64::from(place.unwrap_or(u32::MAX))
}

fn highest(bits: u64) -> Option<u32> {
    bits.checked_ilog2()
}

/// What `alu` gives for `arguments`, each of the width beside it, as the bits of a value of
/// width `result`.
pub fn fold(alu: Alu, arguments: &[(u64, Width)], result: Width) -> u64 {
    let (a, width) = arguments[0];
    let argument = |index: usize| arguments.get(index).map_or(0, |&(bits, _)| bits);
    let (b, c) = (argument(1), argument(2));
    let signed = |bits: u64| signed_value(bits, width);
    let float = |bits: u64| float_value(bits, width);
    let bits = match alu {
        Alu::Select => match a {
            0 => c,
            _ => b,
        },
        Alu::FNeg => a ^ 1 << (width.bits() - 1),
        Alu::FAbs => a & width.mask() >> 1,
        _ if is_unary_float(alu) => float_bits(unary_float(alu, float(a)), result),
        Alu::FAdd => float_bits(float(a) + float(b), result),
        Alu::FMul => float_bits(float(a) * float(b), result),
        Alu::FMulZero => match float(a) == 0.0 || float(b) == 0.0 {
            true => 0,
            false => float_bits(float(a) * float(b), result),
        },
        Alu::FDiv => float_bits(float(a) / float(b), result),
        Alu::Fma => fused(a, b, c, width),
        Alu::FMin => float_bits(math::fmin(float(a), float(b)), result),
        Alu::FMax => float_bits(math::fmax(float(a), float(b)), result),
        Alu::FLoadExponent => {
            let exponent = signed_value(b, arguments[1].1).clamp(-5000, 5000) as i32;
            float_bits(math::scalbn(float(a), exponent), result)
        }
        Alu::FExponent => {
            let value = float(a);
            match value.is_finite() {
                true => math::frexp(value).1 as u64,
                false => 0,
            }
        }
        Alu::FLess => u64::from(float(a) < float(b)),
        Alu::FLessEqual => u64::from(float(a) <= float(b)),
        Alu::FEqual => u64::from(float(a) == float(b)),
        Alu::FNotEqual => u64::from(float(a) != float(b)),

        Alu::IAdd => a.wrapping_add(b),
        Alu::ISub => a.wrapping_sub(b),
        Alu::IMul => a.wrapping_mul(b),
        Alu::UMulHigh => upper_half_unsigned(a, b, width),
        Alu::SMulHigh => upper_half_signed(a, b, width),
        Alu::UDiv => a.checked_div(b).unwrap_or(u64::MAX),
        Alu::URem => a.checked_rem(b).unwrap_or(u64::MAX),
        Alu::SDiv => match b {
            0 => u64::MAX,
            _ => signed(a).wrapping_div(signed(b)) as u64,
        },
        Alu::SRem => match b {
            0 => u64::MAX,
            _ => signed(a).wrapping_rem(signed(b)) as u64,
        },
        Alu::INeg => a.wrapping_neg(),
        Alu::And => a & b,
        Alu::Or => a | b,
        Alu::Xor => a ^ b,
        Alu::Not => !a,
        Alu::ShiftLeft => a << (b % u64::from(width.bits())),
        Alu::ShiftRight => a >> (b % u64::from(width.bits())),
        Alu::ShiftRightSigned => (signed(a) >> (b % u64::from(width.bits()))) as u64,
        Alu::UMin => a.min(b),
        Alu::UMax => a.max(b),
        Alu::SMin => signed(a).min(signed(b)) as u64,
        Alu::SMax => signed(a).max(signed(b)) as u64,
        Alu::ULess => u64::from(a < b),
        Alu::SLess => u64::from(signed(a) < signed(b)),
        Alu::IEqual => u64::from(a == b),
        Alu::INotEqual => u64::from(a != b),
        Alu::BitCount => u64::from(a.count_ones()),
        Alu::BitReverse => a.reverse_bits() >> (64 - width.bits()),
        Alu::FindLowest => place_or_all_ones((a != 0).then(|| a.trailing_zeros())),
        Alu::FindHighest => place_or_all_ones(highest(a)),
        Alu::FindHighestSigned => {
            let differing = match signed(a) < 0 {
                true => !a & width.mask(),
                false => a,
            };
            place_or_all_ones(highest(differing))
        }
        Alu::ExtractUnsigned => extract(a, b, c, width).0,
        Alu::ExtractSigned => match extract(a, b, c, width) {
            (_, 0) => 0,
            (bits, count) => (((bits << (64 - count)) as i64) >> (64 - count)) as u64,
        },

        Alu::FToS => float_to_signed(float(a), result),
        Alu::FToU => float_to_unsigned(float(a), result),
        Alu::SToF => integer_to_float(signed(a).unsigned_abs(), signed(a) < 0, result),
        Alu::UToF => integer_to_float(a, false, result),
        Alu::UToU => a,
        Alu::SToS => signed(a) as u64,
        Alu::Join => a | b << width.bits(),
        Alu::Low => a,
        Alu::High => a >> result.bits(),
        _ => 0,
    };
    bits & result.mask()
}

fn integer_to_float(magnitude: u64, is_negative: bool, width: Width) -> u64 {
    let sign = match is_negative {
        true => -1.0,
        false => 1.0,
    };
    match width {
        Width::W32 => u64::from((magnitude as f32 * sign as f32).to_bits()),
        _ => float_bits(magnitude as f64 * sign, width),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold32(alu: Alu, arguments: &[u32]) -> u32 {
        let arguments: Vec<(u64, Width)> = arguments
            .iter()
            .map(|&bits| (u64::from(bits), Width::W32))
            .collect();
        fold(alu, &arguments, Width::W32) as u32
    }

    #[test]
    fn half_floats_go_to_doubles_and_back() {
        for bits in 0..=u16::MAX {
            let value = half_to_double(bits);
            if value.is_nan() {
                assert!(half_to_double(double_to_half(value)).is_nan());
            } else {
                assert_eq!(double_to_half(value), bits, "{value}");
            }
        }
    }

    #[test]
    fn a_double_between_two_half_floats_goes_to_the_even_one() {
        assert_eq!(double_to_half(1.0 + 1.0 / 2048.0), 0x3c00);
        assert_eq!(double_to_half(1.0 + 3.0 / 2048.0), 0x3c02);
        assert_eq!(double_to_half(65519.0), 0x7bff);
        assert_eq!(double_to_half(65520.0), 0x7c00);
        assert_eq!(double_to_half(1e-9), 0);
    }

    #[test]
    fn dividing_by_zero_gives_all_ones() {
        for alu in [Alu::UDiv, Alu::URem, Alu::SDiv, Alu::SRem] {
            assert_eq!(fold32(alu, &[7, 0]), u32::MAX);
        }
        assert_eq!(fold32(Alu::SDiv, &[i32::MIN as u32, u32::MAX]), 1 << 31);
    }

    #[test]
    fn floats_out_of_range_become_the_nearest_integer() {
        assert_eq!(fold32(Alu::FToS, &[3e9f32.to_bits()]), i32::MAX as u32);
        assert_eq!(fold32(Alu::FToU, &[(-1f32).to_bits()]), 0);
        assert_eq!(fold32(Alu::FToU, &[f32::NAN.to_bits()]), 0);
        assert_eq!(fold32(Alu::FToS, &[(-1.9f32).to_bits()]), u32::MAX);
    }

    #[test]
    fn bit_searches_name_the_place_or_all_ones() {
        assert_eq!(fold32(Alu::FindLowest, &[0]), u32::MAX);
        assert_eq!(fold32(Alu::FindLowest, &[0x50]), 4);
        assert_eq!(fold32(Alu::FindHighest, &[0x50]), 6);
        assert_eq!(fold32(Alu::FindHighestSigned, &[u32::MAX]), u32::MAX);
        assert_eq!(fold32(Alu::FindHighestSigned, &[!0x50]), 6);
    }

    #[test]
    fn extracted_bits_keep_the_sign_when_asked() {
        assert_eq!(fold32(Alu::ExtractUnsigned, &[0xf0, 4, 4]), 0xf);
        assert_eq!(fold32(Alu::ExtractSigned, &[0xf0, 4, 4]), u32::MAX);
        assert_eq!(fold32(Alu::ExtractUnsigned, &[0xf0, 4, 0]), 0);
        assert_eq!(fold32(Alu::ExtractUnsigned, &[0x8000_0000, 31, 32]), 1);
    }

    #[test]
    fn zero_times_anything_can_be_zero() {
        let infinity = f32::INFINITY.to_bits();
        assert_eq!(fold32(Alu::FMulZero, &[infinity, 0]), 0);
        assert_eq!(fold32(Alu::FMulZero, &[1 << 31, f32::NAN.to_bits()]), 0);
        let [two, three, six] = [2f32, 3.0, 6.0].map(f32::to_bits);
        assert_eq!(fold32(Alu::FMulZero, &[two, three]), six);
    }

    #[test]
    fn a_saturated_not_a_number_is_zero() {
        assert_eq!(fold32(Alu::FSaturate, &[f32::NAN.to_bits()]), 0);
        assert_eq!(fold32(Alu::FSaturate, &[7f32.to_bits()]), 1f32.to_bits());
    }

    #[test]
    fn joined_halves_come_apart_again() {
        let halves = [(0x1111_2222, Width::W32), (0x3333_4444, Width::W32)];
        let whole = fold(Alu::Join, &halves, Width::W64);
        assert_eq!(whole, 0x3333_4444_1111_2222);
        let whole = [(whole, Width::W64)];
        assert_eq!(fold(Alu::Low, &whole, Width::W32), 0x1111_2222);
        assert_eq!(fold(Alu::High, &whole, Width::W32), 0x3333_4444);
    }
}
