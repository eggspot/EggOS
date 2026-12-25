//! Geometry shaders as compute: each invocation has room for the most vertices it may give, and
//! writes the order they are drawn in beside them.

use super::assembly::Assembly;
use super::block::{self, Area, Word, given};
use super::culling::Culling;
use super::layout::{Component, Layout};
use super::patches::PLACE_BYTES;
use super::vertices::{GROUP, drawn, inline, into_compute, invocation, primitive_id};
use crate::builder::Builder;
use crate::ir::{Alu, Kind, Local, Shader, Stage, SystemValue, Topology, Value, Width};
use crate::passes::gather_returns;
use crate::passes::rewrite::Rewriter;
use crate::steps::code::{self, Counter};
use alloc::vec::Vec;

/// The index that ends a strip.
const RESTART: u32 = u32::MAX;

/// What the invocations of a geometry shader leave.
#[derive(Debug, Clone)]
pub(super) struct Emission {
    pub layout: Layout,
    /// The most vertices an invocation gives.
    pub vertices: u32,
    /// How often the shader runs for a primitive.
    pub invocations: u32,
    /// The corners of the primitives.
    pub corners: u32,
    /// Whether the primitives are drawn one by one, not as strips, so that some can be left out.
    pub draws_lists: bool,
    pub culling: Culling,
    /// The streams whose primitives are listed for a capture.
    pub streams: Vec<u8>,
    pub is_drawn: bool,
    pub provokes_last: bool,
}

impl Emission {
    /// The most primitives a stream of an invocation has.
    pub(super) const fn primitives(&self) -> u32 {
        (self.vertices + 1).saturating_sub(self.corners)
    }

    /// How many indices an invocation has room for.
    pub(super) const fn indices(&self) -> u32 {
        match (self.draws_lists, self.corners) {
            (_, 1) => self.vertices,
            (true, corners) => self.primitives() * corners,
            (false, _) => self.vertices * 2,
        }
    }

    /// How many vertices an invocation has room for: one more than it gives, where what it
    /// writes after the last goes.
    pub(super) const fn room(&self) -> u32 {
        self.vertices + 1
    }

    /// The bytes of the lists of primitives of an invocation.
    pub(super) fn captured_bytes(&self) -> u32 {
        self.listed_words() * 4 * crate::ir::number(self.streams.len())
    }

    const fn listed_words(&self) -> u32 {
        self.primitives() * self.corners
    }

    /// Where primitive `number` that an invocation gave the stream at `column` is listed.
    pub(super) fn listed(
        &self,
        builder: &mut Builder,
        invocation: Value,
        column: u32,
        number: Value,
    ) -> Value {
        let lists = block::area(builder, Area::Captured);
        let own = code::element(builder, lists, invocation, self.captured_bytes());
        let list = code::after_known(builder, own, column * self.listed_words() * 4);
        code::element(builder, list, number, self.corners * 4)
    }

    /// How the last draw puts the vertices together.
    pub(super) const fn topology(&self) -> Topology {
        match (self.corners, self.draws_lists) {
            (1, _) => Topology::Points,
            (2, true) => Topology::Lines,
            (2, false) => Topology::LineStrip,
            (_, true) => Topology::Triangles,
            (_, false) => Topology::TriangleStrip,
        }
    }

    /// What indices without a vertex are.
    const fn filler(&self) -> u32 {
        match self.topology() {
            Topology::LineStrip | Topology::TriangleStrip => RESTART,
            _ => 0,
        }
    }
}

/// Where the vertices of the primitives are that a geometry shader takes.
#[derive(Debug, Clone, Copy)]
pub(super) enum Source {
    /// The draw's, put together as it says.
    Drawn {
        assembly: Assembly,
        provokes_last: bool,
    },
    /// The draw's, listed one by one for an instance, so many a primitive.
    Listed(u32),
    /// Those that patches were divided into, so many a primitive.
    Divided(u32),
}

impl Source {
    pub(super) const fn corners(self) -> u32 {
        match self {
            Self::Drawn { assembly, .. } => assembly.corners(),
            Self::Listed(corners) | Self::Divided(corners) => corners,
        }
    }

    fn listed(builder: &mut Builder, primitive: Value, corners: u32) -> Vec<Value> {
        let list = block::area(builder, Area::Corners);
        let place = code::element(builder, list, primitive, corners * 4);
        code::load(builder, place, corners as usize)
    }

    /// The records of the primitive's vertices, and the number the shader knows it by.
    fn records(
        self,
        builder: &mut Builder,
        layout: &Layout,
        primitive: Value,
    ) -> (Vec<Value>, Value) {
        let (area, numbers, known_as) = match self {
            Self::Divided(corners) => {
                let numbers = Self::listed(builder, primitive, corners);
                let places = block::area(builder, Area::Places);
                let place = code::element(builder, places, numbers[0], PLACE_BYTES);
                let patch = code::load(builder, place, 4)[3];
                let of_instance = block::number(builder, Word::PatchesOfInstance);
                let patch = builder.alu(Alu::URem, &[patch, of_instance]);
                (Area::Evaluated, numbers, patch)
            }
            Self::Drawn { .. } | Self::Listed(_) => {
                let vertices = block::word(builder, given::VERTICES);
                let places = match self {
                    Self::Drawn {
                        assembly,
                        provokes_last,
                    } => assembly.vertices(builder, primitive, vertices, provokes_last),
                    _ => Self::listed(builder, primitive, self.corners()),
                };
                let instance = builder.system(SystemValue::WorkgroupId(1));
                let first = code::multiply(builder, instance, vertices);
                let numbers = places
                    .into_iter()
                    .map(|place| builder.iadd(first, place))
                    .collect();
                (Area::Vertices, numbers, primitive)
            }
        };
        let start = block::area(builder, area);
        let records = numbers
            .into_iter()
            .map(|number| code::element(builder, start, number, layout.bytes))
            .collect();
        (records, known_as)
    }
}

/// A stream's vertices becoming primitives.
struct Forming {
    stream: u8,
    /// How many vertices the strip has so far, and the last two.
    strip: Counter,
    before: [Counter; 2],
    /// How many primitives there were, and in which column they are listed.
    listed: Option<(u32, Counter)>,
}

struct Emitter<'a> {
    inputs: &'a Layout,
    emission: &'a Emission,
    /// The addresses of the primitive's vertices.
    records: Local,
    primitive: Value,
    invocation: Value,
    /// The number of this run of the shader among all.
    number: Value,
    /// The number of its first vertex, and where the vertices and its indices start.
    first: Value,
    vertices: Value,
    indices: Value,
    emitted: Counter,
    record: Counter,
    drawn: Counter,
    strip: Counter,
    forming: Vec<Forming>,
}

/// `shader`, a geometry shader, as a compute shader that takes records of `inputs` from `source`.
pub(super) fn geometry(
    shader: &Shader,
    source: Source,
    inputs: &Layout,
    emission: &Emission,
) -> Shader {
    let mut shader = shader.clone();
    gather_returns(&mut shader);
    let body = core::mem::take(&mut shader.body);
    let mut builder = Builder::new(shader);
    let own = invocation(&mut builder);
    let primitives = block::number(&mut builder, Word::Primitives);
    let count = builder.imul_constant(primitives, emission.invocations);
    let is_there = code::less(&mut builder, own, count);
    builder.begin_if(is_there);
    let mut emitter = Emitter::new(&mut builder, source, inputs, emission, (own, count));
    inline(&mut builder, body, &mut emitter);
    emitter.finish(&mut builder);
    builder.end();
    into_compute(builder.finish(), [GROUP, 1, 1])
}

impl<'a> Emitter<'a> {
    fn new(
        builder: &mut Builder,
        source: Source,
        inputs: &'a Layout,
        emission: &'a Emission,
        (own, count): (Value, Value),
    ) -> Self {
        let primitive = code::divide(builder, own, emission.invocations);
        let invocation = code::remainder(builder, own, emission.invocations);
        let (addresses, primitive) = source.records(builder, inputs, primitive);
        let records = builder.local(Width::W64, source.corners());
        for (corner, &address) in (0..).zip(&addresses) {
            let corner = builder.integer(corner);
            builder.write_local(records, corner, address);
        }
        let instance = builder.system(SystemValue::WorkgroupId(1));
        let before = code::multiply(builder, instance, count);
        let number = builder.iadd(before, own);
        let first = builder.imul_constant(number, emission.room());
        let vertices = block::area(builder, Area::Emitted);
        let record = code::element(builder, vertices, first, emission.layout.bytes);
        let indices = block::area(builder, Area::Indices);
        let indices = code::element(builder, indices, number, emission.indices() * 4);
        let zero = builder.integer(0);
        let mut streams = emission.streams.clone();
        if emission.draws_lists && !streams.contains(&0) {
            streams.push(0);
        }
        let forming = streams
            .into_iter()
            .map(|stream| Forming {
                stream,
                strip: Counter::new(builder, zero),
                before: [(); 2].map(|()| Counter::new(builder, zero)),
                listed: emission
                    .streams
                    .iter()
                    .position(|&listed| listed == stream)
                    .map(|column| (crate::ir::number(column), Counter::new(builder, zero))),
            })
            .collect();
        Self {
            inputs,
            emission,
            records,
            primitive,
            invocation,
            number,
            first,
            vertices,
            indices,
            emitted: Counter::new(builder, zero),
            record: Counter::new(builder, record),
            drawn: Counter::new(builder, zero),
            strip: Counter::new(builder, zero),
            forming,
        }
    }

    fn draws_strips(&self) -> bool {
        self.emission.is_drawn && !self.emission.draws_lists
    }

    /// Has the last draw take `index` next.
    fn draw(&self, builder: &mut Builder, index: Value) {
        let place = self.drawn.add(builder, 1);
        let place = code::element(builder, self.indices, place, 4);
        code::store(builder, place, &[index]);
    }

    /// The last draw's index of `vertex`: its first is one without a place.
    fn draw_vertex(&self, builder: &mut Builder, vertex: Value) {
        let index = builder.iadd_constant(vertex, 1);
        self.draw(builder, index);
    }

    fn emit(&self, builder: &mut Builder, stream: u8) {
        let emitted = self.emitted.get(builder);
        let most = builder.integer(self.emission.vertices);
        let has_room = code::less(builder, emitted, most);
        code::when(builder, has_room, |builder| {
            let vertex = builder.iadd(self.first, emitted);
            if stream == 0 && self.draws_strips() {
                self.draw_vertex(builder, vertex);
                self.strip.add(builder, 1);
            }
            for forming in &self.forming {
                if forming.stream == stream {
                    self.form(builder, forming, vertex);
                }
            }
            let next = self.emitted.add(builder, 1);
            let next = builder.iadd_constant(next, 1);
            let next = builder.iadd(self.first, next);
            let bytes = self.emission.layout.bytes;
            let record = code::element(builder, self.vertices, next, bytes);
            self.record.set(builder, record);
        });
    }

    fn form(&self, builder: &mut Builder, forming: &Forming, vertex: Value) {
        let place = forming.strip.add(builder, 1);
        let corners = self.emission.corners;
        let [last, one_before] = forming.before.map(|before| before.get(builder));
        let needed = builder.integer(corners);
        let after = builder.iadd_constant(place, 1);
        let is_short = code::less(builder, after, needed);
        let is_whole = builder.not(is_short);
        code::when(builder, is_whole, |builder| {
            let corners = match corners {
                1 => alloc::vec![vertex],
                2 => alloc::vec![last, vertex],
                _ => {
                    let odd = code::remainder(builder, place, 2);
                    let is_odd = builder.is_nonzero(odd);
                    let own = [one_before, last, vertex];
                    let turned = match self.emission.provokes_last {
                        true => [last, one_before, vertex],
                        false => [one_before, vertex, last],
                    };
                    (0..3)
                        .map(|corner| builder.select(is_odd, turned[corner], own[corner]))
                        .collect()
                }
            };
            self.formed(builder, forming, &corners);
        });
        forming.before[1].set(builder, last);
        forming.before[0].set(builder, vertex);
    }

    fn formed(&self, builder: &mut Builder, forming: &Forming, corners: &[Value]) {
        if let Some((column, count)) = forming.listed {
            let number = count.add(builder, 1);
            let place = self.emission.listed(builder, self.number, column, number);
            code::store(builder, place, corners);
        }
        if forming.stream != 0 || !self.emission.draws_lists || !self.emission.is_drawn {
            return;
        }
        let layout = &self.emission.layout;
        let records: Vec<Value> = corners
            .iter()
            .map(|&corner| code::element(builder, self.vertices, corner, layout.bytes))
            .collect();
        let is_outside = self.emission.culling.is_outside(builder, layout, &records);
        let is_inside = builder.not(is_outside);
        code::when(builder, is_inside, |builder| {
            for &corner in corners {
                self.draw_vertex(builder, corner);
            }
        });
    }

    fn end_strip(&self, builder: &mut Builder, stream: u8) {
        let zero = builder.integer(0);
        for forming in self.forming.iter().filter(|one| one.stream == stream) {
            forming.strip.set(builder, zero);
        }
        if stream == 0 && self.draws_strips() && self.emission.filler() == RESTART {
            let strip = self.strip.get(builder);
            let has_some = builder.is_nonzero(strip);
            code::when(builder, has_some, |builder| {
                let restart = builder.integer(RESTART);
                self.draw(builder, restart);
            });
            self.strip.set(builder, zero);
        }
    }

    /// Fills the indices that no vertex took and leaves how many primitives there were.
    fn finish(&self, builder: &mut Builder) {
        if self.emission.is_drawn {
            let drawn = self.drawn.get(builder);
            let room = builder.integer(self.emission.indices());
            let left = builder.alu(Alu::ISub, &[room, drawn]);
            let filler = builder.integer(self.emission.filler());
            code::for_each(builder, left, |builder, _| self.draw(builder, filler));
        }
        let listed = self.forming.iter().filter_map(|forming| forming.listed);
        let mut counts: Vec<(u32, Counter)> = listed.collect();
        counts.sort_by_key(|&(column, _)| column);
        if !counts.is_empty() {
            let columns = crate::ir::number(counts.len());
            let values: Vec<Value> = counts
                .into_iter()
                .map(|(_, count)| count.get(builder))
                .collect();
            let start = block::area(builder, Area::CaptureCounts);
            let place = code::element(builder, start, self.number, columns * 4);
            code::store(builder, place, &values);
        }
    }
}

impl Rewriter for Emitter<'_> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        match kind {
            Kind::WriteOutput {
                slot,
                component,
                index,
                values,
                ..
            } => {
                let record = self.record.get(builder);
                for (component, &value) in (component..).zip(values.as_slice()) {
                    let at = Component {
                        slot,
                        component,
                        index,
                    };
                    self.emission.layout.write(builder, record, at, value);
                }
                None
            }
            Kind::EmitVertex { stream } => {
                self.emit(builder, stream);
                None
            }
            Kind::EndPrimitive { stream } => {
                self.end_strip(builder, stream);
                None
            }
            kind => Some(kind),
        }
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let (layout, record, slot, component, index) = match *kind {
            Kind::System(value) => {
                let value = match value {
                    SystemValue::InvocationId => self.invocation,
                    SystemValue::PrimitiveId => primitive_id(builder, self.primitive),
                    value => drawn(builder, value)?,
                };
                return Some(alloc::vec![value]);
            }
            Kind::ReadInput {
                slot,
                component,
                index,
                vertex,
                ..
            } => {
                let vertex = vertex.unwrap_or_else(|| builder.integer(0));
                let record = builder.read_local(self.records, vertex);
                (self.inputs, record, slot, component, index)
            }
            Kind::ReadOutput {
                slot,
                component,
                index,
                ..
            } => {
                let record = self.record.get(builder);
                (&self.emission.layout, record, slot, component, index)
            }
            _ => return None,
        };
        let values = (component..).zip(widths).map(|(component, &width)| {
            let at = Component {
                slot,
                component,
                index,
            };
            layout.read(builder, record, at, width)
        });
        Some(values.collect())
    }
}

/// A geometry shader that gives the primitives of the stage before, `before`, as they are.
pub(super) fn pass_through(before: &Shader, own_corners: &[u32], gives_number: bool) -> Shader {
    let mut shader = Shader::new(Stage::Geometry);
    shader.inputs = before.outputs.clone();
    shader.outputs = before.outputs.clone();
    shader.captures = before.captures.clone();
    shader.capture_strides = before.capture_strides;
    shader.execution.vertices = crate::ir::number(own_corners.len());
    shader.execution.output = match own_corners.len() {
        1 => Topology::Points,
        2 => Topology::LineStrip,
        _ => Topology::TriangleStrip,
    };
    let number = super::primitive_number();
    let gives_number = gives_number && !shader.outputs.iter().any(|one| one.slot == number.slot);
    if gives_number {
        shader.outputs.push(number);
    }
    let mut builder = Builder::new(shader);
    for &corner in own_corners {
        let corner = builder.integer(corner);
        super::patches::copy_vertex(&mut builder, &before.outputs, corner, None);
        if gives_number {
            let primitive = builder.system(SystemValue::PrimitiveId);
            builder.effect(Kind::WriteOutput {
                slot: number.slot,
                component: 0,
                index: None,
                vertex: None,
                values: crate::ir::Few::new(&[primitive]),
            });
        }
        builder.effect(Kind::EmitVertex { stream: 0 });
    }
    builder.effect(Kind::EndPrimitive { stream: 0 });
    builder.finish()
}
