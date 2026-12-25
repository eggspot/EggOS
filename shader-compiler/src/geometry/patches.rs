//! Control and evaluation shaders as compute, and the shader that divides nothing itself: the
//! one that stands in where a patch has no control shader.

use super::block::{self, Area, Word, given};
use super::layout::{Component, Layout};
use super::vertices::{GROUP, drawn, inline, into_compute, invocation, primitive_id};
use crate::builder::Builder;
use crate::ir::{
    Few, Kind, Shader, Slot, Stage, SystemValue, Topology, Value, Varying, Width, slot,
};
use crate::passes::gather_outputs;
use crate::passes::rewrite::Rewriter;
use crate::steps::code;
use alloc::vec::Vec;

/// The bytes of a place in a patch: its three coordinates and the patch's number.
pub(super) const PLACE_BYTES: u32 = 16;

/// How the outputs of control shaders are in memory: the vertices of each patch, then what is for
/// all of it.
#[derive(Debug, Clone)]
pub(super) struct PatchLayout {
    pub vertex: Layout,
    pub patch: Layout,
    /// How many vertices a patch has after the control shader.
    pub vertices: u32,
}

/// Whether a slot is one for a whole patch.
const fn is_of_patch(slot: Slot) -> bool {
    slot >= slot::FIRST_PATCH || matches!(slot, slot::TESS_LEVEL_OUTER | slot::TESS_LEVEL_INNER)
}

impl PatchLayout {
    pub(super) fn of(control: &Shader) -> Self {
        let levels = [
            Varying::float(slot::TESS_LEVEL_OUTER, 0xF),
            Varying::float(slot::TESS_LEVEL_INNER, 0x3),
        ];
        let mut outputs = control.outputs.clone();
        outputs.extend(levels);
        Self {
            vertex: Layout::of(&outputs, |varying| !is_of_patch(varying.slot)),
            patch: Layout::of(&outputs, |varying| is_of_patch(varying.slot)),
            vertices: control.execution.vertices,
        }
    }

    pub(super) const fn bytes(&self) -> u32 {
        self.vertex.bytes * self.vertices + self.patch.bytes
    }

    /// Where patch `number` of all is, and what is for all of it.
    pub(super) fn records(&self, builder: &mut Builder, number: Value) -> [Value; 2] {
        let patches = block::area(builder, Area::Patches);
        let record = code::element(builder, patches, number, self.bytes());
        let of_patch = code::after_known(builder, record, self.vertex.bytes * self.vertices);
        [record, of_patch]
    }

    /// The four outer and two inner levels of a patch.
    pub(super) fn levels(&self, builder: &mut Builder, number: Value) -> [Value; 6] {
        let [_, record] = self.records(builder, number);
        [0, 1, 2, 3, 4, 5].map(|level: u8| {
            let (slot, component) = match level {
                0..=3 => (slot::TESS_LEVEL_OUTER, level),
                _ => (slot::TESS_LEVEL_INNER, level - 4),
            };
            let at = Component {
                slot,
                component,
                index: None,
            };
            self.patch.read(builder, record, at, Width::W32)
        })
    }
}

/// A control shader that hands its vertices on and divides by the levels the driver gives.
pub(super) fn plain_control(outputs: &[Varying], vertices: u32) -> Shader {
    let mut shader = Shader::new(Stage::TessellationControl);
    shader.execution.vertices = vertices;
    shader.inputs = outputs.to_vec();
    shader.outputs = outputs.to_vec();
    let mut builder = Builder::new(shader);
    let own = builder.system(SystemValue::InvocationId);
    copy_vertex(&mut builder, outputs, own, Some(own));
    for level in 0..6u8 {
        let value = block::word(&mut builder, given::LEVELS + u32::from(level) * 4);
        let (slot, component) = match level {
            0..=3 => (slot::TESS_LEVEL_OUTER, level),
            _ => (slot::TESS_LEVEL_INNER, level - 4),
        };
        builder.effect(Kind::WriteOutput {
            slot,
            component,
            index: None,
            vertex: None,
            values: Few::new(&[value]),
        });
    }
    builder.finish()
}

/// Writes the inputs of vertex `from` as the outputs of vertex `to`, or of the one being made.
pub(super) fn copy_vertex(
    builder: &mut Builder,
    varyings: &[Varying],
    from: Value,
    to: Option<Value>,
) {
    for varying in varyings {
        for slot in varying.slot..varying.slot + varying.slots.max(1) {
            for component in (0..4).filter(|component| varying.components >> component & 1 != 0) {
                let read = Kind::ReadInput {
                    slot,
                    component,
                    index: None,
                    vertex: Some(from),
                    place: crate::ir::InputPlace::Declared,
                };
                let value = builder.one(read, varying.width);
                builder.effect(Kind::WriteOutput {
                    slot,
                    component,
                    index: None,
                    vertex: to,
                    values: Few::new(&[value]),
                });
            }
        }
    }
}

struct Controller<'a> {
    inputs: &'a Layout,
    outputs: &'a PatchLayout,
    /// The vertices of a patch before.
    vertices: u32,
    /// Whether the vertices are listed one by one.
    is_listed: bool,
    /// Where the vertices of the patch's instance start, and where the patch's among them.
    instance_first: Value,
    first: Value,
    patch: Value,
    records: [Value; 2],
}

/// `shader`, a control shader for patches of so many `vertices`, as a compute shader whose
/// workgroups are a patch each. The vertices are one after another, or as [`Area::Corners`] lists
/// them.
pub(super) fn control(
    shader: &Shader,
    (vertices, is_listed): (u32, bool),
    inputs: &Layout,
    outputs: &PatchLayout,
) -> Shader {
    let mut shader = shader.clone();
    let body = core::mem::take(&mut shader.body);
    let mut builder = Builder::new(shader);
    let patch = builder.system(SystemValue::WorkgroupId(0));
    let instance = builder.system(SystemValue::WorkgroupId(1));
    let count = block::word(&mut builder, given::VERTICES);
    let before = code::multiply(&mut builder, instance, count);
    let first = builder.imul_constant(patch, vertices);
    let instance_first = before;
    let of_instance = block::number(&mut builder, Word::PatchesOfInstance);
    let before = code::multiply(&mut builder, instance, of_instance);
    let number = builder.iadd(before, patch);
    let records = outputs.records(&mut builder, number);
    let mut controller = Controller {
        inputs,
        outputs,
        vertices,
        is_listed,
        instance_first,
        first,
        patch,
        records,
    };
    crate::passes::rewrite::rewrite_into(&mut builder, body, &mut controller);
    into_compute(builder.finish(), [outputs.vertices, 1, 1])
}

/// Has a barrier order the memory that outputs and payloads are in now.
pub(super) fn order_memory(kind: Kind) -> Kind {
    match kind {
        Kind::Barrier {
            execution,
            memory,
            mut ordered,
        } => {
            ordered.buffers |= ordered.outputs || execution.is_some();
            Kind::Barrier {
                execution,
                memory: memory.max(crate::ir::Scope::Workgroup),
                ordered,
            }
        }
        kind => kind,
    }
}

impl Controller<'_> {
    /// The number among all vertices of the patch's `vertex`, the first where none is said.
    fn vertex_number(&self, builder: &mut Builder, vertex: Option<Value>) -> Value {
        let place = match vertex {
            Some(vertex) => builder.iadd(self.first, vertex),
            None => self.first,
        };
        let place = if self.is_listed {
            let corners = block::area(builder, Area::Corners);
            let corner = code::element(builder, corners, place, 4);
            code::load_word(builder, corner)
        } else {
            place
        };
        builder.iadd(self.instance_first, place)
    }

    /// Where an output is and in which layout.
    fn output(&self, builder: &mut Builder, slot: Slot, vertex: Option<Value>) -> (&Layout, Value) {
        match vertex {
            Some(vertex) if !is_of_patch(slot) => {
                let bytes = self.outputs.vertex.bytes;
                let record = code::element(builder, self.records[0], vertex, bytes);
                (&self.outputs.vertex, record)
            }
            _ => (&self.outputs.patch, self.records[1]),
        }
    }
}

impl Rewriter for Controller<'_> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        match kind {
            Kind::WriteOutput {
                slot,
                component,
                index,
                vertex,
                values,
            } => {
                let vertex = match vertex {
                    None if !is_of_patch(slot) => {
                        Some(builder.system(SystemValue::LocalInvocationIndex))
                    }
                    vertex => vertex,
                };
                let (layout, record) = self.output(builder, slot, vertex);
                for (component, &value) in (component..).zip(values.as_slice()) {
                    let at = Component {
                        slot,
                        component,
                        index,
                    };
                    layout.write(builder, record, at, value);
                }
                None
            }
            kind => Some(order_memory(kind)),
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
                    SystemValue::InvocationId => builder.system(SystemValue::LocalInvocationIndex),
                    SystemValue::PrimitiveId => primitive_id(builder, self.patch),
                    SystemValue::PatchVertices => builder.integer(self.vertices),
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
                let number = self.vertex_number(builder, vertex);
                let vertices = block::area(builder, Area::Vertices);
                let record = code::element(builder, vertices, number, self.inputs.bytes);
                (self.inputs, record, slot, component, index)
            }
            Kind::ReadOutput {
                slot,
                component,
                index,
                vertex,
            } => {
                let vertex = match vertex {
                    None if !is_of_patch(slot) => {
                        Some(builder.system(SystemValue::LocalInvocationIndex))
                    }
                    vertex => vertex,
                };
                let (layout, record) = self.output(builder, slot, vertex);
                (layout, record, slot, component, index)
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

struct Evaluator<'a> {
    inputs: &'a PatchLayout,
    place: [Value; 3],
    patch: Value,
    records: [Value; 2],
    /// Where the outputs go, or none where they stay outputs.
    output: Option<(&'a Layout, Value)>,
    is_triangle: bool,
}

/// Where place `number` is and in which patch.
fn evaluator<'a>(
    builder: &mut Builder,
    number: Value,
    inputs: &'a PatchLayout,
    is_triangle: bool,
) -> Evaluator<'a> {
    let places = block::area(builder, Area::Places);
    let place = code::element(builder, places, number, PLACE_BYTES);
    let place = code::load(builder, place, 4);
    let records = inputs.records(builder, place[3]);
    let of_instance = block::number(builder, Word::PatchesOfInstance);
    let patch = builder.alu(crate::ir::Alu::URem, &[place[3], of_instance]);
    Evaluator {
        inputs,
        place: [place[0], place[1], place[2]],
        patch,
        records,
        output: None,
        is_triangle,
    }
}

/// `shader`, an evaluation shader, as a compute shader that writes records of `outputs`.
pub(super) fn evaluation(shader: &Shader, inputs: &PatchLayout, outputs: &Layout) -> Shader {
    let is_triangle = shader.execution.input == Topology::Triangles;
    let mut shader = shader.clone();
    gather_outputs(&mut shader);
    let body = core::mem::take(&mut shader.body);
    let mut builder = Builder::new(shader);
    let number = invocation(&mut builder);
    let count = block::number(&mut builder, Word::Evaluations);
    let is_there = code::less(&mut builder, number, count);
    builder.begin_if(is_there);
    let records = block::area(&mut builder, Area::Evaluated);
    let record = code::element(&mut builder, records, number, outputs.bytes);
    let mut evaluator = evaluator(&mut builder, number, inputs, is_triangle);
    evaluator.output = Some((outputs, record));
    inline(&mut builder, body, &mut evaluator);
    builder.end();
    into_compute(builder.finish(), [GROUP, 1, 1])
}

/// The same as the vertex shader of the last draw, which gives the patch's number as well where
/// a fragment shader wants it.
pub(super) fn last_evaluation(shader: &Shader, inputs: &PatchLayout, gives_patch: bool) -> Shader {
    let is_triangle = shader.execution.input == Topology::Triangles;
    let mut shader = shader.clone();
    let body = core::mem::take(&mut shader.body);
    shader.stage = Stage::Vertex;
    shader.execution = Default::default();
    shader.inputs.clear();
    let gives_patch = gives_patch
        && !shader
            .outputs
            .iter()
            .any(|one| one.slot == slot::PRIMITIVE_ID);
    if gives_patch {
        shader.outputs.push(super::primitive_number());
    }
    let mut builder = Builder::new(shader);
    let number = builder.system(SystemValue::VertexIndex);
    let mut evaluator = evaluator(&mut builder, number, inputs, is_triangle);
    if gives_patch {
        let number = primitive_id(&mut builder, evaluator.patch);
        builder.effect(Kind::WriteOutput {
            slot: slot::PRIMITIVE_ID,
            component: 0,
            index: None,
            vertex: None,
            values: Few::new(&[number]),
        });
    }
    crate::passes::rewrite::rewrite_into(&mut builder, body, &mut evaluator);
    builder.finish()
}

impl Rewriter for Evaluator<'_> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let (
            Kind::WriteOutput {
                slot,
                component,
                index,
                values,
                ..
            },
            Some((layout, record)),
        ) = (&kind, self.output)
        else {
            return Some(kind);
        };
        for (component, &value) in (*component..).zip(values.as_slice()) {
            let at = Component {
                slot: *slot,
                component,
                index: *index,
            };
            layout.write(builder, record, at, value);
        }
        None
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        match *kind {
            Kind::System(value) => {
                let value = match value {
                    SystemValue::TessCoordinate(2) if !self.is_triangle => {
                        builder.float(0.0, Width::W32)
                    }
                    SystemValue::TessCoordinate(axis) => self.place[usize::from(axis)],
                    SystemValue::PrimitiveId => primitive_id(builder, self.patch),
                    SystemValue::PatchVertices => builder.integer(self.inputs.vertices),
                    value => drawn(builder, value)?,
                };
                Some(alloc::vec![value])
            }
            Kind::ReadInput {
                slot,
                component,
                index,
                vertex,
                ..
            } => {
                let (layout, record) = match vertex {
                    Some(vertex) if !is_of_patch(slot) => {
                        let bytes = self.inputs.vertex.bytes;
                        let record = code::element(builder, self.records[0], vertex, bytes);
                        (&self.inputs.vertex, record)
                    }
                    _ => (&self.inputs.patch, self.records[1]),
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
            _ => None,
        }
    }
}
