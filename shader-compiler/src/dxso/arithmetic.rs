//! The arithmetic of Direct3D 9: zero times anything is zero, and no result is infinite.

use super::tokens::{Source, Step, Target, file};
use super::{Error, Pending, Translator, places_of};
use crate::builder::Builder;
use crate::formulas;
use crate::ir::{Alu, Derivative, Kind, Value, Width};
use alloc::vec::Vec;

/// Whether `a` and `b` are as the comparison `number` wants.
pub(super) fn compare(
    builder: &mut Builder,
    number: u32,
    a: Value,
    b: Value,
) -> Result<Value, Error> {
    Ok(match number {
        1 => builder.alu(Alu::FLess, &[b, a]),
        2 => builder.alu(Alu::FEqual, &[a, b]),
        3 => builder.alu(Alu::FLessEqual, &[b, a]),
        4 => builder.alu(Alu::FLess, &[a, b]),
        5 => builder.alu(Alu::FNotEqual, &[a, b]),
        6 => builder.alu(Alu::FLessEqual, &[a, b]),
        _ => return Err(Error::Malformed),
    })
}

fn product(builder: &mut Builder, a: Value, b: Value) -> Value {
    builder.alu(Alu::FMulZero, &[a, b])
}

pub(super) fn dot(builder: &mut Builder, a: &[Value], b: &[Value]) -> Value {
    let products: Vec<Value> = a
        .iter()
        .zip(b)
        .map(|(&a, &b)| product(builder, a, b))
        .collect();
    builder.sum(&products)
}

/// `value`, but the largest float where it is infinite.
fn finite(builder: &mut Builder, value: Value) -> Value {
    let [low, high] = [f32::MIN, f32::MAX].map(|most| builder.float(most.into(), Width::W32));
    builder.fclamp(value, low, high)
}

fn finite_alu(builder: &mut Builder, alu: Alu, value: Value) -> Value {
    let value = builder.alu(alu, &[value]);
    finite(builder, value)
}

fn inverse_root_of_size(builder: &mut Builder, value: Value) -> Value {
    let size = builder.alu(Alu::FAbs, &[value]);
    finite_alu(builder, Alu::FInverseSqrt, size)
}

fn logarithm_of_size(builder: &mut Builder, value: Value) -> Value {
    let size = builder.alu(Alu::FAbs, &[value]);
    finite_alu(builder, Alu::FLog2, size)
}

impl Translator<'_> {
    /// The result of one step, not yet written.
    pub(super) fn step(
        &mut self,
        builder: &mut Builder,
        step: &Step<'_>,
    ) -> Result<Option<Pending>, Error> {
        let mut target = step.target.ok_or(Error::Malformed)?;
        let condition = step
            .predicate
            .as_ref()
            .map(|predicate| self.condition(builder, predicate));
        let values = match step.opcode {
            64..=74 | 76 | 77 | 82..=87 | 89 | 93 | 95 => {
                match self.texture(builder, step, &mut target)? {
                    Some(values) => values,
                    None => return Ok(None),
                }
            }
            _ => self.computed(builder, step, &target)?,
        };
        Ok(Some(Pending {
            target,
            condition,
            values,
        }))
    }

    /// Each source's values for the places written, a component after another.
    fn columns(
        &mut self,
        builder: &mut Builder,
        sources: &[Source],
        places: &[u8],
        compute: &mut dyn FnMut(&mut Builder, &[Value]) -> Value,
    ) -> Result<Vec<Value>, Error> {
        let rows = sources
            .iter()
            .map(|source| self.read(builder, source, places))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((0..places.len())
            .map(|place| {
                let column: Vec<Value> = rows.iter().map(|row| row[place]).collect();
                compute(builder, &column)
            })
            .collect())
    }

    fn computed(
        &mut self,
        builder: &mut Builder,
        step: &Step<'_>,
        target: &Target,
    ) -> Result<Vec<Value>, Error> {
        let places: Vec<u8> = places_of(target.mask).collect();
        let count = places.len();
        let sources = &step.sources[..];
        let wanted = match step.opcode {
            2 | 3 | 5 | 8..=13 | 17 | 20..=24 | 32 | 33 | 94 => 2,
            4 | 18 | 80 | 88 | 90 => 3,
            _ => 1,
        };
        if sources.len() < wanted {
            return Err(Error::Malformed);
        }
        let single = |translator: &mut Self, builder: &mut Builder, index: usize| {
            translator
                .read(builder, &sources[index], &[0])
                .map(|values| values[0])
        };
        let is_address = target.file == file::ADDRESS && !self.program.is_pixel;
        Ok(match step.opcode {
            1 if is_address => {
                self.columns(builder, &sources[..1], &places, &mut |builder, of| {
                    let whole = builder.alu(Alu::FFloor, &[of[0]]);
                    builder.alu_to(Alu::FToS, &[whole], Width::W32)
                })?
            }
            46 => self.columns(builder, &sources[..1], &places, &mut |builder, of| {
                let whole = builder.alu(Alu::FRoundEven, &[of[0]]);
                builder.alu_to(Alu::FToS, &[whole], Width::W32)
            })?,
            1 => self.read(builder, &sources[0], &places)?,
            35 => self.columns(builder, &sources[..1], &places, &mut |builder, of| {
                builder.alu(Alu::FAbs, &[of[0]])
            })?,
            19 => self.columns(builder, &sources[..1], &places, &mut |builder, of| {
                builder.alu(Alu::FFraction, &[of[0]])
            })?,
            34 => self.columns(builder, &sources[..1], &places, &mut |builder, of| {
                formulas::fsign(builder, of[0])
            })?,
            91 | 92 => {
                let direction = Derivative {
                    vertical: step.opcode == 92,
                    fine: false,
                };
                self.columns(builder, &sources[..1], &places, &mut |builder, of| {
                    builder.one(Kind::Derivative(direction, of[0]), Width::W32)
                })?
            }
            2 | 3 | 5 | 10..=13 => {
                self.columns(builder, &sources[..2], &places, &mut |builder, of| {
                    let (a, b) = (of[0], of[1]);
                    match step.opcode {
                        2 => builder.fadd(a, b),
                        3 => builder.fsub(a, b),
                        5 => product(builder, a, b),
                        10 => builder.alu(Alu::FMin, &[a, b]),
                        11 => builder.alu(Alu::FMax, &[a, b]),
                        opcode => {
                            let is_less = builder.alu(Alu::FLess, &[a, b]);
                            let [one, zero] =
                                [1.0, 0.0].map(|bits| builder.float(bits, Width::W32));
                            match opcode {
                                12 => builder.select(is_less, one, zero),
                                _ => {
                                    let is_not_less = builder.alu(Alu::FLessEqual, &[b, a]);
                                    builder.select(is_not_less, one, zero)
                                }
                            }
                        }
                    }
                })?
            }
            4 | 18 => self.columns(
                builder,
                &sources[..3],
                &places,
                &mut |builder, of| match step.opcode {
                    4 => {
                        let scaled = product(builder, of[0], of[1]);
                        builder.fadd(scaled, of[2])
                    }
                    _ => {
                        let difference = builder.fsub(of[1], of[2]);
                        let part = product(builder, of[0], difference);
                        builder.fadd(part, of[2])
                    }
                },
            )?,
            80 | 88 => {
                let is_old = step.opcode == 80 && (self.program.major, self.program.minor) < (1, 4);
                let mut chosen = sources[0];
                if is_old {
                    chosen.swizzle = [chosen.swizzle[3]; 4];
                }
                let sources = [chosen, sources[1], sources[2]];
                self.columns(builder, &sources, &places, &mut |builder, of| {
                    let takes_first = match step.opcode {
                        80 => {
                            let half = builder.float(0.5, Width::W32);
                            builder.alu(Alu::FLess, &[half, of[0]])
                        }
                        _ => {
                            let zero = builder.float(0.0, Width::W32);
                            builder.alu(Alu::FLessEqual, &[zero, of[0]])
                        }
                    };
                    builder.select(takes_first, of[1], of[2])
                })?
            }
            94 => self.columns(builder, &sources[..2], &places, &mut |builder, of| {
                compare(builder, step.controls & 7, of[0], of[1])
                    .unwrap_or_else(|_| builder.truth(false))
            })?,
            8 | 9 | 90 => {
                let along: &[u8] = match step.opcode {
                    8 => &[0, 1, 2],
                    9 => &[0, 1, 2, 3],
                    _ => &[0, 1],
                };
                let a = self.read(builder, &sources[0], along)?;
                let b = self.read(builder, &sources[1], along)?;
                let mut value = dot(builder, &a, &b);
                if step.opcode == 90 {
                    let further = single(self, builder, 2)?;
                    value = builder.fadd(value, further);
                }
                alloc::vec![value; count]
            }
            20..=24 => {
                let (along, rows): (&[u8], u8) = match step.opcode {
                    20 => (&[0, 1, 2, 3], 4),
                    21 => (&[0, 1, 2, 3], 3),
                    22 => (&[0, 1, 2], 4),
                    23 => (&[0, 1, 2], 3),
                    _ => (&[0, 1, 2], 2),
                };
                let vector = self.read(builder, &sources[0], along)?;
                let mut values = Vec::with_capacity(count);
                for &row in &places {
                    let line = Source {
                        number: sources[1].number + u32::from(row.min(rows - 1)),
                        ..sources[1]
                    };
                    let line = self.read(builder, &line, along)?;
                    values.push(dot(builder, &vector, &line));
                }
                values
            }
            33 => {
                let a = self.read(builder, &sources[0], &[0, 1, 2])?;
                let b = self.read(builder, &sources[1], &[0, 1, 2])?;
                places
                    .iter()
                    .map(|&place| {
                        let (i, j) = match place {
                            0 => (1, 2),
                            1 => (2, 0),
                            _ => (0, 1),
                        };
                        let first = product(builder, a[i], b[j]);
                        let second = product(builder, a[j], b[i]);
                        builder.fsub(first, second)
                    })
                    .collect()
            }
            36 => {
                let vector = self.read(builder, &sources[0], &[0, 1, 2, 3])?;
                let square = dot(builder, &vector[..3], &vector[..3]);
                let scale = inverse_root_of_size(builder, square);
                places
                    .iter()
                    .map(|&place| product(builder, vector[usize::from(place)], scale))
                    .collect()
            }
            6 | 7 | 14 | 15 | 32 => {
                let value = single(self, builder, 0)?;
                let value = match step.opcode {
                    6 => finite_alu(builder, Alu::FReciprocal, value),
                    7 => inverse_root_of_size(builder, value),
                    14 => finite_alu(builder, Alu::FExp2, value),
                    15 => logarithm_of_size(builder, value),
                    _ => {
                        let power = single(self, builder, 1)?;
                        let size = builder.alu(Alu::FAbs, &[value]);
                        let raised = formulas::pow(builder, size, power);
                        finite(builder, raised)
                    }
                };
                alloc::vec![value; count]
            }
            78 | 79 => {
                let value = single(self, builder, 0)?;
                let parts = match (step.opcode, self.is_before(2)) {
                    (78, true) => old_power(builder, value),
                    (79, true) => old_logarithm(builder, value),
                    (78, false) => [finite_alu(builder, Alu::FExp2, value); 4],
                    _ => [logarithm_of_size(builder, value); 4],
                };
                places
                    .iter()
                    .map(|&place| parts[usize::from(place)])
                    .collect()
            }
            37 => {
                let angle = single(self, builder, 0)?;
                places
                    .iter()
                    .map(|&place| match place {
                        0 => builder.alu(Alu::FCos, &[angle]),
                        _ => builder.alu(Alu::FSin, &[angle]),
                    })
                    .collect()
            }
            16 => {
                let light = self.read(builder, &sources[0], &[0, 1, 3])?;
                let parts = lit(builder, light[0], light[1], light[2]);
                places
                    .iter()
                    .map(|&place| parts[usize::from(place)])
                    .collect()
            }
            17 => {
                let a = self.read(builder, &sources[0], &[1, 2])?;
                let b = self.read(builder, &sources[1], &[1, 3])?;
                let one = builder.float(1.0, Width::W32);
                let across = product(builder, a[0], b[0]);
                let parts = [one, across, a[1], b[1]];
                places
                    .iter()
                    .map(|&place| parts[usize::from(place)])
                    .collect()
            }
            other => return Err(Error::Unsupported(other)),
        })
    }
}

/// The parts of a vertex shader 1.1's quick power of two.
fn old_power(builder: &mut Builder, value: Value) -> [Value; 4] {
    let whole = builder.alu(Alu::FFloor, &[value]);
    [
        finite_alu(builder, Alu::FExp2, whole),
        builder.fsub(value, whole),
        finite_alu(builder, Alu::FExp2, value),
        builder.float(1.0, Width::W32),
    ]
}

/// The parts of a vertex shader 1.1's quick logarithm.
fn old_logarithm(builder: &mut Builder, value: Value) -> [Value; 4] {
    let logarithm = logarithm_of_size(builder, value);
    let exponent = builder.alu(Alu::FFloor, &[logarithm]);
    let part = builder.fsub(logarithm, exponent);
    [
        exponent,
        builder.alu(Alu::FExp2, &[part]),
        logarithm,
        builder.float(1.0, Width::W32),
    ]
}

/// The ambient, diffuse and specular light for the products of the normal with the light and
/// the half vector.
pub fn lit(builder: &mut Builder, light: Value, half: Value, power: Value) -> [Value; 4] {
    let [zero, one] = [0.0, 1.0].map(|bits| builder.float(bits, Width::W32));
    let [low, high] = [-127.996_1, 127.996_1].map(|bits| builder.float(bits, Width::W32));
    let is_lit = builder.alu(Alu::FLess, &[zero, light]);
    let shines = builder.alu(Alu::FLess, &[zero, half]);
    let power = builder.fclamp(power, low, high);
    let size = builder.alu(Alu::FMax, &[half, zero]);
    let highlight = formulas::pow(builder, size, power);
    let both = builder.alu(Alu::And, &[is_lit, shines]);
    [
        one,
        builder.select(is_lit, light, zero),
        builder.select(both, highlight, zero),
        one,
    ]
}
