//! Combines a subgroup's values an invocation at a time, for the widths and the ways of
//! combining a GPU has no faster way for.

use super::rewrite::{Rewriter, rewrite};
use crate::builder::Builder;
use crate::evaluate::{combine_alu, identity};
use crate::ir::{Alu, Combine, Kind, Shader, SubgroupOperation, SystemValue, Value, Width};
use alloc::vec::Vec;

struct Writer<'a> {
    has: &'a dyn Fn(Combine, Width) -> bool,
}

/// Writes as a loop each reduction and scan `has` says the GPU lacks.
pub fn write_out_scans(shader: &mut Shader, has: &dyn Fn(Combine, Width) -> bool) {
    rewrite(shader, &mut Writer { has });
}

/// A combination in one subgroup.
#[derive(Clone, Copy)]
struct Scan {
    combine: Combine,
    operation: SubgroupOperation,
    value: Value,
    cluster: u32,
}

impl Scan {
    /// Whether `lane`'s value belongs in the invocation's own result.
    fn takes(self, builder: &mut Builder, lane: Value) -> Value {
        let own = builder.system(SystemValue::SubgroupInvocation);
        let is_before = match self.operation {
            SubgroupOperation::InclusiveScan(_) => {
                let is_after = builder.alu(Alu::ULess, &[own, lane]);
                builder.not(is_after)
            }
            SubgroupOperation::ExclusiveScan(_) => builder.alu(Alu::ULess, &[lane, own]),
            _ => builder.truth(true),
        };
        if self.cluster == 0 {
            return is_before;
        }
        let apart = builder.alu(Alu::Xor, &[own, lane]);
        let cluster = builder.integer(self.cluster);
        let is_near = builder.alu(Alu::ULess, &[apart, cluster]);
        builder.alu(Alu::And, &[is_before, is_near])
    }

    fn write(self, builder: &mut Builder) -> Value {
        const WORDS: u32 = 4;
        let width = builder.width(self.value);
        let truth = builder.truth(true);
        let all = Kind::Subgroup {
            operation: SubgroupOperation::Ballot,
            value: Some(truth),
            index: None,
            cluster: 0,
        };
        let mut initial = builder.several(all, Width::W32, WORDS as usize);
        initial.push(builder.constant(identity(self.combine, width), width));
        let (again, parameters) = builder.begin_loop(initial);
        let mut parameters: Vec<Value> = parameters.iter().collect();
        let so_far = parameters.pop().unwrap_or(self.value);
        let mut lane = builder.integer(0);
        let mut any = builder.integer(0);
        for (place, &word) in (0..WORDS).zip(&parameters).rev() {
            let first = builder.alu(Alu::FindLowest, &[word]);
            let first = builder.iadd_constant(first, place * 32);
            let is_here = builder.is_nonzero(word);
            lane = builder.select(is_here, first, lane);
            any = builder.alu(Alu::Or, &[any, word]);
        }
        let is_left = builder.is_nonzero(any);
        builder.begin_if(is_left);
        let read = Kind::Subgroup {
            operation: SubgroupOperation::Read,
            value: Some(self.value),
            index: Some(lane),
            cluster: 0,
        };
        let other = builder.one(read, width);
        let alu = combine_alu(self.combine);
        let combined = builder.alu(alu, &[so_far, other]);
        let takes = self.takes(builder, lane);
        let combined = builder.select(takes, combined, so_far);
        let [five, last, one, zero] = [5, 31, 1, 0].map(|number| builder.integer(number));
        let word_of_lane = builder.alu(Alu::ShiftRight, &[lane, five]);
        let place_in_word = builder.alu(Alu::And, &[lane, last]);
        let bit = builder.alu(Alu::ShiftLeft, &[one, place_in_word]);
        let mut next: Vec<Value> = (0..WORDS)
            .zip(&parameters)
            .map(|(place, &word)| {
                let place = builder.integer(place);
                let is_here = builder.alu(Alu::IEqual, &[word_of_lane, place]);
                let done = builder.select(is_here, bit, zero);
                builder.alu(Alu::Xor, &[word, done])
            })
            .collect();
        next.push(combined);
        builder.branch(again, next);
        builder.end();
        builder.effect(Kind::Yield(alloc::vec![so_far]));
        builder.end_with([width]).first
    }
}

impl Rewriter for Writer<'_> {
    fn rewrite(&mut self, _: &mut Builder, kind: Kind) -> Option<Kind> {
        Some(kind)
    }

    fn replace(&mut self, builder: &mut Builder, kind: &Kind, _: &[Width]) -> Option<Vec<Value>> {
        let &Kind::Subgroup {
            operation,
            value: Some(value),
            cluster,
            ..
        } = kind
        else {
            return None;
        };
        let (SubgroupOperation::Reduce(combine)
        | SubgroupOperation::InclusiveScan(combine)
        | SubgroupOperation::ExclusiveScan(combine)) = operation
        else {
            return None;
        };
        if (self.has)(combine, builder.width(value)) {
            return None;
        }
        let scan = Scan {
            combine,
            operation,
            value,
            cluster,
        };
        Some(alloc::vec![scan.write(builder)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate::{Group, Host, Memory, run};
    use crate::ir::{Few, Space, Stage};

    struct Seen(Vec<u32>);

    impl Host for Seen {
        fn read(&mut self, _: Memory, _: u64, bytes: &mut [u8]) {
            bytes.fill(0);
        }

        fn write(&mut self, _: Memory, _: u64, bytes: &[u8]) {
            self.0.push(u32::from_le_bytes(bytes.try_into().unwrap()));
        }
    }

    fn results(operation: SubgroupOperation, cluster: u32, is_written_out: bool) -> Vec<u32> {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let lane = builder.system(SystemValue::SubgroupInvocation);
        let square = builder.alu(Alu::IMul, &[lane, lane]);
        let value = builder.iadd_constant(square, 3);
        let kind = Kind::Subgroup {
            operation,
            value: Some(value),
            index: None,
            cluster,
        };
        let result = builder.one(kind, Width::W32);
        let address = builder.constant(0, Width::W64);
        builder.effect(Kind::Write {
            space: Space::Global,
            address,
            values: Few::new(&[result]),
            alignment: 4,
            access: crate::ir::Access::default(),
        });
        let mut shader = builder.finish();
        if is_written_out {
            write_out_scans(&mut shader, &|_, _| false);
            crate::check::check(&shader).unwrap();
        }
        let mut seen = Seen(Vec::new());
        run(&shader, Group::of(8), &[], &mut seen).unwrap();
        seen.0
    }

    #[test]
    fn the_loop_gives_what_the_operation_does() {
        let combines = [Combine::IAdd, Combine::IMul, Combine::UMax, Combine::Xor];
        for combine in combines {
            let all = [
                (SubgroupOperation::Reduce(combine), 0),
                (SubgroupOperation::Reduce(combine), 4),
                (SubgroupOperation::InclusiveScan(combine), 0),
                (SubgroupOperation::ExclusiveScan(combine), 0),
            ];
            for (operation, cluster) in all {
                let expected = results(operation, cluster, false);
                assert_eq!(results(operation, cluster, true), expected, "{operation:?}");
            }
        }
    }
}
