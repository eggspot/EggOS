//! Vertex shaders as compute: each invocation fetches its vertex and leaves what the shader
//! gives in memory.

use super::block::{self, Area, given};
use super::code;
use super::layout::{Component, Layout};
use crate::attributes::{Attribute, VertexBuffer, fetch};
use crate::builder::Builder;
use crate::ir::{Access, Alu, Kind, Shader, Slot, Space, Stage, SystemValue, Value, Width};
use crate::passes::gather_outputs;
use crate::passes::hardware::from_word;
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// How many invocations of these shaders are a workgroup.
pub(super) const GROUP: u32 = 64;

/// What only the draw knows, of what shaders of any of its stages may ask.
pub(super) fn drawn(builder: &mut Builder, value: SystemValue) -> Option<Value> {
    let at = match value {
        SystemValue::DrawIndex => given::DRAW_INDEX,
        SystemValue::ViewIndex => given::VIEW_INDEX,
        SystemValue::BaseVertex => {
            let first = block::word(builder, given::FIRST);
            let base = block::word(builder, given::BASE_VERTEX);
            let has_indices = has_indices(builder);
            return Some(builder.select(has_indices, base, first));
        }
        SystemValue::BaseInstance => given::FIRST_INSTANCE,
        _ => return None,
    };
    Some(block::word(builder, at))
}

fn has_indices(builder: &mut Builder) -> Value {
    let bytes = block::word(builder, given::INDEX_BYTES);
    builder.is_nonzero(bytes)
}

/// Index number `place` of the draw's, or all ones past the last there is.
pub(super) fn index_at(builder: &mut Builder, place: Value) -> Value {
    let bytes = block::word(builder, given::INDEX_BYTES);
    let start = block::address(builder, given::INDICES);
    let first = block::word(builder, given::FIRST);
    let count = block::word(builder, given::INDEX_COUNT);
    let place = builder.iadd(first, place);
    let is_there = code::less(builder, place, count);
    let missing = builder.integer(u32::MAX);
    let index = code::Counter::new(builder, missing);
    code::when(builder, is_there, |builder| {
        for width in [Width::W8, Width::W16, Width::W32] {
            let size = width.bytes();
            let is_size = code::is_equal(builder, bytes, size);
            code::when(builder, is_size, |builder| {
                let address = code::element(builder, start, place, size);
                let read = Kind::Read {
                    space: Space::Global,
                    address,
                    alignment: size,
                    access: Access {
                        constant: true,
                        ..Access::default()
                    },
                };
                let number = builder.one(read, width);
                let number = match width {
                    Width::W32 => number,
                    _ => builder.alu_to(Alu::UToU, &[number], Width::W32),
                };
                index.set(builder, number);
            });
        }
    });
    index.get(builder)
}

/// The number the shader knows the vertex at `place` of the draw by.
fn vertex_number(builder: &mut Builder, place: Value) -> Value {
    let first = block::word(builder, given::FIRST);
    let own = builder.iadd(first, place);
    let number = code::Counter::new(builder, own);
    let has_indices = has_indices(builder);
    code::when(builder, has_indices, |builder| {
        let index = index_at(builder, place);
        let base = block::word(builder, given::BASE_VERTEX);
        let index = builder.iadd(index, base);
        number.set(builder, index);
    });
    number.get(builder)
}

fn buffer(builder: &mut Builder, buffer: u8) -> VertexBuffer {
    let at = given::VERTEX_BUFFERS + u32::from(buffer) * 16;
    VertexBuffer {
        address: block::address(builder, at),
        bytes: block::word(builder, at + 8),
    }
}

struct Fetcher<'a> {
    shader_inputs: Vec<(Slot, u8, bool)>,
    attributes: &'a [Attribute],
    layout: &'a Layout,
    vertex: Value,
    instance: Value,
    record: Value,
    fetched: BTreeMap<Slot, Vec<Value>>,
}

/// `shader`, a vertex shader, as a compute shader that writes records of `layout`.
pub(super) fn as_compute(shader: &Shader, attributes: &[Attribute], layout: &Layout) -> Shader {
    let mut shader = shader.clone();
    gather_outputs(&mut shader);
    let shader_inputs = shader
        .inputs
        .iter()
        .map(|varying| (varying.slot, varying.components, varying.float))
        .collect();
    let body = core::mem::take(&mut shader.body);
    let mut builder = Builder::new(shader);
    let place = invocation(&mut builder);
    let count = block::word(&mut builder, given::VERTICES);
    let is_there = code::less(&mut builder, place, count);
    builder.begin_if(is_there);
    let group = builder.system(SystemValue::WorkgroupId(1));
    let vertex = vertex_number(&mut builder, place);
    let first = block::word(&mut builder, given::FIRST_INSTANCE);
    let instance = builder.iadd(first, group);
    let before = code::multiply(&mut builder, group, count);
    let number = builder.iadd(before, place);
    let records = block::area(&mut builder, Area::Vertices);
    let record = code::element(&mut builder, records, number, layout.bytes);
    let mut fetcher = Fetcher {
        shader_inputs,
        attributes,
        layout,
        vertex,
        instance,
        record,
        fetched: BTreeMap::new(),
    };
    fetcher.fetch_all(&mut builder);
    inline(&mut builder, body, &mut fetcher);
    builder.end();
    into_compute(builder.finish(), [GROUP, 1, 1])
}

/// `shader` as one of the compute stage, without what only drawing has.
pub(super) fn into_compute(mut shader: Shader, workgroup: [u32; 3]) -> Shader {
    let subgroup_size = shader.execution.subgroup_size;
    shader.stage = Stage::Compute;
    shader.execution = crate::ir::Execution {
        workgroup,
        subgroup_size,
        ..Default::default()
    };
    shader.inputs.clear();
    shader.outputs.clear();
    shader.captures.clear();
    shader
}

/// The invocation's number along the first axis of the dispatch.
pub(super) fn invocation(builder: &mut Builder) -> Value {
    let group = builder.system(SystemValue::WorkgroupId(0));
    let before = builder.imul_constant(group, GROUP);
    let own = builder.system(SystemValue::LocalInvocationIndex);
    builder.iadd(before, own)
}

/// Writes the operations of `body`, whose returns are only at its end, into `builder` as
/// `rewriter` has them.
pub(super) fn inline(
    builder: &mut Builder,
    mut body: crate::ir::Region,
    rewriter: &mut impl Rewriter,
) {
    if matches!(
        body.operations.last().map(|last| &last.kind),
        Some(Kind::Return)
    ) {
        body.operations.pop();
    }
    crate::passes::rewrite::rewrite_into(builder, body, rewriter);
}

impl Rewriter for Fetcher<'_> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::WriteOutput {
            slot,
            component,
            index,
            values,
            ..
        } = kind
        else {
            return Some(kind);
        };
        for (component, &value) in (component..).zip(values.as_slice()) {
            let at = Component {
                slot,
                component,
                index,
            };
            self.layout.write(builder, self.record, at, value);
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
            Kind::System(SystemValue::VertexIndex) => Some(alloc::vec![self.vertex]),
            Kind::System(SystemValue::InstanceIndex) => Some(alloc::vec![self.instance]),
            Kind::System(value) => drawn(builder, value).map(|value| alloc::vec![value]),
            Kind::ReadInput {
                slot, component, ..
            } => Some(
                (component..)
                    .zip(widths)
                    .map(|(component, &width)| self.input(builder, slot, component, width))
                    .collect(),
            ),
            _ => None,
        }
    }
}

impl Fetcher<'_> {
    /// Fetches every attribute the shader takes.
    fn fetch_all(&mut self, builder: &mut Builder) {
        for attribute in self.attributes {
            let is_taken = |&(slot, ..): &(Slot, u8, bool)| slot == attribute.slot;
            if !self.shader_inputs.iter().any(is_taken) {
                continue;
            }
            let element = match attribute.instances {
                None => self.vertex,
                Some(0) => block::word(builder, given::FIRST_INSTANCE),
                Some(instances) => {
                    let first = block::word(builder, given::FIRST_INSTANCE);
                    let own = builder.alu(Alu::ISub, &[self.instance, first]);
                    let own = code::divide(builder, own, instances);
                    builder.iadd(own, first)
                }
            };
            let buffer = buffer(builder, attribute.buffer);
            let words = fetch(builder, attribute, buffer, element);
            self.fetched.insert(attribute.slot, words);
        }
    }

    fn input(&self, builder: &mut Builder, slot: Slot, component: u8, width: Width) -> Value {
        const LAST: u8 = 3;
        let is_float = self
            .shader_inputs
            .iter()
            .any(|&(of, components, is_float)| {
                of == slot && components >> component & 1 != 0 && is_float
            });
        let word = self
            .fetched
            .get(&slot)
            .and_then(|words| words.get(usize::from(component)).copied());
        let word = match word {
            Some(word) => word,
            None if component == LAST && is_float => builder.float(1.0, Width::W32),
            None => builder.integer(u32::from(component == LAST)),
        };
        from_word(builder, word, width, is_float)
    }
}
