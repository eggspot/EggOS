//! Writes an early way out of a block as the other side of its `if`: `if c { a; leave } b` is
//! `if c { a } else { b }`. A GPU then masks its lanes once, and the block itself goes.

use crate::ir::{Kind, Label, Operation, Region, Results, Shader, Value, Width};
use alloc::vec::Vec;

struct Nester<'a> {
    shader: &'a mut Shader,
    label: Label,
    widths: Vec<Width>,
    is_changed: bool,
}

/// Turns the ways out of each block that end what is left of it into yields, and says whether
/// there were any.
pub fn nest_exits(shader: &mut Shader) -> bool {
    let mut body = core::mem::take(&mut shader.body);
    let is_changed = in_region(shader, &mut body);
    shader.body = body;
    is_changed
}

fn in_region(shader: &mut Shader, region: &mut Region) -> bool {
    let mut is_changed = false;
    for operation in &mut region.operations {
        if let Kind::Block { label, body } = &mut operation.kind {
            let widths = operation
                .results
                .iter()
                .map(|value| shader.width(value))
                .collect();
            let mut nester = Nester {
                shader,
                label: *label,
                widths,
                is_changed: false,
            };
            nester.tail(body);
            is_changed |= nester.is_changed;
        }
        for inner in operation.kind.regions_mut() {
            is_changed |= in_region(shader, inner);
        }
    }
    is_changed
}

fn leaves(region: &Region, label: Label) -> bool {
    matches!(region.end(), Some(Kind::Branch { label: to, .. }) if *to == label)
}

fn mentions(kind: &Kind, label: Label) -> bool {
    let mut found = false;
    for region in kind.regions() {
        region.for_each(&mut |operation| {
            found |= matches!(operation.kind, Kind::Branch { label: to, .. } if to == label);
        });
    }
    found
}

fn rename(region: &mut [Operation], from: Results, to: &[Value]) {
    let new_name = |value: &mut Value| {
        if let Some(&new) = value
            .0
            .checked_sub(from.first.0)
            .filter(|&place| place < from.count)
            .and_then(|place| to.get(place as usize))
        {
            *value = new;
        }
    };
    for operation in region {
        operation.kind.operands_mut(&mut |value| new_name(value));
        for inner in operation.kind.regions_mut() {
            inner.for_each_mut(&mut |operation| {
                operation.kind.operands_mut(&mut |value| new_name(value));
            });
        }
    }
}

/// Goes on with `rest` where `region` yields, in place of what it yields to `results`.
fn continue_with(region: &mut Region, results: Results, rest: &mut Vec<Operation>) {
    if let Some(Operation {
        kind: Kind::Yield(values),
        ..
    }) = region
        .operations
        .pop_if(|last| matches!(last.kind, Kind::Yield(_)))
    {
        rename(rest, results, &values);
        region.operations.append(rest);
    }
}

impl Nester<'_> {
    /// Rewrites `region`, whose yield leaves the block.
    fn tail(&mut self, region: &mut Region) {
        let label = self.label;
        let early = region.operations.iter().position(|operation| {
            matches!(&operation.kind, Kind::If { then, otherwise, .. }
                if leaves(then, label) || leaves(otherwise, label))
        });
        if let Some(place) = early {
            let rest = region.operations.split_off(place + 1);
            self.nest(region, rest);
            return;
        }
        let count = region.operations.len();
        if count >= 2 {
            let is_nested = match &region.operations[count - 2].kind {
                kind @ (Kind::If { .. } | Kind::Loop { .. }) => mentions(kind, label),
                _ => false,
            };
            if is_nested {
                let rest = region.operations.split_off(count - 1);
                self.nest(region, rest);
                return;
            }
        }
        self.leave_at_end(region);
    }

    fn leave_at_end(&mut self, region: &mut Region) {
        if let Some(last) = region.operations.last_mut()
            && let Kind::Branch { label, values } = &mut last.kind
            && *label == self.label
        {
            last.kind = Kind::Yield(core::mem::take(values));
            self.is_changed = true;
        }
    }

    /// Moves `rest` into the regions of the operation at `region`'s end, and has it give the
    /// block's results.
    fn nest(&mut self, region: &mut Region, mut rest: Vec<Operation>) {
        let Some(mut operation) = region.operations.pop() else {
            return;
        };
        let old = operation.results;
        for inner in operation.kind.regions_mut() {
            continue_with(inner, old, &mut rest);
            self.tail(inner);
        }
        let goes_on = operation.kind.regions().any(Region::falls_through);
        operation.results = self.shader.define(self.widths.iter().copied());
        let end = match goes_on {
            true => Kind::Yield(operation.results.iter().collect()),
            false => Kind::Unreachable,
        };
        region.operations.push(operation);
        region.operations.push(Operation::effect(end));
        self.is_changed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::check::check;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::{Alu, Stage};

    #[test]
    fn early_ways_out_become_the_other_side_of_their_branch() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let a = read_word(&mut builder, 0);
        let done = builder.begin_block();
        for limit in [10, 20] {
            let bound = builder.integer(limit);
            let is_less = builder.alu(Alu::ULess, &[a, bound]);
            builder.begin_if(is_less);
            let result = builder.integer(limit + 1);
            builder.branch(done, vec![result]);
            builder.end();
        }
        let last = builder.integer(99);
        builder.branch(done, vec![last]);
        let results = builder.end_with([Width::W32]);
        write_word(&mut builder, 0, results.first);
        let mut shader = builder.finish();
        assert!(nest_exits(&mut shader));
        assert_eq!(check(&shader), Ok(()));
        shader.body.for_each(&mut |operation| {
            assert!(!matches!(operation.kind, Kind::Branch { .. }));
        });
        for (given, expected) in [(3, 11), (13, 21), (30, 99)] {
            assert_eq!(compute_words(&shader, &[given], 1), [expected]);
        }
    }

    #[test]
    fn a_way_out_of_a_loop_is_the_loop_s_own_end() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let zero = builder.integer(0);
        let limit = read_word(&mut builder, 0);
        let done = builder.begin_block();
        let (again, values) = builder.begin_loop(vec![zero]);
        let is_past = builder.alu(Alu::ULess, &[limit, values.first]);
        builder.begin_if(is_past);
        builder.branch(done, vec![values.first]);
        builder.end();
        let next = builder.iadd_constant(values.first, 3);
        builder.branch(again, vec![next]);
        builder.end();
        builder.effect(Kind::Unreachable);
        let results = builder.end_with([Width::W32]);
        write_word(&mut builder, 0, results.first);
        let mut shader = builder.finish();
        assert!(nest_exits(&mut shader));
        assert_eq!(check(&shader), Ok(()));
        shader.body.for_each(&mut |operation| {
            assert!(!matches!(operation.kind, Kind::Branch { label, .. } if label == done));
        });
        assert_eq!(compute_words(&shader, &[10], 1), [12]);
    }
}
