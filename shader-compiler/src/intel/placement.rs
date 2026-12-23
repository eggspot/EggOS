//! Which values are held once for all lanes.

use super::arguments::Argument;
use super::own;
use crate::ir::{Alu, Kind, Resource, Results, Shader, Space, SubgroupOperation, Value, Width};
use crate::machine::uniform;
use crate::passes::Divergence;
use alloc::vec::Vec;

/// Whether one lane alone computes `alu`: everything but what takes three operands or the
/// accumulator.
const fn has_shared_form(alu: Alu) -> bool {
    !matches!(
        alu,
        Alu::Fma | Alu::ExtractUnsigned | Alu::ExtractSigned | Alu::UMulHigh | Alu::SMulHigh
    )
}

/// Whether memory of `space` read once stays as it is while the shader runs.
pub(super) const fn is_fixed(space: &Space, is_constant: bool) -> bool {
    matches!(
        space,
        Space::Constants | Space::Table(_) | Space::PushConstant
    ) || is_constant && matches!(space, Space::Global | Space::Buffer(_))
}

/// By each value, whether it is held once.
pub(super) fn place(shader: &Shader, divergence: &Divergence) -> Vec<bool> {
    uniform::place(shader, divergence, &|kind, results, has| {
        is_made_once(shader, kind, results, has)
    })
}

fn is_made_once(
    shader: &Shader,
    kind: &Kind,
    results: Results,
    has: &dyn Fn(Value) -> bool,
) -> bool {
    match kind {
        Kind::Constant(_) | Kind::Undefined => true,
        Kind::Alu { alu, arguments, .. } => {
            has_shared_form(*alu) && arguments.as_slice().iter().all(|&value| has(value))
        }
        Kind::Read {
            space,
            address,
            alignment,
            access,
        } => {
            is_fixed(space, access.constant && !access.volatile)
                && has(*address)
                && *alignment >= 4
                && results
                    .iter()
                    .all(|value| matches!(shader.width(value), Width::W32 | Width::W64))
        }
        Kind::BufferSize(Resource::Table { offset, .. }) => has(*offset),
        Kind::Subgroup {
            operation,
            index,
            cluster,
            ..
        } => match operation {
            SubgroupOperation::All
            | SubgroupOperation::Any
            | SubgroupOperation::AllEqual
            | SubgroupOperation::BroadcastFirst
            | SubgroupOperation::Ballot => true,
            SubgroupOperation::Read => index.is_some_and(has),
            SubgroupOperation::Reduce(_) => *cluster == 0,
            _ => false,
        },
        Kind::Own(own) => match own.number {
            own::ARGUMENT => Argument(own.detail).is_shared(),
            own::PLANE => true,
            _ => false,
        },
        _ => false,
    }
}
