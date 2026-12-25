//! What the shaders of steps are written with: arithmetic on addresses, memory and
//! counted loops.

use crate::builder::Builder;
use crate::ir::{Access, Alu, Few, Kind, Local, Space, Value, Width};
use alloc::vec::Vec;

const MOST_AT_ONCE: usize = 4;

pub(crate) fn wide(builder: &mut Builder, word: Value) -> Value {
    builder.alu_to(Alu::UToU, &[word], Width::W64)
}

/// `address`, 64 bits, and `bytes` further, a word.
pub(crate) fn after(builder: &mut Builder, address: Value, bytes: Value) -> Value {
    let bytes = wide(builder, bytes);
    builder.iadd(address, bytes)
}

pub(crate) fn after_known(builder: &mut Builder, address: Value, bytes: u32) -> Value {
    if bytes == 0 {
        return address;
    }
    let bytes = builder.integer(bytes);
    after(builder, address, bytes)
}

/// Where element `index` of `bytes` bytes is after `address`.
pub(crate) fn element(builder: &mut Builder, address: Value, index: Value, bytes: u32) -> Value {
    let index = wide(builder, index);
    let bytes = builder.constant(bytes.into(), Width::W64);
    let place = builder.alu(Alu::IMul, &[index, bytes]);
    builder.iadd(address, place)
}

fn at_address(address: Value) -> (Space, Value) {
    (Space::Global, address)
}

/// `count` words at `address`.
pub(crate) fn load(builder: &mut Builder, address: Value, count: usize) -> Vec<Value> {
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

pub(crate) fn load_word(builder: &mut Builder, address: Value) -> Value {
    load(builder, address, 1)[0]
}

/// Puts words, or numbers of 64 bits, at `address`.
pub(crate) fn store(builder: &mut Builder, address: Value, values: &[Value]) {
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
pub(crate) fn for_each(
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
pub(crate) fn repeat(builder: &mut Builder, body: impl FnOnce(&mut Builder) -> Value) {
    let (again, _) = builder.begin_loop(Vec::new());
    let goes_on = body(builder);
    builder.begin_if(goes_on);
    builder.branch(again, Vec::new());
    builder.end();
    builder.end();
}

/// Runs `body` where `condition` holds.
pub(crate) fn when(builder: &mut Builder, condition: Value, body: impl FnOnce(&mut Builder)) {
    builder.begin_if(condition);
    body(builder);
    builder.end();
}

/// A word that changes while the shader runs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Counter(Local);

impl Counter {
    pub(crate) fn new(builder: &mut Builder, start: Value) -> Self {
        let width = builder.width(start);
        let counter = Self(builder.local(width, 1));
        counter.set(builder, start);
        counter
    }

    pub(crate) fn get(self, builder: &mut Builder) -> Value {
        let first = builder.integer(0);
        builder.read_local(self.0, first)
    }

    pub(crate) fn set(self, builder: &mut Builder, value: Value) {
        let first = builder.integer(0);
        builder.write_local(self.0, first, value);
    }

    /// What it was, and adds `amount`.
    pub(crate) fn add(self, builder: &mut Builder, amount: u32) -> Value {
        let before = self.get(builder);
        let after = builder.iadd_constant(before, amount);
        self.set(builder, after);
        before
    }

    pub(crate) fn add_value(self, builder: &mut Builder, amount: Value) {
        let before = self.get(builder);
        let after = builder.iadd(before, amount);
        self.set(builder, after);
    }
}

pub(crate) fn less(builder: &mut Builder, a: Value, b: Value) -> Value {
    builder.alu(Alu::ULess, &[a, b])
}

pub(crate) fn is_equal(builder: &mut Builder, a: Value, b: u32) -> Value {
    let b = builder.integer(b);
    builder.alu(Alu::IEqual, &[a, b])
}

pub(crate) fn both(builder: &mut Builder, a: Value, b: Value) -> Value {
    builder.alu(Alu::And, &[a, b])
}

pub(crate) fn multiply(builder: &mut Builder, a: Value, b: Value) -> Value {
    builder.alu(Alu::IMul, &[a, b])
}

/// `a` times `b`, or the greatest number where that is more: too much of anything.
pub(crate) fn product(builder: &mut Builder, a: Value, b: Value) -> Value {
    let low = multiply(builder, a, b);
    let high = builder.alu(Alu::UMulHigh, &[a, b]);
    let is_more = builder.is_nonzero(high);
    let most = builder.integer(u32::MAX);
    builder.select(is_more, most, low)
}

/// `a` and `b` together, or the greatest number where that is more.
pub(crate) fn total(builder: &mut Builder, a: Value, b: Value) -> Value {
    let sum = builder.iadd(a, b);
    let is_more = less(builder, sum, a);
    let most = builder.integer(u32::MAX);
    builder.select(is_more, most, sum)
}

/// `a` less `b`, or zero where `b` is more.
pub(crate) fn left_after(builder: &mut Builder, a: Value, b: u32) -> Value {
    let b = builder.integer(b);
    let least = builder.alu(Alu::UMin, &[a, b]);
    builder.alu(Alu::ISub, &[a, least])
}

pub(crate) fn divide(builder: &mut Builder, a: Value, b: u32) -> Value {
    match b {
        1 => a,
        _ => {
            let b = builder.integer(b);
            builder.alu(Alu::UDiv, &[a, b])
        }
    }
}

pub(crate) fn remainder(builder: &mut Builder, a: Value, b: u32) -> Value {
    match b {
        1 => builder.integer(0),
        _ => {
            let b = builder.integer(b);
            builder.alu(Alu::URem, &[a, b])
        }
    }
}

/// How many groups of `size` take `count`.
pub(crate) fn groups_for(builder: &mut Builder, count: Value, size: u32) -> Value {
    let rounded = builder.iadd_constant(count, size - 1);
    divide(builder, rounded, size)
}

/// A number of 64 bits out of two words.
pub(crate) fn join(builder: &mut Builder, low: Value, high: Value) -> Value {
    builder.alu_to(Alu::Join, &[low, high], Width::W64)
}

pub(crate) fn halves(builder: &mut Builder, number: Value) -> [Value; 2] {
    [Alu::Low, Alu::High].map(|half| builder.alu_to(half, &[number], Width::W32))
}
