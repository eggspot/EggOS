//! Images and samplers: reads through a sampler, reads and writes of texels, and what an image
//! says about itself.

use super::module::{Instruction, decoration};
use super::types::ImageType;
use super::{Error, Meaning, Translator};
use crate::builder::Builder;
use crate::ir::{
    Access, Alu, Few, ImageAccess, ImageQuery, ImageShape, Kind, Level, Resource, Sample,
    SampleKind, SystemValue, Value, Width,
};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// An image that was loaded.
#[derive(Debug, Clone, Copy)]
pub(super) struct Image {
    pub resource: Resource,
    pub of: ImageType,
    pub access: Access,
}

/// What follows an image instruction's own operands.
#[derive(Debug, Default)]
struct Extras {
    bias: Option<Value>,
    level: Option<Value>,
    gradient: Option<(Few, Few)>,
    offset: Few,
    /// Four offsets of two, for a gather.
    offsets: Option<Vec<Value>>,
    sample: Option<Value>,
    least_level: Option<Value>,
    access: Access,
}

const SPARSE_AFTER: u16 = 218;

/// A coordinate, a level or a depth as 32 bits.
fn as_single(builder: &mut Builder, value: Value, is_float: bool) -> Value {
    let alu = match is_float {
        true => Alu::FToF,
        false => Alu::SToS,
    };
    match builder.width(value) {
        Width::W32 => value,
        _ => builder.alu_to(alu, &[value], Width::W32),
    }
}

fn few(builder: &mut Builder, values: &[Value], count: usize, is_float: bool) -> Few {
    let values: Vec<Value> = values
        .iter()
        .take(count)
        .map(|&value| as_single(builder, value, is_float))
        .collect();
    Few::new(&values)
}

impl Translator<'_> {
    fn extras(
        &self,
        builder: &mut Builder,
        words: &[u32],
        shape: ImageShape,
        is_fetch: bool,
    ) -> Result<Extras, Error> {
        let mut extras = Extras::default();
        let Some((&mask, words)) = words.split_first() else {
            return Ok(extras);
        };
        let mut words = words.iter();
        let mut next = || match self.values(*words.next().ok_or(Error::Malformed)?)? {
            values if values.is_empty() => Err(Error::Malformed),
            values => Ok(values),
        };
        let count = shape.offsets();
        for bit in (0..17).filter(|bit| mask & 1 << bit != 0) {
            match 1u32 << bit {
                0x1 => extras.bias = Some(as_single(builder, next()?[0], true)),
                0x2 => extras.level = Some(as_single(builder, next()?[0], !is_fetch)),
                0x4 => {
                    let across = few(builder, &next()?, count, true);
                    let down = few(builder, &next()?, count, true);
                    extras.gradient = Some((across, down));
                }
                0x8 | 0x10 => extras.offset = few(builder, &next()?, count, false),
                0x20 | 0x1_0000 => {
                    let offsets = next()?;
                    if offsets.len() != 8 {
                        return Err(Error::Malformed);
                    }
                    extras.offsets = Some(
                        offsets
                            .iter()
                            .map(|&value| as_single(builder, value, false))
                            .collect(),
                    );
                }
                0x40 => extras.sample = Some(as_single(builder, next()?[0], false)),
                0x80 => extras.least_level = Some(as_single(builder, next()?[0], true)),
                0x100 | 0x200 => {
                    next()?;
                    extras.access.coherent = true;
                }
                0x800 => extras.access.volatile = true,
                _ => {}
            }
        }
        Ok(extras)
    }

    /// The width of a result's components, whether they are floats, and how many there are; a
    /// sparse read's come after a residency code.
    fn texel_type(&self, of: u32, is_sparse: bool) -> Result<(Width, bool, usize), Error> {
        let texel = match is_sparse {
            true => self.types.part(of, 1)?,
            false => of,
        };
        let (width, count) = self.types.leaf(texel)?.ok_or(Error::Malformed)?;
        let (is_float, _) = self.types.number(texel)?;
        Ok((width, is_float, count as usize))
    }

    /// Reads texels as 32-bit components, or 64-bit ones, and gives them as the result's type.
    fn finish_texels(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        read: &mut dyn FnMut(&mut Builder, Width) -> Vec<Value>,
        is_sparse: bool,
    ) -> Result<(), Error> {
        let (width, is_float, count) = self.texel_type(instruction.word(0)?, is_sparse)?;
        let read_width = match width {
            Width::W64 => Width::W64,
            _ => Width::W32,
        };
        let texels = read(builder, read_width);
        let mut values = Vec::with_capacity(count + 1);
        if is_sparse {
            values.extend(texels.last().copied());
        }
        let alu = match is_float {
            true => Alu::FToF,
            false => Alu::UToU,
        };
        for &texel in texels.iter().take(count) {
            values.push(match width == read_width {
                true => texel,
                false => builder.alu_to(alu, &[texel], width),
            });
        }
        self.result(builder, instruction, values)
    }

    fn sampled(&self, id: u32) -> Result<(Image, Option<Resource>), Error> {
        match self.meaning(id)? {
            Meaning::Sampled { image, sampler } => Ok((*image, Some(*sampler))),
            Meaning::Image(image) => Ok((*image, None)),
            _ => Err(Error::Malformed),
        }
    }

    fn sample(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        opcode: u16,
        is_sparse: bool,
    ) -> Result<(), Error> {
        let (image, sampler) = self.sampled(instruction.word(2)?)?;
        let shape = image.of.shape;
        let place = self.values(instruction.word(3)?)?;
        let is_fetch = opcode == 95;
        let has_dref = matches!(opcode, 89 | 90 | 93 | 94 | 97);
        let is_gather = matches!(opcode, 96 | 97);
        let is_projected = matches!(opcode, 91..=94);
        let count = shape.coordinates();
        if place.len() < count + usize::from(is_projected) || is_projected && shape.arrayed {
            return Err(Error::Malformed);
        }
        let mut coordinates = few(builder, &place, count, !is_fetch);
        let mut compare = match has_dref {
            true => Some(as_single(builder, self.single(instruction.word(4)?)?, true)),
            false => None,
        };
        if is_projected {
            let divisor = as_single(builder, place[count], true);
            for value in coordinates.as_mut_slice().iter_mut().chain(&mut compare) {
                *value = builder.alu(Alu::FDiv, &[*value, divisor]);
            }
        }
        let first_extra = 4 + usize::from(has_dref || opcode == 96);
        let extras = self.extras(builder, instruction.rest(first_extra), shape, is_fetch)?;
        let kind = match opcode {
            95 => SampleKind::Fetch,
            96 => SampleKind::Gather(self.known(builder, instruction.word(4)?)?.min(3) as u8),
            97 => SampleKind::Gather(0),
            _ => SampleKind::Filter,
        };
        let is_implicit = !is_fetch && !is_gather && self.has_derivatives;
        let level = match (extras.gradient, extras.level, extras.bias) {
            (Some((across, down)), ..) => Level::Gradient(across, down),
            (_, Some(level), _) => Level::Explicit(level),
            (_, _, Some(bias)) if is_implicit => Level::Bias(bias),
            _ if is_implicit => Level::Implicit,
            _ => Level::Base,
        };
        let sample = Sample {
            kind,
            image: image.resource,
            sampler: sampler.filter(|_| !is_fetch),
            shape,
            number: image.of.number,
            coordinates,
            level,
            compare,
            offset: extras.offset,
            sample: extras.sample,
            least_level: extras.least_level,
            residency: is_sparse,
        };
        let components = match has_dref && !is_gather {
            true => 1,
            false => 4,
        };
        let mut read = |builder: &mut Builder, width: Width| {
            let mut read_one = |builder: &mut Builder, sample: Sample| -> Vec<Value> {
                let widths =
                    core::iter::repeat_n(width, components).chain(is_sparse.then_some(Width::W32));
                builder
                    .define(Kind::Sample(Box::new(sample)), widths)
                    .iter()
                    .collect()
            };
            let Some(offsets) = &extras.offsets else {
                return read_one(builder, sample.clone());
            };
            let mut texels = Vec::with_capacity(components + 1);
            let mut code = None;
            for offset in offsets.chunks_exact(2) {
                let four = read_one(
                    builder,
                    Sample {
                        offset: Few::new(offset),
                        ..sample.clone()
                    },
                );
                texels.push(four[3]);
                if is_sparse {
                    code = Some(match code {
                        Some(code) => builder.alu(Alu::And, &[code, four[4]]),
                        None => four[4],
                    });
                }
            }
            texels.extend(code);
            texels
        };
        self.finish_texels(builder, instruction, &mut read, is_sparse)
    }

    fn texel_place(
        &self,
        builder: &mut Builder,
        image: Image,
        place: &[Value],
        sample: Option<Value>,
        extra: Access,
    ) -> Result<ImageAccess, Error> {
        let shape = image.of.shape;
        let count = shape.texel_coordinates();
        if place.len() < count {
            return Err(Error::Malformed);
        }
        Ok(ImageAccess {
            image: image.resource,
            shape,
            number: image.of.number,
            format: image.of.format,
            coordinates: few(builder, place, count, false),
            sample: sample.filter(|_| shape.multisampled),
            access: Access {
                coherent: image.access.coherent || extra.coherent,
                volatile: image.access.volatile || extra.volatile,
                constant: false,
            },
        })
    }

    /// Reads the attachment drawn to: the texel under the fragment, moved by `place`.
    fn read_attachment(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        image: Image,
        place: &[Value],
        sample: Option<Value>,
    ) -> Result<(), Error> {
        if place.len() < 2 {
            return Err(Error::Malformed);
        }
        let mut coordinates = Few::EMPTY;
        for (axis, &further) in (0..).zip(&place[..2]) {
            let at = builder.system(SystemValue::FragmentCoordinate(axis));
            let texel = builder.alu_to(Alu::FToS, &[at], Width::W32);
            let further = as_single(builder, further, false);
            coordinates.push(builder.iadd(texel, further));
        }
        coordinates.push(builder.system(SystemValue::AttachmentLayer));
        let fetch = Sample {
            kind: SampleKind::Fetch,
            image: image.resource,
            sampler: None,
            shape: image.of.shape,
            number: image.of.number,
            coordinates,
            level: Level::Base,
            compare: None,
            offset: Few::EMPTY,
            sample,
            least_level: None,
            residency: false,
        };
        let mut read = |builder: &mut Builder, width: Width| {
            builder.several(Kind::Sample(Box::new(fetch.clone())), width, 4)
        };
        self.finish_texels(builder, instruction, &mut read, false)
    }

    fn write_texel(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let (image, _) = self.sampled(instruction.word(0)?)?;
        let place = self.values(instruction.word(1)?)?;
        let texel = instruction.word(2)?;
        let (is_float, is_signed) = self.types.number(self.type_of(texel)?)?;
        let alu = match (is_float, is_signed) {
            (true, _) => Alu::FToF,
            (false, true) => Alu::SToS,
            (false, false) => Alu::UToU,
        };
        let mut values = Few::EMPTY;
        for &value in self.values(texel)?.iter().take(4) {
            values.push(match builder.width(value) {
                Width::W32 | Width::W64 => value,
                _ => builder.alu_to(alu, &[value], Width::W32),
            });
        }
        let extras = self.extras(builder, instruction.rest(3), image.of.shape, true)?;
        let access = self.texel_place(builder, image, &place, extras.sample, extras.access)?;
        builder.effect(Kind::WriteImage(Box::new(access), values));
        Ok(())
    }

    fn query_image(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let (image, _) = self.sampled(instruction.word(2)?)?;
        let level = match instruction.opcode {
            103 => Some(as_single(
                builder,
                self.single(instruction.word(3)?)?,
                false,
            )),
            _ => None,
        };
        let query = match instruction.opcode {
            106 => ImageQuery::Levels,
            107 => ImageQuery::Samples,
            _ => ImageQuery::Size,
        };
        let (width, count) = self
            .types
            .leaf(instruction.word(0)?)?
            .ok_or(Error::Malformed)?;
        let kind = Kind::QueryImage {
            image: image.resource,
            shape: image.of.shape,
            query,
            level,
        };
        let mut values = builder.several(kind, Width::W32, count as usize);
        if width != Width::W32 {
            for value in &mut values {
                *value = builder.alu_to(Alu::UToU, &[*value], width);
            }
        }
        self.result(builder, instruction, values)
    }

    pub(super) fn image(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let is_sparse = instruction.opcode >= 305;
        let opcode = match instruction.opcode {
            320 => 98,
            305..=315 => instruction.opcode - SPARSE_AFTER,
            opcode => opcode,
        };
        match opcode {
            60 => {
                let image = self.image_behind(builder, instruction.word(2)?)?;
                let place = self.values(instruction.word(3)?)?;
                let sample = self.single(instruction.word(4)?)?;
                let access =
                    self.texel_place(builder, image, &place, Some(sample), Access::default())?;
                self.mean(instruction.word(1)?, Meaning::Texel(access))
            }
            86 => {
                let id = instruction.word(1)?;
                let is_divergent = self.module.has(id, None, decoration::NON_UNIFORM);
                let (mut image, _) = self.sampled(instruction.word(2)?)?;
                let Meaning::Sampler(mut sampler) = *self.meaning(instruction.word(3)?)? else {
                    return Err(Error::Malformed);
                };
                for resource in [&mut image.resource, &mut sampler] {
                    if let Resource::Binding { divergent, .. } = resource {
                        *divergent |= is_divergent;
                    }
                }
                self.mean(id, Meaning::Sampled { image, sampler })
            }
            87..=97 => self.sample(builder, instruction, opcode, is_sparse),
            98 => {
                let (image, _) = self.sampled(instruction.word(2)?)?;
                let place = self.values(instruction.word(3)?)?;
                let extras = self.extras(builder, instruction.rest(4), image.of.shape, true)?;
                if image.of.is_attachment {
                    let sample = extras.sample;
                    return self.read_attachment(builder, instruction, image, &place, sample);
                }
                let access =
                    self.texel_place(builder, image, &place, extras.sample, extras.access)?;
                let mut read = |builder: &mut Builder, width: Width| {
                    let mut texel =
                        builder.several(Kind::ReadImage(Box::new(access.clone())), width, 4);
                    if is_sparse {
                        texel.push(builder.integer(1));
                    }
                    texel
                };
                self.finish_texels(builder, instruction, &mut read, is_sparse)
            }
            99 => self.write_texel(builder, instruction),
            100 => {
                let (image, _) = self.sampled(instruction.word(2)?)?;
                self.mean(instruction.word(1)?, Meaning::Image(image))
            }
            103 | 104 | 106 | 107 => self.query_image(builder, instruction),
            105 => {
                let (image, sampler) = self.sampled(instruction.word(2)?)?;
                let place = self.values(instruction.word(3)?)?;
                let count = image.of.shape.offsets();
                if place.len() < count {
                    return Err(Error::Malformed);
                }
                let sample = Sample {
                    kind: SampleKind::QueryLevel,
                    image: image.resource,
                    sampler,
                    shape: image.of.shape,
                    number: image.of.number,
                    coordinates: few(builder, &place, count, true),
                    level: Level::Implicit,
                    compare: None,
                    offset: Few::EMPTY,
                    sample: None,
                    least_level: None,
                    residency: false,
                };
                let levels = builder.several(Kind::Sample(Box::new(sample)), Width::W32, 2);
                self.result(builder, instruction, levels)
            }
            316 => {
                let code = self.single(instruction.word(2)?)?;
                let is_there = builder.is_nonzero(code);
                self.result(builder, instruction, [is_there])
            }
            opcode => Err(Error::Unsupported(u32::from(opcode))),
        }
    }
}
