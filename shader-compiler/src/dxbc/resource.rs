//! Reads, writes and questions about textures, buffers and the thread group's memory.

use super::declare::{ResourceKind, SAMPLE_PLACES};
use super::operand::as_mask;
use super::tokens::{Instruction, Operand, file};
use super::{Error, Translator, few};
use crate::builder::Builder;
use crate::ir::{
    Access, Alu, AtomicOperation, BindingClass, Dimension, Few, ImageAccess, ImageQuery,
    ImageShape, Kind, Level, Number, Ordered, Resource, Sample, SampleKind, Scope, Space, Value,
    Width,
};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// Memory an instruction reads or writes, up to the place inside it.
struct Block {
    space: Space,
    /// Where the element starts.
    first: Value,
    access: Access,
}

/// How many numbers say how large an image is, its layers included.
pub(crate) fn size_count(shape: ImageShape) -> usize {
    let axes = match shape.dimension {
        Dimension::One | Dimension::Buffer => 1,
        Dimension::Two | Dimension::Cube => 2,
        Dimension::Three => 3,
    };
    axes + usize::from(shape.arrayed)
}

/// The size of a level, its layers and the image's levels, as Direct3D gives them: zero for
/// what the image doesn't have and for a level that isn't there.
pub(crate) fn image_size(
    builder: &mut Builder,
    image: Resource,
    shape: ImageShape,
    level: Option<Value>,
) -> [Value; 4] {
    let zero = builder.integer(0);
    let has_levels = !shape.multisampled && shape.dimension != Dimension::Buffer;
    let level = level.filter(|_| has_levels);
    let query = |query: ImageQuery, level: Option<Value>| Kind::QueryImage {
        image,
        shape,
        query,
        level,
    };
    let levels = match has_levels {
        true => builder.one(query(ImageQuery::Levels, None), Width::W32),
        false => builder.integer(1),
    };
    let found = builder.several(
        query(ImageQuery::Size, level),
        Width::W32,
        size_count(shape),
    );
    let is_there = level.map(|level| builder.alu(Alu::ULess, &[level, levels]));
    let mut sizes = [zero, zero, zero, levels];
    for (size, found) in sizes.iter_mut().zip(found) {
        *size = match is_there {
            Some(is_there) => builder.select(is_there, found, zero),
            None => found,
        };
    }
    sizes
}

/// The standard place of sample `index` of `count`, from the pixel's centre; zero for one that
/// isn't there. `table` is where the shader's data has them.
pub(crate) fn sample_place(
    builder: &mut Builder,
    table: u32,
    count: Value,
    index: Value,
) -> [Value; 2] {
    let is_there = builder.alu(Alu::ULess, &[index, count]);
    let first = builder.iadd_constant(count, u32::MAX);
    let place = builder.iadd(first, index);
    let place = builder.imul_constant(place, 8);
    let address = builder.iadd_constant(place, table);
    let found = builder.several(
        Kind::Read {
            space: Space::Constants,
            address,
            alignment: 8,
            access: Access::default(),
        },
        Width::W32,
        SAMPLE_PLACES[0].len(),
    );
    let zero = builder.integer(0);
    [found[0], found[1]].map(|value| builder.select(is_there, value, zero))
}

impl Translator<'_> {
    pub(super) fn resource_instruction(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let mut operands = instruction.operands()?;
        match instruction.opcode {
            45 | 46 | 69..=74 | 108 | 109 | 126..=128 | 219..=224 | 228..=233 => {
                self.sample(builder, instruction, &operands)
            }
            61 | 111 | 121 => self.ask(builder, instruction, &operands),
            110 => {
                let [to, from, index] = &operands[..] else {
                    return Err(Error::Malformed);
                };
                let index = self.integers(builder, index, &[0])?[0];
                let count = self.sample_count(builder, from)?;
                let table = self.sample_places(builder);
                let [x, y] = sample_place(builder, table, count, index);
                let zero = builder.integer(0);
                self.write_picked(builder, instruction, to, from, &[x, y, zero, zero])
            }
            163 | 225 => {
                let feedback = take_feedback(&mut operands, instruction.opcode == 225)?;
                let [to, place, view] = &operands[..] else {
                    return Err(Error::Malformed);
                };
                let access = self.texel(builder, view, place)?;
                let texel = builder.several(Kind::ReadImage(Box::new(access)), Width::W32, 4);
                self.write_picked(builder, instruction, to, view, &texel)?;
                self.write_feedback(builder, feedback.as_ref(), None)
            }
            164 => {
                let [view, place, value] = &operands[..] else {
                    return Err(Error::Malformed);
                };
                let access = self.texel(builder, view, place)?;
                let values = self.floats(builder, value, &[0, 1, 2, 3])?;
                builder.effect(Kind::WriteImage(Box::new(access), few(&values)));
                Ok(())
            }
            165 | 167 | 226 | 227 => {
                let is_sparse = instruction.opcode >= 226;
                let feedback = take_feedback(&mut operands, is_sparse)?;
                let (to, rest) = operands.split_first().ok_or(Error::Malformed)?;
                let (from, place) = rest.split_last().ok_or(Error::Malformed)?;
                let block = self.block(builder, from, place)?;
                let components: Vec<u8> = to
                    .written()
                    .into_iter()
                    .map(|written| from.component(written))
                    .collect();
                let values = super::operand::read_words(
                    builder,
                    block.space,
                    block.first,
                    &components,
                    block.access,
                );
                self.write(builder, to, &values)?;
                self.write_feedback(builder, feedback.as_ref(), None)
            }
            166 | 168 => {
                let (to, rest) = operands.split_first().ok_or(Error::Malformed)?;
                let (value, place) = rest.split_last().ok_or(Error::Malformed)?;
                let block = self.block(builder, to, place)?;
                let written = to.written();
                let values = self.floats(builder, value, &written)?;
                if values.is_empty() {
                    return Ok(());
                }
                builder.effect(Kind::Write {
                    space: block.space,
                    address: block.first,
                    values: few(&values),
                    alignment: 4,
                    access: block.access,
                });
                Ok(())
            }
            169..=177 | 180..=189 => self.atomic(builder, instruction, &operands),
            178 | 179 => {
                let [to, view] = &operands[..] else {
                    return Err(Error::Malformed);
                };
                let (counter, _) = self.resource(builder, view, BindingClass::Counter)?;
                let is_consumed = instruction.opcode == 179;
                let change = builder.integer(if is_consumed { u32::MAX } else { 1 });
                let address = builder.integer(0);
                let before = builder.one(
                    Kind::Atomic {
                        space: Space::Buffer(counter),
                        operation: AtomicOperation::IAdd,
                        address,
                        value: change,
                        compare: None,
                    },
                    Width::W32,
                );
                let value = match is_consumed {
                    true => builder.iadd(before, change),
                    false => before,
                };
                self.write(builder, to, &[value])
            }
            190 => {
                let has = |bit: u32| instruction.controls & bit != 0;
                let is_global = has(0x4000);
                builder.effect(Kind::Barrier {
                    execution: has(0x800).then_some(Scope::Workgroup),
                    memory: match is_global {
                        true => Scope::Device,
                        false => Scope::Workgroup,
                    },
                    ordered: Ordered {
                        buffers: is_global || has(0x2000),
                        images: is_global || has(0x2000),
                        shared: has(0x1000),
                        outputs: false,
                    },
                });
                Ok(())
            }
            234 => {
                let [to, code] = &operands[..] else {
                    return Err(Error::Malformed);
                };
                let places = to.written();
                let mut values = self.read(builder, code, &places)?;
                for value in &mut values {
                    let is_there = builder.is_nonzero(*value);
                    *value = as_mask(builder, is_there);
                }
                self.write(builder, to, &values)
            }
            other => Err(Error::Unsupported(other)),
        }
    }

    /// Writes the components of `found` the resource operand picks.
    fn write_picked(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        to: &Operand,
        from: &Operand,
        found: &[Value],
    ) -> Result<(), Error> {
        let values: Vec<Value> = to
            .written()
            .into_iter()
            .map(|written| {
                let value = found[usize::from(from.component(written))];
                match instruction.saturates() {
                    true => builder.alu(Alu::FSaturate, &[value]),
                    false => value,
                }
            })
            .collect();
        self.write(builder, to, &values)
    }

    fn write_feedback(
        &mut self,
        builder: &mut Builder,
        to: Option<&Operand>,
        code: Option<Value>,
    ) -> Result<(), Error> {
        let Some(to) = to else {
            return Ok(());
        };
        let code = match code {
            Some(code) => code,
            None => builder.integer(1),
        };
        self.write(builder, to, &[code])
    }

    fn sample_count(&mut self, builder: &mut Builder, from: &Operand) -> Result<Value, Error> {
        if from.file == file::RASTERISER {
            return Ok(builder.integer(self.options.target_samples));
        }
        let (image, shape, _) = self.image(builder, from)?;
        if !shape.multisampled {
            return Ok(builder.integer(1));
        }
        let query = Kind::QueryImage {
            image,
            shape,
            query: ImageQuery::Samples,
            level: None,
        };
        Ok(builder.one(query, Width::W32))
    }

    /// The image a texture or a view register stands for.
    fn image(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
    ) -> Result<(Resource, ImageShape, Number), Error> {
        let class = match operand.file {
            file::UNORDERED_VIEW => BindingClass::Storage,
            _ => BindingClass::Sampled,
        };
        let (image, declared) = self.resource(builder, operand, class)?;
        match declared.kind {
            ResourceKind::Image(shape, number) => Ok((image, shape, number)),
            _ => Err(Error::Malformed),
        }
    }

    fn ask(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        operands: &[Operand],
    ) -> Result<(), Error> {
        let zero = builder.integer(0);
        match (instruction.opcode, operands) {
            (61, [to, level, from]) => {
                let (image, shape, _) = self.image(builder, from)?;
                let level = match from.file {
                    file::UNORDERED_VIEW => None,
                    _ => Some(self.integers(builder, level, &[0])?[0]),
                };
                let mut found = image_size(builder, image, shape, level);
                let form = instruction.control(11, 2);
                if form != 2 {
                    let axes = size_count(shape) - usize::from(shape.arrayed);
                    for (place, value) in found.iter_mut().enumerate() {
                        *value = builder.alu_to(Alu::UToF, &[*value], Width::W32);
                        if form == 1 && place < axes {
                            *value = builder.alu(Alu::FReciprocal, &[*value]);
                        }
                    }
                }
                self.write_picked(builder, instruction, to, from, &found)
            }
            (111, [to, from]) => {
                let mut count = self.sample_count(builder, from)?;
                if instruction.control(11, 2) == 0 {
                    count = builder.alu_to(Alu::UToF, &[count], Width::W32);
                }
                self.write_picked(builder, instruction, to, from, &[count, zero, zero, zero])
            }
            (121, [to, from]) => {
                let class = match from.file {
                    file::UNORDERED_VIEW => BindingClass::Storage,
                    _ => BindingClass::Sampled,
                };
                let (buffer, declared) = self.resource(builder, from, class)?;
                let size = match declared.kind {
                    ResourceKind::Image(shape, _) => {
                        let query = Kind::QueryImage {
                            image: buffer,
                            shape,
                            query: ImageQuery::Size,
                            level: None,
                        };
                        builder.one(query, Width::W32)
                    }
                    kind => {
                        let bytes = builder.one(Kind::BufferSize(buffer), Width::W32);
                        match kind {
                            ResourceKind::Structured(stride) if stride != 0 => {
                                let stride = builder.integer(stride);
                                builder.alu(Alu::UDiv, &[bytes, stride])
                            }
                            _ => bytes,
                        }
                    }
                };
                self.write_picked(builder, instruction, to, from, &[size, size, size, size])
            }
            _ => Err(Error::Malformed),
        }
    }

    /// Reads through a sampler, of single texels and of a filter's level.
    fn sample(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        operands: &[Operand],
    ) -> Result<(), Error> {
        let (opcode, is_sparse, is_clamped) = match instruction.opcode {
            219 => (109, true, false),
            220 => (126, true, false),
            221 => (127, true, false),
            222 => (128, true, false),
            223 => (45, true, false),
            224 => (46, true, false),
            228 => (72, true, false),
            229 => (71, true, false),
            230 => (69, true, true),
            231 => (74, true, true),
            232 => (73, true, true),
            233 => (70, true, true),
            opcode => (opcode, false, false),
        };
        let mut rest = operands.iter();
        let mut next = || rest.next().ok_or(Error::Malformed);
        let to = next()?;
        let feedback = match is_sparse {
            true => Some(next()?),
            false => None,
        };
        let place = next()?;
        let moved = match opcode {
            127 | 128 => Some(next()?),
            _ => None,
        };
        let from = next()?;
        let is_fetch = matches!(opcode, 45 | 46);
        let sampler = match is_fetch {
            true => None,
            false => Some(next()?),
        };
        let (image, shape, number) = self.image(builder, from)?;
        let axes: Vec<u8> = (0..shape.offsets() as u8).collect();
        let kind = match opcode {
            45 | 46 => SampleKind::Fetch,
            108 => SampleKind::QueryLevel,
            109 | 126..=128 => {
                SampleKind::Gather(sampler.map_or(0, |sampler| sampler.component(0)))
            }
            _ => SampleKind::Filter,
        };
        let count = match kind {
            SampleKind::QueryLevel => shape.offsets(),
            _ => shape.coordinates(),
        } as u8;
        let along: Vec<u8> = (0..count).collect();
        let coordinates = match is_fetch {
            true => self.integers(builder, place, &along)?,
            false => self.floats(builder, place, &along)?,
        };
        let mut request = Sample {
            kind,
            image,
            sampler: match sampler {
                Some(sampler) => Some(self.resource(builder, sampler, BindingClass::Sampler)?.0),
                None => None,
            },
            shape,
            number,
            coordinates: few(&coordinates),
            level: Level::Base,
            compare: None,
            offset: Few::EMPTY,
            sample: None,
            least_level: None,
            residency: is_sparse,
        };
        if shape.dimension != Dimension::Cube {
            if let Some(moved) = moved {
                request.offset = few(&self.integers(builder, moved, &axes)?);
            } else if instruction.extension.offsets != [0; 3] {
                for &step in &instruction.extension.offsets[..axes.len()] {
                    request.offset.push(builder.integer(i32::from(step) as u32));
                }
            }
        }
        match opcode {
            45 if shape.dimension != Dimension::Buffer => {
                request.level = Level::Explicit(self.integers(builder, place, &[3])?[0]);
            }
            46 => request.sample = Some(self.integers(builder, next()?, &[0])?[0]),
            69 | 108 => request.level = Level::Implicit,
            70 => {
                request.level = Level::Implicit;
                request.compare = Some(self.floats(builder, next()?, &[0])?[0]);
            }
            71 | 126 | 128 => request.compare = Some(self.floats(builder, next()?, &[0])?[0]),
            72 => request.level = Level::Explicit(self.floats(builder, next()?, &[0])?[0]),
            73 => {
                let across = few(&self.floats(builder, next()?, &axes)?);
                let down = few(&self.floats(builder, next()?, &axes)?);
                request.level = Level::Gradient(across, down);
            }
            74 => request.level = Level::Bias(self.floats(builder, next()?, &[0])?[0]),
            _ => {}
        }
        if is_clamped {
            request.least_level = Some(self.floats(builder, next()?, &[0])?[0]);
        }
        let results = match (kind, request.compare) {
            (SampleKind::QueryLevel, _) => 2,
            (SampleKind::Filter, Some(_)) => 1,
            _ => 4,
        };
        let mut found = builder.several(
            Kind::Sample(Box::new(request)),
            Width::W32,
            results + usize::from(is_sparse),
        );
        let code = match is_sparse {
            true => found.pop(),
            false => None,
        };
        match results {
            1 => found.resize(4, found[0]),
            2 => {
                let zero = builder.integer(0);
                found.resize(4, zero);
            }
            _ => {}
        }
        self.write_picked(builder, instruction, to, from, &found)?;
        self.write_feedback(builder, feedback, code)
    }

    fn texel(
        &mut self,
        builder: &mut Builder,
        view: &Operand,
        place: &Operand,
    ) -> Result<ImageAccess, Error> {
        let (image, shape, number) = self.image(builder, view)?;
        let access = self
            .views
            .get(&view.number()?)
            .map_or(Access::default(), |declared| declared.access);
        let along: Vec<u8> = (0..shape.texel_coordinates() as u8).collect();
        Ok(ImageAccess {
            image,
            shape,
            number,
            format: None,
            coordinates: few(&self.integers(builder, place, &along)?),
            sample: None,
            access,
        })
    }

    /// The memory of a raw or structured buffer or the thread group, from the element and the
    /// byte in it that `place` names on.
    fn block(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        place: &[Operand],
    ) -> Result<Block, Error> {
        let mut numbers = Vec::new();
        for operand in place {
            let count = 1 + u8::from(place.len() == 1);
            let places: Vec<u8> = (0..count).collect();
            numbers.extend(self.integers(builder, operand, &places)?);
        }
        let &[first, inside, ..] = &numbers[..] else {
            return Err(Error::Malformed);
        };
        let (space, stride, base, access) = match operand.file {
            file::SHARED_MEMORY => {
                let block = *self
                    .shared
                    .get(&operand.number()?)
                    .ok_or(Error::Malformed)?;
                (Space::Shared, block.stride, block.base, Access::default())
            }
            other => {
                let class = match other {
                    file::UNORDERED_VIEW => BindingClass::Storage,
                    _ => BindingClass::Sampled,
                };
                let (buffer, declared) = self.resource(builder, operand, class)?;
                let stride = match declared.kind {
                    ResourceKind::Raw => None,
                    ResourceKind::Structured(stride) => Some(stride),
                    _ => return Err(Error::Malformed),
                };
                (Space::Buffer(buffer), stride, 0, declared.access)
            }
        };
        let first = match stride {
            Some(stride) => {
                let element = builder.imul_constant(first, stride);
                builder.iadd(element, inside)
            }
            None => first,
        };
        Ok(Block {
            space,
            first: builder.iadd_constant(first, base),
            access,
        })
    }

    fn atomic(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        operands: &[Operand],
    ) -> Result<(), Error> {
        let opcode = instruction.opcode;
        let returns = opcode >= 180;
        let (to, rest) = match returns {
            true => operands.split_first().ok_or(Error::Malformed)?,
            false => (operands.first().ok_or(Error::Malformed)?, operands),
        };
        let operation = match opcode {
            169 | 181 => AtomicOperation::And,
            170 | 182 => AtomicOperation::Or,
            171 | 183 => AtomicOperation::Xor,
            172 | 185 => AtomicOperation::CompareExchange,
            173 | 180 => AtomicOperation::IAdd,
            174 | 186 => AtomicOperation::SMax,
            175 | 187 => AtomicOperation::SMin,
            176 | 188 => AtomicOperation::UMax,
            177 | 189 => AtomicOperation::UMin,
            _ => AtomicOperation::Exchange,
        };
        let has_compare = operation == AtomicOperation::CompareExchange;
        let (memory, place, compare, value) = match rest {
            [memory, place, value] if !has_compare => (memory, place, None, value),
            [memory, place, compare, value] if has_compare => (memory, place, Some(compare), value),
            _ => return Err(Error::Malformed),
        };
        let value = self.integers(builder, value, &[0])?[0];
        let compare = match compare {
            Some(compare) => Some(self.integers(builder, compare, &[0])?[0]),
            None => None,
        };
        let is_image = memory.file == file::UNORDERED_VIEW
            && self
                .views
                .get(&memory.number()?)
                .is_some_and(|view| matches!(view.kind, ResourceKind::Image(..)));
        let kind = if is_image {
            Kind::AtomicImage {
                image: Box::new(self.texel(builder, memory, place)?),
                operation,
                value,
                compare,
            }
        } else {
            let block = self.block(builder, memory, core::slice::from_ref(place))?;
            Kind::Atomic {
                space: block.space,
                operation,
                address: block.first,
                value,
                compare,
            }
        };
        let before = builder.one(kind, Width::W32);
        match returns {
            true => self.write(builder, to, &[before]),
            false => Ok(()),
        }
    }
}

/// Takes the second operand out when it is where a sparse read's code goes.
fn take_feedback(operands: &mut Vec<Operand>, is_sparse: bool) -> Result<Option<Operand>, Error> {
    match (is_sparse, operands.len()) {
        (false, _) => Ok(None),
        (true, 0 | 1) => Err(Error::Malformed),
        (true, _) => Ok(Some(operands.remove(1))),
    }
}
