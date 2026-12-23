//! Handles of textures, buffers and samplers, and what is read and written through them.

use super::entry::{form_of, is_signed};
use super::{Class, Dxil, Form, HEAP, Handle, Object, resized};
use crate::bitcode::Type;
use crate::bitcode::lower::{Call, Error, Lower, Meaning, read_memory, write_memory};
use crate::builder::Builder;
use crate::dxbc::declare::add_sample_places;
use crate::dxbc::resource::{image_size, sample_place};
use crate::ir::{
    Access, Alu, AtomicOperation, BindingClass, Dimension, Few, ImageAccess, ImageQuery,
    ImageShape, Kind, Level, Number, Resource, Sample, SampleKind, Space, Value, Width,
};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// The buffer elements at most one operation reads or writes.
const MOST_COMPONENTS: usize = 4;

fn binding_class(class: Class, form: Form) -> BindingClass {
    match (class, form) {
        (_, Form::AccelerationStructure) => BindingClass::AccelerationStructure,
        (Class::Sampled, _) => BindingClass::Sampled,
        (Class::Storage, _) => BindingClass::Storage,
        (Class::Constants, _) => BindingClass::Uniform,
        (Class::Sampler, _) => BindingClass::Sampler,
    }
}

/// The same resource counted among those of `class`.
fn of_class(resource: Resource, class: BindingClass) -> Resource {
    match resource {
        Resource::Binding {
            set,
            binding,
            index,
            divergent,
            ..
        } => Resource::Binding {
            class,
            set,
            binding,
            index,
            divergent,
        },
        other => other,
    }
}

impl Handle {
    pub(super) fn image(&self) -> Result<ImageShape, Error> {
        match self.form {
            Form::Image(shape) => Ok(shape),
            _ => Err(Error::Malformed),
        }
    }

    fn is_storage(&self) -> bool {
        matches!(
            self.resource,
            Resource::Binding {
                class: BindingClass::Storage,
                ..
            }
        )
    }
}

impl Lower<'_, Dxil<'_>> {
    /// What the handle in argument `index` names.
    pub(super) fn handle(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        index: usize,
    ) -> Result<Handle, Error> {
        match self.meaning(builder, Self::argument(call, index)?)? {
            Meaning::Object(Object::Handle(handle)) => Ok(handle),
            _ => Err(Error::Malformed),
        }
    }

    /// The resource at `index` of a declared range, counted from the range's own start.
    fn in_range(&self, range: usize, index: Option<Value>, divergent: bool) -> Handle {
        let range = &self.language.ranges[range];
        Handle {
            resource: Resource::Binding {
                class: binding_class(range.class, range.form),
                set: range.set,
                binding: range.first,
                index: index.filter(|_| range.is_array),
                divergent,
            },
            form: range.form,
            access: range.access,
            is_signed: range.is_signed,
        }
    }

    pub(super) fn handle_operation(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Handle, Error> {
        let class_of = |number: u64| {
            Ok(match number {
                0 => Class::Sampled,
                1 => Class::Storage,
                2 => Class::Constants,
                3 => Class::Sampler,
                _ => return Err(Error::Malformed),
            })
        };
        match operation {
            57 => {
                let class = class_of(u64::from(self.fixed(call, 1)?))?;
                let id = self.fixed(call, 2)?;
                let place = self
                    .language
                    .ranges
                    .iter()
                    .position(|range| range.class == class && range.id == id)
                    .ok_or(Error::Malformed)?;
                let whole = self.integer(builder, call, 3)?;
                let first = self.language.ranges[place].first;
                let index = builder.iadd_constant(whole, first.wrapping_neg());
                let divergent = self.fixed(call, 4)? != 0;
                Ok(self.in_range(place, Some(index), divergent))
            }
            160 => match self.meaning(builder, Self::argument(call, 1)?)? {
                Meaning::Object(Object::Variable { range, index }) => {
                    let divergent = index.is_some_and(|index| builder.known(index).is_none());
                    Ok(self.in_range(range, index, divergent))
                }
                Meaning::Object(Object::Handle(handle)) => Ok(handle),
                _ => Err(Error::Malformed),
            },
            216 => {
                let handle = self.handle(builder, call, 1)?;
                self.annotated(builder, call, handle)
            }
            217 => {
                let binding = self.values(builder, Self::argument(call, 1)?)?;
                let known: Vec<u64> = binding
                    .iter()
                    .map(|&value| builder.known(value).ok_or(Error::Malformed))
                    .collect::<Result<_, _>>()?;
                let &[lower, upper, set, class] = &known[..] else {
                    return Err(Error::Malformed);
                };
                let whole = self.integer(builder, call, 2)?;
                let lower = lower as u32;
                let index = builder.iadd_constant(whole, lower.wrapping_neg());
                Ok(Handle {
                    resource: Resource::Binding {
                        class: binding_class(class_of(class)?, Form::Unknown),
                        set: set as u32,
                        binding: lower,
                        index: (upper as u32 != lower).then_some(index),
                        divergent: self.fixed(call, 3)? != 0,
                    },
                    form: Form::Unknown,
                    access: Access::default(),
                    is_signed: false,
                })
            }
            _ => {
                let index = self.integer(builder, call, 1)?;
                let class = match self.fixed(call, 2)? {
                    0 => BindingClass::Sampled,
                    _ => BindingClass::Sampler,
                };
                Ok(Handle {
                    resource: Resource::Binding {
                        class,
                        set: HEAP,
                        binding: 0,
                        index: Some(index),
                        divergent: self.fixed(call, 3)? != 0,
                    },
                    form: Form::Unknown,
                    access: Access::default(),
                    is_signed: false,
                })
            }
        }
    }

    /// `handle` with what its two words of properties say.
    fn annotated(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        handle: Handle,
    ) -> Result<Handle, Error> {
        const IS_STORAGE: u64 = 1 << 12;
        const IS_ORDERED: u64 = 1 << 13;
        const IS_COHERENT: u64 = 1 << 14;
        let words = self.values(builder, Self::argument(call, 2)?)?;
        let &[first, second] = &*words else {
            return Err(Error::Malformed);
        };
        let [first, second] = [first, second].map(|word| builder.known(word));
        let (first, second) = first.zip(second).ok_or(Error::Malformed)?;
        let kind = first as u32 & 0xff;
        let form = form_of(kind, second as u32).ok_or(Error::Unsupported(kind))?;
        let class = match form {
            Form::Constants => Class::Constants,
            Form::Sampler => Class::Sampler,
            _ if first & IS_STORAGE != 0 => Class::Storage,
            _ => Class::Sampled,
        };
        self.language.has_ordered_views |= first & IS_ORDERED != 0;
        Ok(Handle {
            resource: of_class(handle.resource, binding_class(class, form)),
            form,
            access: Access {
                coherent: first & IS_COHERENT != 0,
                ..Access::default()
            },
            is_signed: matches!(form, Form::Image(_)) && is_signed(second as u32 & 0xff),
        })
    }

    /// Arguments `first` on, as many as there are axes, as 32-bit floats or integers.
    fn along(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        first: usize,
        count: usize,
        is_float: bool,
    ) -> Result<Few, Error> {
        let mut found = Few::EMPTY;
        for index in first..first + count {
            let value = self.scalar(builder, call, index)?;
            found.push(resized(builder, value, Width::W32, is_float, true));
        }
        Ok(found)
    }

    /// The whole texels added to a place, or nothing when they are all zero or not said.
    fn offsets(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        first: usize,
        shape: ImageShape,
    ) -> Result<Few, Error> {
        if matches!(shape.dimension, Dimension::Cube | Dimension::Buffer) {
            return Ok(Few::EMPTY);
        }
        let mut found = Few::EMPTY;
        let mut is_needed = false;
        for index in first..first + shape.offsets() {
            let step = match self.said(builder, call, index)? {
                Some(step) => step,
                None => builder.integer(0),
            };
            is_needed |= builder.known(step) != Some(0);
            found.push(step);
        }
        Ok(match is_needed {
            true => found,
            false => Few::EMPTY,
        })
    }

    /// A float that chooses or changes something, as 32 bits.
    fn factor(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        index: usize,
    ) -> Result<Value, Error> {
        let value = self.scalar(builder, call, index)?;
        Ok(resized(builder, value, Width::W32, true, false))
    }

    /// The finest level allowed, when the shader asks for one above the first.
    fn least_level(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        index: usize,
    ) -> Result<Option<Value>, Error> {
        let level = self.said(builder, call, index)?;
        Ok(level.filter(|&level| builder.known(level) != Some(0)))
    }

    fn gradient(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        first: usize,
        shape: ImageShape,
    ) -> Result<Level, Error> {
        let axes = shape.offsets();
        let across = self.along(builder, call, first, axes, true)?;
        let down = self.along(builder, call, first + 3, axes, true)?;
        Ok(Level::Gradient(across, down))
    }

    /// Reads through a sampler, and of the level a filter would use.
    pub(super) fn sampling(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Vec<Value>, Error> {
        let handle = self.handle(builder, call, 1)?;
        let sampler = self.handle(builder, call, 2)?.resource;
        let shape = handle.image()?;
        let axes = match operation {
            81 => shape.offsets(),
            _ => shape.coordinates(),
        };
        let is_gather = matches!(operation, 73 | 74 | 223);
        let mut request = Sample {
            kind: SampleKind::Filter,
            image: handle.resource,
            sampler: Some(sampler),
            shape,
            number: self.number(call.result, handle),
            coordinates: self.along(builder, call, 3, axes, true)?,
            level: Level::Implicit,
            compare: None,
            offset: Few::EMPTY,
            sample: None,
            least_level: None,
            residency: false,
        };
        if operation == 81 {
            request.kind = SampleKind::QueryLevel;
            let levels = builder.several(Kind::Sample(Box::new(request)), Width::W32, 2);
            let is_clamped = self.scalar(builder, call, 6)?;
            return Ok(alloc::vec![
                builder.select(is_clamped, levels[0], levels[1])
            ]);
        }
        request.offset = match is_gather {
            true if shape.offsets() > 2 => Few::EMPTY,
            _ => self.offsets(builder, call, 7, shape)?,
        };
        if matches!(operation, 64 | 65 | 74 | 224 | 254 | 255) {
            request.compare = Some(self.factor(builder, call, 10)?);
        }
        let clamp = match operation {
            60 => Some(10),
            61 => {
                request.level = Level::Bias(self.factor(builder, call, 10)?);
                Some(11)
            }
            62 => {
                request.level = Level::Explicit(self.factor(builder, call, 10)?);
                None
            }
            63 => {
                request.level = self.gradient(builder, call, 10, shape)?;
                Some(16)
            }
            64 => Some(11),
            224 => {
                request.level = Level::Explicit(self.factor(builder, call, 11)?);
                None
            }
            254 => {
                request.level = self.gradient(builder, call, 11, shape)?;
                Some(17)
            }
            255 => {
                request.level = Level::Bias(self.factor(builder, call, 11)?);
                Some(12)
            }
            _ => {
                request.level = Level::Base;
                None
            }
        };
        if let Some(clamp) = clamp {
            request.least_level = self.least_level(builder, call, clamp)?;
        }
        if operation == 223 {
            return self.raw_gather(builder, call, request);
        }
        if is_gather {
            request.kind = SampleKind::Gather(self.fixed(call, 9)? as u8 & 3);
        }
        self.sampled(builder, call, handle, request)
    }

    /// Runs `request`; its four numbers as the call gives them, then whether all were there.
    fn sampled(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        handle: Handle,
        mut request: Sample,
    ) -> Result<Vec<Value>, Error> {
        request.residency = self.takes_cell(call.number, MOST_COMPONENTS);
        let has_code = request.residency;
        let count = match (request.kind, request.compare) {
            (SampleKind::Filter, Some(_)) => 1,
            _ => MOST_COMPONENTS,
        };
        let mut found = builder.several(
            Kind::Sample(Box::new(request)),
            Width::W32,
            count + usize::from(has_code),
        );
        let code = match has_code {
            true => found.pop(),
            false => None,
        };
        found.resize(MOST_COMPONENTS, found[0]);
        self.returned(builder, call, handle, found, code)
    }

    /// `found` with the widths the call gives back, then the code that says what was there.
    fn returned(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        handle: Handle,
        mut found: Vec<Value>,
        code: Option<Value>,
    ) -> Result<Vec<Value>, Error> {
        let widths = self.widths(call.result)?;
        let (_, widths) = widths.split_last().ok_or(Error::Malformed)?;
        if found.len() > widths.len() {
            return Err(Error::Malformed);
        }
        let is_float = self.is_float(call.result);
        let zero = builder.integer(0);
        found.resize(widths.len(), zero);
        for (value, &width) in found.iter_mut().zip(widths) {
            *value = resized(builder, *value, width, is_float, handle.is_signed);
        }
        found.push(match code {
            Some(code) => code,
            None => builder.integer(1),
        });
        Ok(found)
    }

    /// The bits of the four texels a filter would use, whatever their format.
    fn raw_gather(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        request: Sample,
    ) -> Result<Vec<Value>, Error> {
        let widths = self.widths(call.result)?;
        let width = *widths.first().ok_or(Error::Malformed)?;
        let halves = match width {
            Width::W64 => 2,
            _ => 1,
        };
        let sides: Vec<Vec<Value>> = (0..halves)
            .map(|component| {
                let gather = Sample {
                    kind: SampleKind::Gather(component),
                    number: Number::Unsigned,
                    ..request.clone()
                };
                builder.several(Kind::Sample(Box::new(gather)), Width::W32, MOST_COMPONENTS)
            })
            .collect();
        let mut found: Vec<Value> = (0..MOST_COMPONENTS)
            .map(|texel| match &sides[..] {
                [low, high] => builder.alu(Alu::Join, &[low[texel], high[texel]]),
                _ => resized(builder, sides[0][texel], width, false, false),
            })
            .collect();
        found.push(builder.integer(1));
        Ok(found)
    }

    /// What the texels of `handle` are, read or written as LLVM's type `of`.
    fn number(&self, of: u32, handle: Handle) -> Number {
        Number::new(self.is_float(of), handle.is_signed)
    }

    /// A texel of a storage image, its coordinates in the arguments from `first` on; it is read
    /// or written as LLVM's type `of`.
    fn texel(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        handle: Handle,
        first: usize,
        of: u32,
    ) -> Result<Box<ImageAccess>, Error> {
        let shape = handle.image()?;
        Ok(Box::new(ImageAccess {
            image: handle.resource,
            shape,
            number: self.number(of, handle),
            format: None,
            coordinates: self.along(builder, call, first, shape.texel_coordinates(), false)?,
            sample: None,
            access: handle.access,
        }))
    }

    /// The byte in a buffer that an element, in argument `first`, and an offset in it name.
    fn buffer_place(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        handle: Handle,
        first: usize,
    ) -> Result<Value, Error> {
        let index = self.integer(builder, call, first)?;
        let inside = self.said(builder, call, first + 1)?;
        let start = match handle.form {
            Form::Raw => index,
            Form::Structured(stride) => builder.imul_constant(index, stride),
            _ => return Err(Error::Malformed),
        };
        Ok(match inside {
            Some(inside) => builder.iadd(start, inside),
            None => start,
        })
    }

    /// Whether 16-bit numbers in the buffers of `call` take 32 bits there.
    fn stored_width(operation: u32, width: Width) -> Width {
        match (operation, width) {
            (59 | 68 | 69, Width::W16) => Width::W32,
            _ => width,
        }
    }

    pub(super) fn resource(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Vec<Value>, Error> {
        match operation {
            71 => {
                let code = self.scalar(builder, call, 1)?;
                return Ok(alloc::vec![builder.is_nonzero(code)]);
            }
            76 | 77 => {
                let count = builder.integer(self.language.options.common.target_samples);
                return match operation {
                    76 => {
                        let index = self.integer(builder, call, 1)?;
                        Ok(self.place_of_sample(builder, count, index))
                    }
                    _ => Ok(alloc::vec![count]),
                };
            }
            _ => {}
        }
        let handle = self.handle(builder, call, 1)?;
        match operation {
            58 | 59 => self.constants(builder, operation, call, handle),
            66 if handle.is_storage() => {
                let sample = self.said(builder, call, 2)?;
                let mut texel = self.texel(builder, call, handle, 3, call.result)?;
                texel.sample = sample.filter(|_| texel.shape.multisampled);
                let found = builder.several(Kind::ReadImage(texel), Width::W32, MOST_COMPONENTS);
                self.returned(builder, call, handle, found, None)
            }
            66 => {
                let shape = handle.image()?;
                let chosen = self.said(builder, call, 2)?;
                let request = Sample {
                    sample: chosen.filter(|_| shape.multisampled),
                    level: match chosen {
                        Some(level) if !shape.multisampled => Level::Explicit(level),
                        _ => Level::Base,
                    },
                    offset: self.offsets(builder, call, 6, shape)?,
                    ..self.fetch(builder, call, handle, 3)?
                };
                self.sampled(builder, call, handle, request)
            }
            67 | 225 => {
                let sample = match operation {
                    225 => self.said(builder, call, 10)?,
                    _ => None,
                };
                let of = call.parameters.get(5).copied().ok_or(Error::Malformed)?;
                let mut texel = self.texel(builder, call, handle, 2, of)?;
                texel.sample = sample.filter(|_| texel.shape.multisampled);
                self.write_texel(builder, call, handle, texel, 5)
            }
            69 if matches!(handle.form, Form::Image(_)) => {
                let of = call.parameters.get(4).copied().ok_or(Error::Malformed)?;
                let texel = self.texel(builder, call, handle, 2, of)?;
                self.write_texel(builder, call, handle, texel, 4)
            }
            68 if matches!(handle.form, Form::Image(_)) => match handle.is_storage() {
                true => {
                    let texel = self.texel(builder, call, handle, 2, call.result)?;
                    let kind = Kind::ReadImage(texel);
                    let found = builder.several(kind, Width::W32, MOST_COMPONENTS);
                    self.returned(builder, call, handle, found, None)
                }
                false => {
                    let request = self.fetch(builder, call, handle, 2)?;
                    self.sampled(builder, call, handle, request)
                }
            },
            68 | 139 | 303 => self.read_buffer(builder, operation, call, handle),
            69 | 140 | 304 => self.write_buffer(builder, operation, call, handle),
            70 => {
                let step = self.fixed(call, 2)? as u8 as i8;
                let change = builder.integer(i32::from(step) as u32);
                let kind = Kind::Atomic {
                    space: Space::Buffer(of_class(handle.resource, BindingClass::Counter)),
                    operation: AtomicOperation::IAdd,
                    address: builder.integer(0),
                    value: change,
                    compare: None,
                };
                let before = builder.one(kind, Width::W32);
                Ok(alloc::vec![match step < 0 {
                    true => builder.iadd(before, change),
                    false => before,
                }])
            }
            72 => self.dimensions(builder, call, handle),
            75 => {
                let count = Self::sample_count(builder, handle)?;
                let index = self.integer(builder, call, 2)?;
                Ok(self.place_of_sample(builder, count, index))
            }
            _ => self.change(builder, operation, call, handle),
        }
    }

    fn place_of_sample(&mut self, builder: &mut Builder, count: Value, index: Value) -> Vec<Value> {
        let table = *self
            .language
            .sample_places
            .get_or_insert_with(|| add_sample_places(builder));
        sample_place(builder, table, count, index).to_vec()
    }

    fn sample_count(builder: &mut Builder, handle: Handle) -> Result<Value, Error> {
        let query = Kind::QueryImage {
            image: handle.resource,
            shape: handle.image()?,
            query: ImageQuery::Samples,
            level: None,
        };
        Ok(builder.one(query, Width::W32))
    }

    /// A read of single texels at the coordinates from argument `first` on.
    fn fetch(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        handle: Handle,
        first: usize,
    ) -> Result<Sample, Error> {
        let shape = handle.image()?;
        Ok(Sample {
            kind: SampleKind::Fetch,
            image: handle.resource,
            sampler: None,
            shape,
            number: self.number(call.result, handle),
            coordinates: self.along(builder, call, first, shape.coordinates(), false)?,
            level: Level::Base,
            compare: None,
            offset: Few::EMPTY,
            sample: None,
            least_level: None,
            residency: false,
        })
    }

    fn write_texel(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        handle: Handle,
        texel: Box<ImageAccess>,
        first: usize,
    ) -> Result<Vec<Value>, Error> {
        let is_float = match call.parameters.get(first) {
            Some(&of) => self.is_float(of),
            None => false,
        };
        let mut values = Few::EMPTY;
        for index in first..first + MOST_COMPONENTS {
            let value = self.scalar(builder, call, index)?;
            values.push(resized(
                builder,
                value,
                Width::W32,
                is_float,
                handle.is_signed,
            ));
        }
        builder.effect(Kind::WriteImage(texel, values));
        Ok(Vec::new())
    }

    fn constants(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
        handle: Handle,
    ) -> Result<Vec<Value>, Error> {
        const ROW_BYTES: u32 = 16;
        let widths = self.widths(call.result)?;
        let number = self.integer(builder, call, 2)?;
        let address = match operation {
            59 => builder.imul_constant(number, ROW_BYTES),
            _ => number,
        };
        let &width = widths.first().ok_or(Error::Malformed)?;
        let stored = match widths.len() {
            8 => width,
            _ => Self::stored_width(operation, width),
        };
        let places: Vec<(u32, Width)> = (0..crate::ir::number(widths.len()))
            .map(|place| (place * stored.bytes(), stored))
            .collect();
        let access = Access {
            constant: true,
            ..Access::default()
        };
        let space = Space::Buffer(handle.resource);
        let is_float = self.is_float(call.result);
        Ok(read_memory(builder, space, address, access, &places)
            .into_iter()
            .map(|value| resized(builder, value, width, is_float, false))
            .collect())
    }

    fn read_buffer(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
        handle: Handle,
    ) -> Result<Vec<Value>, Error> {
        let address = self.buffer_place(builder, call, handle, 2)?;
        let widths = self.widths(call.result)?;
        let (_, widths) = widths.split_last().ok_or(Error::Malformed)?;
        let &width = widths.first().ok_or(Error::Malformed)?;
        let stored = Self::stored_width(operation, width);
        let count = (0..widths.len())
            .rev()
            .find(|&cell| self.takes_cell(call.number, cell))
            .map_or(1, |cell| cell + 1);
        let places: Vec<(u32, Width)> = (0..crate::ir::number(count))
            .map(|place| (place * stored.bytes(), stored))
            .collect();
        let space = Space::Buffer(handle.resource);
        let mut found = read_memory(builder, space, address, handle.access, &places);
        let is_float = self.is_float(call.result);
        for value in &mut found {
            *value = resized(builder, *value, width, is_float, false);
        }
        let zero = builder.constant(0, width);
        found.resize(widths.len(), zero);
        found.push(builder.integer(1));
        Ok(found)
    }

    fn write_buffer(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
        handle: Handle,
    ) -> Result<Vec<Value>, Error> {
        const FIRST_VALUE: usize = 4;
        let address = self.buffer_place(builder, call, handle, 2)?;
        let given: Vec<Value> = match operation {
            304 => self
                .values(builder, Self::argument(call, FIRST_VALUE)?)?
                .to_vec(),
            _ => {
                let mask = self.fixed(call, FIRST_VALUE + MOST_COMPONENTS)?;
                let count = (u8::BITS - (mask as u8 & 0xf).leading_zeros()) as usize;
                if mask & 0xf != (1 << count) - 1 {
                    return Err(Error::Malformed);
                }
                (FIRST_VALUE..FIRST_VALUE + count)
                    .map(|index| self.scalar(builder, call, index))
                    .collect::<Result<_, _>>()?
            }
        };
        let Some(&first) = given.first() else {
            return Ok(Vec::new());
        };
        let stored = Self::stored_width(operation, builder.width(first));
        let is_float = match call.parameters.get(FIRST_VALUE) {
            Some(&of) => self.is_float(of),
            None => false,
        };
        let values: Vec<Value> = given
            .into_iter()
            .map(|value| resized(builder, value, stored, is_float, true))
            .collect();
        let places: Vec<(u32, Width)> = (0..crate::ir::number(values.len()))
            .map(|place| (place * stored.bytes(), stored))
            .collect();
        let space = Space::Buffer(handle.resource);
        write_memory(builder, space, address, handle.access, &places, &values);
        Ok(Vec::new())
    }

    /// The size of a texture or a buffer, zero for what it doesn't have.
    fn dimensions(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        handle: Handle,
    ) -> Result<Vec<Value>, Error> {
        let zero = builder.integer(0);
        let bytes = |builder: &mut Builder| {
            let kind = Kind::BufferSize(handle.resource);
            builder.one(kind, Width::W32)
        };
        let width = match handle.form {
            Form::Image(shape) => {
                let level = self
                    .said(builder, call, 2)?
                    .filter(|_| !handle.is_storage());
                let mut sizes = image_size(builder, handle.resource, shape, level);
                if shape.multisampled {
                    sizes[3] = Self::sample_count(builder, handle)?;
                }
                return Ok(sizes.to_vec());
            }
            Form::Structured(stride) if stride != 0 => {
                let bytes = bytes(builder);
                let stride = builder.integer(stride);
                builder.alu(Alu::UDiv, &[bytes, stride])
            }
            _ => bytes(builder),
        };
        Ok(alloc::vec![width, zero, zero, zero])
    }

    fn change(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
        handle: Handle,
    ) -> Result<Vec<Value>, Error> {
        let (effect, first, compare, value) = match operation {
            78 => {
                let effect = match self.fixed(call, 2)? {
                    0 => AtomicOperation::IAdd,
                    1 => AtomicOperation::And,
                    2 => AtomicOperation::Or,
                    3 => AtomicOperation::Xor,
                    4 => AtomicOperation::SMin,
                    5 => AtomicOperation::SMax,
                    6 => AtomicOperation::UMin,
                    7 => AtomicOperation::UMax,
                    8 => AtomicOperation::Exchange,
                    _ => return Err(Error::Malformed),
                };
                (effect, 3, None, 6)
            }
            _ => {
                let compare = self.scalar(builder, call, 5)?;
                (AtomicOperation::CompareExchange, 2, Some(compare), 6)
            }
        };
        let value = self.scalar(builder, call, value)?;
        let kind = match handle.form {
            Form::Image(_) => Kind::AtomicImage {
                image: self.texel(builder, call, handle, first, call.result)?,
                operation: effect,
                value,
                compare,
            },
            _ => Kind::Atomic {
                space: Space::Buffer(handle.resource),
                operation: effect,
                address: self.buffer_place(builder, call, handle, first)?,
                value,
                compare,
            },
        };
        let width = builder.width(value);
        Ok(alloc::vec![builder.one(kind, width)])
    }

    /// Whether what a pointer type points to can be measured.
    pub(super) fn pointed_type(&self, call: &Call<'_>, index: usize) -> Result<u32, Error> {
        let &of = call.parameters.get(index).ok_or(Error::Malformed)?;
        match self.module.of(of) {
            Some(Type::Pointer { .. }) => self.target(of),
            _ => Err(Error::Malformed),
        }
    }
}
