//! Writes a shader with the words AMD's hardware hands it and the arithmetic its texture unit
//! leaves to the shader, still in the shared form.

use super::arguments::{Argument, Weights};
use super::{AmdOptions, CompileError, Generation, Rate, UserData};
use crate::builder::Builder;
use crate::ir::{
    Alu, Dimension, Few, ImageAccess, ImageShape, Kind, Level, Resource, Sample, SampleKind,
    Shader, Slot, Space, Stage, SystemValue, Value, Width,
};
use crate::passes::hardware::{self, Hardware, Way, ask, ask_several, is_of_other_stages};
use alloc::vec::Vec;

/// What an [`Own`] operation of this back end does, by its number.
pub(super) mod own {
    /// The word of the hardware's argument in the detail.
    pub(in super::super) const ARGUMENT: u16 = 0;
    /// The components of the vertex attribute in the detail at an index.
    pub(in super::super) const FETCH: u16 = 1;
    /// The face of a cube a direction meets, its place there, and twice the direction's part
    /// along the face's axis.
    pub(in super::super) const CUBE_FACE: u16 = 2;
    pub(in super::super) const CUBE_ACROSS: u16 = 3;
    pub(in super::super) const CUBE_DOWN: u16 = 4;
    pub(in super::super) const CUBE_AXIS: u16 = 5;
    /// An attribute's component by two weights.
    pub(in super::super) const INTERPOLATE: u16 = 6;
    /// An attribute's component at the first vertex, or for the other two how much it differs
    /// from that where it is interpolated and what it is where it isn't.
    pub(in super::super) const PLANE: u16 = 7;
    /// The invocation's number in its subgroup.
    pub(in super::super) const LANE: u16 = 8;
    /// Whether the invocation writes nothing.
    pub(in super::super) const IS_HELPER: u16 = 9;
}

/// The attribute, component and vertex an operation's detail names.
pub(super) const fn attribute_detail(attribute: u8, channel: u8, vertex: u8) -> u32 {
    attribute as u32 | (channel as u32) << 8 | (vertex as u32) << 16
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
}

/// What AMD's GPUs hand a shader.
struct AmdHardware<'a> {
    options: &'a AmdOptions<'a>,
    stage: Stage,
    is_by_sample: bool,
    workgroup: [u32; 3],
    prepared: Prepared,
    has_inline_constants: bool,
    error: Option<CompileError>,
}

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

/// Rewrites `shader` for the hardware's arguments; `has_inline_constants` says whether push
/// constants are given as words where the shader names them all.
pub(super) fn prepare(
    shader: &mut Shader,
    options: &AmdOptions<'_>,
    has_inline_constants: bool,
) -> Result<Prepared, CompileError> {
    let mut hardware = AmdHardware {
        options,
        stage: shader.stage,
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

const fn weights_of(way: Way) -> Weights {
    match (way.is_linear, way.place) {
        (false, 0) => Weights::Centre,
        (false, 1) => Weights::Centroid,
        (false, _) => Weights::Sample,
        (true, 0) => Weights::LinearCentre,
        (true, 1) => Weights::LinearCentroid,
        (true, _) => Weights::LinearSample,
    }
}

impl AmdHardware<'_> {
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

    /// The attribute the hardware numbers for `slot`.
    fn attribute(&mut self, slot: Slot, is_flat: bool) -> u8 {
        let passed = &mut self.prepared.passed;
        let place = passed.iter().position(|one| one.slot == slot);
        let place = place.unwrap_or_else(|| {
            passed.push(Passed { slot, is_flat });
            passed.len() - 1
        });
        place as u8
    }

    fn weights(builder: &mut Builder, weights: Weights) -> [Value; 2] {
        [0, 1].map(|component| argument(builder, Argument::weight(weights, component)))
    }

    /// Bits of a fragment's packed word.
    fn ancillary(builder: &mut Builder, at: u32, bits: u32) -> Value {
        let word = argument(builder, Argument::ANCILLARY);
        crate::formulas::field(builder, word, at, bits, false)
    }

    fn local_place(&self, builder: &mut Builder, axis: u8) -> Value {
        if self.workgroup[usize::from(axis)] == 1 {
            return builder.integer(0);
        }
        if self.generation() >= Generation::Gfx11 {
            let word = argument(builder, Argument::LOCAL_PLACE);
            return crate::formulas::field(builder, word, u32::from(axis) * 10, 10, false);
        }
        argument(builder, Argument::LOCAL_PLACE.after(u32::from(axis)))
    }

    /// Whether the first generation's lack of images with one axis matters for `shape`.
    fn widens(&self, shape: ImageShape) -> bool {
        self.generation() == Generation::Gfx9 && shape.dimension == Dimension::One
    }

    /// A direction as a place on a face of its cube, and its changes as changes there.
    fn on_face(
        &self,
        builder: &mut Builder,
        direction: &[Value],
        level: Level,
    ) -> (Vec<Value>, Level) {
        const MIDDLE: f64 = 1.5;
        const FACES_TO_A_LAYER: f64 = 8.0;
        let axes = &direction[..3];
        let part =
            |builder: &mut Builder, number: u16| ask(builder, number, 0, axes, true, Width::W32);
        let face = part(builder, own::CUBE_FACE);
        let across = part(builder, own::CUBE_ACROSS);
        let down = part(builder, own::CUBE_DOWN);
        let axis = part(builder, own::CUBE_AXIS);
        let length = builder.alu(Alu::FAbs, &[axis]);
        let over = builder.alu(Alu::FReciprocal, &[length]);
        let middle = builder.float(MIDDLE, Width::W32);
        let [u, v] = [across, down].map(|value| builder.fmul(value, over));
        let [x, y] = [u, v].map(|value| builder.fadd(value, middle));
        let face_and_layer = match direction.get(3) {
            Some(&layer) => {
                let eight = builder.float(FACES_TO_A_LAYER, Width::W32);
                builder.alu(Alu::Fma, &[layer, eight, face])
            }
            None => face,
        };
        let place = alloc::vec![x, y, face_and_layer];
        let Level::Gradient(first, second) = level else {
            return (place, level);
        };
        let [two, four] = [2.0, 4.0].map(|number| builder.float(number, Width::W32));
        let is_below_z = builder.alu(Alu::FLess, &[face, four]);
        let is_x = builder.alu(Alu::FLess, &[face, two]);
        let zero = builder.float(0.0, Width::W32);
        let is_negative = builder.alu(Alu::FLess, &[axis, zero]);
        let mut on_face = |change: Few| {
            let &[dx, dy, dz] = change.as_slice() else {
                return change;
            };
            let signed = |builder: &mut Builder, value: Value, flips: bool| {
                let other = builder.alu(Alu::FNeg, &[value]);
                match flips {
                    true => builder.select(is_negative, value, other),
                    false => builder.select(is_negative, other, value),
                }
            };
            let choose = |builder: &mut Builder, x: Value, y: Value, z: Value| {
                let first = builder.select(is_x, x, y);
                builder.select(is_below_z, first, z)
            };
            let along_x = signed(builder, dz, true);
            let along_z = signed(builder, dx, false);
            let change_across = choose(builder, along_x, dx, along_z);
            let minus_y = builder.alu(Alu::FNeg, &[dy]);
            let down_y = signed(builder, dz, false);
            let change_down = choose(builder, minus_y, down_y, minus_y);
            let main = choose(builder, dx, dy, dz);
            let main = signed(builder, main, false);
            let main = builder.fmul(main, two);
            let changes = [(change_across, u), (change_down, v)].map(|(change, at)| {
                let carried = builder.fmul(at, main);
                let rest = builder.fsub(change, carried);
                builder.fmul(rest, over)
            });
            Few::new(&changes)
        };
        (place, Level::Gradient(on_face(first), on_face(second)))
    }
}

impl Hardware for AmdHardware<'_> {
    fn system(&mut self, builder: &mut Builder, value: SystemValue) -> Option<Value> {
        const LAYER_AT: u32 = 16;
        const LAYER_BITS: u32 = 11;
        let is_fragment = self.stage == Stage::Fragment;
        let is_compute = self.stage == Stage::Compute;
        let is_last = self.generation() == Generation::Gfx12;
        let lanes = self.generation().lanes();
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
                Self::ancillary(builder, LAYER_AT, LAYER_BITS)
            }
            SystemValue::ViewIndex => self.user(builder, UserData::ViewIndex),
            SystemValue::PrimitiveId => argument(builder, Argument::PRIMITIVE),
            SystemValue::FragmentCoordinate(3) => {
                let w = argument(builder, Argument::FRAGMENT_PLACE.after(3));
                builder.alu(Alu::FReciprocal, &[w])
            }
            SystemValue::FragmentCoordinate(axis) => {
                argument(builder, Argument::FRAGMENT_PLACE.after(u32::from(axis)))
            }
            SystemValue::FrontFacing => {
                let face = argument(builder, Argument::FACE);
                builder.is_nonzero(face)
            }
            SystemValue::SampleId => Self::ancillary(builder, 8, 4),
            SystemValue::SamplePosition(axis) => {
                let place = argument(builder, Argument::FRAGMENT_PLACE.after(u32::from(axis)));
                builder.alu(Alu::FFraction, &[place])
            }
            SystemValue::SampleMaskIn => {
                let coverage = argument(builder, Argument::COVERAGE);
                if !self.is_by_sample {
                    return Some(coverage);
                }
                let sample = Self::ancillary(builder, 8, 4);
                let one = builder.integer(1);
                let own = builder.alu(Alu::ShiftLeft, &[one, sample]);
                builder.alu(Alu::And, &[coverage, own])
            }
            SystemValue::HelperInvocation => {
                ask(builder, own::IS_HELPER, 0, &[], true, Width::Bool)
            }
            SystemValue::Barycentric(vertex) | SystemValue::BarycentricLinear(vertex) => {
                let is_linear = matches!(value, SystemValue::BarycentricLinear(_));
                let weights = match (is_linear, self.is_by_sample) {
                    (false, false) => Weights::Centre,
                    (false, true) => Weights::Sample,
                    (true, false) => Weights::LinearCentre,
                    (true, true) => Weights::LinearSample,
                };
                let [second, third] = Self::weights(builder, weights);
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
                let one = builder.integer(1);
                let [across, down] = [2, 4].map(|at| {
                    let rate = Self::ancillary(builder, at, 2);
                    let is_two = builder.alu(Alu::IEqual, &[rate, one]);
                    builder.alu_to(Alu::UToU, &[is_two], Width::W32)
                });
                let across = builder.imul_constant(across, 4);
                builder.alu(Alu::Or, &[across, down])
            }
            SystemValue::LocalInvocationId(axis) => self.local_place(builder, axis),
            SystemValue::LocalInvocationIndex => {
                let [across, down, _] = self.workgroup;
                let [x, y, z] = [0, 1, 2].map(|axis| self.local_place(builder, axis));
                let rows = builder.imul_constant(y, across);
                let layers = builder.imul_constant(z, across * down);
                {
                    let row = builder.iadd(rows, x);
                    builder.iadd(layers, row)
                }
            }
            SystemValue::WorkgroupId(axis) if is_compute && is_last && axis > 0 => {
                let word = argument(builder, Argument::WORKGROUP.after(1));
                crate::formulas::field(builder, word, u32::from(axis - 1) * 16, 16, false)
            }
            SystemValue::WorkgroupId(axis) if is_compute => {
                argument(builder, Argument::WORKGROUP.after(u32::from(axis)))
            }
            SystemValue::WorkgroupCount(axis) => self.user(builder, UserData::WorkgroupCount(axis)),
            SystemValue::SubgroupInvocation => ask(builder, own::LANE, 0, &[], true, Width::W32),
            SystemValue::SubgroupSize => builder.integer(lanes),
            SystemValue::SubgroupId if is_compute => {
                let word = argument(builder, Argument::SUBGROUP);
                let (at, bits) = if is_last { (25, 5) } else { (6, 6) };
                crate::formulas::field(builder, word, at, bits, false)
            }
            SystemValue::SubgroupId => builder.integer(0),
            SystemValue::SubgroupCount if is_compute => {
                let [x, y, z] = self.workgroup;
                builder.integer((x * y * z).div_ceil(lanes))
            }
            SystemValue::SubgroupCount => builder.integer(1),
            _ => return None,
        })
    }

    fn interpolate(&mut self, builder: &mut Builder, slot: Slot, component: u8, way: Way) -> Value {
        let attribute = self.attribute(slot, false);
        let weights = Self::weights(builder, weights_of(way));
        let detail = attribute_detail(attribute, component, 0);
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
        let attribute = self.attribute(slot, is_flat);
        let detail = attribute_detail(attribute, component, vertex);
        ask(builder, own::PLANE, detail, &[], true, Width::W32)
    }

    fn even_weights(&mut self, builder: &mut Builder, is_linear: bool) -> Vec<Value> {
        let (first, count) = match is_linear {
            true => (Argument::weight(Weights::LinearCentre, 0), 2),
            false => (Argument::weight(Weights::OverW, 0), 3),
        };
        (0..count)
            .map(|component| argument(builder, first.after(component)))
            .collect()
    }

    fn fetch(&mut self, builder: &mut Builder, slot: Slot, count: u8) -> Option<Vec<Value>> {
        let place = self
            .options
            .attributes
            .iter()
            .position(|attribute| attribute.slot == slot)?;
        self.user_place(UserData::Attributes);
        let index = match self.options.attributes[place].rate {
            Rate::Vertex => self.system(builder, SystemValue::VertexIndex)?,
            Rate::Instance(divisor) => {
                let first = self.user(builder, UserData::BaseInstance);
                match divisor {
                    0 => first,
                    _ => {
                        let instance = argument(builder, Argument::INSTANCE);
                        let divisor = builder.integer(divisor);
                        let step = builder.alu(Alu::UDiv, &[instance, divisor]);
                        builder.iadd(step, first)
                    }
                }
            }
        };
        let widths = alloc::vec![Width::W32; usize::from(count)];
        let place = crate::ir::number(place);
        Some(ask_several(
            builder,
            own::FETCH,
            place,
            &[index],
            true,
            &widths,
        ))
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
                _ => {}
            }
        }
        for table in tables {
            self.user_place(UserData::Table(table));
        }
        if is_of_other_stages(kind) {
            self.error = Some(CompileError::Unsupported("a stage written out before"));
        }
        if let Kind::OrderedPart { .. } = kind
            && self.generation() < Generation::Gfx11
        {
            self.error = Some(CompileError::Unsupported("ordered fragments"));
        }
    }

    fn texel_access(&mut self, builder: &mut Builder, mut access: ImageAccess) -> ImageAccess {
        if self.widens(access.shape) {
            let mut place = access.coordinates.as_slice().to_vec();
            place.insert(1, builder.integer(0));
            access.coordinates = Few::new(&place);
            access.shape.dimension = Dimension::Two;
        }
        access
    }

    fn sample(&mut self, builder: &mut Builder, mut sample: Sample) -> Sample {
        let is_fetch = sample.kind == SampleKind::Fetch;
        let mut place = sample.coordinates.as_slice().to_vec();
        let mut level = sample.level;
        if self.widens(sample.shape) {
            let middle = match is_fetch {
                true => builder.integer(0),
                false => builder.float(0.5, Width::W32),
            };
            place.insert(1, middle);
            if let Level::Gradient(across, down) = &mut level {
                let zero = builder.float(0.0, Width::W32);
                across.push(zero);
                down.push(zero);
            }
            sample.shape.dimension = Dimension::Two;
        }
        let axes = sample.shape.offsets();
        if sample.shape.arrayed
            && !is_fetch
            && let Some(layer) = place.get_mut(axes)
        {
            *layer = builder.alu(Alu::FRoundEven, &[*layer]);
        }
        if sample.shape.dimension == Dimension::Cube && !is_fetch {
            (place, level) = self.on_face(builder, &place, level);
        }
        if let [_, ..] = sample.offset.as_slice() {
            let six = builder.integer(0x3F);
            let mut packed = builder.integer(0);
            for (at, &offset) in (0..).zip(sample.offset.as_slice()) {
                let low = builder.alu(Alu::And, &[offset, six]);
                let at = builder.integer(at * 8);
                let moved = builder.alu(Alu::ShiftLeft, &[low, at]);
                packed = builder.alu(Alu::Or, &[packed, moved]);
            }
            sample.offset = Few::new(&[packed]);
        }
        sample.coordinates = Few::new(&place);
        sample.level = level;
        sample
    }
}
