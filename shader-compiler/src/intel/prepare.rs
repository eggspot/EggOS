//! Writes a shader with the words Intel's hardware hands it and the arithmetic its sampler
//! leaves to the shader, still in the shared form.

use super::arguments::Argument;
use super::{CompileError, Generation, IntelOptions, UserData};
use crate::builder::Builder;
use crate::ir::{
    Alu, Dimension, Few, ImageQuery, Kind, Level, Resource, Sample, SampleKind, Shader, Slot,
    Space, Stage, SystemValue, Value, Width,
};
use crate::passes::SAMPLE_PLACES;
use crate::passes::hardware::{self, Hardware, Way, ask, is_of_other_stages};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// What an operation of this back end's own does, by its number.
pub(super) mod own {
    /// The word of the hardware's argument in the detail.
    pub(in super::super) const ARGUMENT: u16 = 0;
    /// The invocation's number in its subgroup.
    pub(in super::super) const LANE: u16 = 1;
    /// Where the upper left pixel of the invocation's quad is, along the axis in the detail.
    pub(in super::super) const QUAD_PLACE: u16 = 2;
    /// An input's component by two weights.
    pub(in super::super) const INTERPOLATE: u16 = 3;
    /// An input's component at the first vertex, or how much the other two differ from it, or
    /// what it is there.
    pub(in super::super) const PLANE: u16 = 4;
    /// Whether the invocation writes nothing.
    pub(in super::super) const IS_HELPER: u16 = 5;
}

/// The input, component and vertex an operation's detail names, and whether the value there
/// is asked for.
pub(super) const fn input_of(detail: u32) -> (u16, u8, u8, bool) {
    (
        detail as u16,
        (detail >> 16) as u8 & 3,
        (detail >> 18) as u8 & 3,
        detail >> 20 != 0,
    )
}

const fn input_detail(input: u16, component: u8, vertex: u8, is_value: bool) -> u32 {
    input as u32 | (component as u32) << 16 | (vertex as u32) << 18 | (is_value as u32) << 20
}

/// An input slot of a fragment shader, in the order the hardware numbers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Passed {
    pub slot: Slot,
    /// Whether the driver has it not interpolated.
    pub is_flat: bool,
}

/// What a shader needs around it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Prepared {
    pub user_data: Vec<UserData>,
    pub passed: Vec<Passed>,
    /// Whether the inputs come as they are at each vertex, not as differences.
    pub has_vertex_values: bool,
}

struct IntelHardware<'a> {
    options: &'a IntelOptions<'a>,
    stage: Stage,
    lanes: u32,
    is_by_sample: bool,
    workgroup: [u32; 3],
    prepared: Prepared,
    has_inline_constants: bool,
    error: Option<CompileError>,
}

/// The words of the header with the pixels' sizes and samples, and with the face and layer.
const FRAGMENT_WORD: u32 = 8;
const FACE_WORD: u32 = 9;

fn argument(builder: &mut Builder, which: Argument) -> Value {
    ask(
        builder,
        own::ARGUMENT,
        which.0,
        &[],
        !which.is_shared(),
        Width::W32,
    )
}

/// Bits of a word of the thread's header.
fn header_field(builder: &mut Builder, word: u32, at: u32, bits: u32) -> Value {
    let word = argument(builder, Argument::header(word));
    crate::formulas::field(builder, word, at, bits, false)
}

fn lane(builder: &mut Builder) -> Value {
    ask(builder, own::LANE, 0, &[], true, Width::W32)
}

/// Rewrites `shader` for the hardware's arguments; `has_inline_constants` says whether push
/// constants are given as words where the shader names them all.
pub(super) fn prepare(
    shader: &mut Shader,
    options: &IntelOptions<'_>,
    lanes: u8,
    has_inline_constants: bool,
) -> Result<Prepared, CompileError> {
    let mut hardware = IntelHardware {
        options,
        stage: shader.stage,
        lanes: lanes.into(),
        is_by_sample: shader.execution.per_sample,
        workgroup: shader.execution.workgroup,
        prepared: Prepared::default(),
        has_inline_constants,
        error: None,
    };
    hardware::prepare(shader, &mut hardware);
    match hardware.error {
        Some(error) => Err(error),
        None => Ok(hardware.prepared),
    }
}

impl IntelHardware<'_> {
    fn user_place(&mut self, data: UserData) -> u32 {
        let known = &mut self.prepared.user_data;
        let place = known.iter().position(|one| *one == data);
        crate::ir::number(place.unwrap_or_else(|| {
            known.push(data);
            known.len() - 1
        }))
    }

    fn user(&mut self, builder: &mut Builder, data: UserData) -> Value {
        let place = self.user_place(data);
        argument(builder, Argument::user(place))
    }

    fn generation(&self) -> Generation {
        self.options.generation
    }

    /// The number the hardware has for `slot`.
    fn input(&mut self, slot: Slot, is_flat: bool) -> u16 {
        let passed = &mut self.prepared.passed;
        let place = passed.iter().position(|one| one.slot == slot);
        let place = place.unwrap_or_else(|| {
            passed.push(Passed { slot, is_flat });
            passed.len() - 1
        });
        passed[place].is_flat &= is_flat;
        place as u16
    }

    fn sample_number(builder: &mut Builder) -> Value {
        let numbers = argument(builder, Argument::header(FRAGMENT_WORD));
        let lane = lane(builder);
        let [quads, four] = [0xC, 0xF].map(|bits| builder.integer(bits));
        let at = builder.alu(Alu::And, &[lane, quads]);
        let moved = builder.alu(Alu::ShiftRight, &[numbers, at]);
        builder.alu(Alu::And, &[moved, four])
    }

    /// Where the invocation is in its pixel, along one axis.
    fn within_pixel(&self, builder: &mut Builder, axis: u8) -> Value {
        const SIXTEENTHS: f64 = 16.0;
        if !self.is_by_sample || self.options.samples <= 1 {
            return builder.float(0.5, Width::W32);
        }
        let order = self.options.samples.trailing_zeros() as usize;
        let places: Vec<Value> = SAMPLE_PLACES[order.min(SAMPLE_PLACES.len() - 1)]
            .iter()
            .map(|place| {
                let at = f64::from(place[usize::from(axis)]) / SIXTEENTHS;
                builder.float(at, Width::W32)
            })
            .collect();
        let sample = Self::sample_number(builder);
        crate::formulas::choose(builder, &places, sample)
    }

    /// How many pixels an invocation shades along `axis`.
    fn coarse_size(builder: &mut Builder, axis: u8) -> Value {
        header_field(builder, FRAGMENT_WORD, u32::from(axis) * 8, 8)
    }

    fn pixel_place(&self, builder: &mut Builder, axis: u8) -> Value {
        let quad = ask(builder, own::QUAD_PLACE, axis.into(), &[], true, Width::W32);
        let lane = lane(builder);
        let step = crate::formulas::field(builder, lane, axis.into(), 1, false);
        if !self.options.is_coarse {
            let pixel = builder.iadd(quad, step);
            let pixel = builder.alu_to(Alu::UToF, &[pixel], Width::W32);
            let within = self.within_pixel(builder, axis);
            return builder.fadd(pixel, within);
        }
        let size = Self::coarse_size(builder, axis);
        let step = builder.alu(Alu::IMul, &[step, size]);
        let pixel = builder.iadd(quad, step);
        let pixel = builder.alu_to(Alu::UToF, &[pixel], Width::W32);
        let size = builder.alu_to(Alu::UToF, &[size], Width::W32);
        let within = self.within_pixel(builder, axis);
        let within = builder.fmul(size, within);
        builder.fadd(pixel, within)
    }

    fn subgroup(&self, builder: &mut Builder) -> Value {
        match self.generation() >= Generation::Gfx12Half {
            true => header_field(builder, 2, 0, 8),
            false => argument(builder, Argument::SUBGROUP),
        }
    }

    fn local_index(&self, builder: &mut Builder) -> Value {
        let subgroup = self.subgroup(builder);
        let first = builder.imul_constant(subgroup, self.lanes);
        let lane = lane(builder);
        builder.iadd(first, lane)
    }

    fn local_place(&self, builder: &mut Builder, axis: u8) -> Value {
        let [x, y, _] = self.workgroup;
        let size = self.workgroup[usize::from(axis)];
        if size == 1 {
            return builder.integer(0);
        }
        let mut index = self.local_index(builder);
        let before = [1, x, x * y][usize::from(axis)];
        if before > 1 {
            let before = builder.integer(before);
            index = builder.alu(Alu::UDiv, &[index, before]);
        }
        if axis == 2 {
            return index;
        }
        let size = builder.integer(size);
        builder.alu(Alu::URem, &[index, size])
    }

    /// Whether changes of a place in `sample` must become a level: the sampler takes none for
    /// cubes, has lost them for images with depth, and has no room for them with a least level.
    fn needs_level(&self, sample: &Sample) -> bool {
        let is_new = self.generation() >= Generation::Gfx12Half;
        let has_least = sample.least_level.is_some();
        let has_room = match sample.compare {
            Some(_) => self.generation() >= Generation::Xe2,
            None => is_new,
        };
        matches!(sample.level, Level::Gradient(..))
            && match sample.shape.dimension {
                Dimension::Cube => true,
                Dimension::Three => is_new || has_least,
                _ => has_least && !has_room,
            }
    }

    /// Whether a bias must become a level: it is compared, and there is a least level or an
    /// offset known only when the shader runs.
    fn needs_level_for_bias(&self, builder: &Builder, sample: &Sample) -> bool {
        let is_open = sample
            .offset
            .as_slice()
            .iter()
            .any(|&texels| builder.known(texels).is_none());
        sample.compare.is_some()
            && matches!(sample.level, Level::Bias(_))
            && (sample.least_level.is_some() || is_open)
    }

    /// The level the sampler would choose, moved by `bias`.
    fn biased_level(builder: &mut Builder, sample: &Sample, bias: Value) -> Value {
        let axes = match sample.shape.dimension {
            Dimension::One => 1,
            Dimension::Two | Dimension::Buffer => 2,
            Dimension::Three | Dimension::Cube => 3,
        };
        let ask = Sample {
            kind: SampleKind::QueryLevel,
            coordinates: Few::new(&sample.coordinates.as_slice()[..axes]),
            level: Level::Implicit,
            compare: None,
            offset: Few::EMPTY,
            least_level: None,
            residency: false,
            ..sample.clone()
        };
        let levels = builder.several(Kind::Sample(Box::new(ask)), Width::W32, 2);
        builder.fadd(levels[1], bias)
    }

    /// Has the shader keep to the least level where the message for a level has no room.
    fn keep_least_level(builder: &mut Builder, sample: &mut Sample) {
        let level = match sample.level {
            Level::Explicit(level) => level,
            Level::Base => builder.float(0.0, Width::W32),
            _ => return,
        };
        if let Some(least) = sample.least_level.take() {
            sample.level = Level::Explicit(builder.alu(Alu::FMax, &[level, least]));
        }
    }

    /// The level that changes of this much across and down the screen ask for.
    fn level_of(&self, builder: &mut Builder, sample: &Sample, across: Few, down: Few) -> Value {
        let shape = sample.shape;
        let zero = builder.integer(0);
        let count = match shape.dimension {
            Dimension::Three => 3,
            _ => 2,
        };
        let sizes = builder.several(
            Kind::QueryImage {
                image: sample.image,
                shape,
                query: ImageQuery::Size,
                level: Some(zero),
            },
            Width::W32,
            count + usize::from(shape.arrayed),
        );
        let mut longest: Option<Value> = None;
        for change in [across, down] {
            let mut parts = Vec::new();
            for (axis, &change) in change.as_slice().iter().enumerate() {
                let size = sizes[axis.min(count - 1)];
                let mut size = builder.alu_to(Alu::UToF, &[size], Width::W32);
                if shape.dimension == Dimension::Cube {
                    let half = builder.float(0.5, Width::W32);
                    size = builder.fmul(size, half);
                }
                parts.push(builder.fmul(change, size));
            }
            let length = builder.dot(&parts, &parts);
            longest = Some(match longest {
                Some(longest) => builder.alu(Alu::FMax, &[longest, length]),
                None => length,
            });
        }
        let longest = longest.unwrap_or(zero);
        let level = builder.alu(Alu::FLog2, &[longest]);
        let half = builder.float(0.5, Width::W32);
        builder.fmul(level, half)
    }
}

impl Hardware for IntelHardware<'_> {
    fn system(&mut self, builder: &mut Builder, value: SystemValue) -> Option<Value> {
        let is_fragment = self.stage == Stage::Fragment;
        let is_compute = self.stage == Stage::Compute;
        let generation = self.generation();
        Some(match value {
            SystemValue::VertexIndex => {
                let vertex = argument(builder, Argument::VERTEX);
                let first = self.user(builder, UserData::BaseVertex);
                builder.iadd(vertex, first)
            }
            SystemValue::InstanceIndex => {
                let instance = argument(builder, Argument::INSTANCE);
                let first = self.user(builder, UserData::BaseInstance);
                builder.iadd(instance, first)
            }
            SystemValue::BaseVertex => self.user(builder, UserData::BaseVertex),
            SystemValue::BaseInstance => self.user(builder, UserData::BaseInstance),
            SystemValue::DrawIndex => self.user(builder, UserData::DrawIndex),
            SystemValue::ViewIndex | SystemValue::AttachmentLayer if is_fragment => {
                const BITS: u32 = 11;
                let (word, at) = match generation {
                    Generation::Gfx9 | Generation::Gfx9Small | Generation::Gfx11 => (0, 16),
                    Generation::Gfx12 | Generation::Gfx12Half => (FACE_WORD, 16),
                    Generation::Xe2 | Generation::Xe3 => (FACE_WORD, 0),
                };
                header_field(builder, word, at, BITS)
            }
            SystemValue::ViewIndex => self.user(builder, UserData::ViewIndex),
            SystemValue::FragmentCoordinate(2) => argument(builder, Argument::DEPTH),
            SystemValue::FragmentCoordinate(3) => {
                let w = argument(builder, Argument::W);
                builder.alu(Alu::FReciprocal, &[w])
            }
            SystemValue::FragmentCoordinate(axis) => self.pixel_place(builder, axis),
            SystemValue::FrontFacing => {
                let (word, at) = match generation {
                    Generation::Gfx9 | Generation::Gfx9Small | Generation::Gfx11 => (0, 15),
                    Generation::Gfx12 | Generation::Gfx12Half => (FACE_WORD, 15),
                    Generation::Xe2 | Generation::Xe3 => (FACE_WORD, 11),
                };
                let is_back = header_field(builder, word, at, 1);
                let zero = builder.integer(0);
                builder.alu(Alu::IEqual, &[is_back, zero])
            }
            SystemValue::SampleId => Self::sample_number(builder),
            SystemValue::SamplePosition(axis) => self.within_pixel(builder, axis),
            SystemValue::SampleMaskIn => {
                let coverage = argument(builder, Argument::COVERAGE);
                if !self.is_by_sample {
                    return Some(coverage);
                }
                let sample = Self::sample_number(builder);
                let one = builder.integer(1);
                let own = builder.alu(Alu::ShiftLeft, &[one, sample]);
                builder.alu(Alu::And, &[coverage, own])
            }
            SystemValue::HelperInvocation => {
                ask(builder, own::IS_HELPER, 0, &[], true, Width::Bool)
            }
            SystemValue::Barycentric(vertex) | SystemValue::BarycentricLinear(vertex) => {
                let is_linear = matches!(value, SystemValue::BarycentricLinear(_));
                let way = u32::from(is_linear) * 3 + u32::from(self.is_by_sample) * 2;
                let [second, third] =
                    [0, 1].map(|component| argument(builder, Argument::weight(way, component)));
                match vertex {
                    0 => {
                        let one = builder.float(1.0, Width::W32);
                        let rest = builder.fsub(one, second);
                        builder.fsub(rest, third)
                    }
                    1 => second,
                    _ => third,
                }
            }
            SystemValue::ShadingRate => {
                if !self.options.is_coarse {
                    return Some(builder.integer(0));
                }
                let one = builder.integer(1);
                let [across, down] = [0, 1].map(|axis| {
                    let size = Self::coarse_size(builder, axis);
                    builder.alu(Alu::ShiftRight, &[size, one])
                });
                let across = builder.imul_constant(across, 4);
                builder.alu(Alu::Or, &[across, down])
            }
            SystemValue::LocalInvocationId(axis) => self.local_place(builder, axis),
            SystemValue::LocalInvocationIndex => self.local_index(builder),
            SystemValue::WorkgroupId(axis) if is_compute => {
                const WORDS: [u32; 3] = [1, 6, 7];
                argument(builder, Argument::header(WORDS[usize::from(axis)]))
            }
            SystemValue::WorkgroupCount(axis) => self.user(builder, UserData::WorkgroupCount(axis)),
            SystemValue::SubgroupInvocation => lane(builder),
            SystemValue::SubgroupSize => builder.integer(self.lanes),
            SystemValue::SubgroupId if is_compute => self.subgroup(builder),
            SystemValue::SubgroupId => builder.integer(0),
            SystemValue::SubgroupCount if is_compute => {
                let [x, y, z] = self.workgroup;
                builder.integer((x * y * z).div_ceil(self.lanes))
            }
            SystemValue::SubgroupCount => builder.integer(1),
            _ => return None,
        })
    }

    fn interpolate(&mut self, builder: &mut Builder, slot: Slot, component: u8, way: Way) -> Value {
        let input = self.input(slot, false);
        let number = u32::from(way.is_linear) * 3 + u32::from(way.place);
        let weights =
            [0, 1].map(|component| argument(builder, Argument::weight(number, component)));
        let detail = input_detail(input, component, 0, false);
        ask(
            builder,
            own::INTERPOLATE,
            detail,
            &weights,
            true,
            Width::W32,
        )
    }

    fn plane(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        vertex: u8,
        is_flat: bool,
    ) -> Value {
        let input = self.input(slot, is_flat && vertex == 0);
        let is_value = is_flat && vertex > 0;
        self.prepared.has_vertex_values |= is_value && self.generation() >= Generation::Xe2;
        let detail = input_detail(input, component, vertex, is_value);
        ask(builder, own::PLANE, detail, &[], false, Width::W32)
    }

    fn even_weights(&mut self, builder: &mut Builder, is_linear: bool) -> Vec<Value> {
        let way = u32::from(is_linear) * 3;
        let [i, j] = [0, 1].map(|component| argument(builder, Argument::weight(way, component)));
        if is_linear {
            return alloc::vec![i, j];
        }
        let w = argument(builder, Argument::W);
        let over = builder.alu(Alu::FReciprocal, &[w]);
        alloc::vec![builder.fmul(i, over), builder.fmul(j, over), over]
    }

    fn fetch(&mut self, builder: &mut Builder, slot: Slot, count: u8) -> Option<Vec<Value>> {
        let place = self
            .options
            .attributes
            .iter()
            .position(|&attribute| attribute == slot)?;
        let place = crate::ir::number(place);
        Some(
            (0..count.min(4))
                .map(|component| argument(builder, Argument::attribute(place, component)))
                .collect(),
        )
    }

    fn constant(&mut self, builder: &mut Builder, word: u32) -> Value {
        self.user(builder, UserData::PushConstant(word))
    }

    fn has_inline_constants(&self) -> bool {
        self.has_inline_constants
    }

    fn note(&mut self, kind: &Kind) {
        let mut tables = Vec::new();
        kind.resources(&mut |resource| match *resource {
            Resource::Table { table, .. } => tables.push(table),
            Resource::Binding { .. } => self.error = Some(CompileError::NoLayout),
            Resource::At(_) => {}
        });
        if let Kind::Read { space, .. } | Kind::Write { space, .. } | Kind::Atomic { space, .. } =
            *kind
        {
            match space {
                Space::Table(table) => tables.push(table),
                Space::PushConstant => {
                    self.user_place(UserData::PushConstants);
                }
                Space::Constants => {
                    self.user_place(UserData::Constants);
                }
                _ => {}
            }
        }
        for table in tables {
            self.user_place(UserData::Table(table));
        }
        if is_of_other_stages(kind) {
            self.error = Some(CompileError::Unsupported("a stage written out before"));
        }
    }

    fn sample(&mut self, builder: &mut Builder, mut sample: Sample) -> Sample {
        if self.needs_level(&sample)
            && let Level::Gradient(across, down) = sample.level
        {
            sample.level = Level::Explicit(self.level_of(builder, &sample, across, down));
        }
        if self.needs_level_for_bias(builder, &sample)
            && let Level::Bias(bias) = sample.level
        {
            sample.level = Level::Explicit(Self::biased_level(builder, &sample, bias));
        }
        Self::keep_least_level(builder, &mut sample);
        let is_direction =
            sample.shape.dimension == Dimension::Cube && sample.kind != SampleKind::Fetch;
        if !is_direction {
            return sample;
        }
        let mut place = sample.coordinates.as_slice().to_vec();
        let lengths = [0, 1, 2].map(|axis: usize| builder.alu(Alu::FAbs, &[place[axis]]));
        let longest = builder.alu(Alu::FMax, &[lengths[0], lengths[1]]);
        let longest = builder.alu(Alu::FMax, &[longest, lengths[2]]);
        let over = builder.alu(Alu::FReciprocal, &[longest]);
        for axis in &mut place[..3] {
            *axis = builder.fmul(*axis, over);
        }
        if let Level::Gradient(across, down) = sample.level {
            let mut scaled = |few: Few| {
                let values: Vec<Value> = few
                    .as_slice()
                    .iter()
                    .map(|&value| builder.fmul(value, over))
                    .collect();
                Few::new(&values)
            };
            sample.level = Level::Gradient(scaled(across), scaled(down));
        }
        sample.coordinates = Few::new(&place);
        sample
    }
}
