//! Textures and images: the texture unit's questions, and reads, writes and atomic operations
//! on single texels.

use super::Generation;
use super::instruction::{
    AdrenoInstruction, Compared, Condition, Look, Opcode, Operand, Rounding, Texel, Texture, Two,
    Type,
};
use super::memory::{change_of, changed_type};
use super::select::{Selector, words_of};
use crate::ir::{
    AtomicOperation, BindingClass, Dimension, ImageAccess, ImageQuery, ImageShape, Level, Number,
    Resource, Results, Sample, SampleKind, Stage, Value, Width,
};
use alloc::vec::Vec;

const ALL_COMPONENTS: u8 = 0xF;
const COMPONENTS: usize = 4;

const fn type_of(number: Number) -> Type {
    match number {
        Number::Float => Type::F32,
        Number::Signed => Type::S32,
        Number::Unsigned => Type::U32,
    }
}

/// Whether lanes may ask for different ones of `resource`.
const fn is_divergent(resource: &Resource) -> bool {
    matches!(
        resource,
        Resource::Table {
            divergent: true,
            ..
        }
    )
}

/// Whether `sample` compares the places of a quad's pixels.
pub(super) const fn looks_across(sample: &Sample) -> bool {
    matches!(sample.kind, SampleKind::QueryLevel)
        || matches!(sample.kind, SampleKind::Filter)
            && matches!(sample.level, Level::Implicit | Level::Bias(_))
}

/// The words of the texture unit's two operands.
#[derive(Default)]
struct Asked {
    first: Vec<Operand>,
    second: Vec<Operand>,
}

impl Selector<'_> {
    /// Asks the texture unit and gives the components in `texture`'s mask at their own places.
    fn ask_texture(
        &mut self,
        texture: Texture,
        asked: &Asked,
        (image, sampler): (&Resource, Option<&Resource>),
    ) -> Vec<Operand> {
        let image = self.descriptor_word(image, 0);
        let sampler = match sampler {
            Some(sampler) => self.descriptor_word(sampler, 0),
            None => Operand::ZERO,
        };
        let register_of = |selector: &mut Self, words: &[Operand]| match words {
            [] => Operand::of(selector.join(&[Operand::ZERO])),
            _ => Operand::of(selector.in_vector(words)),
        };
        let first = register_of(self, &asked.first);
        let second = match &asked.second[..] {
            [] => first,
            words => register_of(self, words),
        };
        let table = Operand::of(self.in_vector(&[image, sampler]));
        let count = u8::BITS - texture.mask.leading_zeros();
        let result = self.register(count as u8);
        let operands = [first, second, table];
        self.push(AdrenoInstruction::new(
            Opcode::Sample(texture),
            Some(result),
            &operands,
        ));
        Self::all_words(result)
    }

    fn look_of(&mut self, sample: &Sample) -> (Look, Option<Operand>) {
        let has_changes = self.shader.stage != Stage::Vertex;
        let is_base = |selector: &Self, level: Value| selector.known[level.index()] == Some(0);
        match (sample.kind, sample.level) {
            (SampleKind::Fetch, _) if sample.sample.is_some() => (Look::FetchSample, None),
            (SampleKind::Fetch, Level::Explicit(level)) if !is_base(self, level) => {
                (Look::FetchLevel, Some(self.read(level)))
            }
            (SampleKind::Fetch, _) => (Look::Fetch, None),
            (SampleKind::Gather(component), level) => {
                let is_first = match level {
                    Level::Implicit | Level::Base => true,
                    Level::Explicit(level) => is_base(self, level),
                    _ => false,
                };
                if !is_first {
                    self.unsupported("gathering from another level than the first");
                }
                (Look::Gather(component), None)
            }
            (SampleKind::QueryLevel, _) => (Look::LevelQuery, None),
            (SampleKind::Filter, Level::Gradient(..)) => (Look::Changing, None),
            (SampleKind::Filter, Level::Implicit) if has_changes => (Look::Filter, None),
            (SampleKind::Filter, Level::Bias(bias)) if has_changes => {
                (Look::Bias, Some(self.read(bias)))
            }
            (SampleKind::Filter, Level::Explicit(level)) => (Look::Level, Some(self.read(level))),
            (SampleKind::Filter, _) => (Look::Level, Some(Operand::ZERO)),
        }
    }

    /// The texture unit's words for `sample`, its places first.
    fn asked(&mut self, sample: &Sample, look: Look, level: Option<Operand>) -> Asked {
        const MIDDLE: Operand = Operand::word(0x3F00_0000);
        const LEAST_CHANGES: usize = 2;
        let given = sample.coordinates.as_slice();
        let axes = match sample.shape.dimension {
            Dimension::Cube => 3,
            _ => sample.shape.offsets(),
        };
        let (place, layer) = given.split_at(axes.min(given.len()));
        let mut first: Vec<Operand> = place.iter().map(|&value| self.read(value)).collect();
        if matches!(sample.shape.dimension, Dimension::One | Dimension::Buffer) {
            first.push(match sample.kind {
                SampleKind::Fetch => Operand::ZERO,
                _ => MIDDLE,
            });
        }
        let mut second = Vec::new();
        if look != Look::LevelQuery {
            if let Some(compare) = sample.compare {
                first.push(self.read(compare));
            }
            if sample.shape.arrayed {
                let layer = layer.first().map(|&layer| self.read(layer));
                first.push(layer.unwrap_or(Operand::ZERO));
            }
            if let Some(number) = sample.sample {
                first.push(self.read(number));
            }
        }
        if look == Look::Changing
            && let Level::Gradient(across, down) = sample.level
        {
            first.resize(first.len().max(COMPONENTS), Operand::ZERO);
            for changes in [across, down] {
                let changes = changes.as_slice();
                first.extend(changes.iter().map(|&value| self.read(value)));
                let missing = LEAST_CHANGES.saturating_sub(changes.len());
                first.extend(core::iter::repeat_n(Operand::ZERO, missing));
            }
        }
        if self.is_moved(sample) {
            let offset = sample.offset.as_slice();
            second.extend(offset.iter().map(|&value| self.read(value)));
            if offset.len() == 1 {
                second.push(Operand::ZERO);
            }
        }
        second.extend(level);
        if let Some(least) = sample.least_level {
            second.push(self.read(least));
        }
        Asked { first, second }
    }

    fn is_moved(&self, sample: &Sample) -> bool {
        let mut offset = sample.offset.as_slice().iter();
        offset.any(|value| self.known[value.index()] != Some(0))
    }

    pub(super) fn sample(&mut self, results: Results, sample: &Sample) {
        const LEVEL_MASK: u8 = 0x3;
        let given = results.count - u32::from(sample.residency);
        let used = (0..given)
            .filter_map(|index| Some((index, results.get(index)?)))
            .filter(|(_, value)| self.uses[value.index()] > 0)
            .fold(0u8, |mask, (index, _)| mask | 1 << index);
        let (look, level) = self.look_of(sample);
        let asked = self.asked(sample, look, level);
        let is_query = look == Look::LevelQuery;
        let texture = Texture {
            look,
            gives: Some(match is_query {
                true => Type::S32,
                false => type_of(sample.number),
            }),
            mask: match (is_query, used) {
                (true, _) => LEVEL_MASK,
                (false, 0) => 1,
                (false, used) => used,
            },
            is_deep: matches!(sample.shape.dimension, Dimension::Three | Dimension::Cube),
            is_layered: sample.shape.arrayed && !is_query,
            is_compared: sample.compare.is_some() && !is_query,
            has_offset: self.is_moved(sample),
            has_least_level: sample.least_level.is_some(),
            is_divergent: is_divergent(&sample.image)
                || sample.sampler.as_ref().is_some_and(is_divergent),
        };
        let from = (&sample.image, sample.sampler.as_ref());
        let words = self.ask_texture(texture, &asked, from);
        if is_query {
            self.keep_levels(results, &words);
            return;
        }
        for (value, &word) in results.iter().take(given as usize).zip(&words) {
            if self.uses[value.index()] > 0 {
                self.keep_one(value, word);
            }
        }
        if sample.residency
            && let Some(value) = results.get(given)
            && self.uses[value.index()] > 0
        {
            let asks_there = Texture {
                gives: None,
                mask: 1,
                ..texture
            };
            let is_there = self.ask_texture(asks_there, &asked, from)[0];
            let is_there = self.compare(
                Compared::Unsigned,
                Condition::NotEqual,
                is_there,
                Operand::ZERO,
            );
            self.keep_one(value, is_there);
        }
    }

    /// The level that is looked at and the one the changes ask for, out of what the texture
    /// unit says of both in parts of 256.
    fn keep_levels(&mut self, results: Results, words: &[Operand]) {
        const PART: f32 = 1.0 / 256.0;
        for (value, &parts) in results.iter().zip(words) {
            let opcode = Opcode::Convert {
                from: Type::S32,
                to: Type::F32,
                rounding: Rounding::Nearest,
            };
            let parts = self.compute(opcode, &[parts]);
            let level = self.two(Two::FMul, parts, Operand::word(PART.to_bits()));
            self.keep_one(value, level);
        }
    }

    pub(super) fn query_image(
        &mut self,
        results: Results,
        image: &Resource,
        shape: ImageShape,
        query: ImageQuery,
        level: Option<Value>,
    ) {
        const LEVELS_AT: usize = 2;
        const SAMPLES_AT: usize = 3;
        const LAYERS_AT: usize = 3;
        let is_storage = matches!(
            image,
            Resource::Table {
                class: BindingClass::Storage,
                ..
            }
        );
        let is_buffer = shape.dimension == Dimension::Buffer;
        let axes = match shape.dimension {
            Dimension::Cube => 2,
            _ => shape.offsets(),
        };
        if is_storage && query == ImageQuery::Size {
            let texel = Texel {
                kind: Type::U32,
                axes: (axes + usize::from(shape.arrayed)) as u8,
                components: 1,
                is_divergent: is_divergent(image),
            };
            let place = self.descriptor_word(image, 0);
            let place = Operand::of(self.in_vector(&[place]));
            let size = self.register(3);
            let opcode = Opcode::ImageSize(texel);
            self.push(AdrenoInstruction::new(opcode, Some(size), &[place]));
            let mut words = Self::all_words(size);
            if shape.dimension == Dimension::Cube && shape.arrayed {
                words[axes] = self.cubes_of(words[axes]);
            }
            self.keep_words(results, &words);
            return;
        }
        let look = match query {
            ImageQuery::Size if is_buffer => Look::BufferSizeQuery,
            ImageQuery::Size => Look::SizeQuery,
            ImageQuery::Levels | ImageQuery::Samples => Look::InfoQuery,
        };
        let texture = Texture {
            look,
            gives: Some(Type::U32),
            mask: ALL_COMPONENTS,
            is_deep: axes == 3,
            is_layered: shape.arrayed,
            is_compared: false,
            has_offset: false,
            has_least_level: false,
            is_divergent: is_divergent(image),
        };
        let level = level.map_or(Operand::ZERO, |level| self.read(level));
        let asked = Asked {
            first: alloc::vec![level],
            second: Vec::new(),
        };
        let words = self.ask_texture(texture, &asked, (image, None));
        let words = match query {
            ImageQuery::Levels => alloc::vec![words[LEVELS_AT]],
            ImageQuery::Samples => alloc::vec![words[SAMPLES_AT]],
            ImageQuery::Size => {
                let mut size = words[..axes].to_vec();
                if shape.arrayed {
                    size.push(words[LAYERS_AT]);
                }
                size
            }
        };
        self.keep_words(results, &words);
    }

    /// How many cubes so many layers are.
    fn cubes_of(&mut self, layers: Operand) -> Operand {
        const FACES_INVERSE: u32 = 0x2AAB;
        const DOWN: Operand = Operand::word(16);
        let product = self.multiplied(layers, Operand::word(FACES_INVERSE));
        self.two(Two::ShiftRight, product, DOWN)
    }

    /// How `access` reaches its texel, and the words that say which.
    fn texel_of(
        &mut self,
        access: &ImageAccess,
        kind: Type,
        components: usize,
    ) -> (Texel, [Operand; 2]) {
        if access.shape.multisampled || access.sample.is_some() {
            self.unsupported("writing to images with several samples");
        }
        let place = access.coordinates.as_slice();
        let words: Vec<Operand> = place.iter().map(|&axis| self.read(axis)).collect();
        let image = self.descriptor_word(&access.image, 0);
        let texel = Texel {
            kind,
            axes: words.len() as u8,
            components: components as u8,
            is_divergent: is_divergent(&access.image),
        };
        let image = Operand::of(self.in_vector(&[image]));
        (texel, [image, Operand::of(self.in_vector(&words))])
    }

    pub(super) fn read_image(&mut self, results: Results, access: &ImageAccess) {
        let count = (results.count as usize).clamp(1, COMPONENTS);
        let (texel, operands) = self.texel_of(access, type_of(access.number), count);
        let result = self.register(count as u8);
        let opcode = Opcode::ReadTexel(texel);
        self.push(AdrenoInstruction::new(opcode, Some(result), &operands));
        self.keep_words(results, &Self::all_words(result));
    }

    pub(super) fn write_image(&mut self, access: &ImageAccess, values: &[Value]) {
        let mut words: Vec<Operand> = values.iter().map(|&value| self.read(value)).collect();
        words.resize(COMPONENTS, Operand::ZERO);
        let (texel, [image, place]) = self.texel_of(access, type_of(access.number), COMPONENTS);
        let data = Operand::of(self.in_vector(&words));
        let opcode = Opcode::WriteTexel(texel);
        self.push(AdrenoInstruction::new(opcode, None, &[image, place, data]));
    }

    pub(super) fn atomic_image(
        &mut self,
        result: Option<Value>,
        access: &ImageAccess,
        operation: AtomicOperation,
        (value, compare): (Value, Option<Value>),
    ) {
        let width = self.width(value);
        match operation {
            AtomicOperation::Load => {
                if let Some(first) = result {
                    self.read_image(Results { first, count: 1 }, access);
                }
                return;
            }
            AtomicOperation::Store => {
                self.write_image(access, &[value]);
                return;
            }
            _ => {}
        }
        let Some((change, is_signed)) = change_of(operation) else {
            self.unsupported("an atomic operation on floats in an image");
            return;
        };
        let words = usize::from(words_of(width));
        if width == Width::W64 && self.generation < Generation::Adreno7Late {
            self.unsupported("an atomic operation on 64 bits of an image");
        }
        let kind = changed_type(width, is_signed);
        let (texel, [image, place]) = self.texel_of(access, kind, 1);
        let mut data = alloc::vec![Operand::ZERO; words];
        data.extend(self.words(value));
        if let Some(compare) = compare {
            data.extend(self.words(compare));
        }
        let data = self.join(&data);
        let opcode = Opcode::ChangeTexel(change, texel);
        let operands = [image, place, Operand::of(data)];
        self.push(AdrenoInstruction::new(opcode, None, &operands));
        if let Some(result) = result {
            let old = self.join(&Self::all_words(data.part(0, words as u8)));
            self.keep(result, old);
        }
    }
}
