//! Images: the sampler's messages, and reads, writes and atomic operations on single texels.

use super::Generation;
use super::glue::gather;
use super::instruction::{IntelInstruction, Message, Operand, Piece, Stride, Type, VECTOR};
use super::memory::{Lanes, lsc, lsc_atomic, port, port_atomic, reach_of, word_at, zeroes};
use super::opcodes::{Condition, Opcode, Unit};
use super::select::Selector;
use crate::ir::{
    Access, AtomicOperation, Dimension, ImageAccess, ImageQuery, ImageShape, Level, Resource,
    Results, Sample, SampleKind, Stage, Value, Width,
};
use crate::machine::Register;
use alloc::vec::Vec;

/// The number in a message that says its surface is named by the extended descriptor.
const BINDLESS: u32 = 252;
/// The most registers a message to the sampler has.
const MOST_REGISTERS: usize = 11;
const CUBE_FACES_INVERSE: u32 = 0xAAAA_AAAB;

/// What the sampler is asked for.
mod asking {
    pub(super) const SAMPLE: u32 = 0;
    pub(super) const SAMPLE_COMPARED: u32 = 3;
    pub(super) const BIASED: u32 = 1;
    pub(super) const BIASED_COMPARED: u32 = 5;
    pub(super) const AT_LEVEL: u32 = 2;
    pub(super) const AT_LEVEL_COMPARED: u32 = 6;
    pub(super) const BY_CHANGES: u32 = 4;
    pub(super) const BY_CHANGES_COMPARED: u32 = 20;
    pub(super) const AT_BASE: u32 = 24;
    pub(super) const AT_BASE_COMPARED: u32 = 25;
    pub(super) const TEXEL: u32 = 7;
    pub(super) const TEXEL_AT_BASE: u32 = 26;
    pub(super) const TEXEL_OF_SAMPLE: u32 = 28;
    pub(super) const SAMPLE_PLACES: u32 = 29;
    pub(super) const GATHER: u32 = 8;
    pub(super) const GATHER_COMPARED: u32 = 16;
    pub(super) const GATHER_MOVED: u32 = 17;
    pub(super) const GATHER_MOVED_COMPARED: u32 = 18;
    pub(super) const LEVEL: u32 = 9;
    pub(super) const SIZES: u32 = 10;
    pub(super) const SAMPLES: u32 = 11;

    /// The same with offsets known only when the shader runs, from generation Xe2 on.
    pub(super) const MOVED: u32 = 32;
    pub(super) const MOVED_COMPARED: u32 = 35;
    pub(super) const MOVED_BIASED: u32 = 33;
    pub(super) const MOVED_BIASED_COMPARED: u32 = 37;
    pub(super) const MOVED_AT_LEVEL: u32 = 34;
    pub(super) const MOVED_AT_LEVEL_COMPARED: u32 = 38;
    pub(super) const MOVED_BY_CHANGES: u32 = 36;
    pub(super) const MOVED_BY_CHANGES_COMPARED: u32 = 52;
    pub(super) const MOVED_AT_BASE: u32 = 56;
    pub(super) const MOVED_AT_BASE_COMPARED: u32 = 57;
    pub(super) const NEW_GATHER_MOVED: u32 = 40;
    pub(super) const NEW_GATHER_MOVED_COMPARED: u32 = 48;
}

/// One message to the sampler.
struct Asked {
    kind: u32,
    /// A word for each lane, in the message's order.
    words: Vec<Operand>,
    /// The offsets and the component gathered, as the header has them.
    control: u32,
    /// Whether only the low half of each word is sent.
    is_half: bool,
}

impl Asked {
    const fn new(kind: u32, words: Vec<Operand>) -> Self {
        Self {
            kind,
            words,
            control: 0,
            is_half: false,
        }
    }
}

/// How the level is chosen.
enum Way {
    Own,
    Bias(Operand),
    Level(Operand),
    /// How each axis changes across and down.
    Changes(Vec<[Operand; 2]>),
    Base,
}

/// One 16-bit half of a word.
pub(super) const fn half_of(word: Operand, is_high: bool) -> Operand {
    let at = is_high as u16 * 16;
    match word {
        Operand::Bits(bits, _) => Operand::half((bits >> at) as u16),
        Operand::Region(region) => {
            Operand::of(region.register, Type::U16).after(region.byte + at / 8)
        }
        other => other,
    }
}

impl Selector<'_> {
    fn read_all(&mut self, values: &[Value]) -> Vec<Operand> {
        values
            .iter()
            .map(|&value| self.read(value, Type::U32))
            .collect()
    }

    /// The offsets as the header has them, where they are known and fit.
    fn header_offset(&self, offset: &[Value]) -> Option<u32> {
        const PLACES: [u32; 3] = [8, 4, 0];
        let mut bits = 0;
        for (&value, at) in offset.iter().zip(PLACES) {
            let texels = self.known[value.index()]? as i32;
            if !(-8..=7).contains(&texels) {
                return None;
            }
            bits |= (texels as u32 & 0xF) << at;
        }
        Some(bits)
    }

    /// Whole numbers side by side, `bits` for each.
    fn packed_offset(&mut self, offset: &[Value], bits: u32) -> Operand {
        let most = (1 << bits) - 1;
        let mut packed = Operand::ZERO;
        for (at, &value) in (0..).step_by(bits as usize).zip(offset) {
            let texels = self.read(value, Type::U32);
            let part = self.by_lane(Opcode::And, &[texels, Operand::word(most)]);
            let part = Operand::of(part, Type::U32);
            let part = self.by_lane(Opcode::Shl, &[part, Operand::word(at)]);
            let part = Operand::of(part, Type::U32);
            packed = match packed {
                Operand::Bits(..) => part,
                _ => Operand::of(self.by_lane(Opcode::Or, &[part, packed]), Type::U32),
            };
        }
        packed
    }

    /// `word` with its lowest `bits` replaced by `low`.
    fn with_low_bits(&mut self, word: Operand, low: Operand, bits: u32) -> Operand {
        let kept = self.by_lane(Opcode::And, &[word, Operand::word(u32::MAX << bits)]);
        let both = [Operand::of(kept, Type::U32), low];
        Operand::of(self.by_lane(Opcode::Or, &both), Type::U32)
    }

    /// The whole number nearest to a layer given as a float, in `bits`.
    fn whole_layer(&mut self, layer: Operand, bits: u32) -> Operand {
        let most = Operand::Bits((1 << bits) - 1, Type::S32);
        let float = layer.read_as(Type::F32);
        let nearest = self.compute(Opcode::Rnde, Type::F32, VECTOR, &[float]);
        let nearest = Operand::of(nearest, Type::F32);
        let whole = self.compute(Opcode::Mov, Type::S32, VECTOR, &[nearest]);
        let operands = [Operand::of(whole, Type::S32), Operand::Bits(0, Type::S32)];
        let whole = self.extreme(Condition::GreaterEqual, Type::S32, VECTOR, &operands);
        let operands = [Operand::of(whole, Type::S32), most];
        let whole = self.extreme(Condition::Less, Type::S32, VECTOR, &operands);
        Operand::of(whole, Type::U32)
    }

    /// Offsets above a layer of 12 bits.
    fn offset_and_layer(&mut self, offset: Operand, layer: Option<Operand>) -> Operand {
        const LAYER_BITS: u32 = 12;
        let above = self.by_lane(Opcode::Shl, &[offset, Operand::word(LAYER_BITS)]);
        let above = Operand::of(above, Type::U32);
        match layer {
            Some(layer) => {
                let layer = self.whole_layer(layer, LAYER_BITS);
                Operand::of(self.by_lane(Opcode::Or, &[above, layer]), Type::U32)
            }
            None => above,
        }
    }

    fn way_of(&mut self, level: Level) -> Way {
        match level {
            Level::Implicit if self.shader.stage == Stage::Vertex => Way::Base,
            Level::Implicit => Way::Own,
            Level::Base => Way::Base,
            Level::Bias(bias) => Way::Bias(self.read(bias, Type::U32)),
            Level::Explicit(level) if self.known[level.index()] == Some(0) => Way::Base,
            Level::Explicit(level) => Way::Level(self.read(level, Type::U32)),
            Level::Gradient(across, down) => {
                let across = self.read_all(across.as_slice());
                let down = self.read_all(down.as_slice());
                Way::Changes(
                    across
                        .into_iter()
                        .zip(down)
                        .map(<[Operand; 2]>::from)
                        .collect(),
                )
            }
        }
    }

    fn asked_filter(&mut self, sample: &Sample) -> Asked {
        const PACKED_LAYER_BITS: u32 = 9;
        const AXES_WITH_LAYER: usize = 4;
        let is_new = self.generation().is_xe2();
        let mut place = self.read_all(sample.coordinates.as_slice());
        let least = sample.least_level.map(|level| self.read(level, Type::U32));
        let compared = sample.compare.map(|value| self.read(value, Type::U32));
        let mut words: Vec<Operand> = compared.into_iter().collect();
        let first = words.len();
        let choose = |plain, compared| if first == 0 { plain } else { compared };
        let mut way = self.way_of(sample.level);
        let Some(control) = self.header_offset(sample.offset.as_slice()) else {
            return self.asked_moved(sample, &place, words, way, least);
        };
        if is_new
            && place.len() == AXES_WITH_LAYER
            && let Way::Bias(level) | Way::Level(level) = &mut way
            && let Some(layer) = place.pop()
        {
            let layer = self.whole_layer(layer, PACKED_LAYER_BITS);
            *level = self.with_low_bits(*level, layer, PACKED_LAYER_BITS);
        }
        let mut most = AXES_WITH_LAYER;
        let kind = match way {
            Way::Own => {
                words.extend(place);
                choose(asking::SAMPLE, asking::SAMPLE_COMPARED)
            }
            Way::Bias(bias) => {
                words.push(bias);
                words.extend(place);
                most = if is_new { 4 } else { 5 };
                choose(asking::BIASED, asking::BIASED_COMPARED)
            }
            Way::Level(level) => {
                words.push(level);
                words.extend(place);
                choose(asking::AT_LEVEL, asking::AT_LEVEL_COMPARED)
            }
            Way::Base => {
                words.extend(place);
                choose(asking::AT_BASE, asking::AT_BASE_COMPARED)
            }
            Way::Changes(changes) => {
                most = 7;
                let layer = place.get(changes.len()).copied();
                for (axis, change) in place.iter().zip(&changes) {
                    words.push(*axis);
                    words.extend(change);
                }
                if is_new && first == 1 && (layer.is_some() || least.is_some()) {
                    let level = least.unwrap_or(Operand::ZERO);
                    let layer = layer.unwrap_or(Operand::ZERO);
                    let layer = self.whole_layer(layer, PACKED_LAYER_BITS);
                    words.resize(first + 6, Operand::ZERO);
                    words.push(self.with_low_bits(level, layer, PACKED_LAYER_BITS));
                    return Asked {
                        control,
                        ..Asked::new(asking::BY_CHANGES_COMPARED, words)
                    };
                }
                words.extend(layer);
                choose(asking::BY_CHANGES, asking::BY_CHANGES_COMPARED)
            }
        };
        if let Some(least) = least {
            words.resize(first + most, Operand::ZERO);
            words.push(least);
        }
        Asked {
            control,
            ..Asked::new(kind, words)
        }
    }

    /// Sampling with offsets each lane may have its own of; `words` has what is compared.
    fn asked_moved(
        &mut self,
        sample: &Sample,
        place: &[Operand],
        mut words: Vec<Operand>,
        way: Way,
        least: Option<Operand>,
    ) -> Asked {
        const OFFSET_BITS: u32 = 4;
        const ALL_OFFSET_BITS: u32 = 12;
        let first = words.len();
        let choose = |plain, compared| if first == 0 { plain } else { compared };
        let offset = self.packed_offset(sample.offset.as_slice(), OFFSET_BITS);
        let layer = place.get(2).copied();
        let three = |words: &mut Vec<Operand>| {
            words.extend_from_slice(place);
            words.resize(words.len() + 3 - place.len(), Operand::ZERO);
        };
        let two = |words: &mut Vec<Operand>| {
            let count = place.len().min(2);
            words.extend_from_slice(&place[..count]);
            words.resize(words.len() + 2 - count, Operand::ZERO);
        };
        let kind = match way {
            Way::Own | Way::Base => {
                if first == 0 {
                    three(&mut words);
                    words.push(offset);
                } else {
                    two(&mut words);
                    words.push(self.offset_and_layer(offset, layer));
                }
                match way {
                    Way::Own => choose(asking::MOVED, asking::MOVED_COMPARED),
                    _ => choose(asking::MOVED_AT_BASE, asking::MOVED_AT_BASE_COMPARED),
                }
            }
            Way::Bias(level) | Way::Level(level) => {
                words.push(self.with_low_bits(level, offset, ALL_OFFSET_BITS));
                three(&mut words);
                match way {
                    Way::Bias(_) => choose(asking::MOVED_BIASED, asking::MOVED_BIASED_COMPARED),
                    _ => choose(asking::MOVED_AT_LEVEL, asking::MOVED_AT_LEVEL_COMPARED),
                }
            }
            Way::Changes(changes) => {
                for (axis, change) in place.iter().zip(&changes) {
                    words.push(*axis);
                    words.extend(change);
                }
                words.resize(first + 6, Operand::ZERO);
                words.push(self.offset_and_layer(offset, layer));
                choose(asking::MOVED_BY_CHANGES, asking::MOVED_BY_CHANGES_COMPARED)
            }
        };
        words.extend(least);
        Asked::new(kind, words)
    }

    fn asked_gather(&mut self, sample: &Sample, component: u8) -> Asked {
        const COMPONENT_AT: u32 = 16;
        const OFFSET_BITS: u32 = 6;
        let is_other_level = match sample.level {
            Level::Implicit | Level::Base => false,
            Level::Explicit(level) => self.known[level.index()] != Some(0),
            _ => true,
        };
        if is_other_level {
            self.unsupported("gathering from another level than the first");
        }
        let place = self.read_all(sample.coordinates.as_slice());
        let compared = sample.compare.map(|value| self.read(value, Type::U32));
        let mut words: Vec<Operand> = compared.into_iter().collect();
        let is_compared = !words.is_empty();
        let choose = |plain, compared| if is_compared { compared } else { plain };
        let component = if is_compared { 0 } else { component };
        let mut control = u32::from(component) << COMPONENT_AT;
        let offset = sample.offset.as_slice();
        if let Some(known) = self.header_offset(offset) {
            control |= known;
            words.extend(place);
            return Asked {
                control,
                ..Asked::new(choose(asking::GATHER, asking::GATHER_COMPARED), words)
            };
        }
        let (axes, layer) = place.split_at(2.min(place.len()));
        words.extend_from_slice(axes);
        let kind = if self.generation().is_xe2() {
            let offset = self.packed_offset(offset, OFFSET_BITS);
            match is_compared {
                true => words.push(self.offset_and_layer(offset, layer.first().copied())),
                false => {
                    words.push(offset);
                    words.extend_from_slice(layer);
                }
            }
            choose(asking::NEW_GATHER_MOVED, asking::NEW_GATHER_MOVED_COMPARED)
        } else {
            words.extend(self.read_all(offset));
            words.extend_from_slice(layer);
            choose(asking::GATHER_MOVED, asking::GATHER_MOVED_COMPARED)
        };
        Asked {
            control,
            ..Asked::new(kind, words)
        }
    }

    fn asked_texel(&mut self, sample: &Sample) -> Asked {
        let mut words = self.read_all(sample.coordinates.as_slice());
        let level = match sample.level {
            Level::Explicit(level) if self.known[level.index()] != Some(0) => {
                self.read(level, Type::U32)
            }
            _ => return Asked::new(asking::TEXEL_AT_BASE, words),
        };
        words.resize(words.len().max(2), Operand::ZERO);
        words.insert(2, level);
        Asked::new(asking::TEXEL, words)
    }

    /// One sample's texel, by where the image says that sample's colour is kept.
    fn asked_sample_texel(&mut self, sample: &Sample, number: Value, surface: Register) -> Asked {
        let is_half = self.generation() >= Generation::Gfx12Half;
        let mut place = self.read_all(sample.coordinates.as_slice());
        place.resize(3, Operand::ZERO);
        place.push(Operand::ZERO);
        let places = Asked {
            is_half,
            ..Asked::new(asking::SAMPLE_PLACES, place.clone())
        };
        let count = if is_half { 4 } else { 2 };
        let (kept, _) = self.ask_sampler(&places, surface, None, count, false);
        let mut words = alloc::vec![self.read(number, Type::U32)];
        words.extend(kept);
        words.extend(place);
        Asked {
            is_half,
            ..Asked::new(asking::TEXEL_OF_SAMPLE, words)
        }
    }

    /// The low halves of `words`, each filling a register of its own.
    fn payload_of_halves(&mut self, words: &[Operand], (first, count): Lanes) -> Register {
        let bytes = self.generation().register_bytes();
        let result = self.aligned_register(words.len() as u8 * (bytes / 4));
        let parts: Vec<(Piece, Operand)> = (0..)
            .zip(words)
            .map(|(at, &word)| {
                let piece = Piece {
                    byte: at * u16::from(bytes),
                    kind: Type::U16,
                    every: 1,
                    first: 0,
                    lanes: count,
                };
                let half = match word.kind() {
                    Type::U16 => word,
                    _ => half_of(word, false),
                };
                (piece, half.from_lane(first))
            })
            .collect();
        self.push(gather(result, parts));
        result
    }

    /// The first registers of a message to the sampler, with its offsets and the sampler.
    fn sampler_header(&mut self, control: u32, sampler: Option<Register>) -> Register {
        let header = self.aligned_register(1);
        let mut parts = alloc::vec![zeroes(header.size)];
        if control != 0 {
            parts.push(word_at(2, Operand::word(control)));
        }
        if let Some(sampler) = sampler {
            parts.push(word_at(3, Operand::of(sampler, Type::U32)));
        }
        self.push(gather(header, parts));
        header
    }

    /// The message's descriptor for `count` lanes.
    fn sampler_message(&self, asked: &Asked, count: u8, surface: Register) -> Message {
        const KIND_AT: u32 = 12;
        const KIND_BITS: u32 = 5;
        const MORE_KIND_AT: u32 = 31;
        const LANES_AT: u32 = 17;
        const MORE_LANES_AT: u32 = 29;
        const HALVES: u32 = 4;
        let generation = self.generation();
        let mut lanes = u32::from(count / (generation.register_bytes() / 4));
        if asked.is_half {
            lanes |= HALVES;
        }
        let kind = (asked.kind & ((1 << KIND_BITS) - 1)) << KIND_AT
            | asked.kind >> KIND_BITS << MORE_KIND_AT;
        let lanes = (lanes & 3) << LANES_AT | lanes >> 2 << MORE_LANES_AT;
        Message {
            extended_by: Some(surface),
            is_surface_alone: generation.has_lsc(),
            ..Message::new(Unit::Sampler, BINDLESS | kind | lanes)
        }
    }

    /// Moves `count` words of `lanes`, one row after another from the start of `from`, to where
    /// each lane's own are.
    fn take_rows(&mut self, from: Register, to: Register, count: u8, (first, lanes): Lanes) {
        for word in 0..count {
            let byte = u16::from(word) * u16::from(lanes) * 4;
            let from = Operand::at(from, byte, Type::U32, Stride::every(1));
            let to = Operand::of(self.word_of(to, word), Type::U32).from_lane(first);
            self.push(IntelInstruction {
                first,
                is_updated: true,
                ..IntelInstruction::new(Opcode::Mov, lanes, to, &[from])
            });
        }
    }

    /// Sends what is `asked` and gives the first `count` words of the answer, with the lanes
    /// whose texels all were there where that is asked too.
    fn ask_sampler(
        &mut self,
        asked: &Asked,
        surface: Register,
        sampler: Option<Register>,
        count: u8,
        has_residency: bool,
    ) -> (Vec<Operand>, Option<Register>) {
        const SAYS_WHAT_IS_THERE: u32 = 1 << 23;
        let control = match has_residency {
            true => asked.control | SAYS_WHAT_IS_THERE,
            false => asked.control,
        };
        let needs_header = sampler.is_some()
            || control != 0
            || asked.kind == asking::SAMPLES
            || asked.kind == asking::TEXEL && self.generation() >= Generation::Xe3;
        let row = usize::from(self.shape.row());
        let registers = usize::from(needs_header) + asked.words.len() * row;
        let is_by_changes = matches!(asked.kind, asking::BY_CHANGES | asking::BY_CHANGES_COMPARED);
        let is_split = row > 1 && !asked.is_half && (registers > MOST_REGISTERS || is_by_changes);
        let runs: Vec<Lanes> = match is_split {
            true => self.halves().collect(),
            false => alloc::vec![self.all_lanes()],
        };
        let header = needs_header.then(|| self.sampler_header(control, sampler));
        let result = self.vector_register(count);
        let mut there: Option<Operand> = None;
        for lanes in runs {
            let words = match (&asked.words[..], asked.is_half) {
                ([], _) => None,
                (words, true) => Some(self.payload_of_halves(words, lanes)),
                (words, false) => {
                    let numbers: Vec<Vec<Operand>> =
                        words.iter().map(|&word| alloc::vec![word]).collect();
                    Some(self.payload(&numbers, lanes))
                }
            };
            let (first, second) = match (header, words) {
                (Some(header), words) => (header, words),
                (None, Some(words)) => (words, None),
                (None, None) => return (Vec::new(), None),
            };
            let mut message = self.sampler_message(asked, lanes.1, surface);
            message.has_header = needs_header;
            let is_direct = !is_split && !has_residency;
            let filled = count * lanes.1;
            let to = match is_direct {
                true => result,
                false => self.aligned_register(filled + u8::from(has_residency)),
            };
            self.push(IntelInstruction {
                first: lanes.0,
                ..IntelInstruction::send(lanes.1, message, Some(to), first, second)
            });
            if !is_direct {
                self.take_rows(to, result, count, lanes);
            }
            if has_residency {
                let bits = Operand::of(to.part(filled, 1), Type::U32);
                there = Some(self.more_lanes(there, bits, lanes));
            }
        }
        let words = (0..count)
            .map(|word| Operand::of(self.word_of(result, word), Type::U32))
            .collect();
        let there = there.map(|bits| {
            let half = half_of(bits, false);
            self.combine(Opcode::Mov, &[half])
        });
        (words, there)
    }

    /// The lanes in `known` and those `bits` has for `lanes`.
    fn more_lanes(&mut self, known: Option<Operand>, bits: Operand, lanes: Lanes) -> Operand {
        let (first, count) = lanes;
        let own = Operand::word((1 << count) - 1);
        let bits = self.shared(Opcode::And, &[bits, own]);
        let bits = Operand::of(bits, Type::U32);
        let Some(known) = known else {
            return bits;
        };
        let moved = self.shared(Opcode::Shl, &[bits, Operand::word(first.into())]);
        let both = [known, Operand::of(moved, Type::U32)];
        Operand::of(self.shared(Opcode::Or, &both), Type::U32)
    }

    pub(super) fn sample(&mut self, results: Results, sample: &Sample) {
        let given = results.count - u32::from(sample.residency);
        let is_used = |index: &u32| {
            results
                .get(*index)
                .is_some_and(|value| self.uses[value.index()] > 0)
        };
        let count = (0..given).rev().find(is_used).map_or(1, |last| last + 1) as u8;
        let of_sample = match sample.kind {
            SampleKind::Fetch => sample.sample,
            _ => None,
        };
        let asked = match (sample.kind, of_sample) {
            (_, Some(_)) => None,
            (SampleKind::Filter, _) => Some(self.asked_filter(sample)),
            (SampleKind::Fetch, _) => Some(self.asked_texel(sample)),
            (SampleKind::Gather(component), _) => Some(self.asked_gather(sample, component)),
            (SampleKind::QueryLevel, _) => {
                let place = self.read_all(sample.coordinates.as_slice());
                Some(Asked::new(asking::LEVEL, place))
            }
        };
        let mut resources = alloc::vec![&sample.image];
        resources.extend(sample.sampler.as_ref());
        self.with_descriptors(&resources, |this, names| {
            let surface = names[0];
            let asked = match (asked, of_sample) {
                (Some(asked), _) => asked,
                (None, Some(number)) => this.asked_sample_texel(sample, number, surface),
                (None, None) => return,
            };
            let sampler = names.get(1).copied();
            let (words, there) =
                this.ask_sampler(&asked, surface, sampler, count, sample.residency);
            for (value, word) in results.iter().zip(words) {
                if let Some(register) = word.register() {
                    this.keep(value, register);
                }
            }
            if let Some(there) = there
                && let Some(value) = results.get(results.count - 1)
            {
                this.keep_truth(value, there);
            }
        });
    }

    /// Notes the lanes in which `value` holds, whether it is a truth or a word.
    pub(super) fn keep_truth(&mut self, value: Value, mask: Register) {
        if self.width(value) == Width::Bool {
            self.keep_mask(value, mask);
            return;
        }
        let word = self.select(mask, Type::U32, Operand::word(1), Operand::ZERO);
        self.keep(value, word);
    }

    pub(super) fn query_image(
        &mut self,
        results: Results,
        image: &Resource,
        shape: ImageShape,
        query: ImageQuery,
        level: Option<Value>,
    ) {
        const LEVELS_WORD: usize = 3;
        let asked = match query {
            ImageQuery::Samples => Asked::new(asking::SAMPLES, Vec::new()),
            _ => {
                let level = level.map_or(Operand::ZERO, |level| self.read(level, Type::U32));
                Asked::new(asking::SIZES, alloc::vec![level])
            }
        };
        self.with_descriptors(&[image], |this, names| {
            let count = match query {
                ImageQuery::Levels => LEVELS_WORD as u8 + 1,
                ImageQuery::Samples => 1,
                ImageQuery::Size => results.count as u8,
            };
            let (mut words, _) = this.ask_sampler(&asked, names[0], None, count, false);
            if query == ImageQuery::Levels {
                words.drain(..LEVELS_WORD);
            }
            let has_faces = shape.dimension == Dimension::Cube && shape.arrayed;
            if has_faces
                && query == ImageQuery::Size
                && let Some(layers) = words.get_mut(2)
            {
                let inverse = Operand::word(CUBE_FACES_INVERSE);
                let high = this.by_lane(Opcode::PMulHigh, &[*layers, inverse]);
                let high = Operand::of(high, Type::U32);
                let cubes = this.by_lane(Opcode::Shr, &[high, Operand::word(2)]);
                *layers = Operand::of(cubes, Type::U32);
            }
            this.keep_words(results, &words);
        });
    }

    /// The runs of lanes a message for single texels takes.
    fn texel_runs(&self) -> Vec<Lanes> {
        match self.generation().is_xe2() {
            true => alloc::vec![self.all_lanes()],
            false => self.halves().collect(),
        }
    }

    /// A message for the texels of `surface`: the memory unit's operation, or the data port's
    /// kind and control for the half of the lanes that starts at `first`.
    fn texel_message(&self, surface: Register, descriptor: u32) -> Message {
        let has_lsc = self.generation().has_lsc();
        let message = match has_lsc {
            true => Message::new(Unit::Images, descriptor | lsc::ADDRESS_32 | lsc::BINDLESS),
            false => Message::new(Unit::Data1, descriptor | BINDLESS),
        };
        Message {
            extended_by: Some(surface),
            is_surface_alone: has_lsc,
            ..message
        }
    }

    /// The descriptor that moves the first `count` components of each lane's texel.
    fn components_descriptor(&self, count: u8, is_store: bool, access: Access, first: u8) -> u32 {
        const COMPONENTS_AT: u32 = 12;
        if self.generation().has_lsc() {
            let operation = match is_store {
                true => lsc::STORE_MASKED,
                false => lsc::LOAD_MASKED,
            };
            let components = ((1 << count) - 1) << COMPONENTS_AT;
            let cache = lsc::cache(self.generation(), reach_of(access));
            return operation | components | lsc::DATA_32 | cache;
        }
        let kind = match is_store {
            true => port::TYPED_WRITE,
            false => port::TYPED_READ,
        };
        let missing = 0xF & 0xF << count;
        let half = 1 + u32::from(first / 8);
        port::message(kind, missing | half << 4, 0)
    }

    fn texel_place(&mut self, access: &ImageAccess) -> Vec<Vec<Operand>> {
        if access.sample.is_some() {
            self.unsupported("a sample of an image that is written");
        }
        self.read_all(access.coordinates.as_slice())
            .into_iter()
            .map(|word| alloc::vec![word])
            .collect()
    }

    pub(super) fn read_image(&mut self, results: Results, access: &ImageAccess) {
        let place = self.texel_place(access);
        let count = results.count as u8;
        self.with_descriptors(&[&access.image], |this, names| {
            let to = this.vector_register(count);
            for lanes in this.texel_runs() {
                let at = this.payload(&place, lanes);
                let descriptor = this.components_descriptor(count, false, access.access, lanes.0);
                let message = this.texel_message(names[0], descriptor);
                let is_all = lanes == this.all_lanes();
                let taken = match is_all {
                    true => to,
                    false => this.aligned_register(count * lanes.1),
                };
                this.push(IntelInstruction {
                    first: lanes.0,
                    ..IntelInstruction::send(lanes.1, message, Some(taken), at, None)
                });
                if !is_all {
                    this.take_rows(taken, to, count, lanes);
                }
            }
            let words: Vec<Operand> = (0..count)
                .map(|word| Operand::of(this.word_of(to, word), Type::U32))
                .collect();
            this.keep_words(results, &words);
        });
    }

    pub(super) fn write_image(&mut self, access: &ImageAccess, values: &[Value]) {
        let place = self.texel_place(access);
        let data: Vec<Vec<Operand>> = self
            .read_all(values)
            .into_iter()
            .map(|word| alloc::vec![word])
            .collect();
        let count = values.len() as u8;
        self.with_descriptors(&[&access.image], |this, names| {
            for lanes in this.texel_runs() {
                let at = this.payload(&place, lanes);
                let given = this.payload(&data, lanes);
                let descriptor = this.components_descriptor(count, true, access.access, lanes.0);
                let message = this.texel_message(names[0], descriptor);
                let store = IntelInstruction {
                    first: lanes.0,
                    ..IntelInstruction::send(lanes.1, message, None, at, Some(given))
                };
                let store = this.in_live_lanes(store);
                this.push(store);
            }
        });
    }

    pub(super) fn atomic_image(
        &mut self,
        result: Option<Value>,
        image: &ImageAccess,
        operation: AtomicOperation,
        value: Value,
        compare: Option<Value>,
    ) {
        let mut coherent = image.clone();
        coherent.access.coherent = true;
        match (operation, result) {
            (AtomicOperation::Load, Some(first)) => {
                self.read_image(Results { first, count: 1 }, &coherent);
                return;
            }
            (AtomicOperation::Load, None) => return,
            (AtomicOperation::Store, _) => {
                self.write_image(&coherent, &[value]);
                return;
            }
            _ => {}
        }
        let place = self.texel_place(image);
        let is_wide = self.width(value) == Width::W64;
        let words = if is_wide { 2 } else { 1 };
        let data = self.atomic_data(operation, value, compare);
        let wanted = result.filter(|result| self.uses[result.index()] > 0);
        self.with_descriptors(&[&image.image], |this, names| {
            let old = wanted.map(|_| this.vector_register(words));
            for lanes in this.texel_runs() {
                let Some(descriptor) =
                    this.texel_atomic(operation, is_wide, old.is_some(), lanes.0)
                else {
                    this.unsupported("an atomic operation on images the generation lacks");
                    return;
                };
                let at = this.payload(&place, lanes);
                let given = this.payload(&data, lanes);
                let message = this.texel_message(names[0], descriptor);
                let is_direct = lanes == this.all_lanes() && !is_wide;
                let to = old.map(|old| match is_direct {
                    true => old,
                    false => this.aligned_register(words * lanes.1),
                });
                let own = IntelInstruction {
                    first: lanes.0,
                    ..IntelInstruction::send(lanes.1, message, to, at, Some(given))
                };
                let own = this.in_live_lanes(own);
                this.push(own);
                match (to, old) {
                    (Some(to), Some(old)) if is_wide => this.take_wide(to, old, lanes),
                    (Some(to), Some(old)) if !is_direct => this.take_rows(to, old, 1, lanes),
                    _ => {}
                }
            }
            if let Some(result) = wanted
                && let Some(old) = old
            {
                this.keep(result, old);
            }
        });
    }

    fn texel_atomic(
        &self,
        operation: AtomicOperation,
        is_wide: bool,
        has_old: bool,
        first: u8,
    ) -> Option<u32> {
        if self.generation().has_lsc() {
            let data = if is_wide { lsc::DATA_64 } else { lsc::DATA_32 };
            let cache = lsc::cache(self.generation(), lsc::Reach::Far);
            return Some(lsc_atomic(operation) | data | cache);
        }
        let (number, is_float) = port_atomic(operation)?;
        if is_float || is_wide {
            return None;
        }
        let control = number | u32::from(has_old) << 5 | u32::from(first / 8) << 4;
        Some(port::message(port::TYPED_ATOMIC, control, 0))
    }
}
