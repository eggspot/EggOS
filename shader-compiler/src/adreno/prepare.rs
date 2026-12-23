//! Writes a shader with what Adreno's hardware hands it, still in the shared form.

use super::{AdrenoOptions, CompileError, Generation, UserData};
use crate::builder::Builder;
use crate::ir::{
    Alu, Interpolation, Kind, Local, Operation, Resource, Results, Shader, Slot, Space, Stage,
    SystemValue, Value, Varying, Width, slot,
};
use crate::passes::hardware::{
    self, Hardware, Way, ask, index_in_workgroup, is_of_other_stages, place_of_sample,
};
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::vec::Vec;

/// What an operation of this back end's own does, by its number.
pub(super) mod own {
    /// The driver's word with the number in the detail.
    pub(in super::super) const USER: u16 = 0;
    /// A word the hardware put in a register: which, by its place in the list, and its word.
    pub(in super::super) const PRELOADED: u16 = 1;
    /// Which workgroup runs, along the axis in the detail.
    pub(in super::super) const WORKGROUP: u16 = 2;
    pub(in super::super) const LANE: u16 = 3;
    /// The input in the detail at the weights of the second and third vertex.
    pub(in super::super) const INTERPOLATE: u16 = 4;
    /// The same as the first vertex has it.
    pub(in super::super) const FLAT: u16 = 5;
    /// A value of the lane with a number, and the lane's own number.
    pub(in super::super) const OF_LANE: u16 = 6;
}

const WORD_BITS: u32 = 8;

/// The place in the list and the word a [`own::PRELOADED`] detail names.
pub(super) const fn preloaded_of(detail: u32) -> (usize, u8) {
    ((detail >> WORD_BITS) as usize, detail as u8)
}

/// Something the hardware puts in registers before a lane starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Preloaded {
    /// The number of the vertex, the first one's counted in.
    Vertex,
    /// The number of the instance, from zero on.
    Instance,
    /// The components of the attribute with this place in [`AdrenoOptions::attributes`].
    Attribute {
        place: u8,
        components: u8,
    },
    /// The place in the workgroup, three words.
    LocalPlace,
    /// The weights of the second and third vertex: at the centre, the centroid or the sample.
    Weights {
        is_linear: bool,
        place: u8,
    },
    /// w at the pixel's centre.
    W,
    /// The place on the screen in sixteenths, two whole numbers.
    Place,
    /// The depth and 1/w.
    DepthAndOverW,
    /// All ones in the lower half where the back is seen.
    Facing,
    Sample,
    Coverage,
    ShadingRate,
}

impl Preloaded {
    /// How many registers it takes.
    pub const fn words(self) -> u8 {
        match self {
            Self::LocalPlace => 3,
            Self::Weights { .. } | Self::Place | Self::DepthAndOverW => 2,
            Self::Attribute { components, .. } => components,
            _ => 1,
        }
    }
}

/// A component a fragment shader takes from the stage before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Input {
    pub slot: Slot,
    pub component: u8,
    /// Whether it is the first vertex's for the whole primitive.
    pub is_flat: bool,
}

/// What a shader needs around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Prepared {
    pub user_data: Vec<UserData>,
    pub preloaded: Vec<Preloaded>,
    pub inputs: Vec<Input>,
    pub lanes: u8,
}

impl Prepared {
    /// What the hardware puts in registers and the first word of each.
    pub(super) fn places(&self) -> Vec<(Preloaded, u8)> {
        let mut at = 0;
        self.preloaded
            .iter()
            .map(|&one| {
                let place = at;
                at += one.words();
                (one, place)
            })
            .collect()
    }

    pub(super) fn preloaded_words(&self) -> u16 {
        self.preloaded
            .iter()
            .map(|one| u16::from(one.words()))
            .sum()
    }
}

/// Has a fragment that was given up know that it is one of those that only help others.
struct Demotions {
    is_given_up: Local,
}

impl Rewriter for Demotions {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        if let Kind::Demote(condition) = kind {
            let zero = builder.integer(0);
            let given_up = match condition {
                Some(condition) => {
                    let before = builder.read_local(self.is_given_up, zero);
                    builder.alu(Alu::Or, &[before, condition])
                }
                None => builder.truth(true),
            };
            builder.write_local(self.is_given_up, zero, given_up);
        }
        Some(kind)
    }

    fn replace(&mut self, builder: &mut Builder, kind: &Kind, _: &[Width]) -> Option<Vec<Value>> {
        if !matches!(kind, Kind::System(SystemValue::HelperInvocation)) {
            return None;
        }
        let zero = builder.integer(0);
        let given_up = builder.read_local(self.is_given_up, zero);
        let was_one = builder.system(SystemValue::HelperInvocation);
        Some(alloc::vec![builder.alu(Alu::Or, &[was_one, given_up])])
    }
}

/// Has the shader itself follow which fragments it gave up, where it asks: the hardware only
/// says which were none from the start.
pub(super) fn follow_demotions(shader: &mut Shader) {
    let (mut asks, mut gives_up) = (false, false);
    shader.body.for_each(&mut |operation| match operation.kind {
        Kind::System(SystemValue::HelperInvocation) => asks = true,
        Kind::Demote(_) => gives_up = true,
        _ => {}
    });
    if !asks || !gives_up {
        return;
    }
    let mut start = Builder::new(core::mem::replace(shader, Shader::new(shader.stage)));
    let is_given_up = start.local(Width::Bool, 1);
    *shader = start.finish();
    rewrite(shader, &mut Demotions { is_given_up });
    let mut define = |kind: Kind, width: Width| {
        let results: Results = shader.define([width]);
        (results.first, Operation { results, kind })
    };
    let (index, zero) = define(Kind::Constant(0), Width::W32);
    let (value, no) = define(Kind::Constant(0), Width::Bool);
    let write = Operation::effect(Kind::WriteLocal {
        local: is_given_up,
        index,
        value,
    });
    shader.body.operations.splice(0..0, [zero, no, write]);
}

struct AdrenoHardware<'a> {
    options: &'a AdrenoOptions<'a>,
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
    options: &AdrenoOptions<'_>,
    lanes: u8,
) -> Result<Prepared, CompileError> {
    let mut hardware = AdrenoHardware {
        options,
        stage: shader.stage,
        is_by_sample: shader.execution.per_sample,
        workgroup: shader.execution.workgroup,
        inputs: shader.inputs.clone(),
        prepared: Prepared {
            user_data: Vec::new(),
            preloaded: Vec::new(),
            inputs: Vec::new(),
            lanes,
        },
        error: None,
    };
    hardware::prepare(shader, &mut hardware);
    match hardware.error {
        Some(error) => Err(error),
        None => Ok(hardware.prepared),
    }
}

impl AdrenoHardware<'_> {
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
        ask(builder, own::USER, place, &[], false, Width::W32)
    }

    fn refuse(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    fn preloaded(&mut self, builder: &mut Builder, what: Preloaded, word: u8) -> Value {
        let known = &mut self.prepared.preloaded;
        let place = known.iter().position(|one| *one == what);
        let place = crate::ir::number(place.unwrap_or_else(|| {
            known.push(what);
            known.len() - 1
        }));
        let detail = place << WORD_BITS | u32::from(word);
        ask(builder, own::PRELOADED, detail, &[], true, Width::W32)
    }

    fn weights(&mut self, builder: &mut Builder, way: Way) -> [Value; 2] {
        const AT_SAMPLE: u8 = 2;
        let place = match way.place {
            0 if self.is_by_sample => AT_SAMPLE,
            place => place,
        };
        let what = Preloaded::Weights {
            is_linear: way.is_linear,
            place,
        };
        [0, 1].map(|word| self.preloaded(builder, what, word))
    }

    /// The number of an input among those the hardware is asked for.
    fn input_place(&mut self, slot: Slot, component: u8, is_flat: bool) -> u32 {
        let input = Input {
            slot,
            component,
            is_flat,
        };
        let known = &mut self.prepared.inputs;
        let place = known.iter().position(|one| *one == input);
        crate::ir::number(place.unwrap_or_else(|| {
            known.push(input);
            known.len() - 1
        }))
    }

    fn at_weights(
        &mut self,
        builder: &mut Builder,
        (slot, component): (Slot, u8),
        weights: [Value; 2],
    ) -> Value {
        let place = self.input_place(slot, component, false);
        ask(builder, own::INTERPOLATE, place, &weights, true, Width::W32)
    }

    fn at_vertex(&mut self, builder: &mut Builder, input: (Slot, u8), vertex: u8) -> Value {
        let weights = [1, 2].map(|other| {
            let weight = if other == vertex { 1.0 } else { 0.0 };
            builder.float(weight, Width::W32)
        });
        self.at_weights(builder, input, weights)
    }

    fn flat(&mut self, builder: &mut Builder, slot: Slot, component: u8) -> Value {
        let place = self.input_place(slot, component, true);
        ask(builder, own::FLAT, place, &[], true, Width::W32)
    }

    fn local_index(&mut self, builder: &mut Builder) -> Value {
        let place = [0, 1, 2].map(|axis: u8| match self.workgroup[usize::from(axis)] {
            1 => builder.integer(0),
            _ => self.preloaded(builder, Preloaded::LocalPlace, axis),
        });
        index_in_workgroup(builder, place, self.workgroup)
    }

    fn lane(&mut self, builder: &mut Builder) -> Value {
        if self.options.generation > Generation::Adreno6 {
            return ask(builder, own::LANE, 0, &[], true, Width::W32);
        }
        if self.stage != Stage::Compute {
            self.refuse("a lane's number outside of compute shaders");
            return builder.integer(0);
        }
        let index = self.local_index(builder);
        let last = builder.integer(u32::from(self.prepared.lanes) - 1);
        builder.alu(Alu::And, &[index, last])
    }

    /// The samples of the pixel this invocation's primitive covers, a bit each.
    fn coverage(&mut self, builder: &mut Builder, is_own: bool) -> Value {
        let coverage = self.preloaded(builder, Preloaded::Coverage, 0);
        if !is_own {
            return coverage;
        }
        let sample = self.preloaded(builder, Preloaded::Sample, 0);
        let one = builder.integer(1);
        let own = builder.alu(Alu::ShiftLeft, &[one, sample]);
        builder.alu(Alu::And, &[coverage, own])
    }

    fn is_zero(builder: &mut Builder, word: Value) -> Value {
        let zero = builder.integer(0);
        builder.alu(Alu::IEqual, &[word, zero])
    }

    fn varying_of(&self, slot: Slot, component: u8) -> Option<&Varying> {
        self.inputs.iter().find(|varying| {
            let reach = varying.slot..varying.slot + varying.slots.max(1);
            reach.contains(&slot) && varying.components >> component & 1 != 0
        })
    }

    fn weight_of_vertex(&mut self, builder: &mut Builder, vertex: u8, is_linear: bool) -> Value {
        let way = Way {
            is_linear,
            ..Way::CENTRE
        };
        let [second, third] = self.weights(builder, way);
        match vertex {
            0 => {
                let one = builder.float(1.0, Width::W32);
                let left = builder.fsub(one, second);
                builder.fsub(left, third)
            }
            1 => second,
            _ => third,
        }
    }
}

impl Hardware for AdrenoHardware<'_> {
    fn system(&mut self, builder: &mut Builder, value: SystemValue) -> Option<Value> {
        const LOWER_HALF: u32 = 0xFFFF;
        const SIXTEENTH: f64 = 1.0 / 16.0;
        let is_fragment = self.stage == Stage::Fragment;
        let is_compute = self.stage == Stage::Compute;
        let lanes = u32::from(self.prepared.lanes);
        let [x, y, z] = self.workgroup;
        Some(match value {
            SystemValue::VertexIndex => self.preloaded(builder, Preloaded::Vertex, 0),
            SystemValue::InstanceIndex => {
                let instance = self.preloaded(builder, Preloaded::Instance, 0);
                let first = self.user(builder, UserData::BaseInstance);
                builder.iadd(instance, first)
            }
            SystemValue::BaseVertex => self.user(builder, UserData::BaseVertex),
            SystemValue::BaseInstance => self.user(builder, UserData::BaseInstance),
            SystemValue::DrawIndex => self.user(builder, UserData::DrawIndex),
            SystemValue::ViewIndex | SystemValue::AttachmentLayer if is_fragment => {
                self.flat(builder, slot::LAYER, 0)
            }
            SystemValue::ViewIndex => self.user(builder, UserData::ViewIndex),
            SystemValue::FragmentCoordinate(axis) if axis < 2 => {
                let place = self.preloaded(builder, Preloaded::Place, axis);
                let place = builder.alu_to(Alu::SToF, &[place], Width::W32);
                let part = builder.float(SIXTEENTH, Width::W32);
                builder.fmul(place, part)
            }
            SystemValue::FragmentCoordinate(axis) => {
                self.preloaded(builder, Preloaded::DepthAndOverW, axis - 2)
            }
            SystemValue::FrontFacing => {
                let word = self.preloaded(builder, Preloaded::Facing, 0);
                let half = builder.integer(LOWER_HALF);
                let half = builder.alu(Alu::And, &[word, half]);
                Self::is_zero(builder, half)
            }
            SystemValue::SampleId => self.preloaded(builder, Preloaded::Sample, 0),
            SystemValue::SamplePosition(axis) => {
                let samples = if self.is_by_sample {
                    self.options.samples
                } else {
                    1
                };
                let sample = self.preloaded(builder, Preloaded::Sample, 0);
                place_of_sample(builder, samples, sample, axis)
            }
            SystemValue::SampleMaskIn => self.coverage(builder, self.is_by_sample),
            SystemValue::HelperInvocation => {
                let own = self.coverage(builder, true);
                Self::is_zero(builder, own)
            }
            SystemValue::Barycentric(vertex) => self.weight_of_vertex(builder, vertex, false),
            SystemValue::BarycentricLinear(vertex) => self.weight_of_vertex(builder, vertex, true),
            SystemValue::ShadingRate => self.preloaded(builder, Preloaded::ShadingRate, 0),
            SystemValue::LocalInvocationId(axis) => match self.workgroup[usize::from(axis)] {
                1 => builder.integer(0),
                _ => self.preloaded(builder, Preloaded::LocalPlace, axis),
            },
            SystemValue::LocalInvocationIndex => self.local_index(builder),
            SystemValue::WorkgroupId(axis) if is_compute => {
                ask(builder, own::WORKGROUP, axis.into(), &[], false, Width::W32)
            }
            SystemValue::WorkgroupCount(axis) => self.user(builder, UserData::WorkgroupCount(axis)),
            SystemValue::SubgroupInvocation => self.lane(builder),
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
        let weights = self.weights(builder, way);
        self.at_weights(builder, (slot, component), weights)
    }

    fn plane(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        vertex: u8,
        is_flat: bool,
    ) -> Value {
        let input = (slot, component);
        if !is_flat {
            let first = self.at_vertex(builder, input, 0);
            if vertex == 0 {
                return first;
            }
            let other = self.at_vertex(builder, input, vertex);
            return builder.fsub(other, first);
        }
        let varying = self.varying_of(slot, component);
        let is_at_vertices =
            varying.is_some_and(|varying| varying.interpolation == Interpolation::PerVertex);
        if !is_at_vertices {
            return self.flat(builder, slot, component);
        }
        if varying.is_some_and(|varying| !varying.float) {
            self.refuse("a whole number at each vertex");
        }
        self.at_vertex(builder, input, vertex)
    }

    fn even_weights(&mut self, builder: &mut Builder, is_linear: bool) -> Vec<Value> {
        let way = Way {
            is_linear,
            ..Way::CENTRE
        };
        let place = way.place;
        let what = Preloaded::Weights { is_linear, place };
        let weights = [0, 1].map(|word| self.preloaded(builder, what, word));
        if is_linear {
            return weights.to_vec();
        }
        let w = self.preloaded(builder, Preloaded::W, 0);
        let over_w = builder.alu(Alu::FReciprocal, &[w]);
        let mut even: Vec<Value> = weights
            .iter()
            .map(|&weight| builder.fmul(weight, over_w))
            .collect();
        even.push(over_w);
        even
    }

    fn fetch(&mut self, builder: &mut Builder, slot: Slot, count: u8) -> Option<Vec<Value>> {
        let place = self
            .options
            .attributes
            .iter()
            .position(|&attribute| attribute == slot)?;
        let components = count.clamp(1, 4);
        let what = Preloaded::Attribute {
            place: place as u8,
            components,
        };
        Some(
            (0..components)
                .map(|word| self.preloaded(builder, what, word))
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
                Space::Constants => {
                    for is_high in [false, true] {
                        self.user_place(UserData::Constants { is_high });
                    }
                }
                _ => {}
            }
        }
        for table in tables {
            for is_high in [false, true] {
                self.user_place(UserData::Table { table, is_high });
            }
        }
        if is_of_other_stages(kind) {
            self.refuse("a stage written out before");
        }
    }
}
