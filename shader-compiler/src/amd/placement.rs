//! Which values one scalar register holds for all lanes.

use super::arguments::Argument;
use super::own;
use crate::ir::{
    Alu, Kind, Label, Region, Resource, Results, Shader, Space, SubgroupOperation, Value, Width,
};
use crate::passes::Divergence;
use alloc::collections::BTreeMap;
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

struct Placer<'a> {
    shader: &'a Shader,
    is_scalar: Vec<bool>,
    carried: BTreeMap<Label, Results>,
    is_changed: bool,
}

/// By each value, whether it is held once.
pub(super) fn place(shader: &Shader, divergence: &Divergence) -> Vec<bool> {
    let mut placer = Placer {
        shader,
        is_scalar: (0..shader.widths.len())
            .map(|index| !divergence.differs(Value(crate::ir::number(index))))
            .collect(),
        carried: BTreeMap::new(),
        is_changed: true,
    };
    while core::mem::take(&mut placer.is_changed) {
        placer.region(&shader.body, Results::NONE);
    }
    placer.is_scalar
}

impl Placer<'_> {
    fn has(&self, value: Value) -> bool {
        self.is_scalar[value.index()]
    }

    fn deny(&mut self, results: Results) {
        for value in results.iter() {
            self.is_changed |= core::mem::take(&mut self.is_scalar[value.index()]);
        }
    }

    fn carry(&mut self, to: Results, from: &[Value]) {
        for (to, &from) in to.iter().zip(from) {
            if !self.has(from) {
                self.is_changed |= core::mem::take(&mut self.is_scalar[to.index()]);
            }
        }
    }

    fn region(&mut self, region: &Region, yielded: Results) {
        for operation in &region.operations {
            let results = operation.results;
            match &operation.kind {
                Kind::If {
                    then, otherwise, ..
                } => {
                    self.region(then, results);
                    self.region(otherwise, results);
                }
                Kind::Block { label, body } => {
                    self.carried.insert(*label, results);
                    self.region(body, results);
                }
                Kind::Loop {
                    label,
                    initial,
                    parameters,
                    body,
                } => {
                    self.carried.insert(*label, *parameters);
                    self.carry(*parameters, initial);
                    self.region(body, results);
                }
                Kind::Yield(values) => self.carry(yielded, values),
                Kind::Branch { label, values } => {
                    if let Some(&carried) = self.carried.get(label) {
                        self.carry(carried, values);
                    }
                }
                kind => {
                    if !self.is_made_scalar(kind, results) {
                        self.deny(results);
                    }
                }
            }
        }
    }

    fn is_made_scalar(&self, kind: &Kind, results: Results) -> bool {
        let reaches = |resource: &Resource| match *resource {
            Resource::Table { offset, .. } => self.has(offset),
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
                has_scalar_form(*alu, self.shader.width(first))
                    && arguments.iter().all(|&value| self.has(value))
            }
            Kind::Read {
                space,
                address,
                alignment,
                access,
            } => {
                is_fixed(space, access.constant && !access.volatile)
                    && self.has(*address)
                    && *alignment >= 4
                    && match space {
                        Space::Buffer(resource) => reaches(resource),
                        _ => true,
                    }
                    && results
                        .iter()
                        .all(|value| matches!(self.shader.width(value), Width::W32 | Width::W64))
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
                SubgroupOperation::Read => index.is_some_and(|index| self.has(index)),
                SubgroupOperation::Reduce(_) => *cluster == 0,
                _ => false,
            },
            Kind::Own(own) => own.number == own::ARGUMENT && Argument(own.detail).is_shared(),
            _ => false,
        }
    }
}
