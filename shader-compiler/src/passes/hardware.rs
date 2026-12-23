//! What preparing a shader for a GPU has in common: every input is read at the shader's start
//! where the hardware has it, outputs, places and texels become whole words, and the values of
//! the pipeline come from what the hardware hands the shader. A back end says how, as a
//! [`Hardware`].

use super::rewrite::{Rewriter, rewrite};
use super::samples::SAMPLE_PLACES;
use crate::builder::Builder;
use crate::ir::{
    Alu, Derivative, Dimension, Few, ImageAccess, ImageQuery, InputPlace, Interpolation, Kind,
    Level, Number, Own, Region, Resource, Sample, SampleKind, Sampling, Shader, Slot, Space, Stage,
    SystemValue, Value, Varying, Width, slot,
};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// The input slot of a fragment shader for its place in a point, which the hardware makes.
pub const POINT_COORDINATE: Slot = 120;

/// Where in a pixel a component is interpolated, and whether straight across the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Way {
    pub is_linear: bool,
    /// 0 for the centre, 1 for the centroid, 2 for the sample.
    pub place: u8,
}

impl Way {
    pub(crate) const CENTRE: Self = Self {
        is_linear: false,
        place: 0,
    };
}

/// What a back end's GPU hands a shader and takes from it. All values are words of 32 bits.
pub(crate) trait Hardware {
    /// A value of the pipeline, or none when a shader of this stage has none. The place in a
    /// point and a fragment's primitive are asked for as inputs.
    fn system(&mut self, builder: &mut Builder, value: SystemValue) -> Option<Value>;

    fn interpolate(&mut self, builder: &mut Builder, slot: Slot, component: u8, way: Way) -> Value;

    /// A component at the first vertex, or for the other two how much it differs from that
    /// where it is interpolated, and what it is there where it isn't.
    fn plane(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        vertex: u8,
        is_flat: bool,
    ) -> Value;

    /// The weights of the second and third vertex at the pixel's centre, straight across the
    /// screen; or both divided by w, and 1/w. Asked for only when the hardware doesn't
    /// interpolate at an offset itself.
    fn even_weights(&mut self, _: &mut Builder, _is_linear: bool) -> Vec<Value> {
        Vec::new()
    }

    /// Whether [`Hardware::interpolate_at`] can be asked.
    fn interpolates_at_offsets(&self) -> bool {
        false
    }

    /// A component interpolated this far from the pixel's centre, across and down.
    fn interpolate_at(
        &mut self,
        builder: &mut Builder,
        _slot: Slot,
        _component: u8,
        _offset: [Value; 2],
        _is_linear: bool,
    ) -> Value {
        builder.integer(0)
    }

    /// The first `count` components of a vertex attribute, or none when the driver has none.
    fn fetch(&mut self, builder: &mut Builder, slot: Slot, count: u8) -> Option<Vec<Value>>;

    /// A word of the push constants the driver gives by itself; asked for only when
    /// [`Hardware::has_inline_constants`] says so.
    fn constant(&mut self, builder: &mut Builder, word: u32) -> Value;

    fn has_inline_constants(&self) -> bool;

    /// Notes what the driver must give for `kind`, and what this GPU can't do.
    fn note(&mut self, kind: &Kind);

    /// `access` with words for its place, as this GPU takes it.
    fn texel_access(&mut self, _: &mut Builder, access: ImageAccess) -> ImageAccess {
        access
    }

    /// `sample` with words for its place, its level and its changes, as this GPU takes it.
    fn sample(&mut self, _: &mut Builder, sample: Sample) -> Sample {
        sample
    }
}

/// How a component of an input is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Taken {
    By(Way),
    /// By the vertex's place in the hardware's order.
    AtVertex(u8),
}

/// A component of an input slot and how it is taken.
type Need = (Slot, u8, Taken);

struct Preparer<'a, H> {
    hardware: &'a mut H,
    stage: Stage,
    inputs: Vec<Varying>,
    outputs: Vec<Varying>,
    has_inline_constants: bool,
    taken: BTreeMap<Need, Value>,
    fetched: BTreeMap<Slot, Vec<Value>>,
    /// The weights divided by w and 1/w, or the ones straight across the screen, and how each
    /// changes across and down.
    offset_weights: [Option<Vec<[Value; 3]>>; 2],
}

/// Whether only the stages that are written out as compute before have `kind`.
pub(crate) const fn is_of_other_stages(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::EmitVertex { .. }
            | Kind::EndPrimitive { .. }
            | Kind::SetMeshOutputs { .. }
            | Kind::EmitMeshTasks(_)
            | Kind::RayQuery(_)
            | Kind::TraceRay(_)
            | Kind::CallShader { .. }
            | Kind::ReportHit { .. }
            | Kind::EndAnyHit { .. }
    )
}

/// An operation of a back end's own with one result.
pub(crate) fn ask(
    builder: &mut Builder,
    number: u16,
    detail: u32,
    arguments: &[Value],
    differs: bool,
    width: Width,
) -> Value {
    ask_several(builder, number, detail, arguments, differs, &[width])[0]
}

/// The same with several.
pub(crate) fn ask_several(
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

/// A word as a value of `width`.
pub(crate) fn from_word(builder: &mut Builder, word: Value, width: Width, is_float: bool) -> Value {
    match width {
        Width::W32 => word,
        Width::Bool => builder.is_nonzero(word),
        Width::W16 if is_float => builder.alu_to(Alu::FToF, &[word], width),
        _ => builder.alu_to(Alu::UToU, &[word], width),
    }
}

/// A value as a word of the same number.
pub(crate) fn as_word(builder: &mut Builder, value: Value, number: Number) -> Value {
    match (builder.width(value), number) {
        (Width::W32, _) => value,
        (Width::W16, Number::Float) => builder.alu_to(Alu::FToF, &[value], Width::W32),
        (_, Number::Signed) => builder.alu_to(Alu::SToS, &[value], Width::W32),
        _ => builder.alu_to(Alu::UToU, &[value], Width::W32),
    }
}

/// Where `sample` is in a pixel of so many samples along one axis, from its corner.
pub(crate) fn place_of_sample(
    builder: &mut Builder,
    samples: u32,
    sample: Value,
    axis: u8,
) -> Value {
    const SIXTEENTHS: f64 = 16.0;
    if samples <= 1 {
        return builder.float(0.5, Width::W32);
    }
    let order = samples.trailing_zeros() as usize;
    let places: Vec<Value> = SAMPLE_PLACES[order.min(SAMPLE_PLACES.len() - 1)]
        .iter()
        .map(|place| {
            let at = f64::from(place[usize::from(axis)]) / SIXTEENTHS;
            builder.float(at, Width::W32)
        })
        .collect();
    crate::formulas::choose(builder, &places, sample)
}

/// The number of the invocation at `place` of a workgroup of this size.
pub(crate) fn index_in_workgroup(
    builder: &mut Builder,
    [x, y, z]: [Value; 3],
    workgroup: [u32; 3],
) -> Value {
    let rows = builder.imul_constant(z, workgroup[1]);
    let rows = builder.iadd(rows, y);
    let before = builder.imul_constant(rows, workgroup[0]);
    builder.iadd(before, x)
}

/// Rewrites `shader` for what `hardware` hands it.
pub(crate) fn prepare<H: Hardware>(shader: &mut Shader, hardware: &mut H) {
    let mut preparer = Preparer {
        stage: shader.stage,
        inputs: shader.inputs.clone(),
        outputs: shader.outputs.clone(),
        has_inline_constants: hardware.has_inline_constants() && names_all_constants(shader),
        taken: BTreeMap::new(),
        fetched: BTreeMap::new(),
        offset_weights: [None, None],
        hardware,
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

/// `access` with whole words, a cube as the layers it has.
fn whole_access(builder: &mut Builder, access: &ImageAccess) -> ImageAccess {
    let mut access = access.clone();
    let place: Vec<Value> = access
        .coordinates
        .as_slice()
        .iter()
        .map(|&axis| as_word(builder, axis, Number::Signed))
        .collect();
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

fn whole_floats(builder: &mut Builder, few: Few) -> Few {
    let words: Vec<Value> = few
        .as_slice()
        .iter()
        .map(|&value| as_word(builder, value, Number::Float))
        .collect();
    Few::new(&words)
}

/// `sample` with whole words, and with its changes known where lanes are taken apart by their
/// resources.
fn whole_sample(builder: &mut Builder, sample: &Sample) -> Sample {
    let mut sample = sample.clone();
    let number = match sample.kind == SampleKind::Fetch {
        true => Number::Signed,
        false => Number::Float,
    };
    let place: Vec<Value> = sample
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
            let across = whole_floats(builder, across);
            Level::Gradient(across, whole_floats(builder, down))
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
        level = gradient_of(builder, &place[..sample.shape.offsets()], level);
    }
    let offsets: Vec<Value> = sample
        .offset
        .as_slice()
        .iter()
        .map(|&offset| as_word(builder, offset, Number::Signed))
        .collect();
    sample.offset = Few::new(&offsets);
    for value in [&mut sample.compare, &mut sample.least_level] {
        *value = value.map(|value| as_word(builder, value, Number::Float));
    }
    sample.sample = sample
        .sample
        .map(|value| as_word(builder, value, Number::Unsigned));
    sample.coordinates = Few::new(&place);
    sample.level = level;
    sample
}

/// How `place` changes, found before the lanes are taken apart by their resources.
fn gradient_of(builder: &mut Builder, place: &[Value], level: Level) -> Level {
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

/// The level the sampler would choose, moved by `bias`.
pub(crate) fn biased_level(builder: &mut Builder, sample: &Sample, bias: Value) -> Value {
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

/// Has the shader keep to the least level itself where a level is given.
pub(crate) fn keep_least_level(builder: &mut Builder, sample: &mut Sample) {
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
pub(crate) fn level_of(builder: &mut Builder, sample: &Sample, across: Few, down: Few) -> Value {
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

/// How a read of a fragment's input takes it; none when it is worked out from the vertices.
fn way_of(varying: &Varying, vertex: Option<u64>, place: InputPlace) -> Option<Taken> {
    let sampling = match place {
        InputPlace::Centroid => Sampling::Centroid,
        _ => varying.sampling,
    };
    let is_apart = matches!(place, InputPlace::Offset(..) | InputPlace::Sample(_));
    let is_linear = varying.interpolation == Interpolation::Linear;
    match varying.interpolation {
        Interpolation::Flat => Some(Taken::AtVertex(0)),
        Interpolation::PerVertex => Some(Taken::AtVertex(vertex.unwrap_or(0).min(2) as u8)),
        _ if is_apart => None,
        _ => Some(Taken::By(Way {
            is_linear,
            place: match sampling {
                Sampling::Centre => 0,
                Sampling::Centroid => 1,
                Sampling::Sample => 2,
            },
        })),
    }
}

impl<H: Hardware> Preparer<'_, H> {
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

    /// Reads every input of a fragment shader at its start, where the whole quad is there.
    fn take_all(&mut self, builder: &mut Builder, body: &Region) {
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
                    match way_of(&varying, known.flatten(), place) {
                        Some(way) => {
                            needs.insert((slot, component, way));
                        }
                        None if self.hardware.interpolates_at_offsets() => {}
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
                needs.insert((POINT_COORDINATE, axis, Taken::By(Way::CENTRE)));
            }
            Kind::System(SystemValue::PrimitiveId) => {
                needs.insert((slot::PRIMITIVE_ID, 0, Taken::AtVertex(0)));
            }
            _ => {}
        });
        for need @ (slot, component, way) in needs {
            let value = match way {
                Taken::By(way) => self.hardware.interpolate(builder, slot, component, way),
                Taken::AtVertex(vertex) => {
                    let is_flat = matches!(
                        self.declared(slot, component).interpolation,
                        Interpolation::Flat | Interpolation::PerVertex
                    );
                    self.hardware
                        .plane(builder, slot, component, vertex, is_flat)
                }
            };
            self.taken.insert(need, value);
        }
        for is_linear in places {
            let weights = self.hardware.even_weights(builder, is_linear);
            let changing = weights
                .into_iter()
                .map(|value| {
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
                match (way_of(&varying, known.flatten(), place), place) {
                    (Some(way), _) => self.input(slot, component, way, builder),
                    (None, InputPlace::Offset(x, y)) => {
                        let is_linear = varying.interpolation == Interpolation::Linear;
                        match self.hardware.interpolates_at_offsets() {
                            true => self.hardware.interpolate_at(
                                builder,
                                slot,
                                component,
                                [x, y],
                                is_linear,
                            ),
                            false => self.at_offset(builder, slot, component, [x, y], is_linear),
                        }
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
    fn fetch_all(&mut self, builder: &mut Builder, body: &Region) {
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
            if let Some(words) = self.hardware.fetch(builder, slot, count) {
                self.fetched.insert(slot, words);
            }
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

    fn inline_constants(
        &mut self,
        builder: &mut Builder,
        address: Value,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let mut at = u32::try_from(builder.known(address)?).ok()? / 4;
        let mut word = |builder: &mut Builder| {
            at += 1;
            self.hardware.constant(builder, at - 1)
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
}

impl<H: Hardware> Rewriter for Preparer<'_, H> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        self.hardware.note(&kind);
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
                let access = whole_access(builder, &access);
                let access = self.hardware.texel_access(builder, access);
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
                let image = whole_access(builder, &image);
                let image = Box::new(self.hardware.texel_access(builder, image));
                Some(Kind::AtomicImage {
                    image,
                    operation,
                    value,
                    compare,
                })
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
                let is_fragment = self.stage == Stage::Fragment;
                let found = match value {
                    SystemValue::PointCoordinate(axis) if is_fragment => {
                        Some(self.input(POINT_COORDINATE, axis, Taken::By(Way::CENTRE), builder))
                    }
                    SystemValue::PrimitiveId if is_fragment => {
                        Some(self.input(slot::PRIMITIVE_ID, 0, Taken::AtVertex(0), builder))
                    }
                    _ => self.hardware.system(builder, value),
                };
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
                self.hardware.note(kind);
                let sample = whole_sample(builder, sample);
                let sample = self.hardware.sample(builder, sample);
                let number = sample.number;
                let is_level = sample.kind == SampleKind::QueryLevel;
                let kind = Kind::Sample(Box::new(sample));
                let number = if is_level { Number::Float } else { number };
                Some(widened(builder, kind, widths, number))
            }
            Kind::ReadImage(access) => {
                self.hardware.note(kind);
                let access = whole_access(builder, access);
                let access = self.hardware.texel_access(builder, access);
                let number = access.number;
                let kind = Kind::ReadImage(Box::new(access));
                Some(widened(builder, kind, widths, number))
            }
            _ => None,
        }
    }
}
