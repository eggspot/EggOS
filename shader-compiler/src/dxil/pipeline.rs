//! What the pipeline tells a shader and what a shader tells it.

use super::{Dxil, resized};
use crate::bitcode::lower::{Call, Error, Lower, write_memory};
use crate::builder::Builder;
use crate::ir::{
    Access, Derivative, Few, Kind, Ordered, Scope, Slot, Space, SystemValue, Topology, Value,
    Width, slot,
};
use alloc::vec::Vec;

const PRIMITIVE_INDICES: Slot = slot::PRIMITIVE_INDICES;

/// Waits for the group when `waits`, and orders what is written to views and the group's memory.
fn barrier(builder: &mut Builder, waits: bool, views: Option<Scope>, shared: bool) {
    let memory = match (views, shared) {
        (Some(scope), true) => scope.max(Scope::Workgroup),
        (Some(scope), false) => scope,
        (None, true) => Scope::Workgroup,
        (None, false) => Scope::Invocation,
    };
    builder.effect(Kind::Barrier {
        execution: waits.then_some(Scope::Workgroup),
        memory,
        ordered: Ordered {
            buffers: views.is_some(),
            images: views.is_some(),
            shared,
            outputs: false,
        },
    });
}

impl Lower<'_, Dxil<'_>> {
    /// One of up to `count` components argument 1 names.
    fn component(&self, call: &Call<'_>, count: u32) -> Result<u8, Error> {
        match self.fixed(call, 1)? {
            component if component < count => Ok(component as u8),
            _ => Err(Error::Malformed),
        }
    }

    pub(super) fn pipeline(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Vec<Value>, Error> {
        let value = match operation {
            80 => {
                let mode = self.fixed(call, 1)?;
                let views = match mode & 6 {
                    0 => None,
                    4 => Some(Scope::Workgroup),
                    _ => Some(Scope::Device),
                };
                barrier(builder, mode & 1 != 0, views, mode & 8 != 0);
                return Ok(Vec::new());
            }
            244 | 245 => {
                let memory = match operation {
                    244 => self.fixed(call, 1)?,
                    _ => 1,
                };
                let meaning = self.fixed(call, 2)?;
                let scope = match meaning & 4 {
                    0 => Scope::Workgroup,
                    _ => Scope::Device,
                };
                let views = (memory & 1 != 0 && meaning & 6 != 0).then_some(scope);
                let shared = memory & 2 != 0 && meaning & 6 != 0;
                barrier(builder, meaning & 1 != 0, views, shared);
                return Ok(Vec::new());
            }
            82 => {
                let condition = self.scalar(builder, call, 1)?;
                builder.effect(Kind::Demote(Some(condition)));
                return Ok(Vec::new());
            }
            83..=86 => {
                let derivative = Derivative {
                    vertical: operation % 2 == 0,
                    fine: operation >= 85,
                };
                let given = self.values(builder, Self::argument(call, 1)?)?;
                return Ok(given
                    .iter()
                    .map(|&value| {
                        let width = builder.width(value);
                        builder.one(Kind::Derivative(derivative, value), width)
                    })
                    .collect());
            }
            90 => {
                builder.shader_mut().execution.per_sample = true;
                builder.system(SystemValue::SampleId)
            }
            91 => builder.system(SystemValue::SampleMaskIn),
            93 => {
                let axis = self.component(call, 3)?;
                let size = builder.shader().execution.workgroup[usize::from(axis)];
                let group = builder.system(SystemValue::WorkgroupId(axis));
                let first = builder.imul_constant(group, size);
                let own = builder.system(SystemValue::LocalInvocationId(axis));
                builder.iadd(first, own)
            }
            94 => builder.system(SystemValue::WorkgroupId(self.component(call, 3)?)),
            95 => builder.system(SystemValue::LocalInvocationId(self.component(call, 3)?)),
            96 => builder.system(SystemValue::LocalInvocationIndex),
            97..=99 => {
                let stream = self.component(call, 4)?;
                if operation != 98 {
                    self.language.write_all_outputs(builder, stream.into());
                    builder.effect(Kind::EmitVertex { stream });
                }
                if operation != 97 {
                    builder.effect(Kind::EndPrimitive { stream });
                }
                return Ok(Vec::new());
            }
            100 | 107 => builder.system(SystemValue::InvocationId),
            105 => builder.system(SystemValue::TessCoordinate(self.component(call, 3)?)),
            108 => builder.system(SystemValue::PrimitiveId),
            109 => return Ok(builder.several(Kind::ShaderClock, Width::W32, 2)),
            138 => builder.system(SystemValue::ViewIndex),
            168 => {
                let vertices = self.integer(builder, call, 1)?;
                let primitives = self.integer(builder, call, 2)?;
                builder.effect(Kind::SetMeshOutputs {
                    vertices,
                    primitives,
                });
                return Ok(Vec::new());
            }
            169 => {
                let primitive = self.integer(builder, call, 1)?;
                let corners = match builder.shader().execution.output {
                    Topology::Lines => 2,
                    _ => 3,
                };
                let mut values = Few::EMPTY;
                for corner in 0..corners {
                    values.push(self.integer(builder, call, 2 + corner)?);
                }
                builder.effect(Kind::WriteOutput {
                    slot: PRIMITIVE_INDICES,
                    component: 0,
                    index: None,
                    vertex: Some(primitive),
                    values,
                });
                return Ok(Vec::new());
            }
            173 => {
                let mut counts = Few::EMPTY;
                for index in 1..4 {
                    counts.push(self.integer(builder, call, index)?);
                }
                let of = self.pointed_type(call, 4)?;
                let from = self.pointer(builder, Self::argument(call, 4)?)?;
                let values = self.load_values(builder, &from, of)?;
                let places = self.places(of)?;
                let address = builder.integer(0);
                let access = Access::default();
                write_memory(
                    builder,
                    Space::TaskPayload,
                    address,
                    access,
                    &places,
                    &values,
                );
                builder.effect(Kind::EmitMeshTasks(counts));
                builder.effect(Kind::Return);
                return Ok(Vec::new());
            }
            221 => builder.system(SystemValue::HelperInvocation),
            256 => builder.system(SystemValue::BaseVertex),
            257 => builder.system(SystemValue::BaseInstance),
            312 => builder.system(SystemValue::SubgroupId),
            313 => builder.system(SystemValue::SubgroupCount),
            other => return Err(Error::Unsupported(other)),
        };
        let width = self.width(call.result)?;
        let is_float = self.is_float(call.result);
        Ok(alloc::vec![resized(builder, value, width, is_float, false)])
    }
}
