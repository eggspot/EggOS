//! Operations on numbers alone, each number of a vector by itself.

use super::{Dxil, resized};
use crate::bitcode::lower::{Call, Error, Lower};
use crate::builder::Builder;
use crate::dxbc::arithmetic::{from_the_top, masked_differences};
use crate::formulas::{
    acos, asin, atan, cosh, field, from_half_bits, insert_bits, is_infinite, is_not_a_number, pack,
    sinh, tan, tanh, to_half_bits,
};
use crate::ir::{Alu, Value, Width};
use alloc::rc::Rc;
use alloc::vec::Vec;

/// The operation that is one step of the form, with floats or integers as they come.
fn single_step(operation: u32) -> Option<Alu> {
    Some(match operation {
        6 => Alu::FAbs,
        7 => Alu::FSaturate,
        12 => Alu::FCos,
        13 => Alu::FSin,
        21 => Alu::FExp2,
        22 => Alu::FFraction,
        23 => Alu::FLog2,
        24 => Alu::FSqrt,
        25 => Alu::FInverseSqrt,
        26 => Alu::FRoundEven,
        27 => Alu::FFloor,
        28 => Alu::FCeil,
        29 => Alu::FTruncate,
        30 => Alu::BitReverse,
        31 => Alu::BitCount,
        32 => Alu::FindLowest,
        35 => Alu::FMax,
        36 => Alu::FMin,
        37 => Alu::SMax,
        38 => Alu::SMin,
        39 => Alu::UMax,
        40 => Alu::UMin,
        47 => Alu::Fma,
        _ => return None,
    })
}

/// The two numbers an operation with two results gives.
fn both(builder: &mut Builder, operation: u32, a: Value, b: Value) -> [Value; 2] {
    let pair = match operation {
        41 => [Alu::SMulHigh, Alu::IMul],
        42 => [Alu::UMulHigh, Alu::IMul],
        43 => [Alu::UDiv, Alu::URem],
        44 => {
            let sum = builder.iadd(a, b);
            return [sum, builder.alu(Alu::ULess, &[sum, a])];
        }
        _ => [Alu::ISub, Alu::ULess],
    };
    pair.map(|alu| builder.alu(alu, &[a, b]))
}

/// The least float of a width that isn't stored with fewer bits.
fn least_normal(width: Width) -> f64 {
    match width {
        Width::W16 => 1.0 / 16384.0,
        Width::W64 => f64::MIN_POSITIVE,
        _ => f64::from(f32::MIN_POSITIVE),
    }
}

fn one(
    builder: &mut Builder,
    operation: u32,
    part: &[Value],
    width: Width,
) -> Result<Value, Error> {
    if let Some(alu) = single_step(operation) {
        return match part.len() == alu.arity() {
            true => Ok(builder.alu(alu, part)),
            false => Err(Error::Malformed),
        };
    }
    let &first = part.first().ok_or(Error::Malformed)?;
    let own = builder.width(first);
    Ok(match (operation, part) {
        (8, _) => is_not_a_number(builder, first),
        (9, _) => is_infinite(builder, first),
        (10 | 11, _) => {
            let size = builder.alu(Alu::FAbs, &[first]);
            let infinity = builder.float(f64::INFINITY, own);
            let is_finite = builder.alu(Alu::FLess, &[size, infinity]);
            if operation == 10 {
                return Ok(is_finite);
            }
            let least = builder.float(least_normal(own), own);
            let is_large = builder.alu(Alu::FLessEqual, &[least, size]);
            builder.alu(Alu::And, &[is_finite, is_large])
        }
        (14, _) => tan(builder, first),
        (15, _) => acos(builder, first),
        (16, _) => asin(builder, first),
        (17, _) => atan(builder, first),
        (18, _) => cosh(builder, first),
        (19, _) => sinh(builder, first),
        (20, _) => tanh(builder, first),
        (33, _) => from_the_top(builder, Alu::FindHighest, first),
        (34, _) => from_the_top(builder, Alu::FindHighestSigned, first),
        (46, &[a, b, c]) => {
            let product = builder.fmul(a, b);
            builder.fadd(product, c)
        }
        (48 | 49, &[a, b, c]) => {
            let product = builder.alu(Alu::IMul, &[a, b]);
            builder.iadd(product, c)
        }
        (50, &[reference, source, sum]) => masked_differences(builder, reference, source, sum),
        (51..=53, &[count, offset, value, ..]) => {
            let [count, offset] = [count, offset].map(|number| {
                let number = resized(builder, number, Width::W32, false, false);
                let low = builder.integer(own.bits() - 1);
                builder.alu(Alu::And, &[number, low])
            });
            match (operation, part.get(3)) {
                (51, None) => builder.alu(Alu::ExtractSigned, &[value, offset, count]),
                (52, None) => builder.alu(Alu::ExtractUnsigned, &[value, offset, count]),
                (53, Some(&base)) => insert_bits(builder, base, value, offset, count),
                _ => return Err(Error::Malformed),
            }
        }
        (124..=129, _) => first,
        (130, _) => to_half_bits(builder, first),
        (131, _) => from_half_bits(builder, first, 0),
        (132, _) => builder.alu_to(Alu::FToF, &[first], width),
        (133, _) => builder.alu_to(Alu::FToS, &[first], width),
        (134, _) => builder.alu_to(Alu::FToU, &[first], width),
        _ => return Err(Error::Unsupported(operation)),
    })
}

impl Lower<'_, Dxil<'_>> {
    pub(super) fn arithmetic(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Vec<Value>, Error> {
        let given: Vec<Rc<[Value]>> = call.arguments[1..]
            .iter()
            .map(|&argument| self.values(builder, argument))
            .collect::<Result<_, _>>()?;
        let cells = given.first().ok_or(Error::Malformed)?.len();
        if cells == 0 || given.iter().any(|values| values.len() != cells) {
            return Err(Error::Malformed);
        }
        let first: Vec<Value> = given.iter().map(|values| values[0]).collect();
        let widths = self.widths(call.result)?;
        let &width = widths.first().ok_or(Error::Malformed)?;
        Ok(match (operation, &first[..]) {
            (54..=56, sides) => {
                let axes = (operation - 52) as usize;
                if sides.len() != 2 * axes {
                    return Err(Error::Malformed);
                }
                alloc::vec![builder.dot(&sides[..axes], &sides[axes..])]
            }
            (101, &[low, high]) => alloc::vec![builder.alu(Alu::Join, &[low, high])],
            (102, &[whole]) => [Alu::Low, Alu::High]
                .map(|half| builder.alu(half, &[whole]))
                .to_vec(),
            (162, &[sum, ax, ay, bx, by]) => {
                let [ax, ay, bx, by] =
                    [ax, ay, bx, by].map(|half| resized(builder, half, Width::W32, true, false));
                let product = builder.dot(&[ax, ay], &[bx, by]);
                alloc::vec![builder.fadd(sum, product)]
            }
            (163 | 164, &[sum, a, b]) => {
                let mut sum = sum;
                for byte in 0..4 {
                    let sides =
                        [a, b].map(|value| field(builder, value, 8 * byte, 8, operation == 163));
                    let product = builder.alu(Alu::IMul, &sides);
                    sum = builder.iadd(sum, product);
                }
                alloc::vec![sum]
            }
            (219, &[_, packed]) => {
                let is_signed = self.fixed(call, 1)? != 0;
                (0..4)
                    .map(|byte| {
                        let part = field(builder, packed, 8 * byte, 8, is_signed);
                        resized(builder, part, width, false, is_signed)
                    })
                    .collect()
            }
            (220, &[_, x, y, z, w]) => {
                let range = match self.fixed(call, 1)? {
                    0 => None,
                    1 => Some([0, 255]),
                    _ => Some([-128i32, 127]),
                };
                let parts = [x, y, z, w].map(|value| {
                    let mut value = resized(builder, value, Width::W32, false, true);
                    if let Some(range) = range {
                        let [low, high] = range.map(|bound| builder.integer(bound as u32));
                        value = builder.alu(Alu::SMax, &[value, low]);
                        value = builder.alu(Alu::SMin, &[value, high]);
                    }
                    field(builder, value, 0, 8, false)
                });
                alloc::vec![pack(builder, &parts, 8)]
            }
            (309 | 310, _) => {
                let alu = match operation {
                    309 => Alu::And,
                    _ => Alu::Or,
                };
                let mut whole = given[0][0];
                for &value in &given[0][1..] {
                    whole = builder.alu(alu, &[whole, value]);
                }
                alloc::vec![whole]
            }
            (311, &[_, _]) => alloc::vec![builder.dot(&given[0], &given[1])],
            (41..=45, &[_, _]) => {
                let pairs: Vec<[Value; 2]> = given[0]
                    .iter()
                    .zip(&*given[1])
                    .map(|(&a, &b)| both(builder, operation, a, b))
                    .collect();
                (0..2)
                    .flat_map(|side| pairs.iter().map(move |pair| pair[side]))
                    .collect()
            }
            _ => (0..cells)
                .map(|cell| {
                    let part: Vec<Value> = given.iter().map(|values| values[cell]).collect();
                    one(builder, operation, &part, width)
                })
                .collect::<Result<_, _>>()?,
        })
    }
}
