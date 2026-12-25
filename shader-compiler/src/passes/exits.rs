//! Has a shader write its outputs once, at its very end, whichever way it goes: what a GPU that
//! exports a vertex or a fragment as a whole needs.

use super::rewrite::{Rewriter, rewrite};
use crate::builder::Builder;
use crate::ir::{
    Few, Kind, Label, Local, LocalArray, Operation, Region, Shader, Slot, Value, Width,
};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

struct Gatherer {
    homes: BTreeMap<(Slot, u8), (Local, Width)>,
    end: Label,
}

/// Takes out the colours there is no target for, after [`gather_outputs`].
pub(crate) fn drop_absent_colours(shader: &mut Shader, targets: &[bool; 8]) {
    let is_absent = |slot: Slot| targets.get(usize::from(slot)) == Some(&false);
    shader.body.operations.retain(
        |operation| !matches!(&operation.kind, Kind::WriteOutput { slot, .. } if is_absent(*slot)),
    );
}

/// Turns the outputs into local arrays that are written out where the shader ends, and every
/// return into a way to that place. The slots are known: [`super::lower`] has been there.
pub fn gather_outputs(shader: &mut Shader) {
    let mut homes = BTreeMap::new();
    let mut found = Vec::new();
    shader.body.for_each(&mut |operation| {
        if let Kind::WriteOutput {
            slot,
            component,
            values,
            ..
        } = &operation.kind
        {
            for (further, &value) in (0..).zip(values.as_slice()) {
                found.push(((*slot, component + further), shader.width(value)));
            }
        }
    });
    for (place, width) in found {
        homes.entry(place).or_insert_with(|| {
            let local = Local(crate::ir::number(shader.locals.len()));
            shader.locals.push(LocalArray { width, length: 1 });
            (local, width)
        });
    }
    let end = shader.label();
    let mut gatherer = Gatherer { homes, end };
    rewrite(shader, &mut gatherer);
    let mut builder = end_once(shader, end);
    let zero = builder.integer(0);
    for ((slot, component), (local, _)) in gatherer.homes {
        let value = builder.read_local(local, zero);
        builder.effect(Kind::WriteOutput {
            slot,
            component,
            index: None,
            vertex: None,
            values: Few::new(&[value]),
        });
    }
    *shader = builder.finish();
    super::promote_locals(shader);
}

struct Returner(Label);

impl Rewriter for Returner {
    fn rewrite(&mut self, _builder: &mut Builder, kind: Kind) -> Option<Kind> {
        Some(match kind {
            Kind::Return => Kind::Branch {
                label: self.0,
                values: Vec::new(),
            },
            other => other,
        })
    }
}

/// Turns every return into a way to the shader's end, so that something can follow it.
pub(crate) fn gather_returns(shader: &mut Shader) {
    let end = shader.label();
    rewrite(shader, &mut Returner(end));
    *shader = end_once(shader, end).finish();
}

/// Takes the shader's body, whose returns are branches to `end` by now, and gives back a builder
/// that is where they all lead.
fn end_once(shader: &mut Shader, end: Label) -> Builder {
    let mut body = core::mem::take(&mut shader.body);
    let is_last = |operation: &Operation| matches!(operation.kind, Kind::Branch { label, .. } if label == end);
    if body.operations.last().is_some_and(is_last) {
        body.operations.pop();
        body.operations
            .push(Operation::effect(Kind::Yield(Vec::new())));
    }
    let mut has_others = false;
    body.for_each(&mut |operation| has_others |= is_last(operation));
    let taken = core::mem::replace(shader, Shader::new(shader.stage));
    let mut builder = Builder::new(taken);
    if has_others {
        builder.effect(Kind::Block { label: end, body });
    } else {
        body.operations.pop();
        for operation in body.operations {
            builder.push(operation);
        }
    }
    builder
}

impl Rewriter for Gatherer {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        match kind {
            Kind::WriteOutput {
                slot,
                component,
                values,
                ..
            } => {
                let zero = builder.integer(0);
                for (further, &value) in (0..).zip(values.as_slice()) {
                    if let Some(&(local, width)) = self.homes.get(&(slot, component + further)) {
                        let value = match builder.width(value) == width {
                            true => value,
                            false => builder.alu_to(crate::ir::Alu::UToU, &[value], width),
                        };
                        builder.write_local(local, zero, value);
                    }
                }
                None
            }
            Kind::Return => Some(Kind::Branch {
                label: self.end,
                values: Vec::new(),
            }),
            other => Some(other),
        }
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let &Kind::ReadOutput {
            slot, component, ..
        } = kind
        else {
            return None;
        };
        let zero = builder.integer(0);
        let values = (0..).zip(widths).map(|(further, &width)| {
            match self.homes.get(&(slot, component + further)) {
                Some(&(local, _)) => builder.read_local(local, zero),
                None => builder.undefined(width),
            }
        });
        Some(values.collect())
    }
}

/// The region's operations without its terminator.
#[cfg(test)]
fn without_end(region: &Region) -> &[Operation] {
    region.operations.split_last().map_or(&[], |(_, rest)| rest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::check;
    use crate::ir::{Alu, Stage, SystemValue, Varying, slot};

    #[test]
    fn outputs_are_written_once_whichever_way_the_shader_ends() {
        let mut shader = Shader::new(Stage::Vertex);
        shader.outputs.push(Varying::float(slot::POSITION, 1));
        let mut builder = Builder::new(shader);
        let vertex = builder.system(SystemValue::VertexIndex);
        let write = |builder: &mut Builder, value: Value| {
            builder.effect(Kind::WriteOutput {
                slot: slot::POSITION,
                component: 0,
                index: None,
                vertex: None,
                values: Few::new(&[value]),
            });
        };
        let two = builder.integer(2);
        let is_small = builder.alu(Alu::ULess, &[vertex, two]);
        write(&mut builder, two);
        builder.begin_if(is_small);
        write(&mut builder, vertex);
        builder.effect(Kind::Return);
        builder.end();
        let more = builder.iadd(vertex, two);
        write(&mut builder, more);
        let mut shader = builder.finish();
        gather_outputs(&mut shader);
        check(&shader).unwrap();
        let mut writes = 0;
        shader.body.for_each(&mut |operation| {
            writes += usize::from(matches!(operation.kind, Kind::WriteOutput { .. }));
        });
        assert_eq!(writes, 1);
        assert!(matches!(
            without_end(&shader.body).last().map(|last| &last.kind),
            Some(Kind::WriteOutput { .. })
        ));
        assert!(shader.locals.is_empty() || super::super::promote_locals(&mut shader));
    }
}
