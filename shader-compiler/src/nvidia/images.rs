//! Textures and images: the texture unit's questions, and reads, writes and atomic operations
//! on single texels.

use super::encode::atom_of;
use super::glue::table;
use super::instruction::{
    Layout, LevelMode, Look, NvidiaInstruction, Opcode, Operand, Reach, Rounding, SCALAR, Texture,
    Truth, VECTOR,
};
use super::memory::{change_of, reach_of};
use super::select::{Selector, words_of};
use crate::ir::{
    Access, AtomicOperation, BindingClass, Dimension, ImageAccess, ImageQuery, ImageShape, Level,
    Resource, Results, Sample, SampleKind, Stage, Value, Width,
};
use crate::machine::Register;
use alloc::vec::Vec;

const CUBE_FACES_INVERSE: u32 = 0xAAAA_AAAB;
const MOST_LAYER: Operand = Operand::word(0xFFFF);
/// How far up the offsets, the least level and the high half of a number are.
const HALF: Operand = Operand::word(16);

const fn layout_of(shape: ImageShape) -> Layout {
    match (shape.dimension, shape.arrayed) {
        (Dimension::One, false) => Layout::One,
        (Dimension::One, true) => Layout::OneLayered,
        (Dimension::Two, false) => Layout::Two,
        (Dimension::Two, true) => Layout::TwoLayered,
        (Dimension::Three, _) => Layout::Three,
        (Dimension::Cube, false) => Layout::Cube,
        (Dimension::Cube, true) => Layout::CubeLayered,
        (Dimension::Buffer, _) => Layout::Buffer,
    }
}

/// The components a register of so many words has, as single texels are asked for.
const fn texel_mask(words: usize) -> u8 {
    match words {
        0 | 1 => 0x1,
        2 => 0x3,
        _ => 0xF,
    }
}

/// How the texture unit is asked: what it does and the words of its two operands.
struct Asked {
    texture: Texture,
    first: Vec<Operand>,
    second: Vec<Operand>,
}

impl Selector<'_> {
    /// What names an image, and its sampler, to the texture unit.
    fn handle(&mut self, image: &Resource, sampler: Option<&Resource>) -> Operand {
        const SAMPLER_AT: Operand = Operand::word(20);
        let image = self.descriptor_word(image, 0);
        let Some(sampler) = sampler else {
            return image;
        };
        let sampler = self.descriptor_word(sampler, 0);
        let is_shared = |word: Operand| {
            word.register()
                .is_none_or(|register| register.file == SCALAR)
        };
        let file = match is_shared(image) && is_shared(sampler) && self.can_share() {
            true => SCALAR,
            false => VECTOR,
        };
        let moved = self.shift_word(file, sampler, SAMPLER_AT, false, false);
        let operands = [image, Operand::of(moved), Operand::ZERO];
        self.word(Opcode::Logic(table::OR), file, &operands)
    }

    /// A whole number from a float, no less than zero.
    fn whole_from(&mut self, float: Operand) -> Operand {
        let opcode = Opcode::FloatToWhole {
            from: Width::W32,
            to: Width::W32,
            is_signed: false,
        };
        Operand::of(self.float_result(opcode, Width::W32, &[float], Rounding::ToZero))
    }

    /// The number of the layer nearest to one given as a float, or as a whole number.
    fn layer(&mut self, layer: Value, is_float: bool) -> Operand {
        const HALF_LAYER: f32 = 0.5;
        if let Some(bits) = self.known[layer.index()] {
            let number = match is_float {
                true => (f32::from_bits(bits as u32) + HALF_LAYER) as u32,
                false => bits as u32,
            };
            return Operand::word(number.min(0xFFFF));
        }
        let mut number = self.read(layer);
        if is_float {
            let operands = [number, Operand::word(HALF_LAYER.to_bits())];
            let moved = self.float_result(Opcode::FAdd, Width::W32, &operands, Rounding::Nearest);
            number = self.whole_from(Operand::of(moved));
        }
        Operand::of(self.extreme_whole(true, false, [number, MOST_LAYER]))
    }

    /// `high` in the upper half of a word and `low`, that has nothing there, in the lower.
    fn halves(&mut self, high: Operand, low: Operand) -> Operand {
        if let [Some(high), Some(low)] = [high.known(), low.known()] {
            return Operand::word(high << 16 | low);
        }
        let high = Operand::of(self.shift_word(VECTOR, high, HALF, false, false));
        match low.known() {
            Some(0) => high,
            _ => self.word(
                Opcode::Logic(table::OR),
                VECTOR,
                &[high, low, Operand::ZERO],
            ),
        }
    }

    /// The least level, in parts of 256, for the upper half of a word.
    fn least_level(&mut self, level: Value) -> Operand {
        const PARTS: f32 = 256.0;
        const LEAST: f32 = 16.0;
        if let Some(bits) = self.known[level.index()] {
            let level = f32::from_bits(bits as u32) * PARTS;
            return Operand::word((level.max(LEAST) as u32).min(0xFFFF));
        }
        let operands = [self.read(level), Operand::word(PARTS.to_bits())];
        let parts = self.float_result(Opcode::FMul, Width::W32, &operands, Rounding::Nearest);
        let operands = [Operand::of(parts), Operand::word(LEAST.to_bits())];
        let parts = self.extreme_float(false, Width::W32, &operands);
        self.whole_from(Operand::of(parts))
    }

    /// Whole numbers side by side, `bits` for each.
    fn packed_offset(&mut self, offset: &[Value], bits: u32) -> Operand {
        let most = (1u32 << bits) - 1;
        let mut known = 0;
        let mut packed: Option<Operand> = None;
        for (at, &value) in (0..).step_by(bits as usize).zip(offset) {
            if let Some(texels) = self.known[value.index()] {
                known |= (texels as u32 & most) << at;
                continue;
            }
            let texels = self.read(value);
            let own = [texels, Operand::word(most), Operand::ZERO];
            let own = self.word(Opcode::Logic(table::AND), VECTOR, &own);
            let own = Operand::of(self.shift_word(VECTOR, own, Operand::word(at), false, false));
            packed = Some(match packed {
                None => own,
                Some(before) => {
                    let both = [own, before, Operand::ZERO];
                    self.word(Opcode::Logic(table::OR), VECTOR, &both)
                }
            });
        }
        match packed {
            None => Operand::word(known),
            Some(packed) if known == 0 => packed,
            Some(packed) => {
                let both = [packed, Operand::word(known), Operand::ZERO];
                self.word(Opcode::Logic(table::OR), VECTOR, &both)
            }
        }
    }

    /// Asks the texture unit and gives the components in `texture`'s mask, the lowest first,
    /// and, where `asks_there`, whether their texels all were in memory.
    fn ask_texture(&mut self, asked: &Asked, asks_there: bool) -> (Vec<Operand>, Option<Register>) {
        const IN_FIRST: u8 = 2;
        let count = asked.texture.mask.count_ones() as u8;
        let first = self.vector_register(count.min(IN_FIRST));
        let second = (count > IN_FIRST).then(|| self.vector_register(count - IN_FIRST));
        let mut operands = alloc::vec![Operand::of(self.in_vector(&asked.first))];
        if !asked.second.is_empty() {
            operands.push(Operand::of(self.in_vector(&asked.second)));
        }
        let is_missing = asks_there.then(|| self.truth_register());
        let opcode = Opcode::Sample(asked.texture);
        self.push(NvidiaInstruction {
            results: [Some(first), second],
            truths: [is_missing, None],
            ..NvidiaInstruction::new(opcode, None, &operands)
        });
        let mut words = Self::all_words(first);
        words.extend(second.map(Self::all_words).unwrap_or_default());
        let is_there =
            is_missing.map(|missing| self.combine(table::NOT, VECTOR, &[Truth::of(missing)]));
        (words, is_there)
    }

    fn level_mode(&mut self, level: Level, has_least: bool) -> (LevelMode, Option<Operand>) {
        let has_changes = self.shader.stage != Stage::Vertex;
        match level {
            Level::Implicit if !has_changes => (LevelMode::First, None),
            Level::Implicit if has_least => (LevelMode::ImplicitFrom, None),
            Level::Implicit | Level::Gradient(..) => (LevelMode::Implicit, None),
            Level::Base => (LevelMode::First, None),
            Level::Bias(bias) => {
                let bias = self.read(bias);
                let mode = match has_least {
                    true => LevelMode::BiasFrom,
                    false => LevelMode::Bias,
                };
                (mode, Some(bias))
            }
            Level::Explicit(level) if self.known[level.index()] == Some(0) => {
                (LevelMode::First, None)
            }
            Level::Explicit(level) => (LevelMode::Explicit, Some(self.read(level))),
        }
    }

    fn asked(&mut self, sample: &Sample, mask: u8) -> Asked {
        const OFFSET_BITS: u32 = 4;
        const GATHER_OFFSET_BITS: u32 = 8;
        let look = match (sample.kind, sample.level) {
            (SampleKind::Fetch, _) => Look::Fetch,
            (SampleKind::Gather(component), _) => Look::Gather(component),
            (SampleKind::QueryLevel, _) => Look::LevelQuery,
            (SampleKind::Filter, Level::Gradient(..)) => Look::Changing,
            (SampleKind::Filter, _) => Look::Filter,
        };
        let is_gather = matches!(look, Look::Gather(_));
        let is_base = match sample.level {
            Level::Implicit | Level::Base => true,
            Level::Explicit(level) => self.known[level.index()] == Some(0),
            _ => false,
        };
        if is_gather && !is_base {
            self.unsupported("gathering from another level than the first");
        }
        let given = sample.coordinates.as_slice();
        let axes = sample.shape.offsets().min(given.len());
        let (place, layer) = given.split_at(axes);
        let place: Vec<Operand> = place.iter().map(|&value| self.read(value)).collect();
        let layer = match layer.first() {
            Some(&layer) if sample.shape.arrayed && look != Look::LevelQuery => {
                Some(self.layer(layer, look != Look::Fetch))
            }
            _ => sample.shape.arrayed.then_some(Operand::ZERO),
        };
        let least = sample.least_level.map(|level| self.least_level(level));
        let (level, level_word) = match look {
            Look::Gather(_) | Look::LevelQuery => (LevelMode::First, None),
            _ => self.level_mode(sample.level, least.is_some()),
        };
        let offset = sample.offset.as_slice();
        let bits = match is_gather {
            true => GATHER_OFFSET_BITS,
            false => OFFSET_BITS,
        };
        let is_moved = offset
            .iter()
            .any(|value| self.known[value.index()] != Some(0));
        let offset = is_moved.then(|| self.packed_offset(offset, bits));
        let handle = self.handle(&sample.image, sample.sampler.as_ref());
        let texture = Texture {
            look,
            layout: layout_of(sample.shape),
            level,
            mask,
            has_offset: is_moved,
            is_compared: sample.compare.is_some(),
            is_multisampled: sample.sample.is_some(),
        };
        if let (Look::Changing, Level::Gradient(across, down)) = (look, sample.level) {
            let mut first = alloc::vec![handle];
            first.extend(place);
            if offset.is_some() || layer.is_some() {
                let [high, low] = [offset, layer].map(|word| word.unwrap_or(Operand::ZERO));
                first.push(self.halves(high, low));
            }
            let mut second = Vec::new();
            for (&across, &down) in across.as_slice().iter().zip(down.as_slice()) {
                second.extend([across, down].map(|value| self.read(value)));
            }
            return Asked {
                texture,
                first,
                second,
            };
        }
        let mut first = Vec::new();
        match (least, layer) {
            (Some(least), layer) => {
                first.push(self.halves(least, layer.unwrap_or(Operand::ZERO)));
            }
            (None, Some(layer)) => first.push(layer),
            (None, None) => {}
        }
        first.extend(place);
        let mut second = alloc::vec![handle];
        second.extend(level_word);
        second.extend(offset);
        let compared = [sample.compare, sample.sample];
        for value in compared.into_iter().flatten() {
            second.push(self.read(value));
        }
        Asked {
            texture,
            first,
            second,
        }
    }

    pub(super) fn sample(&mut self, results: Results, sample: &Sample) {
        const LEVEL_MASK: u8 = 0x3;
        let given = results.count - u32::from(sample.residency);
        let wanted: Vec<Value> = results.iter().take(given as usize).collect();
        let is_used: Vec<bool> = wanted
            .iter()
            .map(|value| self.uses[value.index()] > 0)
            .collect();
        if sample.kind == SampleKind::QueryLevel {
            let asked = self.asked(sample, LEVEL_MASK);
            let (words, _) = self.ask_texture(&asked, false);
            self.keep_levels(results, words[0], words[1]);
            return;
        }
        let used = (0..).zip(&is_used).fold(0u8, |mask, (index, &is_used)| {
            mask | u8::from(is_used) << index
        });
        let mask = if used == 0 { 1 } else { used };
        let there = results
            .get(given)
            .filter(|value| sample.residency && self.uses[value.index()] > 0);
        let asked = self.asked(sample, mask);
        let (words, is_there) = self.ask_texture(&asked, there.is_some());
        let taken = wanted.iter().zip(&is_used).filter(|(_, is_used)| **is_used);
        for ((&value, _), word) in taken.zip(words) {
            self.keep_one(value, word);
        }
        if let (Some(value), Some(is_there)) = (there, is_there) {
            self.keep_truth(value, is_there);
        }
    }

    /// The level that is looked at and the one the changes ask for, out of what the texture
    /// unit says of both in parts of 256: the latter first, with a sign in 16 bits.
    fn keep_levels(&mut self, results: Results, asked_for: Operand, looked_at: Operand) {
        const PART: f32 = 1.0 / 256.0;
        const HALF_BITS: Operand = Operand::word(16);
        let asked_for = self.word(Opcode::SignExtend, VECTOR, &[asked_for, HALF_BITS]);
        let own = [looked_at, MOST_LAYER, Operand::ZERO];
        let looked_at = self.word(Opcode::Logic(table::AND), VECTOR, &own);
        for (value, parts) in results.iter().zip([looked_at, asked_for]) {
            let opcode = Opcode::WholeToFloat {
                from: Width::W32,
                to: Width::W32,
                is_signed: true,
            };
            let parts = self.float_result(opcode, Width::W32, &[parts], Rounding::Nearest);
            let operands = [Operand::of(parts), Operand::word(PART.to_bits())];
            let level = self.float_result(Opcode::FMul, Width::W32, &operands, Rounding::Nearest);
            self.keep(value, level);
        }
    }

    /// Asks for what is known of an image without looking at a texel.
    fn ask_about(&mut self, look: Look, mask: u8, handle: Operand, more: Operand) -> Vec<Operand> {
        let texture = Texture {
            look,
            layout: Layout::Two,
            level: LevelMode::First,
            mask,
            has_offset: false,
            is_compared: false,
            is_multisampled: false,
        };
        let asked = Asked {
            texture,
            first: alloc::vec![handle, more],
            second: Vec::new(),
        };
        self.ask_texture(&asked, false).0
    }

    /// How many samples the image a word of a table names has.
    pub(super) fn sample_count(&mut self, handle: Operand) -> Operand {
        const COUNT: u8 = 0b100;
        self.ask_about(Look::SampleCountQuery, COUNT, handle, Operand::ZERO)[0]
    }

    /// Where a sample is in its pixel: two signed halves, in parts of 4096.
    pub(super) fn sample_place(&mut self, handle: Operand, sample: Operand) -> Operand {
        self.ask_about(Look::SamplePlaceQuery, 1, handle, sample)[0]
    }

    pub(super) fn query_image(
        &mut self,
        results: Results,
        image: &Resource,
        shape: ImageShape,
        query: ImageQuery,
        level: Option<Value>,
    ) {
        const LEVELS: u8 = 0b1000;
        let handle = self.handle(image, None);
        let level = level.map_or(Operand::ZERO, |level| self.read(level));
        let words = match query {
            ImageQuery::Samples => alloc::vec![self.sample_count(handle)],
            ImageQuery::Levels => self.ask_about(Look::SizeQuery, LEVELS, handle, level),
            ImageQuery::Size => {
                let mask = ((1u32 << results.count) - 1) as u8;
                let mut words = self.ask_about(Look::SizeQuery, mask, handle, level);
                let is_written = matches!(
                    image,
                    Resource::Table {
                        class: BindingClass::Storage,
                        ..
                    }
                );
                if shape.multisampled && is_written {
                    self.divide_by_samples(&mut words, handle);
                }
                let has_faces = shape.dimension == Dimension::Cube && shape.arrayed;
                if has_faces && let Some(layers) = words.get_mut(2) {
                    *layers = self.cubes_of(*layers);
                }
                words
            }
        };
        self.keep_words(results, &words);
    }

    /// A sixth of `layers`.
    fn cubes_of(&mut self, layers: Operand) -> Operand {
        const TWO: Operand = Operand::word(2);
        let factors = [layers, Operand::word(CUBE_FACES_INVERSE)];
        let product = self.wide_product(VECTOR, factors, false);
        let high = Operand::of(product.part(1, 1));
        Operand::of(self.shift_word(VECTOR, high, TWO, true, false))
    }

    /// The pixels of an image that is written as a larger one with every sample a texel.
    fn divide_by_samples(&mut self, sizes: &mut [Operand], handle: Operand) {
        const ONE: Operand = Operand::word(1);
        let count = self.sample_count(handle);
        let opcode = Opcode::FindHighest {
            is_signed: false,
            gives_distance: false,
        };
        let order = self.word(opcode, VECTOR, &[count]);
        let down = Operand::of(self.shift_word(VECTOR, order, ONE, true, false));
        let across = [order, down.subtracted(), Operand::ZERO];
        let across = Operand::of(self.sum_of(VECTOR, across));
        for (size, by) in sizes.iter_mut().zip([across, down]) {
            *size = Operand::of(self.shift_word(VECTOR, *size, by, true, false));
        }
    }

    /// The place of a single texel and the image it is in.
    fn texel(&mut self, access: &ImageAccess) -> [Operand; 2] {
        if access.sample.is_some() {
            self.unsupported("a sample of an image that is written");
        }
        let mut place = Vec::new();
        for &value in access.coordinates.as_slice() {
            place.push(self.read(value));
        }
        let place = self.in_vector(&place);
        let handle = self.handle(&access.image, None);
        [place, self.in_vector(&[handle])].map(Operand::of)
    }

    pub(super) fn read_image(&mut self, results: Results, access: &ImageAccess) {
        let [place, handle] = self.texel(access);
        let words: u8 = results
            .iter()
            .map(|value| words_of(self.width(value)))
            .sum();
        let mask = texel_mask(words.into());
        let result = self.vector_register(mask.count_ones() as u8);
        let opcode = Opcode::ReadTexel(layout_of(access.shape), mask, reach_of(access.access));
        self.push(NvidiaInstruction::new(
            opcode,
            Some(result),
            &[place, handle],
        ));
        self.keep_words(results, &Self::all_words(result));
    }

    pub(super) fn write_image(&mut self, access: &ImageAccess, values: &[Value]) {
        let [place, handle] = self.texel(access);
        let mut words = Vec::new();
        for &value in values {
            words.extend(self.words(value));
        }
        let mask = texel_mask(words.len());
        words.resize(mask.count_ones() as usize, Operand::ZERO);
        let reach = reach_of(Access {
            constant: false,
            ..access.access
        });
        let data = Operand::of(self.in_vector(&words));
        let opcode = Opcode::WriteTexel(layout_of(access.shape), mask, reach);
        self.push(NvidiaInstruction::new(opcode, None, &[place, data, handle]));
    }

    pub(super) fn atomic_image(
        &mut self,
        result: Option<Value>,
        access: &ImageAccess,
        operation: AtomicOperation,
        value: Value,
        compare: Option<Value>,
    ) {
        let [place, handle] = self.texel(access);
        let layout = layout_of(access.shape);
        let width = self.width(value);
        let mut words = Vec::new();
        for value in compare.into_iter().chain([value]) {
            words.extend(self.words(value));
        }
        let mask = texel_mask(words_of(width).into());
        let wanted = result.filter(|result| self.uses[result.index()] > 0);
        let data = Operand::of(self.in_vector(&words));
        let (opcode, operands) = match operation {
            AtomicOperation::Load => (
                Opcode::ReadTexel(layout, mask, Reach::Far),
                alloc::vec![place, handle],
            ),
            AtomicOperation::Store => (
                Opcode::WriteTexel(layout, mask, Reach::Far),
                alloc::vec![place, data, handle],
            ),
            AtomicOperation::CompareExchange => (
                Opcode::TexelExchangeIf(layout, atom_of(width, false, false)),
                alloc::vec![place, data, handle],
            ),
            _ => {
                let Some((atomic, is_float, is_signed)) = change_of(operation) else {
                    self.unsupported("an atomic operation written out before");
                    return;
                };
                let atom = atom_of(width, is_float, is_signed);
                (
                    Opcode::TexelChange(layout, atomic, atom),
                    alloc::vec![place, data, handle],
                )
            }
        };
        let old = wanted.map(|_| self.vector_register(words_of(width)));
        self.push(NvidiaInstruction::new(opcode, old, &operands));
        if let (Some(result), Some(old)) = (wanted, old) {
            self.keep(result, old);
        }
    }
}
