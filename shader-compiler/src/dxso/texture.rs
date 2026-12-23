//! Texture reads of every pixel shader version, the bump and matrix reads of 1.x among them.

use super::arithmetic::dot;
use super::state::bump_matrix;
use super::tokens::{Source, Step, Target, file};
use super::{Error, FIRST_COORDINATE, Translator, places_of};
use crate::builder::Builder;
use crate::ir::{
    Alu, BindingClass, Dimension, Few, ImageShape, Kind, Level, Number, Resource, Sample,
    SampleKind, Stage, Value, Width,
};
use alloc::boxed::Box;
use alloc::vec::Vec;

fn binding(class: BindingClass, number: u32) -> Resource {
    Resource::Binding {
        class,
        set: 0,
        binding: number,
        index: None,
        divergent: false,
    }
}

impl Translator<'_> {
    /// Reads the texture of sampler `number` at `place`; four components.
    fn sample(
        &mut self,
        builder: &mut Builder,
        number: u32,
        place: &[Value],
        level: Level,
        dimension: Option<Dimension>,
    ) -> Result<Vec<Value>, Error> {
        let bound = *self
            .state
            .samplers
            .get(number as usize)
            .ok_or(Error::Malformed)?;
        self.samplers |= 1 << number;
        let dimension = dimension
            .or_else(|| self.dimensions.get(&number).copied())
            .unwrap_or(bound.dimension);
        let shape = ImageShape {
            dimension,
            arrayed: false,
            multisampled: false,
        };
        let zero = builder.float(0.0, Width::W32);
        let mut coordinates = Few::EMPTY;
        for axis in 0..shape.coordinates() {
            coordinates.push(place.get(axis).copied().unwrap_or(zero));
        }
        let compare = bound
            .is_shadow
            .then(|| place.get(2).copied().unwrap_or(zero));
        let level = match level {
            Level::Implicit | Level::Bias(_) if builder.shader().stage != Stage::Fragment => {
                Level::Base
            }
            level => level,
        };
        let sample = Sample {
            kind: SampleKind::Filter,
            image: binding(BindingClass::Sampled, number),
            sampler: Some(binding(BindingClass::Sampler, number)),
            shape,
            number: Number::Float,
            coordinates,
            level,
            compare,
            offset: Few::EMPTY,
            sample: None,
            least_level: None,
            residency: false,
        };
        let count = if compare.is_some() { 1 } else { 4 };
        let mut found = builder.several(Kind::Sample(Box::new(sample)), Width::W32, count);
        found.resize(4, found[0]);
        Ok(found)
    }

    /// The coordinates interpolated for texture register `number`.
    fn coordinates(&mut self, builder: &mut Builder, number: u32) -> Vec<Value> {
        (0..4)
            .map(|place| {
                let index = builder.integer(4 * (FIRST_COORDINATE + (number & 15)) + place);
                builder.read_local(self.inputs, index)
            })
            .collect()
    }

    /// What a texture step computes; `None` when it writes nothing itself.
    pub(super) fn texture(
        &mut self,
        builder: &mut Builder,
        step: &Step<'_>,
        target: &mut Target,
    ) -> Result<Option<Vec<Value>>, Error> {
        let version = (self.program.major, self.program.minor);
        let number = target.number;
        let source = step.sources.first();
        let whole: &[u8] = &[0, 1, 2, 3];
        let found = match step.opcode {
            64 => match source {
                Some(source) => self.read(builder, source, whole)?,
                None => {
                    let place = self.coordinates(builder, number);
                    let mut kept: Vec<Value> = place[..3]
                        .iter()
                        .map(|&value| builder.alu(Alu::FSaturate, &[value]))
                        .collect();
                    kept.push(builder.float(1.0, Width::W32));
                    kept
                }
            },
            65 => {
                self.kill(builder, target, version)?;
                return Ok(None);
            }
            66 if version < (1, 4) => {
                let mut place = self.coordinates(builder, number);
                let bound = self
                    .state
                    .samplers
                    .get(number as usize)
                    .copied()
                    .unwrap_or_default();
                if bound.is_projected {
                    divide_by(builder, &mut place, 3);
                }
                self.sample(builder, number, &place, Level::Implicit, None)?
            }
            66 if version == (1, 4) => {
                let place = self.read(builder, source.ok_or(Error::Malformed)?, whole)?;
                self.sample(builder, number, &place, Level::Implicit, None)?
            }
            66 | 93 | 95 => self.read_sampler(builder, step)?,
            67 | 68 => {
                let bump = self.read(builder, source.ok_or(Error::Malformed)?, whole)?;
                let place = self.coordinates(builder, number);
                let matrix = bump_matrix(builder, number);
                let moved = bumped(builder, &matrix, [place[0], place[1]], [bump[0], bump[1]]);
                let mut texel = self.sample(builder, number, &moved, Level::Implicit, None)?;
                if step.opcode == 68 {
                    let scaled = builder.fmul(bump[2], matrix[4]);
                    let light = builder.fadd(scaled, matrix[5]);
                    let light = builder.alu(Alu::FSaturate, &[light]);
                    for part in &mut texel[..3] {
                        *part = builder.fmul(*part, light);
                    }
                }
                texel
            }
            89 => {
                let [base, bump] = &step.sources[..] else {
                    return Err(Error::Malformed);
                };
                let base = self.read(builder, base, &[0, 1])?;
                let bump = self.read(builder, bump, &[0, 1])?;
                let matrix = bump_matrix(builder, number);
                let moved = bumped(builder, &matrix, [base[0], base[1]], [bump[0], bump[1]]);
                alloc::vec![moved[0], moved[1], moved[0], moved[1]]
            }
            69 | 70 | 82 => {
                let places: &[u8] = match step.opcode {
                    69 => &[3, 0],
                    70 => &[1, 2],
                    _ => &[0, 1, 2],
                };
                let place = self.read(builder, source.ok_or(Error::Malformed)?, places)?;
                self.sample(builder, number, &place, Level::Implicit, None)?
            }
            87 => {
                let place = builder.integer(0);
                let depth = builder.integer(4 * number);
                let over = builder.integer(4 * number + 1);
                let depth = builder.read_local(self.temps, depth);
                let over = builder.read_local(self.temps, over);
                let depth = quotient_or_one(builder, depth, over);
                builder.write_local(self.depth, place, depth);
                return Ok(None);
            }
            71..=74 | 76 | 77 | 83..=86 => {
                return self.matrix_read(builder, step, number);
            }
            other => return Err(Error::Unsupported(other)),
        };
        if version < (1, 4) {
            target.mask = 0xf;
        }
        Ok(Some(
            places_of(target.mask)
                .map(|place| found[usize::from(place)])
                .collect(),
        ))
    }

    /// Drops the fragment when a component is below zero.
    fn kill(
        &mut self,
        builder: &mut Builder,
        target: &Target,
        version: (u32, u32),
    ) -> Result<(), Error> {
        let places: Vec<u8> = match version >= (2, 0) {
            true => places_of(target.mask).collect(),
            false => alloc::vec![0, 1, 2],
        };
        let source = Source {
            file: target.file,
            number: target.number,
            swizzle: [0, 1, 2, 3],
            change: super::tokens::Change::None,
            is_negated: false,
            relative: None,
        };
        let zero = builder.float(0.0, Width::W32);
        let mut is_out = builder.truth(false);
        for value in self.read(builder, &source, &places)? {
            let is_below = builder.alu(Alu::FLess, &[value, zero]);
            is_out = builder.alu(Alu::Or, &[is_out, is_below]);
        }
        builder.effect(Kind::Demote(Some(is_out)));
        Ok(())
    }

    /// A read through a sampler register, from version 2.0 on.
    fn read_sampler(
        &mut self,
        builder: &mut Builder,
        step: &Step<'_>,
    ) -> Result<Vec<Value>, Error> {
        let [place, sampler, rest @ ..] = &step.sources[..] else {
            return Err(Error::Malformed);
        };
        if sampler.file != file::SAMPLER {
            return Err(Error::Malformed);
        }
        let mut coordinates = self.read(builder, place, &[0, 1, 2, 3])?;
        let level = match step.opcode {
            93 => {
                let [across, down, ..] = rest else {
                    return Err(Error::Malformed);
                };
                let axes: &[u8] = match self.dimensions.get(&sampler.number) {
                    Some(Dimension::Three | Dimension::Cube) => &[0, 1, 2],
                    _ => &[0, 1],
                };
                let across = Few::new(&self.read(builder, across, axes)?);
                let down = Few::new(&self.read(builder, down, axes)?);
                Level::Gradient(across, down)
            }
            95 => Level::Explicit(coordinates[3]),
            _ => match step.controls & 3 {
                1 => {
                    divide_by(builder, &mut coordinates, 3);
                    Level::Implicit
                }
                2 => Level::Bias(coordinates[3]),
                _ => Level::Implicit,
            },
        };
        self.sample(builder, sampler.number, &coordinates, level, None)
    }

    /// The steps that multiply a texel by rows of texture coordinates, and what the last one
    /// reads with the product.
    fn matrix_read(
        &mut self,
        builder: &mut Builder,
        step: &Step<'_>,
        number: u32,
    ) -> Result<Option<Vec<Value>>, Error> {
        let source = step.sources.first().ok_or(Error::Malformed)?;
        let vector = self.read(builder, source, &[0, 1, 2])?;
        let row = self.coordinates(builder, number);
        let along = dot(builder, &row[..3], &vector);
        if matches!(step.opcode, 71 | 73) {
            self.rows.push(along);
            return Ok(None);
        }
        let mut place = core::mem::take(&mut self.rows);
        place.push(along);
        let zero = builder.float(0.0, Width::W32);
        let one = builder.float(1.0, Width::W32);
        let wanted = match step.opcode {
            83 | 85 => 1,
            72 | 84 => 2,
            _ => 3,
        };
        if place.len() != wanted {
            return Err(Error::Malformed);
        }
        Ok(Some(match step.opcode {
            85 => alloc::vec![along; 4],
            86 => alloc::vec![place[0], place[1], place[2], one],
            83 => {
                let place = [along, zero];
                self.sample(builder, number, &place, Level::Implicit, None)?
            }
            72 | 74 => self.sample(builder, number, &place, Level::Implicit, None)?,
            84 => {
                let depth = quotient_or_one(builder, place[0], place[1]);
                let first = builder.integer(0);
                builder.write_local(self.depth, first, depth);
                return Ok(None);
            }
            opcode => {
                let eye = match opcode {
                    76 => {
                        let eye = step.sources.get(1).ok_or(Error::Malformed)?;
                        self.read(builder, eye, &[0, 1, 2])?
                    }
                    _ => {
                        let first = number.checked_sub(2).ok_or(Error::Malformed)?;
                        (first..=number)
                            .map(|row| self.coordinates(builder, row)[3])
                            .collect()
                    }
                };
                let mirrored = mirrored(builder, &place, &eye);
                self.sample(builder, number, &mirrored, Level::Implicit, None)?
            }
        }))
    }
}

/// `eye` mirrored by a normal of any length.
fn mirrored(builder: &mut Builder, normal: &[Value], eye: &[Value]) -> Vec<Value> {
    let along = dot(builder, normal, eye);
    let square = dot(builder, normal, normal);
    let ratio = builder.alu(Alu::FDiv, &[along, square]);
    let twice = builder.fadd(ratio, ratio);
    normal
        .iter()
        .zip(eye)
        .map(|(&normal, &eye)| {
            let moved = builder.fmul(twice, normal);
            builder.fsub(moved, eye)
        })
        .collect()
}

/// A place moved by a bump texel times the stage's matrix.
pub fn bumped(
    builder: &mut Builder,
    matrix: &[Value; 6],
    place: [Value; 2],
    bump: [Value; 2],
) -> [Value; 2] {
    [0, 1].map(|axis| {
        let first = builder.fmul(matrix[axis], bump[0]);
        let second = builder.fmul(matrix[2 + axis], bump[1]);
        let step = builder.fadd(first, second);
        builder.fadd(place[axis], step)
    })
}

fn divide_by(builder: &mut Builder, place: &mut [Value], last: usize) {
    let divisor = place[last];
    for value in &mut place[..last] {
        *value = builder.alu(Alu::FDiv, &[*value, divisor]);
    }
}

/// `depth / over`, or one when `over` is zero.
fn quotient_or_one(builder: &mut Builder, depth: Value, over: Value) -> Value {
    let [zero, one] = [0.0, 1.0].map(|bits| builder.float(bits, Width::W32));
    let quotient = builder.alu(Alu::FDiv, &[depth, over]);
    let is_zero = builder.alu(Alu::FEqual, &[over, zero]);
    builder.select(is_zero, one, quotient)
}
