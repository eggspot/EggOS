//! The vertex shaders of the last draw, which only fetch what the steps before it left.

use super::block::{self, Area};
use super::culling::{Culling, is_cull_distance};
use super::layout::{Component, Layout};
use super::mesh::MeshLayout;
use crate::builder::Builder;
use crate::ir::{
    Alu, Few, Interpolation, Kind, Shader, Stage, SystemValue, Value, Varying, Width, slot,
};
use crate::steps::code;
use alloc::vec::Vec;

/// A shader that gives `outputs` of the record of its vertex, whose first number is one without a
/// place.
pub(super) fn emitted(outputs: &[Varying], layout: &Layout, has_cull_distances: bool) -> Shader {
    let outputs = last_outputs(outputs, has_cull_distances);
    let mut builder = builder_of(&outputs);
    let vertex = builder.system(SystemValue::VertexIndex);
    let is_there = builder.is_nonzero(vertex);
    builder.begin_if(is_there);
    let records = block::area(&mut builder, Area::Emitted);
    let number = builder.iadd_constant(vertex, 1u32.wrapping_neg());
    let record = code::element(&mut builder, records, number, layout.bytes);
    hand_on(&mut builder, &outputs, layout, record);
    builder.begin_else();
    leave_out(&mut builder);
    builder.end();
    builder.finish()
}

/// The shader that puts the primitives of mesh shaders together.
pub(super) fn meshed(outputs: &[Varying], layout: &MeshLayout, has_cull_distances: bool) -> Shader {
    let culling = match has_cull_distances {
        true => Culling::default(),
        false => Culling::of(outputs),
    };
    let kept = last_outputs(outputs, has_cull_distances);
    let (of_primitive, of_vertex): (Vec<Varying>, Vec<Varying>) =
        kept.into_iter().partition(|varying| varying.per_primitive);
    let flat: Vec<Varying> = of_primitive
        .iter()
        .map(|&varying| as_flat(varying))
        .collect();
    let mut all = of_vertex.clone();
    all.extend(&flat);
    let mut builder = builder_of(&all);
    let vertex = builder.system(SystemValue::VertexIndex);
    let corner = code::remainder(&mut builder, vertex, layout.corners);
    let number = code::divide(&mut builder, vertex, layout.corners);
    let group = code::divide(&mut builder, number, layout.most_primitives);
    let own = code::remainder(&mut builder, number, layout.most_primitives);
    let [_, primitives] = layout.counts(&mut builder, group);
    let is_there = code::less(&mut builder, own, primitives);
    builder.begin_if(is_there);
    let primitive = layout.primitive_record(&mut builder, group, own);
    let corners = layout.corners_of(&mut builder, primitive);
    let records: Vec<Value> = corners
        .iter()
        .map(|&corner| layout.vertex_record(&mut builder, group, corner))
        .collect();
    let mut is_out = layout.is_culled(&mut builder, primitive);
    if !culling.is_empty() {
        let is_outside = culling.is_outside(&mut builder, &layout.vertex, &records);
        is_out = builder.alu(Alu::Or, &[is_out, is_outside]);
    }
    builder.begin_if(is_out);
    leave_out(&mut builder);
    builder.begin_else();
    let own = builder.local(Width::W64, layout.corners);
    for (corner, &record) in (0..).zip(&records) {
        let corner = builder.integer(corner);
        builder.write_local(own, corner, record);
    }
    let record = builder.read_local(own, corner);
    hand_on(&mut builder, &of_vertex, &layout.vertex, record);
    hand_on(&mut builder, &flat, &layout.primitive, primitive);
    builder.end();
    builder.begin_else();
    leave_out(&mut builder);
    builder.end();
    builder.finish()
}

fn builder_of(outputs: &[Varying]) -> Builder {
    let mut shader = Shader::new(Stage::Vertex);
    shader.outputs = outputs.to_vec();
    if !outputs.iter().any(|varying| varying.slot == slot::POSITION) {
        shader.outputs.push(Varying::float(slot::POSITION, 0xF));
    }
    Builder::new(shader)
}

fn last_outputs(outputs: &[Varying], has_cull_distances: bool) -> Vec<Varying> {
    let is_consumed = |varying: &Varying| {
        matches!(varying.slot, slot::PRIMITIVE_INDICES | slot::CULL_PRIMITIVE)
            || !has_cull_distances && is_cull_distance(varying)
    };
    outputs
        .iter()
        .filter(|varying| !is_consumed(varying))
        .copied()
        .collect()
}

/// The same for all vertices of a primitive.
pub(super) fn as_flat(varying: Varying) -> Varying {
    Varying {
        per_primitive: false,
        interpolation: Interpolation::Flat,
        ..varying
    }
}

fn hand_on(builder: &mut Builder, outputs: &[Varying], layout: &Layout, record: Value) {
    for varying in outputs {
        for slot in varying.slot..varying.slot + varying.slots.max(1) {
            for component in (0..4u8).filter(|component| varying.components >> component & 1 != 0) {
                let at = Component {
                    slot,
                    component,
                    index: None,
                };
                let value = layout.read(builder, record, at, varying.width);
                write(builder, at, value);
            }
        }
    }
}

fn write(builder: &mut Builder, at: Component, value: Value) {
    builder.effect(Kind::WriteOutput {
        slot: at.slot,
        component: at.component,
        index: None,
        vertex: None,
        values: Few::new(&[value]),
    });
}

/// Puts the vertex where nothing is drawn, behind the viewer and on neither side.
fn leave_out(builder: &mut Builder) {
    for (component, place) in (0..).zip([0.0, 0.0, 0.0, -1.0]) {
        let place = builder.float(place, Width::W32);
        let at = Component {
            slot: slot::POSITION,
            component,
            index: None,
        };
        write(builder, at, place);
    }
}
