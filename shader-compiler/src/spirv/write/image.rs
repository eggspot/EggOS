//! Images and samplers, all of them out of the heap.

use super::memory::{is_float, scope};
use super::module::Id;
use super::number::{capability, code};
use super::{HEAP_SET, HeapBinding, Unwritable, Writer};
use crate::ir::{
    AtomicOperation, BindingClass, Dimension, ImageAccess, ImageQuery, ImageShape, Kind, Level,
    Number, Resource, Results, Sample, SampleKind, Value, Width,
};
use crate::spirv::module::decoration;
use crate::spirv::types::class;
use alloc::vec::Vec;

/// From an instruction that reads an image to the one that says too whether all of it was there.
const SPARSE_AFTER: u16 = 218;
const DEPTH_UNSAID: u32 = 2;

/// The numbers of the formats an atomic operation needs named.
mod format {
    pub const UNSAID: u32 = 0;
    pub const FLOAT32: u32 = 3;
    pub const SIGNED32: u32 = 24;
    pub const UNSIGNED32: u32 = 33;
    pub const UNSIGNED64: u32 = 40;
    pub const SIGNED64: u32 = 41;
}

/// What may follow an instruction's own operands; they are added in this order.
mod extra {
    pub const BIAS: u32 = 1;
    pub const LEVEL: u32 = 2;
    pub const GRADIENT: u32 = 4;
    pub const CONSTANT_OFFSET: u32 = 8;
    pub const OFFSET: u32 = 0x10;
    pub const SAMPLE: u32 = 0x40;
    pub const LEAST_LEVEL: u32 = 0x80;
    pub const MAKE_AVAILABLE: u32 = 0x100;
    pub const MAKE_VISIBLE: u32 = 0x200;
    pub const NON_PRIVATE: u32 = 0x400;
    pub const VOLATILE: u32 = 0x800;
}

#[derive(Default)]
struct Extras {
    mask: u32,
    operands: Vec<Id>,
}

impl Extras {
    fn add(&mut self, bit: u32, operands: &[Id]) {
        self.mask |= bit;
        self.operands.extend_from_slice(operands);
    }

    /// `first` and the extras after it.
    fn after(self, first: &[Id]) -> Vec<Id> {
        let mut all = first.to_vec();
        if self.mask != 0 {
            all.push(self.mask);
            all.extend(self.operands);
        }
        all
    }
}

/// An image out of the heap.
#[derive(Clone, Copy)]
struct Found {
    pointer: Id,
    of: Id,
    is_divergent: bool,
}

/// How an image's texels are written in a module.
#[derive(Clone, Copy)]
struct Texels {
    number: Number,
    width: Width,
    is_storage: bool,
    format: u32,
}

fn named_format(number: Number, width: Width) -> u32 {
    match (number, width) {
        (Number::Unsigned, Width::W64) => format::UNSIGNED64,
        (_, Width::W64) => format::SIGNED64,
        (Number::Float, _) => format::FLOAT32,
        (Number::Signed, _) => format::SIGNED32,
        (Number::Unsigned, _) => format::UNSIGNED32,
    }
}

impl Writer<'_> {
    fn image_type(&mut self, shape: ImageShape, texels: Texels) -> Id {
        let dimension = match shape.dimension {
            Dimension::One => 0,
            Dimension::Two => 1,
            Dimension::Three => 2,
            Dimension::Cube => 3,
            Dimension::Buffer => 5,
        };
        self.need_shape(shape, texels.is_storage);
        if texels.width == Width::W64 {
            self.module
                .need_extension(capability::INT64_IMAGE, "SPV_EXT_shader_image_int64");
        }
        let of = self.module.number(texels.number, texels.width);
        self.module.image(&[
            of,
            dimension,
            DEPTH_UNSAID,
            u32::from(shape.arrayed),
            u32::from(shape.multisampled),
            if texels.is_storage { 2 } else { 1 },
            texels.format,
        ])
    }

    fn need_shape(&mut self, shape: ImageShape, is_storage: bool) {
        let wanted = match (shape.dimension, is_storage) {
            (Dimension::One, false) => capability::SAMPLED1_D,
            (Dimension::One, true) => capability::IMAGE1_D,
            (Dimension::Buffer, false) => capability::SAMPLED_BUFFER,
            (Dimension::Buffer, true) => capability::IMAGE_BUFFER,
            (Dimension::Cube, false) if shape.arrayed => capability::SAMPLED_CUBE_ARRAY,
            (Dimension::Cube, true) if shape.arrayed => capability::IMAGE_CUBE_ARRAY,
            (Dimension::Two, true) if shape.multisampled => {
                if shape.arrayed {
                    self.module.need(capability::IMAGE_MS_ARRAY);
                }
                capability::STORAGE_IMAGE_MULTISAMPLE
            }
            _ => return,
        };
        self.module.need(wanted);
    }

    /// The array `binding` of the heap with elements of `of`.
    fn heap(&mut self, binding: HeapBinding, of: Id) -> Id {
        if let Some(&id) = self.heap.get(&(binding, of)) {
            return id;
        }
        let array = self.module.open_array(of);
        let id = self.module.variable(class::UNIFORM_CONSTANT, array, None);
        self.module
            .decorate(id, decoration::DESCRIPTOR_SET, &[HEAP_SET]);
        self.module
            .decorate(id, decoration::BINDING, &[binding as u32]);
        if matches!(
            binding,
            HeapBinding::StorageImages | HeapBinding::StorageTexels
        ) {
            self.module.decorate(id, decoration::ALIASED, &[]);
        }
        self.heap.insert((binding, of), id);
        id
    }

    fn need_indexing(&mut self, binding: HeapBinding, is_divergent: bool) {
        let (dynamic, divergent) = match binding {
            HeapBinding::SampledImages | HeapBinding::Samplers => (
                capability::SAMPLED_IMAGE_ARRAY_DYNAMIC_INDEXING,
                capability::SAMPLED_IMAGE_ARRAY_NON_UNIFORM_INDEXING,
            ),
            HeapBinding::StorageImages => (
                capability::STORAGE_IMAGE_ARRAY_DYNAMIC_INDEXING,
                capability::STORAGE_IMAGE_ARRAY_NON_UNIFORM_INDEXING,
            ),
            HeapBinding::UniformTexels => (
                capability::UNIFORM_TEXEL_BUFFER_ARRAY_DYNAMIC_INDEXING,
                capability::UNIFORM_TEXEL_BUFFER_ARRAY_NON_UNIFORM_INDEXING,
            ),
            HeapBinding::StorageTexels => (
                capability::STORAGE_TEXEL_BUFFER_ARRAY_DYNAMIC_INDEXING,
                capability::STORAGE_TEXEL_BUFFER_ARRAY_NON_UNIFORM_INDEXING,
            ),
        };
        self.module.need(dynamic);
        if is_divergent {
            self.module.need(capability::SHADER_NON_UNIFORM);
            self.module.need(divergent);
        }
    }

    fn mark_divergent(&mut self, id: Id, is_divergent: bool) {
        if is_divergent {
            self.module.decorate(id, decoration::NON_UNIFORM, &[]);
        }
    }

    /// The element of the heap that `resource`'s entry in its table names.
    fn find(&mut self, resource: Resource, binding: HeapBinding, of: Id) -> Option<Found> {
        let Resource::Table {
            class: kind,
            table,
            offset,
            divergent,
        } = resource
        else {
            self.fail(Unwritable::Unplaced);
            return None;
        };
        let is_right = match binding {
            HeapBinding::Samplers => kind == BindingClass::Sampler,
            HeapBinding::StorageImages | HeapBinding::StorageTexels => {
                kind == BindingClass::Storage
            }
            HeapBinding::SampledImages | HeapBinding::UniformTexels => {
                matches!(kind, BindingClass::Sampled | BindingClass::Uniform)
            }
        };
        if !is_right {
            self.fail(Unwritable::WrongClass(kind));
            return None;
        }
        self.need_indexing(binding, divergent);
        let heap = self.heap(binding, of);
        let entry = self.table_address(table, offset);
        let index = self.constant_at(entry, Width::W32);
        self.mark_divergent(index, divergent);
        let to = self.module.pointer(class::UNIFORM_CONSTANT, of);
        let pointer = self.step(code::ACCESS_CHAIN, to, &[heap, index]);
        self.mark_divergent(pointer, divergent);
        Some(Found {
            pointer,
            of,
            is_divergent: divergent,
        })
    }

    fn load(&mut self, found: Found) -> Id {
        let id = self.step(code::LOAD, found.of, &[found.pointer]);
        self.mark_divergent(id, found.is_divergent);
        id
    }

    fn find_image(
        &mut self,
        resource: Resource,
        shape: ImageShape,
        texels: Texels,
    ) -> Option<Found> {
        let binding = match (shape.dimension, texels.is_storage) {
            (Dimension::Buffer, false) => HeapBinding::UniformTexels,
            (Dimension::Buffer, true) => HeapBinding::StorageTexels,
            (_, false) => HeapBinding::SampledImages,
            (_, true) => HeapBinding::StorageImages,
        };
        let of = self.image_type(shape, texels);
        self.find(resource, binding, of)
    }

    /// The width of the texels `results` are made of.
    fn texel_width(&self, results: Results, number: Number) -> Width {
        let is_wide = results
            .get(0)
            .is_some_and(|first| self.width(first) == Width::W64);
        match is_wide && number != Number::Float {
            true => Width::W64,
            false => Width::W32,
        }
    }

    pub(super) fn image(&mut self, kind: &Kind, results: Results) {
        let done = match kind {
            Kind::Sample(sample) => self.sample(sample, results),
            Kind::ReadImage(access) => self.read_texel(access, results),
            Kind::WriteImage(access, values) => self.write_texel(access, values.as_slice()),
            Kind::AtomicImage {
                image,
                operation,
                value,
                compare,
            } => self.atomic_texel(image, *operation, *value, *compare, results),
            Kind::QueryImage {
                image,
                shape,
                query,
                level,
            } => self.query(*image, *shape, *query, *level, results),
            _ => Some(()),
        };
        if done.is_none() {
            self.fail(Unwritable::Unplaced);
        }
    }

    /// Gives `results` the components of `texel`, which has `count` of them of `texels`' kind.
    fn give_texel(&mut self, results: &[Value], texel: Id, count: usize, texels: Texels) {
        let of = self.module.number(texels.number, texels.width);
        for (place, &value) in (0..).zip(results) {
            if place as usize >= count {
                let zero = self.module.word_constant(0);
                self.set_word(value, zero);
                continue;
            }
            let id = match count {
                1 => texel,
                _ => self.extract(of, texel, &[place]),
            };
            self.give_component(value, id, texels);
        }
    }

    fn give_component(&mut self, value: Value, id: Id, texels: Texels) {
        if texels.number == Number::Float {
            return self.set_single(value, id);
        }
        let id = match texels.number {
            Number::Signed => {
                let of = self.module.integer(texels.width, false);
                self.step(code::BITCAST, of, &[id])
            }
            _ => id,
        };
        match texels.width {
            Width::W64 => self.set_bits(value, id),
            _ => self.set_word(value, id),
        }
    }

    fn offset(&mut self, sample: &Sample, extras: &mut Extras) {
        let offsets = sample.offset.as_slice();
        if offsets.is_empty() {
            return;
        }
        let word = self.module.word();
        let is_known = offsets
            .iter()
            .all(|offset| self.known[offset.index()].is_some());
        let ids: Vec<Id> = offsets.iter().map(|&offset| self.bits(offset)).collect();
        if is_known {
            let offset = match *ids {
                [only] => only,
                _ => {
                    let vector = self.module.vector(word, ids.len());
                    self.module.composite(vector, &ids)
                }
            };
            return extras.add(extra::CONSTANT_OFFSET, &[offset]);
        }
        self.module.need(capability::IMAGE_GATHER_EXTENDED);
        let offset = self.compose(word, &ids);
        extras.add(extra::OFFSET, &[offset]);
    }

    /// What a filtered sample is told about its level, and whether it finds one by itself.
    fn level(&mut self, level: &Level, extras: &mut Extras) -> bool {
        let is_implicit =
            matches!(level, Level::Implicit | Level::Bias(_)) && self.has_neighbours();
        match *level {
            Level::Implicit if is_implicit => {}
            Level::Bias(bias) if is_implicit => {
                let bias = self.float(bias);
                extras.add(extra::BIAS, &[bias]);
            }
            Level::Explicit(level) => {
                let level = self.float(level);
                extras.add(extra::LEVEL, &[level]);
            }
            Level::Gradient(across, down) => {
                let single = self.module.single();
                let changes = [across, down].map(|change| {
                    let change = self.all_floats(change.as_slice());
                    self.compose(single, &change)
                });
                extras.add(extra::GRADIENT, &changes);
            }
            Level::Implicit | Level::Bias(_) | Level::Base => {
                let first = self.module.single_constant(0.0);
                extras.add(extra::LEVEL, &[first]);
            }
        }
        is_implicit
    }

    fn sample(&mut self, sample: &Sample, results: Results) -> Option<()> {
        let mut values: Vec<Value> = results.iter().collect();
        let residency = match sample.residency {
            true => values.pop(),
            false => None,
        };
        let texels = Texels {
            number: sample.number,
            width: self.texel_width(results, sample.number),
            is_storage: false,
            format: format::UNSAID,
        };
        let found = self.find_image(sample.image, sample.shape, texels)?;
        if sample.kind == SampleKind::Fetch {
            return self.fetch(sample, found, texels, &values, residency);
        }
        let sampler = self.module.sampler();
        let sampler = self.find(sample.sampler?, HeapBinding::Samplers, sampler)?;
        let is_divergent = found.is_divergent || sampler.is_divergent;
        let image = self.load(found);
        let sampler = self.load(sampler);
        let both = self.module.sampled_image(found.of);
        let sampled = self.step(code::SAMPLED_IMAGE, both, &[image, sampler]);
        self.mark_divergent(sampled, is_divergent);
        let coordinates = self.all_floats(sample.coordinates.as_slice());
        let single = self.module.single();
        let place = self.compose(single, &coordinates);
        let compare = sample.compare.map(|compare| self.single(compare));
        let mut extras = Extras::default();
        let (opcode, count, first) = match sample.kind {
            SampleKind::QueryLevel => {
                self.query_level(sampled, place, &values);
                return Some(());
            }
            SampleKind::Gather(component) => {
                self.offset(sample, &mut extras);
                match compare {
                    Some(compare) => (
                        code::IMAGE_DREF_GATHER,
                        4,
                        alloc::vec![sampled, place, compare],
                    ),
                    None => {
                        let component = self.module.word_constant(u32::from(component));
                        (
                            code::IMAGE_GATHER,
                            4,
                            alloc::vec![sampled, place, component],
                        )
                    }
                }
            }
            SampleKind::Filter | SampleKind::Fetch => {
                let is_implicit = self.level(&sample.level, &mut extras);
                self.offset(sample, &mut extras);
                let has_change = is_implicit || matches!(sample.level, Level::Gradient(..));
                if let (Some(least), true) = (sample.least_level, has_change) {
                    self.module.need(capability::MIN_LOD);
                    let least = self.float(least);
                    extras.add(extra::LEAST_LEVEL, &[least]);
                }
                match (compare, is_implicit) {
                    (None, true) => (
                        code::IMAGE_SAMPLE_IMPLICIT_LOD,
                        4,
                        alloc::vec![sampled, place],
                    ),
                    (None, false) => (
                        code::IMAGE_SAMPLE_EXPLICIT_LOD,
                        4,
                        alloc::vec![sampled, place],
                    ),
                    (Some(compare), true) => (
                        code::IMAGE_SAMPLE_DREF_IMPLICIT_LOD,
                        1,
                        alloc::vec![sampled, place, compare],
                    ),
                    (Some(compare), false) => (
                        code::IMAGE_SAMPLE_DREF_EXPLICIT_LOD,
                        1,
                        alloc::vec![sampled, place, compare],
                    ),
                }
            }
        };
        let operands = extras.after(&first);
        self.read_with(opcode, &operands, count, texels, &values, residency);
        Some(())
    }

    /// Reads `count` components with `opcode` and gives them to `values`; `residency` learns
    /// whether every texel was there.
    fn read_with(
        &mut self,
        opcode: u16,
        operands: &[Id],
        count: usize,
        texels: Texels,
        values: &[Value],
        residency: Option<Value>,
    ) {
        let of = self.module.number(texels.number, texels.width);
        let vector = self.module.vector(of, count);
        let texel = match residency {
            None => self.step(opcode, vector, operands),
            Some(residency) => {
                self.module.need(capability::SPARSE_RESIDENCY);
                let word = self.module.word();
                let pair = self.module.pair(word, vector);
                let both = self.step(opcode + SPARSE_AFTER, pair, operands);
                let code = self.extract(word, both, &[0]);
                let truth = self.module.truth();
                let is_there = self.step(code::IMAGE_SPARSE_TEXELS_RESIDENT, truth, &[code]);
                let [one, zero] = [1, 0].map(|number| self.module.word_constant(number));
                let number = self.step(code::SELECT, word, &[is_there, one, zero]);
                self.set_word(residency, number);
                self.extract(vector, both, &[1])
            }
        };
        self.give_texel(values, texel, count, texels);
    }

    fn fetch(
        &mut self,
        sample: &Sample,
        found: Found,
        texels: Texels,
        values: &[Value],
        residency: Option<Value>,
    ) -> Option<()> {
        let image = self.load(found);
        let word = self.module.word();
        let coordinates: Vec<Id> = sample
            .coordinates
            .as_slice()
            .iter()
            .map(|&place| self.bits(place))
            .collect();
        let place = self.compose(word, &coordinates);
        let mut extras = Extras::default();
        let has_levels = sample.shape.dimension != Dimension::Buffer && !sample.shape.multisampled;
        if has_levels {
            let level = match sample.level {
                Level::Explicit(level) => self.bits(level),
                _ => self.module.word_constant(0),
            };
            extras.add(extra::LEVEL, &[level]);
        }
        self.offset(sample, &mut extras);
        if sample.shape.multisampled {
            let sample = match sample.sample {
                Some(sample) => self.bits(sample),
                None => self.module.word_constant(0),
            };
            extras.add(extra::SAMPLE, &[sample]);
        }
        let operands = extras.after(&[image, place]);
        self.read_with(code::IMAGE_FETCH, &operands, 4, texels, values, residency);
        Some(())
    }

    fn query_level(&mut self, sampled: Id, place: Id, values: &[Value]) {
        let single = self.module.single();
        let pair = self.module.vector(single, 2);
        let levels = match self.has_neighbours() {
            true => {
                self.module.need(capability::IMAGE_QUERY);
                self.step(code::IMAGE_QUERY_LOD, pair, &[sampled, place])
            }
            false => self.module.zero(pair),
        };
        for (which, &value) in (0..2).zip(values) {
            let level = self.extract(single, levels, &[which]);
            self.set_single(value, level);
        }
    }

    fn texel_place(&mut self, access: &ImageAccess) -> Id {
        let word = self.module.word();
        let coordinates: Vec<Id> = access
            .coordinates
            .as_slice()
            .iter()
            .map(|&place| self.bits(place))
            .collect();
        self.compose(word, &coordinates)
    }

    fn texel_extras(&mut self, access: &ImageAccess, is_write: bool) -> Extras {
        let mut extras = Extras::default();
        if access.shape.multisampled {
            let sample = match access.sample {
                Some(sample) => self.bits(sample),
                None => self.module.word_constant(0),
            };
            extras.add(extra::SAMPLE, &[sample]);
        }
        if access.access.coherent {
            let bit = match is_write {
                true => extra::MAKE_AVAILABLE,
                false => extra::MAKE_VISIBLE,
            };
            let far = self.module.word_constant(scope::QUEUE_FAMILY);
            extras.add(bit, &[far]);
        }
        extras.add(extra::NON_PRIVATE, &[]);
        if access.access.volatile {
            extras.add(extra::VOLATILE, &[]);
        }
        extras
    }

    fn storage_texels(number: Number, width: Width, is_named: bool) -> Texels {
        Texels {
            number,
            width,
            is_storage: true,
            format: match is_named || width == Width::W64 {
                true => named_format(number, width),
                false => format::UNSAID,
            },
        }
    }

    fn read_texel(&mut self, access: &ImageAccess, results: Results) -> Option<()> {
        let width = self.texel_width(results, access.number);
        let texels = Self::storage_texels(access.number, width, false);
        if texels.format == format::UNSAID {
            self.module
                .need(capability::STORAGE_IMAGE_READ_WITHOUT_FORMAT);
        }
        let found = self.find_image(access.image, access.shape, texels)?;
        let image = self.load(found);
        let place = self.texel_place(access);
        let operands = self.texel_extras(access, false).after(&[image, place]);
        let values: Vec<Value> = results.iter().collect();
        self.read_with(code::IMAGE_READ, &operands, 4, texels, &values, None);
        Some(())
    }

    fn write_texel(&mut self, access: &ImageAccess, values: &[Value]) -> Option<()> {
        let is_wide = values
            .first()
            .is_some_and(|&first| self.width(first) == Width::W64);
        let width = match is_wide && access.number != Number::Float {
            true => Width::W64,
            false => Width::W32,
        };
        let texels = Self::storage_texels(access.number, width, false);
        if texels.format == format::UNSAID {
            self.module
                .need(capability::STORAGE_IMAGE_WRITE_WITHOUT_FORMAT);
        }
        let found = self.find_image(access.image, access.shape, texels)?;
        let image = self.load(found);
        let place = self.texel_place(access);
        let of = self.module.number(access.number, width);
        let mut parts: Vec<Id> = values
            .iter()
            .map(|&value| self.component(value, texels))
            .collect();
        let zero = self.module.zero(of);
        parts.resize(4, zero);
        let texel = self.compose(of, &parts);
        let operands = self
            .texel_extras(access, true)
            .after(&[image, place, texel]);
        self.act(code::IMAGE_WRITE, &operands);
        Some(())
    }

    /// `value` as a component of a texel.
    fn component(&mut self, value: Value, texels: Texels) -> Id {
        match (texels.number, texels.width) {
            (Number::Float, _) => self.single(value),
            (Number::Signed, width) => {
                let bits = match width {
                    Width::W64 => self.bits(value),
                    _ => self.signed_word(value),
                };
                let of = self.module.integer(width, true);
                self.step(code::BITCAST, of, &[bits])
            }
            (Number::Unsigned, Width::W64) => self.bits(value),
            (Number::Unsigned, _) => self.word(value),
        }
    }

    fn atomic_texel(
        &mut self,
        access: &ImageAccess,
        operation: AtomicOperation,
        value: Value,
        compare: Option<Value>,
        results: Results,
    ) -> Option<()> {
        let width = self.width(value);
        let number = match is_float(operation) {
            true => Number::Float,
            false => Number::Unsigned,
        };
        let texels = Self::storage_texels(number, width, true);
        let found = self.find_image(access.image, access.shape, texels)?;
        let place = self.texel_place(access);
        let sample = match access.sample {
            Some(sample) if access.shape.multisampled => self.bits(sample),
            _ => self.module.word_constant(0),
        };
        let of = self.module.number(number, width);
        let to = self.module.pointer(class::IMAGE, of);
        let operands = [found.pointer, place, sample];
        let pointer = self.step(code::IMAGE_TEXEL_POINTER, to, &operands);
        self.mark_divergent(pointer, found.is_divergent);
        self.atomic(
            pointer,
            scope::QUEUE_FAMILY,
            operation,
            value,
            compare,
            results,
        );
        Some(())
    }

    fn query(
        &mut self,
        image: Resource,
        shape: ImageShape,
        query: ImageQuery,
        level: Option<Value>,
        results: Results,
    ) -> Option<()> {
        let Resource::Table { class: kind, .. } = image else {
            return None;
        };
        let is_storage = kind == BindingClass::Storage;
        let texels = Texels {
            number: Number::Float,
            width: Width::W32,
            is_storage,
            format: format::UNSAID,
        };
        self.module.need(capability::IMAGE_QUERY);
        let found = self.find_image(image, shape, texels)?;
        let image = self.load(found);
        let word = self.module.word();
        let has_levels = !is_storage && shape.dimension != Dimension::Buffer && !shape.multisampled;
        let (id, count) = match query {
            ImageQuery::Size => {
                let across = match shape.dimension {
                    Dimension::One | Dimension::Buffer => 1,
                    Dimension::Two | Dimension::Cube => 2,
                    Dimension::Three => 3,
                };
                let count = across + usize::from(shape.arrayed);
                let of = self.module.vector(word, count);
                let id = match has_levels {
                    true => {
                        let level = match level {
                            Some(level) => self.bits(level),
                            None => self.module.word_constant(0),
                        };
                        self.step(code::IMAGE_QUERY_SIZE_LOD, of, &[image, level])
                    }
                    false => self.step(code::IMAGE_QUERY_SIZE, of, &[image]),
                };
                (id, count)
            }
            ImageQuery::Levels if has_levels => {
                (self.step(code::IMAGE_QUERY_LEVELS, word, &[image]), 1)
            }
            ImageQuery::Samples if shape.multisampled => {
                (self.step(code::IMAGE_QUERY_SAMPLES, word, &[image]), 1)
            }
            ImageQuery::Levels | ImageQuery::Samples => (self.module.word_constant(1), 1),
        };
        let texels = Texels {
            number: Number::Unsigned,
            ..texels
        };
        let values: Vec<Value> = results.iter().collect();
        self.give_texel(&values, id, count, texels);
        Some(())
    }
}
