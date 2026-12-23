//! Writes a shader with the words AMD's hardware hands it and the arithmetic its texture unit
//! leaves to the shader, still in the shared form.

use super::arguments::{Argument, Weights};
use super::{AmdOptions, CompileError, Generation, POINT_COORDINATE, Rate, UserData};
use crate::builder::Builder;
use crate::ir::{
    Alu, Derivative, Dimension, Few, ImageAccess, ImageShape, InputPlace, Interpolation, Kind,
    Level, Number, Own, Resource, Sample, SampleKind, Sampling, Shader, Slot, Space, Stage,
    SystemValue, Value, Varying, Width, slot,
};
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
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

/// How a component of an input is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Taken {
    By(Weights),
    /// By the vertex's place in the hardware's order.
    AtVertex(u8),
}

/// A component of an input slot and how it is taken.
type Need = (Slot, u8, Taken);

struct Preparer<'a> {
    options: &'a AmdOptions<'a>,
    stage: Stage,
    is_by_sample: bool,
    workgroup: [u32; 3],
    inputs: Vec<Varying>,
    outputs: Vec<Varying>,
    prepared: Prepared,
    has_inline_constants: bool,
    taken: BTreeMap<Need, Value>,
    fetched: BTreeMap<Slot, Vec<Value>>,
    /// The weights divided by w and 1/w, or the ones straight across the screen, and how each
    /// changes across and down.
    offset_weights: [Option<Vec<[Value; 3]>>; 2],
    error: Option<CompileError>,
}

fn ask(
    builder: &mut Builder,
    number: u16,
    detail: u32,
    arguments: &[Value],
    differs: bool,
    width: Width,
) -> Value {
    ask_several(builder, number, detail, arguments, differs, &[width])[0]
}

fn ask_several(
    builder: &mut Builder,
    number: u16,
    detail: u32,
    arguments: &[Value],
    differs: bool,
    widths: &[Width],
) -> Vec<Value> {
    let kind = Kind::Own(Box::new(Own {
        number,
        detail,
        arguments: arguments.to_vec(),
        is_effect: false,
        differs,
        is_shared: !differs,
    }));
    builder
        .define(kind, widths.iter().copied())
        .iter()
        .collect()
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

/// A word as a value of `width`.
fn from_word(builder: &mut Builder, word: Value, width: Width, is_float: bool) -> Value {
    match width {
        Width::W32 => word,
        Width::Bool => builder.is_nonzero(word),
        Width::W16 if is_float => builder.alu_to(Alu::FToF, &[word], width),
        _ => builder.alu_to(Alu::UToU, &[word], width),
    }
}

/// A value as a word of the same number.
fn as_word(builder: &mut Builder, value: Value, number: Number) -> Value {
    match (builder.width(value), number) {
        (Width::W32, _) => value,
        (Width::W16, Number::Float) => builder.alu_to(Alu::FToF, &[value], Width::W32),
        (_, Number::Signed) => builder.alu_to(Alu::SToS, &[value], Width::W32),
        _ => builder.alu_to(Alu::UToU, &[value], Width::W32),
    }
}

/// Rewrites `shader` for the hardware's arguments; `has_inline_constants` says whether push
/// constants are given as words where the shader names them all.
pub(super) fn prepare(
    shader: &mut Shader,
    options: &AmdOptions<'_>,
    has_inline_constants: bool,
) -> Result<Prepared, CompileError> {
    let mut preparer = Preparer {
        options,
        stage: shader.stage,
        is_by_sample: shader.execution.per_sample,
        workgroup: shader.execution.workgroup,
        inputs: shader.inputs.clone(),
        outputs: shader.outputs.clone(),
        prepared: Prepared::default(),
        has_inline_constants: has_inline_constants && names_all_constants(shader),
        taken: BTreeMap::new(),
        fetched: BTreeMap::new(),
        offset_weights: [None, None],
        error: None,
    };
    let body = core::mem::take(&mut shader.body);
    let taken = core::mem::replace(shader, Shader::new(shader.stage));
    let mut builder = Builder::new(taken);
    match preparer.stage {
        Stage::Vertex => preparer.fetch_all(&mut builder, &body),
        Stage::Fragment => preparer.take_all(&mut builder, &body),
        _ => {}
    }
    *shader = builder.finish();
    let mut start = core::mem::take(&mut shader.body.operations);
    start.pop();
    shader.body = body;
    rewrite(shader, &mut preparer);
    start.append(&mut shader.body.operations);
    shader.body.operations = start;
    match preparer.error {
        Some(error) => Err(error),
        None => Ok(preparer.prepared),
    }
}

/// Whether every push constant is read as whole words at a place known now, and they are few.
fn names_all_constants(shader: &Shader) -> bool {
    const MOST_WORDS: usize = 8;
    let constants = shader.constants();
    let mut words = BTreeSet::new();
    let mut is_known = true;
    shader.body.for_each(&mut |operation| {
        let Kind::Read {
            space: Space::PushConstant,
            address,
            ..
        } = operation.kind
        else {
            return;
        };
        let Some(address) = constants[address.index()].filter(|address| address % 4 == 0) else {
            is_known = false;
            return;
        };
        let mut at = address / 4;
        for result in operation.results.iter() {
            let width = shader.width(result);
            is_known &= matches!(width, Width::W32 | Width::W64);
            for _ in 0..width.bytes() / 4 {
                words.insert(at);
                at += 1;
            }
        }
    });
    is_known && words.len() <= MOST_WORDS
}

impl Preparer<'_> {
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

    fn declared(&self, slot: Slot, component: u8) -> Varying {
        self.inputs
            .iter()
            .find(|varying| {
                let reach = varying.slot..varying.slot + varying.slots.max(1);
                reach.contains(&slot) && varying.components >> component & 1 != 0
            })
            .copied()
            .unwrap_or(Varying {
                interpolation: Interpolation::Flat,
                float: false,
                ..Varying::float(slot, 1 << component)
            })
    }

    /// How a read of a fragment's input takes it; none when it is worked out from the vertices.
    fn way(varying: &Varying, vertex: Option<u64>, place: InputPlace) -> Option<Taken> {
        let sampling = match place {
            InputPlace::Centroid => Sampling::Centroid,
            _ => varying.sampling,
        };
        Some(match (varying.interpolation, sampling) {
            (Interpolation::Flat, _) => Taken::AtVertex(0),
            (Interpolation::PerVertex, _) => Taken::AtVertex(vertex.unwrap_or(0).min(2) as u8),
            _ if matches!(place, InputPlace::Offset(..) | InputPlace::Sample(_)) => return None,
            (Interpolation::Smooth, Sampling::Centre) => Taken::By(Weights::Centre),
            (Interpolation::Smooth, Sampling::Centroid) => Taken::By(Weights::Centroid),
            (Interpolation::Smooth, Sampling::Sample) => Taken::By(Weights::Sample),
            (Interpolation::Linear, Sampling::Centre) => Taken::By(Weights::LinearCentre),
            (Interpolation::Linear, Sampling::Centroid) => Taken::By(Weights::LinearCentroid),
            (Interpolation::Linear, Sampling::Sample) => Taken::By(Weights::LinearSample),
        })
    }

    fn weights(builder: &mut Builder, weights: Weights) -> [Value; 2] {
        [0, 1].map(|component| argument(builder, Argument::weight(weights, component)))
    }

    /// Reads every input of a fragment shader at its start, where the whole quad is there.
    fn take_all(&mut self, builder: &mut Builder, body: &crate::ir::Region) {
        let mut constants = BTreeMap::new();
        body.for_each(&mut |operation| {
            if let Kind::Constant(bits) = operation.kind {
                constants.insert(operation.results.first, bits);
            }
        });
        let mut needs: BTreeSet<Need> = BTreeSet::new();
        let mut places = BTreeSet::new();
        body.for_each(&mut |operation| match operation.kind {
            Kind::ReadInput {
                slot,
                component,
                vertex,
                place,
                ..
            } => {
                for further in 0..operation.results.count as u8 {
                    let component = component + further;
                    let varying = self.declared(slot, component);
                    let known = vertex.map(|vertex| constants.get(&vertex).copied());
                    if varying.interpolation == Interpolation::PerVertex && known == Some(None) {
                        for vertex in 0..3 {
                            needs.insert((slot, component, Taken::AtVertex(vertex)));
                        }
                        continue;
                    }
                    match Self::way(&varying, known.flatten(), place) {
                        Some(way) => {
                            needs.insert((slot, component, way));
                        }
                        None => {
                            for vertex in 0..3 {
                                needs.insert((slot, component, Taken::AtVertex(vertex)));
                            }
                            places.insert(varying.interpolation == Interpolation::Linear);
                        }
                    }
                }
            }
            Kind::System(SystemValue::PointCoordinate(axis)) => {
                needs.insert((POINT_COORDINATE, axis, Taken::By(Weights::Centre)));
            }
            Kind::System(SystemValue::PrimitiveId) => {
                needs.insert((slot::PRIMITIVE_ID, 0, Taken::AtVertex(0)));
            }
            _ => {}
        });
        for need @ (slot, component, way) in needs {
            let value = match way {
                Taken::By(weights) => {
                    let attribute = self.attribute(slot, false);
                    let weights = Self::weights(builder, weights);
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
                Taken::AtVertex(vertex) => {
                    let interpolation = self.declared(slot, component).interpolation;
                    let is_flat = matches!(
                        interpolation,
                        Interpolation::Flat | Interpolation::PerVertex
                    );
                    let attribute = self.attribute(slot, is_flat);
                    let detail = attribute_detail(attribute, component, vertex);
                    ask(builder, own::PLANE, detail, &[], true, Width::W32)
                }
            };
            self.taken.insert(need, value);
        }
        for is_linear in places {
            let first = match is_linear {
                true => Argument::weight(Weights::LinearCentre, 0),
                false => Argument::weight(Weights::OverW, 0),
            };
            let count = if is_linear { 2 } else { 3 };
            let changing = (0..count)
                .map(|component| {
                    let value = argument(builder, first.after(component));
                    let change = |builder: &mut Builder, vertical| {
                        let derivative = Derivative {
                            vertical,
                            fine: true,
                        };
                        builder.one(Kind::Derivative(derivative, value), Width::W32)
                    };
                    [value, change(builder, false), change(builder, true)]
                })
                .collect();
            self.offset_weights[usize::from(is_linear)] = Some(changing);
        }
    }

    fn input(&self, slot: Slot, component: u8, way: Taken, builder: &mut Builder) -> Value {
        match self.taken.get(&(slot, component, way)) {
            Some(&value) => value,
            None => builder.integer(0),
        }
    }

    fn fragment_input(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Vec<Value> {
        let &Kind::ReadInput {
            slot,
            component,
            vertex,
            place,
            ..
        } = kind
        else {
            return Vec::new();
        };
        let mut values = Vec::with_capacity(widths.len());
        for (component, &width) in (component..).zip(widths) {
            let varying = self.declared(slot, component);
            let known = vertex.map(|vertex| builder.known(vertex));
            let word = if let (Interpolation::PerVertex, Some(None), Some(vertex)) =
                (varying.interpolation, known, vertex)
            {
                let all =
                    [0, 1, 2].map(|at| self.input(slot, component, Taken::AtVertex(at), builder));
                crate::formulas::choose(builder, &all, vertex)
            } else {
                match (Self::way(&varying, known.flatten(), place), place) {
                    (Some(way), _) => self.input(slot, component, way, builder),
                    (None, InputPlace::Offset(x, y)) => {
                        let is_linear = varying.interpolation == Interpolation::Linear;
                        self.at_offset(builder, slot, component, [x, y], is_linear)
                    }
                    (None, _) => builder.integer(0),
                }
            };
            values.push(from_word(builder, word, width, varying.float));
        }
        values
    }

    /// An input worked out from its vertices at an offset from the pixel's centre.
    fn at_offset(
        &self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        offset: [Value; 2],
        is_linear: bool,
    ) -> Value {
        let Some(changing) = &self.offset_weights[usize::from(is_linear)] else {
            return builder.integer(0);
        };
        let moved: Vec<Value> = changing
            .iter()
            .map(|&[value, across, down]| {
                let x = builder.fmul(across, offset[0]);
                let y = builder.fmul(down, offset[1]);
                builder.sum(&[value, x, y])
            })
            .collect();
        let weights = match moved[..] {
            [i, j, over_w] => {
                let w = builder.alu(Alu::FReciprocal, &[over_w]);
                [builder.fmul(i, w), builder.fmul(j, w)]
            }
            _ => [moved[0], moved[1]],
        };
        let [first, second, third] =
            [0, 1, 2].map(|vertex| self.input(slot, component, Taken::AtVertex(vertex), builder));
        let second = builder.fmul(second, weights[0]);
        let third = builder.fmul(third, weights[1]);
        builder.sum(&[first, second, third])
    }

    /// Reads every attribute of a vertex at the shader's start.
    fn fetch_all(&mut self, builder: &mut Builder, body: &crate::ir::Region) {
        let mut slots: BTreeMap<Slot, u8> = BTreeMap::new();
        body.for_each(&mut |operation| {
            if let Kind::ReadInput {
                slot, component, ..
            } = operation.kind
            {
                let end = component + operation.results.count as u8;
                let most = slots.entry(slot).or_insert(0);
                *most = (*most).max(end);
            }
        });
        for (slot, count) in slots {
            let place = self
                .options
                .attributes
                .iter()
                .position(|attribute| attribute.slot == slot);
            let Some(place) = place else {
                continue;
            };
            self.user_place(UserData::Attributes);
            let index = match self.options.attributes[place].rate {
                Rate::Vertex => self.system(builder, SystemValue::VertexIndex),
                Rate::Instance(divisor) => {
                    let first = self.user(builder, UserData::BaseInstance);
                    match divisor {
                        0 => Some(first),
                        _ => {
                            let instance = argument(builder, Argument::INSTANCE);
                            let divisor = builder.integer(divisor);
                            let step = builder.alu(Alu::UDiv, &[instance, divisor]);
                            Some(builder.iadd(step, first))
                        }
                    }
                }
            };
            let Some(index) = index else {
                continue;
            };
            let widths = alloc::vec![Width::W32; usize::from(count)];
            let place = crate::ir::number(place);
            let words = ask_several(builder, own::FETCH, place, &[index], true, &widths);
            self.fetched.insert(slot, words);
        }
    }

    fn vertex_input(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        widths: &[Width],
    ) -> Vec<Value> {
        (component..)
            .zip(widths)
            .map(|(component, &width)| {
                let is_float = self.declared(slot, component).float;
                let word = self
                    .fetched
                    .get(&slot)
                    .and_then(|words| words.get(usize::from(component)).copied());
                let word = match word {
                    Some(word) => word,
                    None if component == 3 && is_float => builder.float(1.0, Width::W32),
                    None => builder.integer(u32::from(component == 3)),
                };
                from_word(builder, word, width, is_float)
            })
            .collect()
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

    /// A value of the pipeline, or none when a shader of this stage has none.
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
            SystemValue::PrimitiveId if is_fragment => {
                self.input(slot::PRIMITIVE_ID, 0, Taken::AtVertex(0), builder)
            }
            SystemValue::PrimitiveId => argument(builder, Argument::PRIMITIVE),
            SystemValue::FragmentCoordinate(3) => {
                let w = argument(builder, Argument::FRAGMENT_PLACE.after(3));
                builder.alu(Alu::FReciprocal, &[w])
            }
            SystemValue::FragmentCoordinate(axis) => {
                argument(builder, Argument::FRAGMENT_PLACE.after(u32::from(axis)))
            }
            SystemValue::PointCoordinate(axis) => {
                let way = Taken::By(Weights::Centre);
                self.input(POINT_COORDINATE, axis, way, builder)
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

    /// Notes what the driver must give for `kind` to reach its memory.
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
        if let Kind::OrderedPart { .. } = kind
            && self.generation() < Generation::Gfx11
        {
            self.error = Some(CompileError::Unsupported("ordered fragments"));
        }
    }

    fn inline_constants(
        &mut self,
        builder: &mut Builder,
        address: Value,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let mut at = u32::try_from(builder.known(address)?).ok()? / 4;
        let mut word = |builder: &mut Builder| {
            at += 1;
            self.user(builder, UserData::PushConstant(at - 1))
        };
        let values = widths
            .iter()
            .map(|&width| {
                let low = word(builder);
                match width {
                    Width::W64 => {
                        let high = word(builder);
                        builder.alu(Alu::Join, &[low, high])
                    }
                    _ => low,
                }
            })
            .collect();
        Some(values)
    }

    /// Whether the first generation's lack of images with one axis matters for `shape`.
    fn widens(&self, shape: ImageShape) -> bool {
        self.generation() == Generation::Gfx9 && shape.dimension == Dimension::One
    }

    fn texel_access(&self, builder: &mut Builder, access: &ImageAccess) -> ImageAccess {
        let mut access = access.clone();
        let mut place: Vec<Value> = access
            .coordinates
            .as_slice()
            .iter()
            .map(|&axis| as_word(builder, axis, Number::Signed))
            .collect();
        if self.widens(access.shape) {
            place.insert(1, builder.integer(0));
            access.shape.dimension = Dimension::Two;
        }
        if access.shape.dimension == Dimension::Cube {
            access.shape.dimension = Dimension::Two;
            access.shape.arrayed = true;
        }
        access.coordinates = Few::new(&place);
        access.sample = access
            .sample
            .map(|sample| as_word(builder, sample, Number::Unsigned));
        access
    }

    /// `sample` with its place and changes as the texture unit takes them.
    fn sample(&self, builder: &mut Builder, sample: &Sample) -> Sample {
        let mut sample = sample.clone();
        let is_fetch = sample.kind == SampleKind::Fetch;
        let number = match is_fetch {
            true => Number::Signed,
            false => Number::Float,
        };
        let mut place: Vec<Value> = sample
            .coordinates
            .as_slice()
            .iter()
            .map(|&axis| as_word(builder, axis, number))
            .collect();
        let mut level = match sample.level {
            Level::Bias(bias) => Level::Bias(as_word(builder, bias, Number::Float)),
            Level::Explicit(level) => {
                let level = as_word(builder, level, number);
                match builder.known(level) {
                    Some(0) => Level::Base,
                    _ => Level::Explicit(level),
                }
            }
            Level::Gradient(across, down) => {
                let mut full = |few: Few| {
                    let words: Vec<Value> = few
                        .as_slice()
                        .iter()
                        .map(|&value| as_word(builder, value, Number::Float))
                        .collect();
                    Few::new(&words)
                };
                Level::Gradient(full(across), full(down))
            }
            level => level,
        };
        let is_apart = |resource: &Resource| {
            matches!(
                resource,
                Resource::Table {
                    divergent: true,
                    ..
                }
            )
        };
        let is_divergent = is_apart(&sample.image) || sample.sampler.as_ref().is_some_and(is_apart);
        if is_divergent
            && matches!(sample.kind, SampleKind::Filter)
            && matches!(level, Level::Implicit | Level::Bias(_))
        {
            level = self.gradient_of(builder, &place[..sample.shape.offsets()], level);
        }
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
                let offset = as_word(builder, offset, Number::Signed);
                let low = builder.alu(Alu::And, &[offset, six]);
                let at = builder.integer(at * 8);
                let moved = builder.alu(Alu::ShiftLeft, &[low, at]);
                packed = builder.alu(Alu::Or, &[packed, moved]);
            }
            sample.offset = Few::new(&[packed]);
        }
        sample.compare = sample
            .compare
            .map(|value| as_word(builder, value, Number::Float));
        sample.least_level = sample
            .least_level
            .map(|value| as_word(builder, value, Number::Float));
        sample.sample = sample
            .sample
            .map(|value| as_word(builder, value, Number::Unsigned));
        sample.coordinates = Few::new(&place);
        sample.level = level;
        sample
    }

    /// How `place` changes, found before the lanes are taken apart by their resources.
    fn gradient_of(&self, builder: &mut Builder, place: &[Value], level: Level) -> Level {
        let scale = match level {
            Level::Bias(bias) => Some(builder.alu(Alu::FExp2, &[bias])),
            _ => None,
        };
        let mut change = |vertical: bool| {
            let values: Vec<Value> = place
                .iter()
                .map(|&axis| {
                    let derivative = Derivative {
                        vertical,
                        fine: false,
                    };
                    let change = builder.one(Kind::Derivative(derivative, axis), Width::W32);
                    match scale {
                        Some(scale) => builder.fmul(change, scale),
                        None => change,
                    }
                })
                .collect();
            Few::new(&values)
        };
        Level::Gradient(change(false), change(true))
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

    /// Reads whole words with `kind` and gives them back in `widths`.
    fn widened(builder: &mut Builder, kind: Kind, widths: &[Width], number: Number) -> Vec<Value> {
        let full = widths.iter().map(|&width| match width {
            Width::W64 => Width::W64,
            _ => Width::W32,
        });
        let words = builder.define(kind, full);
        words
            .iter()
            .zip(widths)
            .map(|(word, &width)| match width {
                Width::W64 => word,
                _ => from_word(builder, word, width, number == Number::Float),
            })
            .collect()
    }
}

impl Rewriter for Preparer<'_> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        self.note(&kind);
        match kind {
            Kind::WriteOutput {
                slot,
                component,
                values,
                ..
            } => {
                for (component, &value) in (component..).zip(values.as_slice()) {
                    let varying = self.outputs.iter().find(|varying| {
                        varying.slot == slot && varying.components >> component & 1 != 0
                    });
                    let number = varying.map_or(Number::Float, |varying| {
                        Number::new(varying.float, varying.signed)
                    });
                    let value = as_word(builder, value, number);
                    builder.effect(Kind::WriteOutput {
                        slot,
                        component,
                        index: None,
                        vertex: None,
                        values: Few::new(&[value]),
                    });
                }
                None
            }
            Kind::WriteImage(access, values) => {
                let access = self.texel_access(builder, &access);
                let values: Vec<Value> = values
                    .as_slice()
                    .iter()
                    .map(|&value| match builder.width(value) {
                        Width::W64 => value,
                        _ => as_word(builder, value, access.number),
                    })
                    .collect();
                Some(Kind::WriteImage(Box::new(access), Few::new(&values)))
            }
            Kind::AtomicImage {
                image,
                operation,
                value,
                compare,
            } => {
                let image = Box::new(self.texel_access(builder, &image));
                Some(Kind::AtomicImage {
                    image,
                    operation,
                    value,
                    compare,
                })
            }
            Kind::EmitVertex { .. }
            | Kind::EndPrimitive { .. }
            | Kind::SetMeshOutputs { .. }
            | Kind::EmitMeshTasks(_)
            | Kind::RayQuery(_)
            | Kind::TraceRay(_)
            | Kind::CallShader { .. }
            | Kind::ReportHit { .. }
            | Kind::EndAnyHit { .. } => {
                self.error = Some(CompileError::Unsupported("a stage written out before"));
                None
            }
            other => Some(other),
        }
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        match kind {
            &Kind::Constant(bits) => Some(alloc::vec![builder.constant(bits, widths[0])]),
            &Kind::System(value) => {
                let found = self.system(builder, value);
                let found = found.unwrap_or_else(|| builder.undefined(widths[0]));
                Some(alloc::vec![found])
            }
            &Kind::ReadInput {
                slot, component, ..
            } => Some(match self.stage {
                Stage::Vertex => self.vertex_input(builder, slot, component, widths),
                _ => self.fragment_input(builder, kind, widths),
            }),
            &Kind::Read {
                space: Space::PushConstant,
                address,
                ..
            } if self.has_inline_constants => self.inline_constants(builder, address, widths),
            Kind::Sample(sample) => {
                self.note(kind);
                let sample = self.sample(builder, sample);
                let number = sample.number;
                let is_level = sample.kind == SampleKind::QueryLevel;
                let kind = Kind::Sample(Box::new(sample));
                let number = if is_level { Number::Float } else { number };
                Some(Self::widened(builder, kind, widths, number))
            }
            Kind::ReadImage(access) => {
                self.note(kind);
                let access = self.texel_access(builder, access);
                let number = access.number;
                let kind = Kind::ReadImage(Box::new(access));
                Some(Self::widened(builder, kind, widths, number))
            }
            _ => None,
        }
    }
}
