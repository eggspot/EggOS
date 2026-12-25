//! Writes a shader with what Mali's hardware hands it, still in the shared form.

use super::instruction::{Made, Spot};
use super::{CompileError, LANES, MaliOptions, UserData};
use crate::builder::Builder;
use crate::ir::{
    Alu, Dimension, Kind, Level, Resource, Sample, Shader, Slot, Space, Stage, SystemValue, Value,
    Varying, Width, slot,
};
use crate::passes::hardware::{
    self, Hardware, POINT_COORDINATE, Way, ask, index_in_workgroup, is_of_other_stages,
    keep_least_level, level_of, place_of_sample,
};
use alloc::vec::Vec;

/// What an operation of this back end's own does, by its number.
pub(super) mod own {
    /// The driver's word with the number in the detail.
    pub(in super::super) const USER: u16 = 0;
    /// What the hardware put in the register so many after r48.
    pub(in super::super) const PRELOADED: u16 = 1;
    pub(in super::super) const LANE: u16 = 2;
    /// A component of an input, as [`super::Taken`] says.
    pub(in super::super) const INPUT: u16 = 3;
    /// Something the hardware makes for each fragment, as [`super::TakenMade`] says.
    pub(in super::super) const MADE: u16 = 4;
    /// A component of the vertex and the instance in the arguments, as [`super::Fetched`] says.
    pub(in super::super) const ATTRIBUTE: u16 = 5;
    /// Where the vertex in the argument is written in the buffer in the detail.
    pub(in super::super) const OUTPUT_ADDRESS: u16 = 6;
    /// Writes the arguments after the first at the address that is, as [`super::Handed`] says.
    pub(in super::super) const HAND_ON: u16 = 7;
    /// Which parts of a vertex are asked for.
    pub(in super::super) const OUTPUTS: u16 = 8;
}

/// The registers the hardware fills, by how many after r48 they are.
pub(super) mod filled {
    pub(in super::super) const LOCAL_PLACE: u8 = 7;
    pub(in super::super) const WORKGROUP: u8 = 9;
    pub(in super::super) const OUTPUT_PLACE: u8 = 11;
    pub(in super::super) const VERTEX: u8 = 12;
    pub(in super::super) const INSTANCE: u8 = 13;
    pub(in super::super) const PRIMITIVE: u8 = 9;
    pub(in super::super) const PRIMITIVE_FLAGS: u8 = 10;
    pub(in super::super) const PIXEL: u8 = 11;
    /// The samples a fragment still has.
    pub(in super::super) const COVERAGE: u8 = 12;
    /// The samples its primitive covers, and which one it runs for.
    pub(in super::super) const SAMPLE: u8 = 13;
}

const SPOTS: [Spot; 4] = [Spot::Centre, Spot::Centroid, Spot::Sample, Spot::Given];

/// How a component of an input is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Taken {
    pub component: u8,
    /// How many of the slot's components the shader takes at all.
    pub count: u8,
    pub spot: Spot,
    pub is_flat: bool,
    /// Where the slot is.
    pub offset: u32,
}

impl Taken {
    pub(super) const fn detail(self) -> u32 {
        self.component as u32
            | (self.count as u32) << 2
            | (self.spot as u32) << 5
            | (self.is_flat as u32) << 7
            | self.offset << 8
    }

    pub(super) const fn of(detail: u32) -> Self {
        Self {
            component: detail as u8 & 3,
            count: (detail >> 2) as u8 & 7,
            spot: SPOTS[(detail >> 5) as usize & 3],
            is_flat: detail >> 7 & 1 != 0,
            offset: detail >> 8,
        }
    }
}

/// Which component of what the hardware makes for a fragment is taken, and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TakenMade {
    pub component: u8,
    pub made: Made,
    pub spot: Spot,
}

impl TakenMade {
    const fn detail(self) -> u32 {
        self.component as u32 | (self.spot as u32) << 2 | (self.made as u32) << 4
    }

    pub(super) const fn of(detail: u32) -> Self {
        Self {
            component: detail as u8 & 3,
            spot: SPOTS[(detail >> 2) as usize & 3],
            made: match detail >> 4 {
                0 => Made::PlaceInPoint,
                2 => Made::OverW,
                _ => Made::Depth,
            },
        }
    }
}

/// Which component of an attribute is taken, and how many are in all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fetched {
    pub component: u8,
    pub count: u8,
    pub place: u8,
}

impl Fetched {
    const fn detail(self) -> u32 {
        self.component as u32 | (self.count as u32) << 2 | (self.place as u32) << 5
    }

    pub(super) const fn of(detail: u32) -> Self {
        Self {
            component: detail as u8 & 3,
            count: (detail >> 2) as u8 & 7,
            place: (detail >> 5) as u8,
        }
    }
}

/// What a shader needs around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Prepared {
    pub user_data: Vec<UserData>,
    /// A bit for each register from r48 on that the hardware must fill.
    pub preloaded: u16,
}

impl Prepared {
    pub(super) fn user(&mut self, builder: &mut Builder, data: UserData) -> Value {
        let known = &mut self.user_data;
        let place = known.iter().position(|one| *one == data);
        let place = place.unwrap_or_else(|| {
            known.push(data);
            known.len() - 1
        });
        let place = crate::ir::number(place);
        ask(builder, own::USER, place, &[], false, Width::W32)
    }

    pub(super) fn filled(&mut self, builder: &mut Builder, register: u8) -> Value {
        self.preloaded |= 1 << register;
        ask(
            builder,
            own::PRELOADED,
            register.into(),
            &[],
            true,
            Width::W32,
        )
    }
}

struct MaliHardware<'a> {
    options: &'a MaliOptions<'a>,
    stage: Stage,
    is_by_sample: bool,
    workgroup: [u32; 3],
    inputs: Vec<Varying>,
    prepared: Prepared,
    error: Option<CompileError>,
}

/// Rewrites `shader` for what the hardware hands it.
pub(super) fn prepare(
    shader: &mut Shader,
    options: &MaliOptions<'_>,
) -> Result<Prepared, CompileError> {
    let mut preloaded = 0;
    if shader.stage == Stage::Fragment {
        preloaded |= 1 << filled::COVERAGE;
        if options.samples > 1 {
            preloaded |= 1 << filled::SAMPLE;
        }
    }
    let mut hardware = MaliHardware {
        options,
        stage: shader.stage,
        is_by_sample: shader.execution.per_sample,
        workgroup: shader.execution.workgroup,
        inputs: shader.inputs.clone(),
        prepared: Prepared {
            user_data: Vec::new(),
            preloaded,
        },
        error: None,
    };
    hardware::prepare(shader, &mut hardware);
    match hardware.error {
        Some(error) => Err(error),
        None => Ok(hardware.prepared),
    }
}

/// The number in `count` bits of `word` from bit `at` on.
fn field(builder: &mut Builder, word: Value, at: u32, count: u32) -> Value {
    crate::formulas::field(builder, word, at, count, false)
}

impl MaliHardware<'_> {
    fn refuse(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    fn spot_of(&self, way: Way) -> Spot {
        match way.place {
            0 if self.is_by_sample => Spot::Sample,
            0 => Spot::Centre,
            1 => Spot::Centroid,
            _ => Spot::Sample,
        }
    }

    /// The word that says where in the pixel `spot` is.
    fn place_of(&mut self, builder: &mut Builder, spot: Spot, given: Option<Value>) -> Vec<Value> {
        match spot {
            Spot::Centre => Vec::new(),
            Spot::Given => given.into_iter().collect(),
            _ => alloc::vec![self.prepared.filled(builder, filled::SAMPLE)],
        }
    }

    fn made(
        &mut self,
        builder: &mut Builder,
        made: Made,
        component: u8,
        (spot, given): (Spot, Option<Value>),
    ) -> Value {
        let place = self.place_of(builder, spot, given);
        let taken = TakenMade {
            component,
            made,
            spot,
        };
        ask(builder, own::MADE, taken.detail(), &place, true, Width::W32)
    }

    /// How many components of a slot the shader has, from the first on.
    fn components_of(&self, slot: Slot) -> u8 {
        self.inputs
            .iter()
            .filter(|varying| {
                let reach = varying.slot..varying.slot + varying.slots.max(1);
                reach.contains(&slot)
            })
            .map(|varying| (u8::BITS - varying.components.leading_zeros()) as u8)
            .max()
            .unwrap_or(1)
    }

    /// Where a slot is among those that come from the vertices.
    fn offset_of(&self, slot: Slot) -> Option<u32> {
        const SLOT_BYTES: u32 = 16;
        let mut varyings = self.options.varyings.iter();
        let place = varyings.position(|linked| linked.slot == slot)?;
        Some(crate::ir::number(place) * SLOT_BYTES)
    }

    fn input(
        &mut self,
        builder: &mut Builder,
        (slot, component): (Slot, u8),
        (spot, given): (Spot, Option<Value>),
        is_flat: bool,
    ) -> Value {
        let Some(offset) = self.offset_of(slot) else {
            return builder.integer(0);
        };
        let place = self.place_of(builder, spot, given);
        let taken = Taken {
            component,
            count: self.components_of(slot).max(component + 1),
            spot,
            is_flat,
            offset,
        };
        ask(
            builder,
            own::INPUT,
            taken.detail(),
            &place,
            true,
            Width::W32,
        )
    }

    fn interpolated(
        &mut self,
        builder: &mut Builder,
        input: (Slot, u8),
        spot: (Spot, Option<Value>),
        is_linear: bool,
    ) -> Value {
        if input.0 == POINT_COORDINATE {
            return self.made(builder, Made::PlaceInPoint, input.1, spot);
        }
        let value = self.input(builder, input, spot, false);
        if !is_linear {
            return value;
        }
        let over_w = self.made(builder, Made::OverW, 0, spot);
        builder.fmul(value, over_w)
    }

    fn local_place(&mut self, builder: &mut Builder, axis: u8) -> Value {
        const HALF: u32 = 16;
        if self.workgroup[usize::from(axis)] == 1 {
            return builder.integer(0);
        }
        let word = self
            .prepared
            .filled(builder, filled::LOCAL_PLACE + axis / 2);
        field(builder, word, u32::from(axis % 2) * HALF, HALF)
    }

    fn local_index(&mut self, builder: &mut Builder) -> Value {
        let place = [0, 1, 2].map(|axis| self.local_place(builder, axis));
        index_in_workgroup(builder, place, self.workgroup)
    }

    fn sample_number(&mut self, builder: &mut Builder) -> Value {
        let word = self.prepared.filled(builder, filled::SAMPLE);
        field(builder, word, 16, 5)
    }

    /// The samples of the pixel this invocation's primitive covers, a bit each.
    fn coverage(&mut self, builder: &mut Builder, is_own: bool) -> Value {
        let word = self.prepared.filled(builder, filled::SAMPLE);
        let coverage = field(builder, word, 0, 16);
        if !is_own {
            return coverage;
        }
        let sample = self.sample_number(builder);
        let one = builder.integer(1);
        let own = builder.alu(Alu::ShiftLeft, &[one, sample]);
        builder.alu(Alu::And, &[coverage, own])
    }

    fn is_zero(builder: &mut Builder, word: Value) -> Value {
        let zero = builder.integer(0);
        builder.alu(Alu::IEqual, &[word, zero])
    }

    fn place_in_pixel(&mut self, builder: &mut Builder, axis: u8) -> Value {
        if !self.is_by_sample || self.options.samples <= 1 {
            return builder.float(0.5, Width::W32);
        }
        let sample = self.sample_number(builder);
        place_of_sample(builder, self.options.samples, sample, axis)
    }
}

impl Hardware for MaliHardware<'_> {
    fn system(&mut self, builder: &mut Builder, value: SystemValue) -> Option<Value> {
        const HALF: u32 = 16;
        let is_fragment = self.stage == Stage::Fragment;
        let is_compute = self.stage == Stage::Compute;
        let lanes = u32::from(LANES);
        let by_sample = match self.is_by_sample {
            true => (Spot::Sample, None),
            false => (Spot::Centre, None),
        };
        let [x, y, z] = self.workgroup;
        Some(match value {
            SystemValue::VertexIndex => self.prepared.filled(builder, filled::VERTEX),
            SystemValue::InstanceIndex => {
                let instance = self.prepared.filled(builder, filled::INSTANCE);
                let first = self.prepared.user(builder, UserData::BaseInstance);
                builder.iadd(instance, first)
            }
            SystemValue::BaseVertex => self.prepared.user(builder, UserData::BaseVertex),
            SystemValue::BaseInstance => self.prepared.user(builder, UserData::BaseInstance),
            SystemValue::DrawIndex => self.prepared.user(builder, UserData::DrawIndex),
            SystemValue::ViewIndex => self.prepared.user(builder, UserData::ViewIndex),
            SystemValue::AttachmentLayer if is_fragment => {
                self.input(builder, (slot::LAYER, 0), (Spot::Centre, None), true)
            }
            SystemValue::FragmentCoordinate(axis) if axis < 2 => {
                let pixel = self.prepared.filled(builder, filled::PIXEL);
                let pixel = field(builder, pixel, u32::from(axis) * HALF, HALF);
                let pixel = builder.alu_to(Alu::UToF, &[pixel], Width::W32);
                let place = self.place_in_pixel(builder, axis);
                builder.fadd(pixel, place)
            }
            SystemValue::FragmentCoordinate(2) => self.made(builder, Made::Depth, 0, by_sample),
            SystemValue::FragmentCoordinate(_) => self.made(builder, Made::OverW, 0, by_sample),
            SystemValue::FrontFacing => {
                let flags = self.prepared.filled(builder, filled::PRIMITIVE_FLAGS);
                let is_back = field(builder, flags, 0, 8);
                Self::is_zero(builder, is_back)
            }
            SystemValue::SampleId => self.sample_number(builder),
            SystemValue::SamplePosition(axis) => self.place_in_pixel(builder, axis),
            SystemValue::SampleMaskIn => self.coverage(builder, self.is_by_sample),
            SystemValue::HelperInvocation => {
                let covered = self.coverage(builder, false);
                Self::is_zero(builder, covered)
            }
            SystemValue::Barycentric(_) | SystemValue::BarycentricLinear(_) => {
                self.refuse("the weights of a primitive's vertices");
                builder.integer(0)
            }
            SystemValue::LocalInvocationId(axis) => self.local_place(builder, axis),
            SystemValue::LocalInvocationIndex => self.local_index(builder),
            SystemValue::WorkgroupId(axis) if is_compute => {
                self.prepared.filled(builder, filled::WORKGROUP + axis)
            }
            SystemValue::WorkgroupCount(axis) => {
                self.prepared.user(builder, UserData::WorkgroupCount(axis))
            }
            SystemValue::SubgroupInvocation => ask(builder, own::LANE, 0, &[], true, Width::W32),
            SystemValue::SubgroupSize => builder.integer(lanes),
            SystemValue::SubgroupId if is_compute => {
                let index = self.local_index(builder);
                let by = builder.integer(lanes.ilog2());
                builder.alu(Alu::ShiftRight, &[index, by])
            }
            SystemValue::SubgroupId => builder.integer(0),
            SystemValue::SubgroupCount if is_compute => {
                builder.integer((x * y * z).div_ceil(lanes))
            }
            SystemValue::SubgroupCount => builder.integer(1),
            _ => return None,
        })
    }

    fn interpolate(&mut self, builder: &mut Builder, slot: Slot, component: u8, way: Way) -> Value {
        let spot = (self.spot_of(way), None);
        self.interpolated(builder, (slot, component), spot, way.is_linear)
    }

    fn plane(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        vertex: u8,
        _is_flat: bool,
    ) -> Value {
        if vertex != 0 {
            self.refuse("an input at each vertex");
        }
        if slot == slot::PRIMITIVE_ID && self.offset_of(slot).is_none() {
            return self.prepared.filled(builder, filled::PRIMITIVE);
        }
        self.input(builder, (slot, component), (Spot::Centre, None), true)
    }

    fn interpolates_at_offsets(&self) -> bool {
        true
    }

    fn interpolate_at(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        offset: [Value; 2],
        is_linear: bool,
    ) -> Value {
        const PARTS: f64 = 256.0;
        const MIDDLE: f64 = 128.0;
        const HALF: u32 = 16;
        let place = offset.map(|axis| {
            let parts = builder.float(PARTS, Width::W32);
            let middle = builder.float(MIDDLE, Width::W32);
            let place = builder.fmul(axis, parts);
            let place = builder.fadd(place, middle);
            let place = builder.alu(Alu::FRoundEven, &[place]);
            builder.alu_to(Alu::FToS, &[place], Width::W32)
        });
        let across = field(builder, place[0], 0, HALF);
        let by = builder.integer(HALF);
        let down = builder.alu(Alu::ShiftLeft, &[place[1], by]);
        let place = builder.alu(Alu::Or, &[down, across]);
        let spot = (Spot::Given, Some(place));
        self.interpolated(builder, (slot, component), spot, is_linear)
    }

    fn fetch(&mut self, builder: &mut Builder, slot: Slot, count: u8) -> Option<Vec<Value>> {
        let mut attributes = self.options.attributes.iter();
        let place = attributes.position(|&attribute| attribute == slot)? as u8;
        let count = count.clamp(1, 4);
        let vertex = self.prepared.filled(builder, filled::VERTEX);
        let instance = self.prepared.filled(builder, filled::INSTANCE);
        Some(
            (0..count)
                .map(|component| {
                    let fetched = Fetched {
                        component,
                        count,
                        place,
                    };
                    let from = [vertex, instance];
                    let detail = fetched.detail();
                    ask(builder, own::ATTRIBUTE, detail, &from, true, Width::W32)
                })
                .collect(),
        )
    }

    fn constant(&mut self, builder: &mut Builder, _word: u32) -> Value {
        builder.integer(0)
    }

    fn has_inline_constants(&self) -> bool {
        false
    }

    fn note(&mut self, kind: &Kind) {
        let mut has_place = true;
        kind.resources(&mut |resource| has_place &= !matches!(resource, Resource::Binding { .. }));
        if let Kind::Read { space, .. } | Kind::Write { space, .. } | Kind::Atomic { space, .. } =
            kind
        {
            has_place &= !matches!(space, Space::Buffer(_));
        }
        if !has_place {
            self.error = Some(CompileError::NoLayout);
        }
        if is_of_other_stages(kind) {
            self.refuse("a stage written out before");
        }
    }

    fn sample(&mut self, builder: &mut Builder, mut sample: Sample) -> Sample {
        if let Level::Gradient(across, down) = sample.level
            && (sample.least_level.is_some() || sample.shape.dimension == Dimension::Cube)
        {
            sample.level = Level::Explicit(level_of(builder, &sample, across, down));
        }
        if matches!(sample.level, Level::Explicit(_) | Level::Base) {
            keep_least_level(builder, &mut sample);
        }
        sample
    }
}
