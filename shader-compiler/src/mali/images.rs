//! Textures and images: the texture unit's questions, and reads, writes and atomic operations
//! on single texels.

use super::instruction::{
    Clamp, Condition, Level as Looked, Logic, Look, MaliInstruction, Memory, Number, One, Opcode,
    Operand, Part, Rounding, Shift, Texture,
};
use super::select::Selector;
use crate::ir::{
    AtomicOperation, Dimension, ImageAccess, ImageQuery, ImageShape, Level, Number as Meaning,
    Resource, Results, Sample, SampleKind, Stage, Value, Width,
};
use crate::machine::Register;
use alloc::vec::Vec;

const COMPONENTS: usize = 4;
/// Where the words of an image's entry in a table are.
const SIZE_AT: u32 = 4;
const LEVELS_AT: u32 = 8;
const LAYERS_AT: u32 = 12;
/// Where the words of a sampler's entry are.
const LIMITS_AT: u32 = 4;
const TAKES_NEAREST_AT: u32 = 8;
/// The parts of a level that the texture unit counts in.
const LEVEL_PARTS: f32 = 256.0;

/// Whether `sample` compares the places of a quad's pixels.
pub(super) const fn looks_across(sample: &Sample) -> bool {
    matches!(sample.kind, SampleKind::QueryLevel)
        || matches!(sample.kind, SampleKind::Filter)
            && matches!(sample.level, Level::Implicit | Level::Bias(_))
}

/// The axes of an image as the texture unit is told them.
fn axes_of(shape: ImageShape) -> u8 {
    match shape.dimension {
        Dimension::Cube => 0,
        _ => shape.offsets() as u8,
    }
}

impl Selector<'_> {
    /// Runs `body` with the handles of an image and a sampler, once for each different two
    /// where lanes name different ones.
    fn with_handles(
        &mut self,
        image: &Resource,
        sampler: Option<&Resource>,
        body: impl FnOnce(&mut Self, [Operand; 2]),
    ) {
        let mut is_apart = false;
        for resource in [Some(image), sampler].into_iter().flatten() {
            if let Resource::Table {
                offset,
                divergent: true,
                ..
            } = *resource
            {
                is_apart |= self.divergence.differs(offset);
            }
        }
        let image = self.descriptor_word(image, 0);
        let sampler = match sampler {
            Some(sampler) => self.descriptor_word(sampler, 0),
            None => Operand::ZERO,
        };
        if !is_apart {
            body(self, [image, sampler]);
            return;
        }
        self.for_each_alike(&[image, sampler], |selector, handles| {
            body(selector, [handles[0], handles[1]]);
        });
    }

    fn ask_texture(
        &mut self,
        texture: Texture,
        words: &[Operand],
        handles: [Operand; 2],
        count: u8,
    ) -> Vec<Operand> {
        let handles = Operand::of(self.in_vector(&handles));
        let handed = self.in_vector(words);
        let result = self.register(count);
        let opcode = Opcode::Sample(texture);
        self.push(MaliInstruction::new(opcode, Some(result), &[handles]).handing(handed));
        Self::all_words(result)
    }

    /// A level in the parts the texture unit counts in, in the lower half of a word.
    fn level_parts(&mut self, level: Value) -> Operand {
        const REACH: f32 = 16.0;
        const PARTS_IN_REACH: f32 = REACH * LEVEL_PARTS;
        if let Some(bits) = self.known[level.index()] {
            let parts = f32::from_bits(bits as u32).clamp(-REACH, REACH) * LEVEL_PARTS;
            let half = if parts < 0.0 { -0.5 } else { 0.5 };
            return Operand::word((parts + half) as i32 as u32 & 0xFFFF);
        }
        let level = self.whole_float(level);
        let part = self.register(1);
        let opcode = Opcode::MultiplyAdd(Number::Float);
        let operands = [level, Operand::float(1.0 / REACH), Operand::MINUS_ZERO];
        let own = MaliInstruction::new(opcode, Some(part), &operands);
        self.emit(own.clamped(Clamp::BetweenMinusOneAndOne));
        let parts = Operand::float(PARTS_IN_REACH);
        let parts = self.fused(Operand::of(part), parts, Operand::MINUS_ZERO);
        self.one(One::ToSigned(Rounding::Nearest), parts)
    }

    fn level_word(&mut self, low: Operand, high: Operand) -> Operand {
        let [low, high] = [low, high].map(|word| word.part(Part::Low));
        self.halves(low, high)
    }

    /// Which level a filter looks at, and the words that say more of it.
    fn level_of(&mut self, sample: &Sample, handles: [Operand; 2]) -> (Looked, Vec<Operand>) {
        const NONE: Operand = Operand::ZERO;
        let has_changes = self.shader.stage != Stage::Vertex;
        let least = |selector: &mut Self| match sample.least_level {
            Some(least) => selector.level_parts(least),
            None => NONE,
        };
        match sample.level {
            Level::Implicit if has_changes && sample.least_level.is_none() => {
                (Looked::Computed, Vec::new())
            }
            Level::Implicit if has_changes => {
                let least = least(self);
                (Looked::Biased, alloc::vec![self.level_word(NONE, least)])
            }
            Level::Bias(bias) if has_changes => {
                let bias = self.level_parts(bias);
                let least = least(self);
                (Looked::Biased, alloc::vec![self.level_word(bias, least)])
            }
            Level::Explicit(level) | Level::Bias(level) => {
                let level = self.level_parts(level);
                (Looked::Given, alloc::vec![self.level_word(level, NONE)])
            }
            Level::Gradient(across, down) => {
                let mut words = Vec::new();
                for (&across, &down) in across.as_slice().iter().zip(down.as_slice()) {
                    words.extend([across, down].map(|value| self.read(value)));
                }
                let texture = Texture {
                    look: Look::LevelOfChanges,
                    gives: Meaning::Unsigned,
                    axes: axes_of(sample.shape),
                    is_layered: false,
                    is_compared: false,
                    has_offset: false,
                };
                let words = self.ask_texture(texture, &words, handles, 2);
                (Looked::ByChanges, words)
            }
            Level::Implicit | Level::Base => (Looked::First, Vec::new()),
        }
    }

    /// Four small numbers, the ones that are there, as the bytes of a word.
    fn bytes(&mut self, bytes: [Option<Operand>; 4]) -> Operand {
        use super::instruction::From;
        const BYTE: u32 = 0xFF;
        let mut known = 0;
        let mut left = Vec::new();
        for (at, byte) in (0u8..).step_by(8).zip(bytes) {
            match byte.map(|byte| (byte, byte.from)) {
                Some((_, From::Bits(bits))) => known |= (bits & BYTE) << at,
                Some((byte, _)) => left.push((at, byte)),
                None => {}
            }
        }
        let mut word = Operand::word(known);
        for (at, byte) in left {
            let byte = self.logic(Logic::And, byte, Operand::word(BYTE));
            word = match at {
                0 => self.logic(Logic::Or, byte, word),
                _ => self.above(byte, at, word),
            };
        }
        word
    }

    /// The word of what a place is moved by, with a single texel's sample or level.
    fn offset_word(&mut self, sample: &Sample) -> Option<Operand> {
        const LAST_LEVEL: Operand = Operand::word(0xFF);
        let mut bytes = [None; 4];
        for (byte, &offset) in bytes.iter_mut().zip(sample.offset.as_slice()) {
            *byte = Some(self.read(offset));
        }
        if sample.kind == SampleKind::Fetch {
            if let Some(number) = sample.sample {
                bytes[2] = Some(self.read(number));
            }
            if let Level::Explicit(level) = sample.level {
                let level = self.read(level);
                bytes[3] = Some(self.extreme(Number::Unsigned, Condition::Less, level, LAST_LEVEL));
            }
        }
        let is_moved = bytes.iter().flatten().any(|byte| *byte != Operand::ZERO);
        is_moved.then(|| self.bytes(bytes))
    }

    /// A direction as the face of a cube it goes through and where on it: the place across with
    /// the face above its bits, and the place down.
    fn cube_place(&mut self, direction: [Operand; 3]) -> [Operand; 2] {
        const PLACE_BITS: Operand = Operand::word((1 << 29) - 1);
        const MIDDLE: Operand = Operand::float(0.5);
        let [x, y, z] = direction;
        let size = self.compute(Opcode::FaceSize, &direction);
        let face = self.compute(Opcode::Face, &direction);
        let [across, down] = [(false, z, x), (true, y, z)]
            .map(|(is_down, a, b)| self.compute(Opcode::FacePlace { is_down }, &[a, b, face]));
        let scale = self.one(One::Reciprocal, size);
        let scale = self.fused(scale, MIDDLE, Operand::MINUS_ZERO);
        let [across, down] = [across, down].map(|place| {
            let result = self.register(1);
            let opcode = Opcode::MultiplyAdd(Number::Float);
            let own = MaliInstruction::new(opcode, Some(result), &[place, scale, MIDDLE]);
            self.emit(own.clamped(Clamp::BetweenZeroAndOne));
            Operand::of(result)
        });
        let across = self.compute(Opcode::ChooseBits, &[across, face, PLACE_BITS]);
        [across, down]
    }

    /// The words of a place, the layer after the axes where it has one.
    fn place_of_sample(&mut self, sample: &Sample, has_layer: bool) -> Vec<Operand> {
        let given: Vec<Operand> = sample
            .coordinates
            .as_slice()
            .iter()
            .map(|&value| self.read(value))
            .collect();
        let is_cube = sample.shape.dimension == Dimension::Cube;
        let axes = if is_cube { 3 } else { sample.shape.offsets() };
        let (place, layer) = given.split_at(axes.min(given.len()));
        let mut words = match *place {
            [x, y, z] if is_cube => self.cube_place([x, y, z]).to_vec(),
            _ => place.to_vec(),
        };
        if has_layer && sample.shape.arrayed {
            let layer = layer.first().copied().unwrap_or(Operand::ZERO);
            words.push(match sample.kind {
                SampleKind::Fetch => layer,
                _ => self.one(One::ToUnsigned(Rounding::Nearest), layer),
            });
        }
        words
    }

    pub(super) fn sample(&mut self, results: Results, sample: &Sample) {
        if sample.kind == SampleKind::QueryLevel {
            self.query_level(results, sample);
            return;
        }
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
            self.keep_one(value, Operand::word(1));
        }
        let mut answer = Vec::new();
        if sample.shape.dimension == Dimension::Buffer {
            let index = self.read(sample.coordinates.as_slice()[0]);
            answer = self.read_element(&sample.image, index, sample.number, count);
        } else {
            self.with_handles(
                &sample.image,
                sample.sampler.as_ref(),
                |selector, handles| {
                    answer = selector.answer(sample, handles, count);
                },
            );
        }
        for (value, &word) in results.iter().take(given as usize).zip(&answer) {
            self.keep_one(value, word);
        }
    }

    /// Asks the texture unit for the first `count` components of what `sample` looks at.
    fn answer(&mut self, sample: &Sample, handles: [Operand; 2], count: u8) -> Vec<Operand> {
        let (look, level) = match sample.kind {
            SampleKind::Gather(component) => {
                let is_first = match sample.level {
                    Level::Implicit | Level::Base => true,
                    Level::Explicit(level) => self.known[level.index()] == Some(0),
                    _ => false,
                };
                if !is_first {
                    self.unsupported("gathering from another level than the first");
                }
                (Look::Gather(component), Vec::new())
            }
            SampleKind::Filter => {
                let (looked, words) = self.level_of(sample, handles);
                (Look::Filter(looked), words)
            }
            _ => (Look::Fetch, Vec::new()),
        };
        let mut words = self.place_of_sample(sample, true);
        if let Some(compare) = sample.compare {
            words.push(self.read(compare));
        }
        let offset = self.offset_word(sample);
        words.extend(offset);
        words.extend(level);
        let texture = Texture {
            look,
            gives: sample.number,
            axes: axes_of(sample.shape),
            is_layered: sample.shape.arrayed,
            is_compared: sample.compare.is_some(),
            has_offset: offset.is_some(),
        };
        self.ask_texture(texture, &words, handles, count)
    }

    /// The level that is looked at and the one the changes ask for.
    fn query_level(&mut self, results: Results, sample: &Sample) {
        let words = self.place_of_sample(sample, false);
        let texture = Texture {
            look: Look::LevelOfPlaces,
            gives: Meaning::Unsigned,
            axes: axes_of(sample.shape),
            is_layered: false,
            is_compared: false,
            has_offset: false,
        };
        let mut asked = Operand::ZERO;
        self.with_handles(
            &sample.image,
            sample.sampler.as_ref(),
            |selector, handles| {
                asked = selector.ask_texture(texture, &words, handles, 2)[0];
            },
        );
        let asked = self.filled(asked, Width::W16, true);
        let looked = self.looked_at(sample, asked);
        for (value, parts) in results.iter().zip([looked, asked]) {
            let parts = self.one(One::FromSigned, parts);
            let part = Operand::float(1.0 / LEVEL_PARTS);
            let level = self.fused(parts, part, Operand::MINUS_ZERO);
            self.keep_one(value, level);
        }
    }

    /// The level a sampler takes where `asked` is asked for, both in parts.
    fn looked_at(&mut self, sample: &Sample, asked: Operand) -> Operand {
        const NEARLY_HALF: Operand = Operand::word(127);
        const WHOLE_LEVELS: Operand = Operand::word(!0xFF);
        const PART_BITS: u8 = 8;
        let last = self.descriptor_word(&sample.image, LEVELS_AT);
        let last = self.filled(last, Width::W8, false);
        let last = self.above(last, PART_BITS, Operand::ZERO);
        let clamped = |selector: &mut Self, least: Operand, level: Operand, most: Operand| {
            let level = selector.extreme(Number::Signed, Condition::Greater, level, least);
            selector.extreme(Number::Signed, Condition::Less, level, most)
        };
        let Some(sampler) = &sample.sampler else {
            return clamped(self, Operand::ZERO, asked, last);
        };
        let limits = self.descriptor_word(sampler, LIMITS_AT);
        let [least, most] = [Part::Low, Part::High].map(|part| {
            let widen = One::Widen { is_signed: true };
            self.one(widen, limits.part(part))
        });
        let level = clamped(self, least, asked, most);
        let level = clamped(self, Operand::ZERO, level, last);
        let takes_nearest = self.descriptor_word(sampler, TAKES_NEAREST_AT);
        let nearest = self.add(level, NEARLY_HALF);
        let nearest = self.logic(Logic::And, nearest, WHOLE_LEVELS);
        self.select(takes_nearest, nearest, level)
    }

    pub(super) fn query_image(
        &mut self,
        results: Results,
        image: &Resource,
        shape: ImageShape,
        query: ImageQuery,
        level: Option<Value>,
    ) {
        const ONE: Operand = Operand::word(1);
        let more = |selector: &mut Self, word: Operand, part: Part| {
            let least = selector.one(One::Widen { is_signed: false }, word.part(part));
            selector.add(least, ONE)
        };
        let is_buffer = shape.dimension == Dimension::Buffer;
        let words = match query {
            ImageQuery::Size if is_buffer => {
                let count = self.descriptor_word(image, SIZE_AT);
                alloc::vec![self.add(count, ONE)]
            }
            ImageQuery::Size => {
                let size = self.descriptor_word(image, SIZE_AT);
                let axes = match shape.dimension {
                    Dimension::Cube => 2,
                    _ => shape.offsets(),
                };
                let mut words = alloc::vec![more(self, size, Part::Low)];
                if axes > 1 {
                    words.push(more(self, size, Part::High));
                }
                if axes > 2 || shape.arrayed {
                    let layers = self.descriptor_word(image, LAYERS_AT);
                    words.push(more(self, layers, Part::Low));
                }
                if let Some(level) = level
                    && self.known[level.index()] != Some(0)
                {
                    for size in words.iter_mut().take(axes) {
                        *size = self.size_at_level(*size, level);
                    }
                }
                words
            }
            ImageQuery::Levels => {
                let word = self.descriptor_word(image, LEVELS_AT);
                alloc::vec![more(self, word, Part::Byte(0))]
            }
            ImageQuery::Samples => {
                let word = self.descriptor_word(image, LEVELS_AT);
                let order = self.one(One::Widen { is_signed: false }, word.part(Part::Byte(1)));
                let shift = Opcode::Logic {
                    logic: Logic::Or,
                    shift: Shift::Left,
                    is_wide: false,
                    turns_last: false,
                    turns_result: false,
                };
                let operands = [ONE, order.part(Part::Byte(0)), Operand::ZERO];
                alloc::vec![self.compute(shift, &operands)]
            }
        };
        self.keep_words(results, &words);
    }

    fn size_at_level(&mut self, size: Operand, level: Value) -> Operand {
        const ONE: Operand = Operand::word(1);
        let level = self.read(level);
        let shift = Opcode::Logic {
            logic: Logic::Or,
            shift: Shift::Right,
            is_wide: false,
            turns_last: false,
            turns_result: false,
        };
        let operands = [size, level.part(Part::Byte(0)), Operand::ZERO];
        let size = self.compute(shift, &operands);
        self.extreme(Number::Unsigned, Condition::Greater, size, ONE)
    }

    /// The two words that say which texel, four halves: the axes, the sample in place of the
    /// third, and the layer. What is above the halves goes to one that isn't used, so that a
    /// place too far away is outside there too.
    fn texel_place(&mut self, access: &ImageAccess) -> [Operand; 2] {
        const LAYER: usize = 3;
        let axes = access.shape.offsets();
        let place: Vec<Operand> = access
            .coordinates
            .as_slice()
            .iter()
            .map(|&axis| self.read(axis))
            .collect();
        let mut halves = [None; 4];
        for (half, word) in halves.iter_mut().zip(&place).take(axes) {
            *half = Some(*word);
        }
        if access.shape.arrayed {
            halves[LAYER] = place.get(axes).copied();
        }
        if let Some(number) = access.sample {
            halves[2] = Some(self.read(number));
        }
        let mut all = None;
        for word in halves.into_iter().flatten() {
            all = Some(match all {
                None => word,
                Some(all) => self.logic(Logic::Or, all, word),
            });
        }
        let all = all.unwrap_or(Operand::ZERO);
        let free = halves.iter().position(|half| half.is_none());
        let mut halves = halves.map(|half| half.unwrap_or(Operand::ZERO).part(Part::Low));
        match free {
            Some(free) => halves[free] = all.part(Part::High),
            None => {
                let above = self.shifted_by(Shift::Right, all, 16);
                let outside = Operand::word(0xFFFF);
                let number = Operand {
                    part: Part::Whole,
                    ..halves[2]
                };
                halves[2] = self.select(above, outside, number).part(Part::Low);
            }
        }
        [
            self.halves(halves[0], halves[1]),
            self.halves(halves[2], halves[3]),
        ]
    }

    /// The address of a texel, and in a third word how it is converted.
    fn texel_address(&mut self, access: &ImageAccess) -> (Register, Operand) {
        const ADDRESS_WORDS: u8 = 2;
        if access.shape.dimension == Dimension::Buffer {
            let index = self.read(access.coordinates.as_slice()[0]);
            return self.element_address(&access.image, index);
        }
        let place = self.texel_place(access);
        let result = self.register(ADDRESS_WORDS + 1);
        self.with_handles(&access.image, None, |selector, [image, _]| {
            let operands = [place[0], place[1], image];
            let own = MaliInstruction::new(Opcode::TexelAddress, Some(result), &operands);
            selector.emit(own);
        });
        let conversion = Operand::of(result.part(ADDRESS_WORDS, 1));
        (result.part(0, ADDRESS_WORDS), conversion)
    }

    fn element_address(&mut self, image: &Resource, index: Operand) -> (Register, Operand) {
        let address = self.register(2);
        self.with_handles(image, None, |selector, [image, _]| {
            let own = MaliInstruction::new(Opcode::ElementAddress, Some(address), &[index, image]);
            selector.emit(own);
        });
        (address, self.descriptor_word(image, LEVELS_AT))
    }

    fn read_element(
        &mut self,
        image: &Resource,
        index: Operand,
        number: Meaning,
        count: u8,
    ) -> Vec<Operand> {
        let (address, conversion) = self.element_address(image, index);
        let operands = [Operand::of(address), conversion];
        let opcode = Opcode::LoadConverted(number);
        Self::all_words(self.compute_several(opcode, &operands, count))
    }

    pub(super) fn read_image(&mut self, results: Results, access: &ImageAccess) {
        let count = (results.count as usize).clamp(1, COMPONENTS) as u8;
        if access.shape.dimension == Dimension::Buffer {
            let index = self.read(access.coordinates.as_slice()[0]);
            let words = self.read_element(&access.image, index, access.number, count);
            self.keep_words(results, &words);
            return;
        }
        let place = self.texel_place(access);
        let result = self.register(count);
        self.with_handles(&access.image, None, |selector, [image, _]| {
            let operands = [place[0], place[1], image];
            let opcode = Opcode::ReadTexel(access.number);
            selector.emit(MaliInstruction::new(opcode, Some(result), &operands));
        });
        self.keep_words(results, &Self::all_words(result));
    }

    pub(super) fn write_image(&mut self, access: &ImageAccess, values: &[Value]) {
        let mut words: Vec<Operand> = values.iter().map(|&value| self.read(value)).collect();
        words.resize(COMPONENTS, Operand::ZERO);
        let (address, conversion) = self.texel_address(access);
        let data = self.in_vector(&words);
        let operands = [Operand::of(address), conversion];
        let opcode = Opcode::StoreConverted(access.number);
        self.emit(MaliInstruction::new(opcode, None, &operands).handing(data));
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
                let (address, _) = self.texel_address(access);
                let target = Self::target_at(Memory::Global, address);
                self.change(result, &target, operation, data);
            }
        }
    }
}
