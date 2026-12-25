//! Sums before each of many counts, so that what they count can go one after another.

use super::block::{self, Area, Heap, Word};
use super::code::{self, Counter};
use super::vertices::{GROUP, into_compute, invocation};
use crate::builder::Builder;
use crate::ir::{Shader, Stage, Value};
use alloc::vec::Vec;

/// How many counts one invocation adds up.
const BLOCK: u32 = 256;

/// Counts in memory, a few beside each other, and where their sums go.
#[derive(Debug, Clone, Copy)]
pub(super) struct Sums {
    pub counts: Area,
    pub sums: Area,
    pub blocks: Area,
    /// How many counts are beside each other.
    pub columns: u32,
    /// How many of them there are.
    pub count: Word,
}

/// How many steps the sums take.
pub(super) const STEPS: u32 = 3;

impl Sums {
    const fn bytes(&self) -> u32 {
        self.columns * 4
    }

    /// Gives memory for `count` counts, and says how large the steps from `step` on are.
    pub(super) fn size(&self, builder: &mut Builder, heap: &Heap, step: u32, count: Value) {
        let blocks = code::groups_for(builder, count, BLOCK);
        heap.give(builder, self.counts, count, self.bytes());
        heap.give(builder, self.sums, count, self.bytes());
        heap.give(builder, self.blocks, blocks, self.bytes());
        let one = builder.integer(1);
        let groups = code::groups_for(builder, blocks, GROUP);
        block::leave_groups(builder, step, [groups, one, one]);
        block::leave_groups(builder, step + 1, [one; 3]);
        block::leave_groups(builder, step + 2, [groups, one, one]);
    }

    fn place(&self, builder: &mut Builder, area: Area, number: Value) -> Value {
        let start = block::area(builder, area);
        code::element(builder, start, number, self.bytes())
    }

    fn load(&self, builder: &mut Builder, area: Area, number: Value) -> Vec<Value> {
        let place = self.place(builder, area, number);
        code::load(builder, place, self.columns as usize)
    }

    fn store(&self, builder: &mut Builder, area: Area, number: Value, values: &[Value]) {
        let place = self.place(builder, area, number);
        code::store(builder, place, values);
    }

    fn counters(&self, builder: &mut Builder, start: &[Value]) -> Vec<Counter> {
        start
            .iter()
            .map(|&start| Counter::new(builder, start))
            .collect()
    }

    /// A shader each of whose invocations has a block: `start` says what its sums start with,
    /// `each` sees every count with the sums before it, and `end` gets the block's.
    fn for_blocks(
        &self,
        start: impl FnOnce(&mut Builder, Value) -> Vec<Value>,
        each: impl FnOnce(&mut Builder, Value, &[Value]),
        end: impl FnOnce(&mut Builder, Value, &[Value]),
    ) -> Shader {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let own = invocation(&mut builder);
        let first = builder.imul_constant(own, BLOCK);
        let count = block::number(&mut builder, self.count);
        let is_there = code::less(&mut builder, first, count);
        code::when(&mut builder, is_there, |builder| {
            let start = start(builder, own);
            let sums = self.counters(builder, &start);
            let left = builder.alu(crate::ir::Alu::ISub, &[count, first]);
            let most = builder.integer(BLOCK);
            let left = builder.alu(crate::ir::Alu::UMin, &[left, most]);
            code::for_each(builder, left, |builder, index| {
                let number = builder.iadd(first, index);
                let before: Vec<Value> = sums.iter().map(|sum| sum.get(builder)).collect();
                each(builder, number, &before);
                let counts = self.load(builder, self.counts, number);
                for (sum, count) in sums.iter().zip(counts) {
                    sum.add_value(builder, count);
                }
            });
            let sums: Vec<Value> = sums.iter().map(|sum| sum.get(builder)).collect();
            end(builder, own, &sums);
        });
        into_compute(builder.finish(), [GROUP, 1, 1])
    }

    /// The first step: what the counts of each block are together.
    pub(super) fn add_blocks(&self) -> Shader {
        self.for_blocks(
            |builder, _| {
                let zero = builder.integer(0);
                alloc::vec![zero; self.columns as usize]
            },
            |_, _, _| {},
            |builder, block, sums| self.store(builder, self.blocks, block, sums),
        )
    }

    /// The second step: what comes before each block; `then` sees what there is in all.
    pub(super) fn add_all(&self, then: impl FnOnce(&mut Builder, &[Value])) -> Shader {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let count = block::number(&mut builder, self.count);
        let blocks = code::groups_for(&mut builder, count, BLOCK);
        let zero = builder.integer(0);
        let totals = self.counters(&mut builder, &alloc::vec![zero; self.columns as usize]);
        code::for_each(&mut builder, blocks, |builder, block| {
            let own = self.load(builder, self.blocks, block);
            let before: Vec<Value> = totals.iter().map(|total| total.get(builder)).collect();
            self.store(builder, self.blocks, block, &before);
            for ((total, before), own) in totals.iter().zip(before).zip(own) {
                let after = code::total(builder, before, own);
                total.set(builder, after);
            }
        });
        let totals: Vec<Value> = totals.iter().map(|total| total.get(&mut builder)).collect();
        then(&mut builder, &totals);
        into_compute(builder.finish(), [1; 3])
    }

    /// The third step: what comes before each count.
    pub(super) fn spread(&self) -> Shader {
        self.for_blocks(
            |builder, block| self.load(builder, self.blocks, block),
            |builder, number, before| self.store(builder, self.sums, number, before),
            |_, _, _| {},
        )
    }
}
