//! Textures and images: the texture unit's questions, and reads, writes and atomic operations
//! on single texels.

use super::UserData;
use super::instruction::{
    AppleInstruction, Conversion, Function, Level as Looked, Look, MemoryFormat, Opcode, Operand,
    Part, Question, Relation, Shape, Sum, Texture, fence, table,
};
use super::memory::indexed;
use super::select::Selector;
use crate::ir::{
    AtomicOperation, Dimension, ImageAccess, ImageQuery, ImageShape, Level, Resource, Results,
    Sample, SampleKind, Stage, Value, Width,
};
use alloc::vec::Vec;

const COMPONENTS: usize = 4;
const ONE: Operand = Operand::word(1);
/// A place that is outside of every image.
const OUTSIDE: Operand = Operand::word(u32::MAX);
/// Where the words of an image's entry in a table are.
const SIZE_AT: u32 = 4;
const LEVELS_AT: u32 = 8;
const LAYERS_AT: u32 = 12;
/// Where in an image's place in the heap it is described for writing, and its texels' address.
const WRITTEN_AT: u32 = 24;
const TEXELS_AT: u32 = 48;

/// The shape an image is described with: a second axis for those with one.
const fn shape_of(shape: ImageShape) -> Shape {
    match (shape.dimension, shape.multisampled, shape.arrayed) {
        (Dimension::Three, ..) => Shape::Three,
        (Dimension::Cube, _, false) => Shape::Cube,
        (Dimension::Cube, _, true) => Shape::CubeLayered,
        (_, true, false) => Shape::TwoSampled,
        (_, true, true) => Shape::TwoSampledLayered,
        (_, false, false) => Shape::Two,
        (_, false, true) => Shape::TwoLayered,
    }
}

const fn is_line(shape: ImageShape) -> bool {
    matches!(shape.dimension, Dimension::One)
}

impl Selector<'_> {
    /// The four words at `place` in the heap.
    fn load_from_heap(&mut self, place: Operand) -> Vec<Operand> {
        const TO_WORDS: Operand = Operand::word(2);
        let heap = self.heap();
        let index = self.field(place, TO_WORDS, 0);
        let result = self.register(4);
        let opcode = Opcode::Load(MemoryFormat::Whole32, 0);
        self.push(AppleInstruction::new(opcode, Some(result), &[heap, index]));
        Self::all_words(result)
    }

    fn heap(&mut self) -> Operand {
        self.user_address(|is_high| UserData::Heap { is_high })
    }

    /// An image's place in the heap, `more` bytes further.
    fn place_in_heap(&mut self, image: &Resource, more: u32) -> Operand {
        let place = self.descriptor_word(image, 0);
        let place = match more {
            0 => place,
            _ => self.add(place, Operand::word(more)),
        };
        self.in_register(place)
    }

    /// The least of two whole numbers without signs.
    fn least(&mut self, a: Operand, b: Operand) -> Operand {
        self.compute(Opcode::Choose(Relation::Below), &[a, b, a, b])
    }

    /// Asks the texture unit for `count` words.
    fn ask_texture(
        &mut self,
        texture: Texture,
        image: &Resource,
        words: [&[Operand]; 3],
        sampler: Operand,
        count: u8,
    ) -> Vec<Operand> {
        let [place, level, more] = words;
        let place = Operand::of(self.in_vector(place));
        let level = match *level {
            [] => Operand::ZERO,
            [one] => self.in_register(one),
            _ => Operand::of(self.in_vector(level)),
        };
        let heap = self.heap();
        let index = self.place_in_heap(image, 0);
        let mut operands = alloc::vec![place, level, heap, index, sampler];
        if !more.is_empty() {
            operands.push(Operand::of(self.in_vector(more)));
        }
        let result = self.register(count);
        let opcode = Opcode::Sample(texture);
        self.push(AppleInstruction::new(opcode, Some(result), &operands));
        Self::all_words(result)
    }

    /// A float as the half next to it, in the lower half of a word.
    fn half(&mut self, value: Value) -> Operand {
        let word = self.plain_float(value);
        let result = self.register(1);
        let opcode = Opcode::Sum(Sum::Add);
        let operands = [word, Operand::MINUS_ZERO];
        self.emit(AppleInstruction::new(opcode, Some(result), &operands).halved());
        Operand::of(result).part(Part::Low)
    }

    /// Two halves in one word.
    fn both_halves(&mut self, low: Operand, high: Operand) -> Operand {
        const HALF: Operand = Operand::word(16);
        let low = self.logic(table::FIRST, low.part(Part::Low), Operand::ZERO);
        let high = self.moved_up(high.part(Part::Whole), HALF);
        self.logic(table::OR, low, high)
    }

    /// Which level a filter looks at, and the words that say more of it.
    fn level_of(&mut self, sample: &Sample) -> (Looked, Vec<Operand>) {
        let has_changes = self.shader.stage != Stage::Vertex;
        let is_zero = |selector: &Self, level: Value| selector.known[level.index()] == Some(0);
        match (sample.level, sample.least_level) {
            (Level::Implicit, None) if has_changes => (Looked::Computed, Vec::new()),
            (Level::Implicit, Some(least)) if has_changes => {
                let least = self.half(least);
                let word = self.both_halves(Operand::ZERO, least);
                (Looked::BiasedFromLeast, alloc::vec![word])
            }
            (Level::Bias(bias), None) if has_changes => {
                (Looked::Biased, alloc::vec![self.half(bias)])
            }
            (Level::Bias(bias), Some(least)) if has_changes => {
                let [bias, least] = [bias, least].map(|value| self.half(value));
                let word = self.both_halves(bias, least);
                (Looked::BiasedFromLeast, alloc::vec![word])
            }
            (Level::Gradient(across, down), least) => {
                let mut words = Vec::new();
                for (&across, &down) in across.as_slice().iter().zip(down.as_slice()) {
                    words.extend([across, down].map(|value| self.read(value)));
                }
                if is_line(sample.shape) {
                    words.extend([Operand::ZERO; 2]);
                }
                let looked = match least {
                    Some(least) => {
                        let least = self.half(least);
                        words.push(least.part(Part::Whole));
                        Looked::ByChangesFromLeast
                    }
                    None => Looked::ByChanges,
                };
                (looked, words)
            }
            (Level::Explicit(level) | Level::Bias(level), _) if !is_zero(self, level) => {
                (Looked::Given, alloc::vec![self.half(level)])
            }
            _ => {
                let zero = self.in_register(Operand::ZERO);
                (Looked::Given, alloc::vec![zero.part(Part::Low)])
            }
        }
    }

    /// The offsets of a place, four bits each.
    fn offset_word(&mut self, sample: &Sample) -> Option<Operand> {
        const BITS: u32 = 4;
        const NIBBLE: u32 = 0xF;
        let mut known = 0;
        let mut left = Vec::new();
        for (at, &offset) in (0..).step_by(BITS as usize).zip(sample.offset.as_slice()) {
            match self.known[offset.index()] {
                Some(bits) => known |= (bits as u32 & NIBBLE) << at,
                None => left.push((at, offset)),
            }
        }
        if known == 0 && left.is_empty() {
            return None;
        }
        let mut word = Operand::word(known);
        for (at, offset) in left {
            let offset = self.read(offset);
            let nibble = self.logic(table::AND, offset, Operand::word(NIBBLE));
            let up = match at {
                0 => nibble,
                _ => self.moved_up(nibble, Operand::word(at)),
            };
            word = self.logic(table::OR, word, up);
        }
        Some(word)
    }

    /// The last layer, or the last cube, of an image.
    fn last_layer(&mut self, image: &Resource) -> Operand {
        self.descriptor_word(image, LAYERS_AT)
    }

    /// The words of the place a filter or a gather is asked for.
    fn place_of_sample(&mut self, sample: &Sample, has_layer: bool) -> Vec<Operand> {
        const MIDDLE: Operand = Operand::float(0.5);
        let given: Vec<Operand> = sample
            .coordinates
            .as_slice()
            .iter()
            .map(|&value| self.read(value))
            .collect();
        let axes = match sample.shape.dimension {
            Dimension::Cube => 3,
            _ => sample.shape.offsets(),
        };
        let (place, layer) = given.split_at(axes.min(given.len()));
        let mut words = place.to_vec();
        if is_line(sample.shape) {
            words.push(MIDDLE);
        }
        if has_layer && sample.shape.arrayed {
            let layer = layer.first().copied().unwrap_or(Operand::ZERO);
            let nearest = self.function(Function::RoundEven, layer);
            let whole = self.compute(Opcode::Convert(Conversion::ToUnsigned), &[nearest]);
            let last = self.last_layer(&sample.image);
            words.push(self.least(whole, last));
        }
        words
    }

    /// Whether `word` is above `last`, where that can be.
    fn is_past(&mut self, word: Operand, last: Operand, before: Option<Operand>) -> Operand {
        let own = self.answer(Question::is(Relation::Above), [word, last]);
        match before {
            Some(before) => self.logic(table::OR, before, own),
            None => own,
        }
    }

    /// The words of a single texel's place: the axes, then the sample and the layer in a half
    /// each. What names a layer or a level that isn't there is outside altogether.
    fn place_of_texel(
        &mut self,
        image: &Resource,
        shape: ImageShape,
        place: &[Value],
        (sample, level): (Option<Value>, Option<Value>),
    ) -> Vec<Operand> {
        const HALF: Operand = Operand::word(16);
        let given: Vec<Operand> = place.iter().map(|&value| self.read(value)).collect();
        if shape.dimension == Dimension::Buffer {
            return self.place_of_element(image, given[0]);
        }
        let axes = shape.offsets().min(given.len());
        let mut words = given[..axes].to_vec();
        if is_line(shape) {
            words.push(Operand::ZERO);
        }
        let mut is_outside = None;
        let layer = given.get(axes).copied().filter(|_| shape.arrayed);
        if let Some(layer) = layer {
            let last = self.last_layer(image);
            is_outside = Some(self.is_past(layer, last, is_outside));
        }
        if let Some(level) = level {
            let level = self.read(level);
            let last = self.descriptor_word(image, LEVELS_AT);
            let last = self.filled(last, Width::W8, false);
            is_outside = Some(self.is_past(level, last, is_outside));
        }
        if let Some(is_outside) = is_outside {
            let is_inside = Question::is(Relation::Equal);
            words[0] = self.choose(is_inside, [is_outside, Operand::ZERO], [words[0], OUTSIDE]);
        }
        let sample = sample.map(|sample| self.read(sample));
        match (sample, layer) {
            (Some(sample), Some(layer)) => {
                let layer = self.moved_up(layer, HALF);
                words.push(self.logic(table::OR, sample, layer));
            }
            (one, other) => words.extend(one.or(other)),
        }
        words
    }

    /// Where a buffer's element is in the image of 1024 across that stands for it.
    fn place_of_element(&mut self, image: &Resource, index: Operand) -> Vec<Operand> {
        const WIDTH_BITS: u32 = 10;
        let last = self.descriptor_word(image, SIZE_AT);
        let is_past = Question::is(Relation::Above);
        let across = self.logic(table::AND, index, Operand::word((1 << WIDTH_BITS) - 1));
        let across = self.choose(is_past, [index, last], [OUTSIDE, across]);
        let down = self.field(index, Operand::word(WIDTH_BITS), 0);
        alloc::vec![across, down]
    }

    pub(super) fn sample(&mut self, results: Results, sample: &Sample) {
        let given = results.count - u32::from(sample.residency);
        let used = (0..given)
            .filter_map(|index| Some((index, results.get(index)?)))
            .filter(|(_, value)| self.uses[value.index()] > 0)
            .map(|(index, _)| index + 1)
            .max();
        let count = used.unwrap_or(1) as u8;
        if sample.residency
            && let Some(value) = results.get(given)
        {
            self.keep_one(value, ONE);
        }
        let answer = match sample.kind {
            SampleKind::Fetch => {
                let level = match sample.level {
                    Level::Explicit(level) if self.known[level.index()] != Some(0) => Some(level),
                    _ => None,
                };
                let place = sample.coordinates.as_slice();
                let at = (sample.sample, level);
                self.fetch(&sample.image, sample.shape, (place, at), sample, count)
            }
            _ => self.filtered(sample, count),
        };
        for (value, &word) in results.iter().take(given as usize).zip(&answer) {
            self.keep_one(value, word);
        }
    }

    /// Reads a single texel of a texture.
    fn fetch(
        &mut self,
        image: &Resource,
        shape: ImageShape,
        (place, at): (&[Value], (Option<Value>, Option<Value>)),
        sample: &Sample,
        count: u8,
    ) -> Vec<Operand> {
        let words = self.place_of_texel(image, shape, place, at);
        let (looked, level) = match at.1 {
            Some(level) => {
                let level = self.read(level);
                let level = self.in_register(level).part(Part::Low);
                (Looked::Given, alloc::vec![level])
            }
            None => (Looked::Computed, Vec::new()),
        };
        let offset = self.offset_word(sample);
        let texture = Texture {
            look: Look::Fetch { is_image: false },
            shape: shape_of(shape),
            level: looked,
            is_compared: false,
            has_offset: offset.is_some(),
        };
        let offset: Vec<Operand> = offset.into_iter().collect();
        let words = [&words[..], &level, &offset];
        self.ask_texture(texture, image, words, Operand::ZERO, count)
    }

    /// Asks a sampler: for a filter, a gather or a level.
    fn filtered(&mut self, sample: &Sample, count: u8) -> Vec<Operand> {
        let is_query = sample.kind == SampleKind::QueryLevel;
        let (look, looked, level) = match sample.kind {
            SampleKind::Gather(component) => {
                let is_first = match sample.level {
                    Level::Implicit | Level::Base => true,
                    Level::Explicit(level) => self.known[level.index()] == Some(0),
                    _ => false,
                };
                if !is_first {
                    self.unsupported("gathering from another level than the first");
                }
                (Look::Gather(component), Looked::Computed, Vec::new())
            }
            SampleKind::QueryLevel => (Look::LevelQuery, Looked::Computed, Vec::new()),
            _ => {
                let (looked, words) = self.level_of(sample);
                (Look::Filter, looked, words)
            }
        };
        let place = self.place_of_sample(sample, !is_query);
        let offset = self.offset_word(sample).filter(|_| !is_query);
        let compare = sample.compare.filter(|_| !is_query);
        let mut more: Vec<Operand> = Vec::new();
        if let Some(compare) = compare {
            more.push(self.read(compare));
        }
        more.extend(offset);
        let shape = match is_query {
            true => shape_of(ImageShape {
                arrayed: false,
                ..sample.shape
            }),
            false => shape_of(sample.shape),
        };
        let texture = Texture {
            look,
            shape,
            level: looked,
            is_compared: compare.is_some(),
            has_offset: offset.is_some(),
        };
        let sampler = match &sample.sampler {
            Some(sampler) => {
                let number = self.descriptor_word(sampler, 0);
                self.in_register(number).part(Part::Low)
            }
            None => Operand::ZERO,
        };
        let words = [&place[..], &level, &more];
        self.ask_texture(texture, &sample.image, words, sampler, count)
    }

    pub(super) fn query_image(
        &mut self,
        results: Results,
        image: &Resource,
        shape: ImageShape,
        query: ImageQuery,
        level: Option<Value>,
    ) {
        const HALF: Operand = Operand::word(16);
        const BYTE: u8 = 8;
        let more = |selector: &mut Self, word: Operand| selector.add(word, ONE);
        let words = match query {
            ImageQuery::Size if shape.dimension == Dimension::Buffer => {
                let last = self.descriptor_word(image, SIZE_AT);
                alloc::vec![more(self, last)]
            }
            ImageQuery::Size => {
                let size = self.descriptor_word(image, SIZE_AT);
                let axes = match shape.dimension {
                    Dimension::Cube => 2,
                    _ => shape.offsets(),
                };
                let across = self.filled(size, Width::W16, false);
                let mut words = alloc::vec![more(self, across)];
                if axes > 1 {
                    let down = self.field(size, HALF, 0);
                    words.push(more(self, down));
                }
                if axes > 2 || shape.arrayed {
                    let last = self.last_layer(image);
                    words.push(more(self, last));
                }
                if let Some(level) = level
                    && self.known[level.index()] != Some(0)
                {
                    let level = self.read(level);
                    for size in words.iter_mut().take(axes) {
                        let smaller = self.field(*size, level, 0);
                        let relation = Opcode::Choose(Relation::Above);
                        *size = self.compute(relation, &[smaller, ONE, smaller, ONE]);
                    }
                }
                words
            }
            ImageQuery::Levels => {
                let word = self.descriptor_word(image, LEVELS_AT);
                let last = self.filled(word, Width::W8, false);
                alloc::vec![more(self, last)]
            }
            ImageQuery::Samples => {
                let word = self.descriptor_word(image, LEVELS_AT);
                let order = self.field(word, Operand::word(BYTE.into()), BYTE);
                alloc::vec![self.moved_up(ONE, order)]
            }
        };
        self.keep_words(results, &words);
    }

    pub(super) fn read_image(&mut self, results: Results, access: &ImageAccess) {
        let count = (results.count as usize).clamp(1, COMPONENTS) as u8;
        let place = access.coordinates.as_slice();
        let at = (access.sample, None);
        let words = self.place_of_texel(&access.image, access.shape, place, at);
        let texture = Texture {
            look: Look::Fetch { is_image: true },
            shape: shape_of(access.shape),
            level: Looked::Computed,
            is_compared: false,
            has_offset: false,
        };
        let words = [&words[..], &[], &[]];
        let words = self.ask_texture(texture, &access.image, words, Operand::ZERO, count);
        self.keep_words(results, &words);
    }

    pub(super) fn write_image(&mut self, access: &ImageAccess, values: &[Value]) {
        if access.shape.multisampled || access.sample.is_some() {
            self.unsupported("writing to images with several samples");
        }
        let mut words: Vec<Operand> = values.iter().map(|&value| self.read(value)).collect();
        words.resize(COMPONENTS, Operand::ZERO);
        let place = access.coordinates.as_slice();
        let place = self.place_of_texel(&access.image, access.shape, place, (None, None));
        let data = Operand::of(self.in_vector(&words));
        let place = Operand::of(self.in_vector(&place));
        let heap = self.heap();
        let index = self.place_in_heap(&access.image, WRITTEN_AT);
        let opcode = Opcode::WriteTexel(shape_of(access.shape));
        let operands = [data, place, heap, index];
        self.push(AppleInstruction::new(opcode, None, &operands));
        if self.reads_texels() {
            self.fence(&fence::IMAGES);
        }
    }

    /// The number of the texel among all of the image, and where the first one is: those of a
    /// tile are in turn across and down.
    fn texel_number(&mut self, access: &ImageAccess) -> (crate::machine::Register, Operand) {
        const SIDE_BITS: u8 = 5;
        const ACROSS_AT: Operand = Operand::word(16);
        const DOWN_AT: Operand = Operand::word(5);
        let place = access.coordinates.as_slice();
        let words = self.place_of_texel(&access.image, access.shape, place, (None, None));
        let texels = self.place_in_heap(&access.image, TEXELS_AT);
        let texels = self.load_from_heap(texels);
        let [low, high, shape, layer] = [0, 1, 2, 3].map(|at| texels[at]);
        let wide = self.field(shape, Operand::ZERO, SIDE_BITS);
        let tall = self.field(shape, DOWN_AT, SIDE_BITS);
        let tiles_across = self.field(shape, ACROSS_AT, 0);
        let [x, y] = [words[0], words[1]];
        let (tile_x, tile_y) = (self.field(x, wide, 0), self.field(y, tall, 0));
        let below = |selector: &mut Self, word: Operand, tile: Operand, bits: Operand| {
            let start = selector.moved_up(tile, bits);
            selector.subtract(word, start)
        };
        let in_x = below(self, x, tile_x, wide);
        let in_y = below(self, y, tile_y, tall);
        let [in_x, in_y] = [in_x, in_y].map(|word| word.part(Part::Low));
        let within = self.compute(Opcode::Interleave, &[in_x, in_y]);
        let product = Opcode::MultiplyAdd(0);
        let tile = self.compute(product, &[tile_y, tiles_across, tile_x]);
        let both = self.add(wide, tall);
        let start = self.moved_up(tile, both);
        let mut number = self.add(start, within);
        if let Some(&deep) = words.get(2) {
            number = self.compute(product, &[deep, layer, number]);
        }
        (self.in_pair(&[low, high]), number)
    }

    pub(super) fn atomic_image(
        &mut self,
        result: Option<Value>,
        access: &ImageAccess,
        operation: AtomicOperation,
        data: (Value, Option<Value>),
    ) {
        match operation {
            AtomicOperation::Load => {
                if let Some(first) = result {
                    self.read_image(Results { first, count: 1 }, access);
                }
            }
            AtomicOperation::Store => self.write_image(access, &[data.0]),
            _ => {
                if access.shape.multisampled || access.sample.is_some() {
                    self.unsupported("atomic operations on images with several samples");
                }
                let (texels, number) = self.texel_number(access);
                let target = indexed(texels, number);
                self.change(result, &target, operation, data);
                if self.reads_texels() {
                    self.fence(&[fence::MEMORY, fence::SECOND_MEMORY]);
                    self.fence(&fence::IMAGES);
                    self.fence(&[fence::TO_TEXTURES]);
                }
            }
        }
    }
}
