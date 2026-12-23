//! Which values are held once for all lanes. The unit that computes them runs once for all lanes
//! that run together, so none is made on one side of a branch that lanes take apart.

use super::prepare::own;
use crate::ir::{
    Alu, Kind, Region, Resource, Results, Shader, Space, SubgroupOperation, Value, Width,
};
use crate::machine::uniform;
use crate::passes::Divergence;
use alloc::vec::Vec;

/// Whether the shared unit computes `alu`: whole numbers and truths only.
const fn has_shared_form(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::Select
            | Alu::Low
            | Alu::High
            | Alu::Join
            | Alu::UToU
            | Alu::SToS
            | Alu::IAdd
            | Alu::ISub
            | Alu::IMul
            | Alu::UMulHigh
            | Alu::SMulHigh
            | Alu::INeg
            | Alu::And
            | Alu::Or
            | Alu::Xor
            | Alu::Not
            | Alu::ShiftLeft
            | Alu::ShiftRight
            | Alu::ShiftRightSigned
            | Alu::ULess
            | Alu::SLess
            | Alu::IEqual
            | Alu::INotEqual
            | Alu::BitCount
            | Alu::BitReverse
            | Alu::FindLowest
            | Alu::FindHighest
            | Alu::FindHighestSigned
            | Alu::ExtractUnsigned
            | Alu::ExtractSigned
    )
}

/// Whether memory of `space` read once stays as it is while the shader runs.
pub(super) const fn is_fixed(space: &Space, is_constant: bool) -> bool {
    matches!(space, Space::Constants | Space::Table(_))
        || is_constant && matches!(space, Space::Global)
}

/// By each value, whether it is held once; with `has_shared` off only those that take no
/// register are.
pub(super) fn place(shader: &Shader, divergence: &Divergence, has_shared: bool) -> Vec<bool> {
    let known = shader.constants();
    let is_given = |kind: &Kind| match kind {
        Kind::Constant(_) | Kind::Undefined => true,
        Kind::Own(own) => own.number == own::USER,
        Kind::Read {
            space: Space::PushConstant,
            address,
            ..
        } => known[address.index()].is_some_and(|address| address % 4 == 0),
        _ => false,
    };
    let mut apart = Apart {
        divergence,
        is_given: &is_given,
        values: alloc::vec![!has_shared; shader.widths.len()],
    };
    apart.region(&shader.body, !has_shared);
    let is_apart = apart.values;
    let placed = uniform::place(shader, divergence, &|kind, results, has| {
        is_given(kind)
            || results.iter().all(|value| !is_apart[value.index()])
                && is_made_once(shader, kind, results, has)
    });
    placed
        .into_iter()
        .zip(is_apart)
        .map(|(is_once, is_apart)| is_once && !is_apart)
        .collect()
}

/// Finds the values made where some lanes may be on another side of a branch.
struct Apart<'a> {
    divergence: &'a Divergence,
    /// Whether an operation's results take no register.
    is_given: &'a dyn Fn(&Kind) -> bool,
    values: Vec<bool>,
}

impl Apart<'_> {
    fn mark(&mut self, results: Results, is_apart: bool) {
        for value in results.iter() {
            self.values[value.index()] = is_apart;
        }
    }

    fn region(&mut self, region: &Region, is_apart: bool) {
        for operation in &region.operations {
            let is_given = (self.is_given)(&operation.kind);
            self.mark(operation.results, is_apart && !is_given);
            match &operation.kind {
                Kind::If {
                    condition,
                    then,
                    otherwise,
                } => {
                    let is_apart = is_apart || self.divergence.differs(*condition);
                    self.mark(operation.results, is_apart);
                    self.region(then, is_apart);
                    self.region(otherwise, is_apart);
                }
                Kind::Block { label, body } => {
                    self.mark(operation.results, is_apart || self.divergence.parts(*label));
                    self.region(body, is_apart);
                }
                Kind::Loop {
                    label,
                    parameters,
                    body,
                    ..
                } => {
                    let is_parted = is_apart || self.divergence.parts(*label);
                    self.mark(operation.results, is_parted);
                    self.mark(*parameters, is_parted);
                    self.region(body, is_apart);
                }
                _ => {}
            }
        }
    }
}

fn is_made_once(
    shader: &Shader,
    kind: &Kind,
    results: Results,
    has: &dyn Fn(Value) -> bool,
) -> bool {
    match kind {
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
            operation, cluster, ..
        } => match operation {
            SubgroupOperation::Reduce(combine) => {
                *cluster == 0 && super::lanes::is_reduced_at_once(*combine)
            }
            SubgroupOperation::Ballot => true,
            _ => false,
        },
        _ => false,
    }
}
