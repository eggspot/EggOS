//! Sums before each of many counts, so that what they count can go one after another.

use super::code::{self, Counter};
use super::{GROUP, invocation};
use crate::builder::Builder;
use crate::ir::{Shader, Stage, Value};
use alloc::vec::Vec;

/// How many counts one invocation adds up.
const BLOCK: u32 = 256;

/// Counts in memory, a few beside each other, and where their sums go, all by the bytes of the
/// block that say so: addresses of 64 bits and a number.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sums {
    pub counts: u32,
    pub sums: u32,
    /// Room for [`blocks_for`] what there is.
    pub blocks: u32,
    /// How many counts are beside each other.
    pub columns: u32,
    /// How many of them there are.
    pub count: u32,
}

/// How many steps the sums take.
pub(crate) const STEPS: u32 = 3;

/// How many blocks there are of so many counts.
pub(crate) fn blocks_for(builder: &mut Builder, count: Value) -> Value {
    code::groups_for(builder, count, BLOCK)
}

/// How many groups each of the three steps has for so many counts.
pub(crate) fn groups_for(builder: &mut Builder, count: Value) -> [Value; STEPS as usize] {
    let blocks = blocks_for(builder, count);
    let one = builder.integer(1);
    let groups = code::groups_for(builder, blocks, GROUP);
    [groups, one, groups]
}

impl Sums {
    /// The bytes of the counts beside each other.
    pub(crate) const fn bytes(&self) -> u32 {
        self.columns * 4
    }

    fn place(&self, builder: &mut Builder, at: u32, number: Value) -> Value {
        let start = super::address(builder, at);
        code::element(builder, start, number, self.bytes())
    }

    fn load(&self, builder: &mut Builder, at: u32, number: Value) -> Vec<Value> {
        let place = self.place(builder, at, number);
        code::load(builder, place, self.columns as usize)
    }

    fn store(&self, builder: &mut Builder, at: u32, number: Value, values: &[Value]) {
        let place = self.place(builder, at, number);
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
        let count = super::word(&mut builder, self.count);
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
        super::into_compute(builder.finish(), [GROUP, 1, 1])
    }

    /// The first step: what the counts of each block are together.
    pub(crate) fn add_blocks(&self) -> Shader {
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
    pub(crate) fn add_all(&self, then: impl FnOnce(&mut Builder, &[Value])) -> Shader {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let count = super::word(&mut builder, self.count);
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
        super::into_compute(builder.finish(), [1; 3])
    }

    /// The third step: what comes before each count.
    pub(crate) fn spread(&self) -> Shader {
        self.for_blocks(
            |builder, block| self.load(builder, self.blocks, block),
            |builder, number, before| self.store(builder, self.sums, number, before),
            |_, _, _| {},
        )
    }
}
