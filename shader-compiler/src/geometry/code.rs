//! What the shaders of this module are written with: arithmetic on addresses, memory and
//! counted loops.

use crate::builder::Builder;
use crate::ir::{Access, Alu, Few, Kind, Local, Space, Value, Width};
use alloc::vec::Vec;

const MOST_AT_ONCE: usize = 4;

pub(super) fn wide(builder: &mut Builder, word: Value) -> Value {
    builder.alu_to(Alu::UToU, &[word], Width::W64)
}

/// `address`, 64 bits, and `bytes` further, a word.
pub(super) fn after(builder: &mut Builder, address: Value, bytes: Value) -> Value {
    let bytes = wide(builder, bytes);
    builder.iadd(address, bytes)
}

pub(super) fn after_known(builder: &mut Builder, address: Value, bytes: u32) -> Value {
    if bytes == 0 {
        return address;
    }
    let bytes = builder.integer(bytes);
    after(builder, address, bytes)
}

/// Where element `index` of `bytes` bytes is after `address`.
pub(super) fn element(builder: &mut Builder, address: Value, index: Value, bytes: u32) -> Value {
    let index = wide(builder, index);
    let bytes = builder.constant(bytes.into(), Width::W64);
    let place = builder.alu(Alu::IMul, &[index, bytes]);
    builder.iadd(address, place)
}

fn at_address(address: Value) -> (Space, Value) {
    (Space::Global, address)
}

/// `count` words at `address`.
pub(super) fn load(builder: &mut Builder, address: Value, count: usize) -> Vec<Value> {
    let mut words = Vec::with_capacity(count);
    while words.len() < count {
        let now = (count - words.len()).min(MOST_AT_ONCE);
        let further = crate::ir::number(words.len()) * 4;
        let (space, address) = at_address(after_known(builder, address, further));
        let read = Kind::Read {
            space,
            address,
            alignment: 4,
            access: Access::default(),
        };
        words.extend(builder.several(read, Width::W32, now));
    }
    words
}

pub(super) fn load_word(builder: &mut Builder, address: Value) -> Value {
    load(builder, address, 1)[0]
}

/// Puts words, or numbers of 64 bits, at `address`.
pub(super) fn store(builder: &mut Builder, address: Value, values: &[Value]) {
    let mut place = 0;
    for values in values.chunks(MOST_AT_ONCE) {
        let (space, address) = at_address(after_known(builder, address, place));
        for &value in values {
            place += builder.width(value).bytes().max(4);
        }
        builder.effect(Kind::Write {
            space,
            address,
            values: Few::new(values),
            alignment: 4,
            access: Access::default(),
        });
    }
}

/// Runs `body` with each number below `count`.
pub(super) fn for_each(
    builder: &mut Builder,
    count: Value,
    body: impl FnOnce(&mut Builder, Value),
) {
    let zero = builder.integer(0);
    let (again, parameters) = builder.begin_loop(alloc::vec![zero]);
    let index = parameters.first;
    let is_left = builder.alu(Alu::ULess, &[index, count]);
    builder.begin_if(is_left);
    body(builder, index);
    let next = builder.iadd_constant(index, 1);
    builder.branch(again, alloc::vec![next]);
    builder.end();
    builder.end();
}

/// Runs `body` as long as it says so.
pub(super) fn repeat(builder: &mut Builder, body: impl FnOnce(&mut Builder) -> Value) {
    let (again, _) = builder.begin_loop(Vec::new());
    let goes_on = body(builder);
    builder.begin_if(goes_on);
    builder.branch(again, Vec::new());
    builder.end();
    builder.end();
}

/// Runs `body` where `condition` holds.
pub(super) fn when(builder: &mut Builder, condition: Value, body: impl FnOnce(&mut Builder)) {
    builder.begin_if(condition);
    body(builder);
    builder.end();
}

/// A word that changes while the shader runs.
#[derive(Debug, Clone, Copy)]
pub(super) struct Counter(Local);

impl Counter {
    pub(super) fn new(builder: &mut Builder, start: Value) -> Self {
        let width = builder.width(start);
        let counter = Self(builder.local(width, 1));
        counter.set(builder, start);
        counter
    }

    pub(super) fn get(self, builder: &mut Builder) -> Value {
        let first = builder.integer(0);
        builder.read_local(self.0, first)
    }

    pub(super) fn set(self, builder: &mut Builder, value: Value) {
        let first = builder.integer(0);
        builder.write_local(self.0, first, value);
    }

    /// What it was, and adds `amount`.
    pub(super) fn add(self, builder: &mut Builder, amount: u32) -> Value {
        let before = self.get(builder);
        let after = builder.iadd_constant(before, amount);
        self.set(builder, after);
        before
    }

    pub(super) fn add_value(self, builder: &mut Builder, amount: Value) {
        let before = self.get(builder);
        let after = builder.iadd(before, amount);
        self.set(builder, after);
    }
}

pub(super) fn less(builder: &mut Builder, a: Value, b: Value) -> Value {
    builder.alu(Alu::ULess, &[a, b])
}

pub(super) fn is_equal(builder: &mut Builder, a: Value, b: u32) -> Value {
    let b = builder.integer(b);
    builder.alu(Alu::IEqual, &[a, b])
}

pub(super) fn both(builder: &mut Builder, a: Value, b: Value) -> Value {
    builder.alu(Alu::And, &[a, b])
}

pub(super) fn multiply(builder: &mut Builder, a: Value, b: Value) -> Value {
    builder.alu(Alu::IMul, &[a, b])
}

/// `a` times `b`, or the greatest number where that is more: too much of anything.
pub(super) fn product(builder: &mut Builder, a: Value, b: Value) -> Value {
    let low = multiply(builder, a, b);
    let high = builder.alu(Alu::UMulHigh, &[a, b]);
    let is_more = builder.is_nonzero(high);
    let most = builder.integer(u32::MAX);
    builder.select(is_more, most, low)
}

/// `a` and `b` together, or the greatest number where that is more.
pub(super) fn total(builder: &mut Builder, a: Value, b: Value) -> Value {
    let sum = builder.iadd(a, b);
    let is_more = less(builder, sum, a);
    let most = builder.integer(u32::MAX);
    builder.select(is_more, most, sum)
}

/// `a` less `b`, or zero where `b` is more.
pub(super) fn left_after(builder: &mut Builder, a: Value, b: u32) -> Value {
    let b = builder.integer(b);
    let least = builder.alu(Alu::UMin, &[a, b]);
    builder.alu(Alu::ISub, &[a, least])
}

pub(super) fn divide(builder: &mut Builder, a: Value, b: u32) -> Value {
    match b {
        1 => a,
        _ => {
            let b = builder.integer(b);
            builder.alu(Alu::UDiv, &[a, b])
        }
    }
}

pub(super) fn remainder(builder: &mut Builder, a: Value, b: u32) -> Value {
    match b {
        1 => builder.integer(0),
        _ => {
            let b = builder.integer(b);
            builder.alu(Alu::URem, &[a, b])
        }
    }
}

/// How many groups of `size` take `count`.
pub(super) fn groups_for(builder: &mut Builder, count: Value, size: u32) -> Value {
    let rounded = builder.iadd_constant(count, size - 1);
    divide(builder, rounded, size)
}

/// A number of 64 bits out of two words.
pub(super) fn join(builder: &mut Builder, low: Value, high: Value) -> Value {
    builder.alu_to(Alu::Join, &[low, high], Width::W64)
}

pub(super) fn halves(builder: &mut Builder, number: Value) -> [Value; 2] {
    [Alu::Low, Alu::High].map(|half| builder.alu_to(half, &[number], Width::W32))
}
