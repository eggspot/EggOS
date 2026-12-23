//! Images: sampling, reading, writing and asking about them.

use super::Generation;
use super::encode::is_filtered;
use super::instruction::{AmdInstruction, Details, Operand, Reach, SCALAR, VECTOR};
use super::opcodes::Opcode;
use super::select::{Selector, units};
use crate::ir::{
    AtomicOperation, Dimension, ImageAccess, ImageQuery, ImageShape, Level, Resource, Results,
    Sample, SampleKind, Value, Width,
};
use crate::machine::Register;
use alloc::vec::Vec;

const ZERO: Operand = Operand::small(0);
const IMAGE_WORDS: u8 = 8;
const SAMPLER_WORDS: u8 = 4;
const BUFFER_WORDS: u8 = 4;
const CUBE_FACES: u32 = 6;

/// The load of a texel of so many components from a buffer with a format.
pub(super) const fn typed_load(count: u8) -> Opcode {
    match count {
        1 => Opcode::BufferLoadFormatX,
        2 => Opcode::BufferLoadFormatXy,
        3 => Opcode::BufferLoadFormatXyz,
        _ => Opcode::BufferLoadFormatXyzw,
    }
}

const fn typed_store(count: u8) -> Opcode {
    match count {
        1 => Opcode::BufferStoreFormatX,
        2 => Opcode::BufferStoreFormatXy,
        3 => Opcode::BufferStoreFormatXyz,
        _ => Opcode::BufferStoreFormatXyzw,
    }
}

/// How the level is chosen, as the instructions tell it apart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Own,
    Gradient,
    Explicit,
    Bias,
    Base,
}

/// The sampling instructions of one way to choose the level: plain, with an offset, with a
/// least level, and with both.
type Family = [Option<Opcode>; 4];

const fn family(is_gather: bool, is_compared: bool, way: Way) -> Family {
    use Opcode as O;
    const fn all(plain: O, offset: O, least: O, both: O) -> Family {
        [Some(plain), Some(offset), Some(least), Some(both)]
    }
    const fn two(plain: O, offset: O) -> Family {
        [Some(plain), Some(offset), None, None]
    }
    match (is_gather, is_compared, way) {
        (false, false, Way::Own) => all(
            O::ImageSample,
            O::ImageSampleO,
            O::ImageSampleCl,
            O::ImageSampleClO,
        ),
        (false, false, Way::Gradient) => all(
            O::ImageSampleD,
            O::ImageSampleDO,
            O::ImageSampleDCl,
            O::ImageSampleDClO,
        ),
        (false, false, Way::Explicit) => two(O::ImageSampleL, O::ImageSampleLO),
        (false, false, Way::Bias) => all(
            O::ImageSampleB,
            O::ImageSampleBO,
            O::ImageSampleBCl,
            O::ImageSampleBClO,
        ),
        (false, false, Way::Base) => two(O::ImageSampleLz, O::ImageSampleLzO),
        (false, true, Way::Own) => all(
            O::ImageSampleC,
            O::ImageSampleCO,
            O::ImageSampleCCl,
            O::ImageSampleCClO,
        ),
        (false, true, Way::Gradient) => all(
            O::ImageSampleCD,
            O::ImageSampleCDO,
            O::ImageSampleCDCl,
            O::ImageSampleCDClO,
        ),
        (false, true, Way::Explicit) => two(O::ImageSampleCL, O::ImageSampleCLO),
        (false, true, Way::Bias) => all(
            O::ImageSampleCB,
            O::ImageSampleCBO,
            O::ImageSampleCBCl,
            O::ImageSampleCBClO,
        ),
        (false, true, Way::Base) => two(O::ImageSampleCLz, O::ImageSampleCLzO),
        (true, _, Way::Gradient) => [None; 4],
        (true, false, Way::Own) => all(
            O::ImageGather4,
            O::ImageGather4O,
            O::ImageGather4Cl,
            O::ImageGather4ClO,
        ),
        (true, false, Way::Explicit) => two(O::ImageGather4L, O::ImageGather4LO),
        (true, false, Way::Bias) => all(
            O::ImageGather4B,
            O::ImageGather4BO,
            O::ImageGather4BCl,
            O::ImageGather4BClO,
        ),
        (true, false, Way::Base) => two(O::ImageGather4Lz, O::ImageGather4LzO),
        (true, true, Way::Own) => all(
            O::ImageGather4C,
            O::ImageGather4CO,
            O::ImageGather4CCl,
            O::ImageGather4CClO,
        ),
        (true, true, Way::Explicit) => two(O::ImageGather4CL, O::ImageGather4CLO),
        (true, true, Way::Bias) => all(
            O::ImageGather4CB,
            O::ImageGather4CBO,
            O::ImageGather4CBCl,
            O::ImageGather4CBClO,
        ),
        (true, true, Way::Base) => two(O::ImageGather4CLz, O::ImageGather4CLzO),
    }
}

/// The hardware's number for a shape.
const fn dimension_of(shape: ImageShape) -> u8 {
    match (shape.dimension, shape.arrayed, shape.multisampled) {
        (Dimension::Two, false, true) => 6,
        (Dimension::Two, true, true) => 7,
        (Dimension::One, false, _) => 0,
        (Dimension::Three, ..) => 2,
        (Dimension::Cube, ..) => 3,
        (Dimension::One, true, _) => 4,
        (Dimension::Two, true, _) => 5,
        _ => 1,
    }
}

const fn image_atomic(operation: AtomicOperation) -> Option<Opcode> {
    Some(match operation {
        AtomicOperation::IAdd => Opcode::ImageAtomicAdd,
        AtomicOperation::UMin => Opcode::ImageAtomicUmin,
        AtomicOperation::UMax => Opcode::ImageAtomicUmax,
        AtomicOperation::SMin => Opcode::ImageAtomicSmin,
        AtomicOperation::SMax => Opcode::ImageAtomicSmax,
        AtomicOperation::And => Opcode::ImageAtomicAnd,
        AtomicOperation::Or => Opcode::ImageAtomicOr,
        AtomicOperation::Xor => Opcode::ImageAtomicXor,
        AtomicOperation::Exchange => Opcode::ImageAtomicSwap,
        AtomicOperation::CompareExchange => Opcode::ImageAtomicCmpswap,
        AtomicOperation::FMin => Opcode::ImageAtomicFmin,
        AtomicOperation::FMax => Opcode::ImageAtomicFmax,
        AtomicOperation::FAdd | AtomicOperation::Load | AtomicOperation::Store => return None,
    })
}

/// Which components an instruction gives, and which of them each result is.
struct Asked {
    components: u8,
    /// Words of data for each result, by the place of the first.
    places: Vec<Option<u8>>,
    words: u8,
}

impl Selector<'_> {
    /// The registers an image instruction finds its address in.
    fn addresses(&mut self, opcode: Opcode, words: &[Operand]) -> Vec<Operand> {
        let count = words.len();
        let slots = match self.generation() {
            Generation::Gfx9 => 1,
            Generation::Gfx10 if count > 5 => 1,
            Generation::Gfx10_3 if count > 13 => 1,
            Generation::Gfx10 | Generation::Gfx10_3 => count,
            Generation::Gfx12 if is_filtered(opcode) => 4,
            _ => 5,
        };
        if slots >= count {
            return words
                .iter()
                .map(|&word| self.to_vector(word).into())
                .collect();
        }
        let (apart, together) = words.split_at(slots - 1);
        let mut addresses: Vec<Operand> = apart
            .iter()
            .map(|&word| self.to_vector(word).into())
            .collect();
        addresses.push(self.join(VECTOR, together).into());
        addresses
    }

    fn image_details(&self, shape: ImageShape, components: u8, reach: Reach) -> Details {
        Details {
            components,
            dimension: dimension_of(shape),
            is_layered: shape.arrayed || shape.dimension == Dimension::Cube,
            reach,
            ..Details::NONE
        }
    }

    /// Which components of a texel the shader uses.
    fn asked(&self, results: Results, texel: usize) -> Asked {
        let mut asked = Asked {
            components: 0,
            places: Vec::with_capacity(results.count as usize),
            words: 0,
        };
        for (place, value) in results.iter().enumerate() {
            let is_texel = place < texel;
            if !is_texel || self.uses[value.index()] == 0 {
                asked.places.push(None);
                continue;
            }
            asked.places.push(Some(asked.words));
            let size = units(self.width(value));
            asked.words += size;
            asked.components |= match size {
                2 => 3,
                _ => 1 << place,
            };
        }
        if asked.words == 0 {
            asked.components = 1;
            asked.words = 1;
        }
        asked
    }

    /// Adds an instruction that reads texels, and hands out what it gives.
    fn load_texel(
        &mut self,
        results: Results,
        asked: &Asked,
        has_residency: bool,
        mut load: AmdInstruction,
    ) {
        let size = asked.words + u8::from(has_residency);
        let to = self.vector_register(size);
        if has_residency {
            let mut moves = Vec::with_capacity(usize::from(size));
            for unit in 0..size {
                moves.push(self.move_word(to.part(unit, 1), ZERO));
            }
            self.moves(moves);
            load.details.says_resident = true;
            load.details.is_updated = true;
        }
        load.result = Some(to);
        self.push(load);
        for (value, place) in results.iter().zip(&asked.places) {
            if let &Some(place) = place {
                let size = units(self.width(value));
                self.keep(value, to.part(place, size));
            }
        }
        if has_residency && let Some(last) = results.iter().next_back() {
            let missing: Operand = to.part(size - 1, 1).into();
            if self.width(last) == Width::Bool {
                let mask = self.compare(Opcode::VCmpEqU32, &[ZERO, missing], Details::NONE);
                self.hold(last, super::select::Held::Mask(mask));
            } else {
                self.keep(last, to.part(size - 1, 1));
            }
        }
    }

    pub(super) fn sample(&mut self, results: Results, sample: &Sample) {
        if sample.shape.dimension == Dimension::Buffer {
            let index = sample.coordinates.as_slice()[0];
            self.read_typed(results, &sample.image, index, sample.residency, Reach::Near);
            return;
        }
        let texel = results.count as usize - usize::from(sample.residency);
        let mut words: Vec<Operand> = Vec::new();
        for &offset in sample.offset.as_slice() {
            words.push(self.read(offset));
        }
        let is_gather = matches!(sample.kind, SampleKind::Gather(_));
        let has_quads = !matches!(self.shader.stage, crate::ir::Stage::Vertex);
        let (way, last) = match sample.level {
            Level::Implicit if is_gather || !has_quads => (Way::Base, None),
            Level::Implicit => (Way::Own, None),
            Level::Base => (Way::Base, None),
            Level::Explicit(level) => (Way::Explicit, Some(level)),
            Level::Bias(bias) => {
                words.push(self.read(bias));
                (Way::Bias, None)
            }
            Level::Gradient(..) => (Way::Gradient, None),
        };
        if let Some(compare) = sample.compare {
            words.push(self.read(compare));
        }
        if let Level::Gradient(across, down) = sample.level {
            for &change in across.as_slice().iter().chain(down.as_slice()) {
                words.push(self.read(change));
            }
        }
        for &axis in sample.coordinates.as_slice() {
            words.push(self.read(axis));
        }
        let least = sample.least_level.filter(|_| last.is_none());
        for value in last.into_iter().chain(least).chain(sample.sample) {
            words.push(self.read(value));
        }
        let (opcode, asked) = match sample.kind {
            SampleKind::QueryLevel => {
                let asked = Asked {
                    components: 3,
                    places: alloc::vec![Some(0), Some(1)],
                    words: 2,
                };
                (Opcode::ImageGetLod, asked)
            }
            SampleKind::Fetch => {
                let opcode = match last {
                    Some(_) => Opcode::ImageLoadMip,
                    None => Opcode::ImageLoad,
                };
                (opcode, self.asked(results, texel))
            }
            SampleKind::Filter | SampleKind::Gather(_) => {
                let place = usize::from(!sample.offset.as_slice().is_empty())
                    + 2 * usize::from(least.is_some());
                let Some(opcode) = family(is_gather, sample.compare.is_some(), way)[place] else {
                    self.unsupported("a way of sampling");
                    return;
                };
                let asked = match sample.kind {
                    SampleKind::Gather(component) => Asked {
                        components: match sample.compare {
                            Some(_) => 1,
                            None => 1 << component,
                        },
                        places: (0..texel as u8).map(Some).collect(),
                        words: 4,
                    },
                    _ => self.asked(results, texel),
                };
                (opcode, asked)
            }
        };
        let addresses = self.addresses(opcode, &words);
        let details = self.image_details(sample.shape, asked.components, Reach::Near);
        let mut resources = alloc::vec![(&sample.image, IMAGE_WORDS)];
        if let Some(sampler) = &sample.sampler {
            resources.push((sampler, SAMPLER_WORDS));
        }
        let has_residency = sample.residency;
        self.with_descriptors(&resources, |this, descriptors| {
            let sampler = descriptors
                .get(1)
                .map_or(Operand::None, |&sampler| sampler.into());
            let mut operands = alloc::vec![descriptors[0].into(), sampler, Operand::None];
            operands.extend_from_slice(&addresses);
            let load = AmdInstruction {
                details,
                ..AmdInstruction::new(opcode, None, &operands)
            };
            this.load_texel(results, &asked, has_residency, load);
        });
    }

    /// Reads a texel of a buffer with a format.
    fn read_typed(
        &mut self,
        results: Results,
        image: &Resource,
        index: Value,
        has_residency: bool,
        reach: Reach,
    ) {
        let texel = results.count as usize - usize::from(has_residency);
        let mut places = Vec::new();
        let mut words = 0;
        for value in results.iter().take(texel) {
            places.push(Some(words));
            words += units(self.width(value));
        }
        places.resize(results.count as usize, None);
        let asked = Asked {
            components: 0,
            places,
            words,
        };
        let lane = self.read_vector(index);
        self.with_descriptors(&[(image, BUFFER_WORDS)], |this, descriptors| {
            let load = AmdInstruction {
                details: Details {
                    has_index: true,
                    reach,
                    ..Details::NONE
                },
                ..AmdInstruction::new(
                    typed_load(words),
                    None,
                    &[descriptors[0].into(), lane.into(), Operand::None],
                )
            };
            this.load_texel(results, &asked, has_residency, load);
        });
    }

    fn texel_place(&mut self, access: &ImageAccess) -> Vec<Operand> {
        let mut words: Vec<Operand> = access
            .coordinates
            .as_slice()
            .iter()
            .map(|&axis| self.read(axis))
            .collect();
        words.extend(access.sample.map(|sample| self.read(sample)));
        words
    }

    fn reach_of_image(access: &ImageAccess) -> Reach {
        match access.access.coherent || access.access.volatile {
            true => Reach::Device,
            false => Reach::Near,
        }
    }

    pub(super) fn read_image(&mut self, results: Results, access: &ImageAccess) {
        let reach = Self::reach_of_image(access);
        if access.shape.dimension == Dimension::Buffer {
            let index = access.coordinates.as_slice()[0];
            self.read_typed(results, &access.image, index, false, reach);
            return;
        }
        let words = self.texel_place(access);
        let addresses = self.addresses(Opcode::ImageLoad, &words);
        let asked = self.asked(results, results.count as usize);
        let details = self.image_details(access.shape, asked.components, reach);
        self.with_descriptors(&[(&access.image, IMAGE_WORDS)], |this, descriptors| {
            let mut operands = alloc::vec![descriptors[0].into(), Operand::None, Operand::None];
            operands.extend_from_slice(&addresses);
            let load = AmdInstruction {
                details,
                ..AmdInstruction::new(Opcode::ImageLoad, None, &operands)
            };
            this.load_texel(results, &asked, false, load);
        });
    }

    pub(super) fn write_image(&mut self, access: &ImageAccess, values: &[Value]) {
        let reach = Self::reach_of_image(access);
        let texel: Vec<Operand> = values.iter().flat_map(|&value| self.words(value)).collect();
        let data = self.join(VECTOR, &texel);
        if access.shape.dimension == Dimension::Buffer {
            let lane = self.read_vector(access.coordinates.as_slice()[0]);
            self.with_descriptors(&[(&access.image, BUFFER_WORDS)], |this, descriptors| {
                this.push(AmdInstruction {
                    details: Details {
                        has_index: true,
                        reach,
                        ..Details::NONE
                    },
                    ..AmdInstruction::new(
                        typed_store(data.size),
                        None,
                        &[
                            descriptors[0].into(),
                            lane.into(),
                            Operand::None,
                            data.into(),
                        ],
                    )
                });
            });
            return;
        }
        let words = self.texel_place(access);
        let addresses = self.addresses(Opcode::ImageStore, &words);
        let components = (1u8 << data.size.min(4)) - 1;
        let details = self.image_details(access.shape, components, reach);
        self.with_descriptors(&[(&access.image, IMAGE_WORDS)], |this, descriptors| {
            let mut operands = alloc::vec![descriptors[0].into(), Operand::None, data.into()];
            operands.extend_from_slice(&addresses);
            this.push(AmdInstruction {
                details,
                ..AmdInstruction::new(Opcode::ImageStore, None, &operands)
            });
        });
    }

    pub(super) fn atomic_image(
        &mut self,
        result: Option<Value>,
        access: &ImageAccess,
        operation: AtomicOperation,
        value: Value,
        compare: Option<Value>,
    ) {
        match operation {
            AtomicOperation::Load => {
                let mut access = access.clone();
                access.access.coherent = true;
                if let Some(first) = result {
                    self.read_image(Results { first, count: 1 }, &access);
                }
                return;
            }
            AtomicOperation::Store => {
                let mut access = access.clone();
                access.access.coherent = true;
                self.write_image(&access, &[value]);
                return;
            }
            _ => {}
        }
        let is_buffer = access.shape.dimension == Dimension::Buffer;
        let size = units(self.width(value));
        let opcode = match is_buffer {
            true => super::memory::buffer_atomic(operation, size == 2),
            false => image_atomic(operation),
        };
        let Some(opcode) = opcode else {
            self.unsupported("an atomic operation on images");
            return;
        };
        let mut given = self.words(value);
        if let Some(compare) = compare {
            given.extend(self.words(compare));
        }
        let is_wanted = result.is_some_and(|result| self.uses[result.index()] > 0);
        let components = (1u8 << given.len()) - 1;
        let words = self.texel_place(access);
        let (addresses, count) = match is_buffer {
            true => (alloc::vec![self.to_vector(words[0]).into()], BUFFER_WORDS),
            false => (self.addresses(opcode, &words), IMAGE_WORDS),
        };
        let details = match is_buffer {
            true => Details {
                has_index: true,
                ..Details::NONE
            },
            false => self.image_details(access.shape, components, Reach::Near),
        };
        self.with_descriptors(&[(&access.image, count)], |this, descriptors| {
            let data = this.join(VECTOR, &given);
            let descriptor = Operand::from(descriptors[0]);
            let mut operands = match is_buffer {
                true => alloc::vec![descriptor, addresses[0], Operand::None, data.into()],
                false => alloc::vec![descriptor, Operand::None, data.into()],
            };
            if !is_buffer {
                operands.extend_from_slice(&addresses);
            }
            let old = data.part(0, size);
            this.push(AmdInstruction {
                result: is_wanted.then_some(old),
                details: Details {
                    gives_old: is_wanted,
                    ..details
                },
                ..AmdInstruction::new(opcode, None, &operands)
            });
            if is_wanted && let Some(result) = result {
                this.keep(result, old);
            }
        });
    }

    pub(super) fn query_image(
        &mut self,
        results: Results,
        image: &Resource,
        shape: ImageShape,
        query: ImageQuery,
        level: Option<Value>,
    ) {
        const ELEMENTS_WORD: u8 = 2;
        if shape.dimension == Dimension::Buffer {
            self.with_descriptors(&[(image, BUFFER_WORDS)], |this, descriptors| {
                this.keep(results.first, descriptors[0].part(ELEMENTS_WORD, 1));
            });
            return;
        }
        if query == ImageQuery::Samples {
            self.query_samples(results.first, image);
            return;
        }
        let level = match level {
            Some(level) => self.read_vector(level),
            None => self.to_vector(ZERO),
        };
        let is_wide = self.generation() == Generation::Gfx9 && shape.dimension == Dimension::One;
        let mut looked_at = shape;
        if is_wide || shape.dimension == Dimension::Cube {
            looked_at.dimension = Dimension::Two;
            looked_at.arrayed = shape.arrayed || shape.dimension == Dimension::Cube;
        }
        const LAYERS: u8 = 2;
        const LEVELS: u8 = 3;
        let places: Vec<u8> = match query {
            ImageQuery::Levels => alloc::vec![LEVELS],
            _ => {
                let axes = match shape.dimension {
                    Dimension::One => 1,
                    Dimension::Three => 3,
                    _ => 2,
                };
                let mut places: Vec<u8> = (0..axes).collect();
                if shape.arrayed {
                    places.push(LAYERS);
                }
                places
            }
        };
        let details = self.image_details(looked_at, 0xF, Reach::Near);
        self.with_descriptors(&[(image, IMAGE_WORDS)], |this, descriptors| {
            let to = this.vector_register(4);
            this.push(AmdInstruction {
                details,
                ..AmdInstruction::new(
                    Opcode::ImageGetResinfo,
                    Some(to),
                    &[
                        descriptors[0].into(),
                        Operand::None,
                        Operand::None,
                        level.into(),
                    ],
                )
            });
            for (value, &place) in results.iter().zip(&places) {
                let mut word = to.part(place, 1);
                if shape.dimension == Dimension::Cube && place == LAYERS {
                    word = this.divide_by_faces(word);
                }
                this.keep(value, word);
            }
        });
    }

    fn divide_by_faces(&mut self, layers: Register) -> Register {
        const SHIFT: i16 = 2;
        let inverse = ((1u64 << (32 + SHIFT)).div_ceil(u64::from(CUBE_FACES))) as u32;
        let operands = [Operand::Literal(inverse), layers.into()];
        let high = self.vector(Opcode::VMulHiU32, 1, &operands);
        let operands = [Operand::small(SHIFT), high.into()];
        self.vector(Opcode::VLshrrevB32, 1, &operands)
    }

    /// How many samples a texel has, from the image's descriptor.
    fn query_samples(&mut self, result: Value, image: &Resource) {
        let (at, bits) = match self.generation() {
            Generation::Gfx12 => (15, 5),
            _ => (16, 4),
        };
        self.with_descriptors(&[(image, IMAGE_WORDS)], |this, descriptors| {
            let (exists, shape) = (descriptors[0].part(1, 1), descriptors[0].part(3, 1));
            let field = Operand::Literal(at | bits << 16);
            let power = this.scalar(Opcode::SBfeU32, 1, &[shape.into(), field]);
            let count = [Operand::small(1), power.into()];
            let count = this.scalar(Opcode::SLshlB32, 1, &count);
            this.test(Opcode::SCmpLgU32, &[exists.into(), ZERO]);
            let count = this.chosen(count.into(), ZERO);
            debug_assert_eq!(count.file, SCALAR);
            this.keep(result, count);
        });
    }
}
