//! Which values one scalar register holds for all lanes.

use super::arguments::Argument;
use super::own;
use crate::ir::{Alu, Kind, Resource, Results, Shader, Space, SubgroupOperation, Value, Width};
use crate::machine::uniform;
use crate::passes::Divergence;
use alloc::vec::Vec;

/// Whether the scalar unit computes `alu` for arguments of `from`.
pub(super) const fn has_scalar_form(alu: Alu, from: Width) -> bool {
    let is_word = matches!(from, Width::W32);
    match alu {
        Alu::Select
        | Alu::And
        | Alu::Or
        | Alu::Xor
        | Alu::Not
        | Alu::IEqual
        | Alu::INotEqual
        | Alu::UToU
        | Alu::SToS
        | Alu::Join
        | Alu::Low
        | Alu::High
        | Alu::FNeg
        | Alu::FAbs => true,
        Alu::IAdd
        | Alu::ISub
        | Alu::INeg
        | Alu::ShiftLeft
        | Alu::ShiftRight
        | Alu::ShiftRightSigned => matches!(from, Width::W32 | Width::W64),
        Alu::IMul
        | Alu::UMulHigh
        | Alu::SMulHigh
        | Alu::UMin
        | Alu::UMax
        | Alu::SMin
        | Alu::SMax
        | Alu::ULess
        | Alu::SLess
        | Alu::BitCount
        | Alu::BitReverse
        | Alu::FindLowest
        | Alu::FindHighest
        | Alu::FindHighestSigned
        | Alu::ExtractUnsigned
        | Alu::ExtractSigned => is_word,
        _ => false,
    }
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
        is_made_scalar(shader, kind, results, has)
    })
}

fn is_made_scalar(
    shader: &Shader,
    kind: &Kind,
    results: Results,
    has: &dyn Fn(Value) -> bool,
) -> bool {
    let reaches = |resource: &Resource| match *resource {
        Resource::Table { offset, .. } => has(offset),
        _ => false,
    };
    match kind {
        Kind::Constant(_) | Kind::Undefined => true,
        Kind::Alu { alu, arguments, .. } => {
            let arguments = arguments.as_slice();
            let first = match alu {
                Alu::Select => arguments[1],
                _ => arguments[0],
            };
            has_scalar_form(*alu, shader.width(first)) && arguments.iter().all(|&value| has(value))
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
                && match space {
                    Space::Buffer(resource) => reaches(resource),
                    _ => true,
                }
                && results
                    .iter()
                    .all(|value| matches!(shader.width(value), Width::W32 | Width::W64))
        }
        Kind::BufferSize(resource) => reaches(resource),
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
            SubgroupOperation::Read => index.is_some_and(|index| has(index)),
            SubgroupOperation::Reduce(_) => *cluster == 0,
            _ => false,
        },
        Kind::Own(own) => own.number == own::ARGUMENT && Argument(own.detail).is_shared(),
        _ => false,
    }
}
