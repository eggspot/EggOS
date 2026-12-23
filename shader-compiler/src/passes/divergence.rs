//! Finds which values may differ between invocations that run together, and which blocks and
//! loops they leave at different times: what a GPU with registers shared by a whole subgroup
//! can keep there, and which branches are real jumps.

use crate::ir::{
    Kind, Label, Operation, Region, Results, Shader, Space, Stage, SubgroupOperation, SystemValue,
    Value,
};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// What differs in a shader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Divergence {
    values: Vec<bool>,
    parted: BTreeSet<Label>,
}

/// What a branch passes on its way out.
#[derive(Clone, Copy)]
enum Around {
    If {
        differs: bool,
    },
    Labelled {
        label: Label,
        carried: Results,
        is_loop: bool,
    },
}

struct Finder<'a> {
    shader: &'a Shader,
    found: Divergence,
    branches: BTreeMap<Label, u32>,
    around: Vec<Around>,
    is_changed: bool,
}

impl Divergence {
    /// Finds it for `shader`.
    pub fn of(shader: &Shader) -> Self {
        let mut branches = BTreeMap::new();
        shader.body.for_each(&mut |operation| {
            if let Kind::Branch { label, .. } = operation.kind {
                *branches.entry(label).or_insert(0) += 1;
            }
        });
        let mut finder = Finder {
            shader,
            found: Self {
                values: alloc::vec![false; shader.widths.len()],
                parted: BTreeSet::new(),
            },
            branches,
            around: Vec::new(),
            is_changed: true,
        };
        while core::mem::take(&mut finder.is_changed) {
            finder.region(&shader.body, Results::NONE);
        }
        finder.found
    }

    /// Whether `value` may differ between invocations that compute it together.
    pub fn differs(&self, value: Value) -> bool {
        self.values.get(value.index()).copied().unwrap_or(true)
    }

    /// Whether invocations leave the block `label` names, or go round its loop, at different
    /// times.
    pub fn parts(&self, label: Label) -> bool {
        self.parted.contains(&label)
    }
}

/// Whether a value of the pipeline is the same for a whole subgroup.
const fn is_shared(value: SystemValue, stage: Stage) -> bool {
    match value {
        SystemValue::BaseVertex
        | SystemValue::BaseInstance
        | SystemValue::DrawIndex
        | SystemValue::WorkgroupId(_)
        | SystemValue::WorkgroupCount(_)
        | SystemValue::SubgroupSize
        | SystemValue::SubgroupId
        | SystemValue::SubgroupCount
        | SystemValue::LaunchSize(_) => true,
        SystemValue::ViewIndex => !matches!(stage, Stage::Fragment),
        _ => false,
    }
}

impl Finder<'_> {
    fn mark(&mut self, value: Value) {
        if !core::mem::replace(&mut self.found.values[value.index()], true) {
            self.is_changed = true;
        }
    }

    fn mark_all(&mut self, values: Results) {
        for value in values.iter() {
            self.mark(value);
        }
    }

    fn part(&mut self, label: Label) {
        self.is_changed |= self.found.parted.insert(label);
    }

    fn carry(&mut self, to: Results, from: &[Value]) {
        for (to, &from) in to.iter().zip(from) {
            if self.found.differs(from) {
                self.mark(to);
            }
        }
    }

    fn branch(&mut self, label: Label, values: &[Value]) {
        let Some(place) = self.around.iter().rposition(
            |around| matches!(around, Around::Labelled { label: open, .. } if *open == label),
        ) else {
            return;
        };
        let inside: Vec<Around> = self.around[place + 1..].to_vec();
        let is_apart = inside.iter().any(|around| match around {
            Around::If { differs } => *differs,
            Around::Labelled { label, .. } => self.found.parts(*label),
        });
        if is_apart {
            for around in &inside {
                if let Around::Labelled { label, .. } = around {
                    self.part(*label);
                }
            }
            self.part(label);
        }
        let Around::Labelled {
            carried, is_loop, ..
        } = self.around[place]
        else {
            return;
        };
        self.carry(carried, values);
        let meets_others = !is_loop || self.branches.get(&label).is_some_and(|&count| count > 1);
        if self.found.parts(label) && meets_others {
            self.mark_all(carried);
        }
    }

    fn region(&mut self, region: &Region, yielded: Results) {
        for Operation { results, kind } in &region.operations {
            match kind {
                Kind::If {
                    condition,
                    then,
                    otherwise,
                } => {
                    let differs = self.found.differs(*condition);
                    self.around.push(Around::If { differs });
                    self.region(then, *results);
                    self.region(otherwise, *results);
                    self.around.pop();
                    if differs && then.falls_through() && otherwise.falls_through() {
                        self.mark_all(*results);
                    }
                }
                Kind::Block { label, body } => {
                    self.around.push(Around::Labelled {
                        label: *label,
                        carried: *results,
                        is_loop: false,
                    });
                    self.region(body, *results);
                    self.around.pop();
                    if self.found.parts(*label) {
                        self.mark_all(*results);
                    }
                }
                Kind::Loop {
                    label,
                    initial,
                    parameters,
                    body,
                } => {
                    self.carry(*parameters, initial);
                    self.around.push(Around::Labelled {
                        label: *label,
                        carried: *parameters,
                        is_loop: true,
                    });
                    self.region(body, *results);
                    self.around.pop();
                    if self.found.parts(*label) {
                        self.mark_all(*results);
                    }
                }
                Kind::Yield(values) => self.carry(yielded, values),
                Kind::Branch { label, values } => self.branch(*label, values),
                _ => {
                    if self.has_different_results(kind) {
                        self.mark_all(*results);
                    }
                }
            }
        }
    }

    fn has_different_results(&self, kind: &Kind) -> bool {
        let mut is_given_different = false;
        kind.operands(&mut |&value| is_given_different |= self.found.differs(value));
        match kind {
            Kind::Constant(_) | Kind::Undefined => false,
            Kind::System(value) => !is_shared(*value, self.shader.stage),
            Kind::Alu { .. } | Kind::BufferSize(_) | Kind::QueryImage { .. } => is_given_different,
            Kind::Read { space, .. } => {
                is_given_different
                    || matches!(
                        space,
                        Space::Scratch | Space::RayPayload | Space::HitAttribute
                    )
            }
            Kind::Subgroup {
                operation, cluster, ..
            } => match operation {
                SubgroupOperation::All
                | SubgroupOperation::Any
                | SubgroupOperation::AllEqual
                | SubgroupOperation::BroadcastFirst
                | SubgroupOperation::Ballot => false,
                SubgroupOperation::Reduce(_) => *cluster != 0,
                SubgroupOperation::Read => {
                    let Kind::Subgroup { index, .. } = kind else {
                        return true;
                    };
                    index.is_none_or(|index| self.found.differs(index))
                }
                _ => true,
            },
            Kind::Own(own) => own.differs || is_given_different && !own.is_shared,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::ir::{Alu, Combine, Width};

    fn compute() -> Builder {
        Builder::new(Shader::new(Stage::Compute))
    }

    fn reduced(builder: &mut Builder, value: Value, cluster: u32) -> Value {
        let kind = Kind::Subgroup {
            operation: SubgroupOperation::Reduce(Combine::IAdd),
            value: Some(value),
            index: None,
            cluster,
        };
        builder.one(kind, Width::W32)
    }

    #[test]
    fn a_result_differs_when_an_argument_does() {
        let mut builder = compute();
        let lane = builder.system(SystemValue::LocalInvocationIndex);
        let group = builder.system(SystemValue::WorkgroupId(0));
        let both = builder.iadd(lane, group);
        let shared = builder.iadd_constant(group, 4);
        let whole = reduced(&mut builder, lane, 0);
        let part = reduced(&mut builder, lane, 4);
        let found = Divergence::of(&builder.finish());
        assert!(found.differs(lane) && found.differs(both) && found.differs(part));
        assert!(!found.differs(group) && !found.differs(shared) && !found.differs(whole));
    }

    #[test]
    fn what_meets_after_a_branch_differs_with_its_condition() {
        for by_lane in [false, true] {
            let mut builder = compute();
            let from = match by_lane {
                true => SystemValue::LocalInvocationIndex,
                false => SystemValue::WorkgroupId(0),
            };
            let value = builder.system(from);
            let condition = builder.is_nonzero(value);
            let (one, two) = (builder.integer(1), builder.integer(2));
            builder.begin_if(condition);
            builder.effect(Kind::Yield(alloc::vec![one]));
            builder.begin_else();
            builder.effect(Kind::Yield(alloc::vec![two]));
            let met = builder.end_with([Width::W32]).first;
            assert_eq!(Divergence::of(&builder.finish()).differs(met), by_lane);
        }
    }

    #[test]
    fn lanes_part_in_a_loop_they_leave_at_different_times() {
        for by_lane in [false, true] {
            let mut builder = compute();
            let from = match by_lane {
                true => SystemValue::LocalInvocationIndex,
                false => SystemValue::WorkgroupId(0),
            };
            let most = builder.system(from);
            let zero = builder.integer(0);
            let (label, carried) = builder.begin_loop(alloc::vec![zero]);
            let index = carried.first;
            let is_inside = builder.alu(Alu::ULess, &[index, most]);
            builder.begin_if(is_inside);
            let next = builder.iadd_constant(index, 1);
            builder.branch(label, alloc::vec![next]);
            builder.end();
            builder.effect(Kind::Yield(alloc::vec![index]));
            let last = builder.end_with([Width::W32]).first;
            let found = Divergence::of(&builder.finish());
            assert!(!found.differs(index));
            assert_eq!(found.parts(label), by_lane);
            assert_eq!(found.differs(last), by_lane);
        }
    }

    #[test]
    fn leaving_an_outer_block_from_a_branch_parts_what_is_between() {
        let mut builder = compute();
        let lane = builder.system(SystemValue::LocalInvocationIndex);
        let condition = builder.is_nonzero(lane);
        let outer = builder.begin_block();
        let inner = builder.begin_block();
        builder.begin_if(condition);
        builder.branch(outer, Vec::new());
        builder.end();
        builder.end();
        builder.end();
        let apart = builder.begin_block();
        builder.branch(apart, Vec::new());
        builder.end();
        let found = Divergence::of(&builder.finish());
        assert!(found.parts(outer) && found.parts(inner));
        assert!(!found.parts(apart));
    }
}
