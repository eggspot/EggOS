//! What compute shaders that run one after another share: a block of memory that all of them have
//! bound, in which the driver tells them what they need and each leaves what the next ones do.

pub(crate) mod code;
pub(crate) mod sums;
#[cfg(test)]
pub(crate) mod testing;

use crate::builder::Builder;
use crate::ir::{Access, Kind, Shader, Space, Stage, SystemValue, Value, Width};

/// The descriptor table the block is bound as.
pub(crate) const TABLE: u8 = 15;

/// How many invocations of these shaders are a workgroup.
pub(crate) const GROUP: u32 = 64;

/// Where every block has its own address, 64 bits.
pub(crate) const SELF: u32 = 0;

/// The word at byte `at` of the block, as it was before the step.
pub(crate) fn word(builder: &mut Builder, at: u32) -> Value {
    let read = Kind::Read {
        space: Space::Table(TABLE),
        address: builder.integer(at),
        alignment: 4,
        access: Access {
            constant: true,
            ..Access::default()
        },
    };
    builder.one(read, Width::W32)
}

/// The number of 64 bits at byte `at` of the block.
pub(crate) fn address(builder: &mut Builder, at: u32) -> Value {
    let [low, high] = [at, at + 4].map(|at| word(builder, at));
    code::join(builder, low, high)
}

/// Leaves `values` from byte `at` of the block on for the next steps.
pub(crate) fn leave(builder: &mut Builder, at: u32, values: &[Value]) {
    let own = address(builder, SELF);
    let place = code::after_known(builder, own, at);
    code::store(builder, place, values);
}

/// `shader` as one of the compute stage, without what only drawing has.
pub(crate) fn into_compute(mut shader: Shader, workgroup: [u32; 3]) -> Shader {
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

/// The invocation's number along the first axis of the dispatch, in workgroups of [`GROUP`].
pub(crate) fn invocation(builder: &mut Builder) -> Value {
    let group = builder.system(SystemValue::WorkgroupId(0));
    let before = builder.imul_constant(group, GROUP);
    let own = builder.system(SystemValue::LocalInvocationIndex);
    builder.iadd(before, own)
}

/// A shader each of whose invocations below the number at byte `count` of the block runs `body`
/// with its own number.
pub(crate) fn for_all(count: u32, body: impl FnOnce(&mut Builder, Value)) -> Shader {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let own = invocation(&mut builder);
    let count = word(&mut builder, count);
    let is_there = code::less(&mut builder, own, count);
    code::when(&mut builder, is_there, |builder| body(builder, own));
    into_compute(builder.finish(), [GROUP, 1, 1])
}

/// A shader of a single invocation.
pub(crate) fn once(body: impl FnOnce(&mut Builder)) -> Shader {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    body(&mut builder);
    into_compute(builder.finish(), [1; 3])
}
