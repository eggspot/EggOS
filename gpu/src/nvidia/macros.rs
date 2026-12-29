//! Small programs of ours for the unit in front of the engine that draws. They read memory
//! while the list goes on: how many draws there are and what each is, what queries have
//! counted, and how many workgroups were started.

use super::words::{Engine, Words, channel, draw, halves};
use alloc::vec::Vec;

/// The programs by their numbers.
pub(super) mod number {
    pub(crate) const DRAW: u32 = 0;
    pub(crate) const DRAW_INDICES: u32 = 1;
    pub(crate) const DIFFERENCE: u32 = 2;
    pub(crate) const ADD_DISPATCHED: u32 = 3;
    pub(crate) const ADD_FROM_MEMORY: u32 = 4;
    pub(crate) const WRITE_DISPATCHED: u32 = 5;
}

/// The words that the unit keeps between programs: how many invocations have computed.
const DISPATCHED_LOW: u32 = draw::MACRO_WORDS;
const DISPATCHED_HIGH: u32 = draw::MACRO_WORDS + 4;

/// What the arithmetic of an instruction does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Operation {
    Add = 0,
    /// With what the first arithmetic of the instruction carried.
    AddCarried = 1,
    Subtract = 2,
    SubtractBorrowed = 3,
    Multiply = 6,
    /// The upper half of what the first arithmetic of the instruction multiplied.
    MultiplyHigh = 5,
    WaitForReads = 7,
    Or = 14,
    ReadState = 22,
    UnlessLess = 26,
    UnlessLessOrEqual = 28,
    UnlessEqual = 29,
}

/// Where arithmetic takes a number from, or puts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Register(u32),
    Zero,
    Number(u16),
    /// The next number that the list gave or memory did.
    Next,
}

impl Place {
    const fn code(self) -> u32 {
        match self {
            Self::Register(number) => number,
            Self::Zero => 24,
            Self::Number(_) => 25,
            Self::Next => 28,
        }
    }
}

use Place::{Next, Number, Register, Zero};

/// What an instruction hands the engine: the method, then a value.
mod out {
    pub(super) const NOTHING: u32 = 0;
    pub(super) const RESULT: u32 = 1;
    pub(super) const NUMBER: u32 = 5;
    pub(super) const WIDE_NUMBER: u32 = 10;
}

const NO_RESULT: [u32; 4] = [0, 24, 24, 24];

#[derive(Debug, Clone, Copy)]
struct Instruction {
    ends_after_next: bool,
    /// The operation, where its result goes and its two operands, twice.
    arithmetic: [[u32; 4]; 2],
    numbers: [u16; 2],
    method: u32,
    value: u32,
}

impl Instruction {
    const NOTHING: Self = Self {
        ends_after_next: false,
        arithmetic: [NO_RESULT; 2],
        numbers: [0; 2],
        method: out::NOTHING,
        value: out::NOTHING,
    };

    fn words(&self) -> [u32; 3] {
        let mut all: u128 = self.ends_after_next.into();
        let mut put = |at: u32, value: u32| all |= u128::from(value) << at;
        put(5, Zero.code());
        let places = [(10, 30, self.numbers[0]), (46, 66, self.numbers[1])];
        for ((at, number_at, number), own) in places.into_iter().zip(self.arithmetic) {
            for (place, value) in (0..).zip(own) {
                put(at + 5 * place, value);
            }
            put(number_at, number.into());
        }
        put(82, self.method);
        put(85, self.value);
        [(all >> 64) as u32, (all >> 32) as u32, all as u32]
    }
}

/// A program as it grows.
#[derive(Debug, Default)]
struct Program {
    all: Vec<Instruction>,
}

const DISTANCE: u16 = 0x1FFF;
const IF_SO: u16 = 1 << 15;

impl Program {
    fn arithmetic(operation: Operation, to: Place, first: Place, second: Place) -> ([u32; 4], u16) {
        let number = match (first, second) {
            (Number(number), _) | (_, Number(number)) => number,
            _ => 0,
        };
        let own = [operation as u32, to.code(), first.code(), second.code()];
        (own, number)
    }

    fn compute(&mut self, to: Place, operation: Operation, first: Place, second: Place) {
        let (own, number) = Self::arithmetic(operation, to, first, second);
        self.all.push(Instruction {
            arithmetic: [own, NO_RESULT],
            numbers: [number, 0],
            ..Instruction::NOTHING
        });
    }

    /// Arithmetic with numbers of 64 bits, whose halves work together in one instruction.
    fn compute_wide(
        &mut self,
        [low, high]: [Place; 2],
        operations: [Operation; 2],
        first: [Place; 2],
        second: [Place; 2],
    ) {
        let (one, _) = Self::arithmetic(operations[0], low, first[0], second[0]);
        let (other, _) = Self::arithmetic(operations[1], high, first[1], second[1]);
        self.all.push(Instruction {
            arithmetic: [one, other],
            ..Instruction::NOTHING
        });
    }

    fn load(&mut self, to: &[Place]) {
        for &to in to {
            self.compute(to, Operation::Add, Next, Zero);
        }
    }

    /// Names the method that values go to, each to the one after the last.
    fn method(&mut self, method: u32) {
        const GOES_ON: u16 = 1 << 12;
        self.all.push(Instruction {
            numbers: [GOES_ON | (method >> 2) as u16, 0],
            method: out::NUMBER,
            ..Instruction::NOTHING
        });
    }

    fn send(&mut self, values: &[Place]) {
        for &value in values {
            let mut own = Instruction::NOTHING;
            match value {
                Number(number) => {
                    own.numbers[0] = number;
                    own.value = out::NUMBER;
                }
                _ => {
                    (own.arithmetic[0], _) = Self::arithmetic(Operation::Add, Zero, value, Zero);
                    own.value = out::RESULT;
                }
            }
            self.all.push(own);
        }
    }

    fn send_wide(&mut self, value: u32) {
        self.all.push(Instruction {
            numbers: [(value >> 16) as u16, value as u16],
            value: out::WIDE_NUMBER,
            ..Instruction::NOTHING
        });
    }

    /// Goes past what follows, up to where [`Self::land`] says, where a comparison doesn't
    /// hold, or where it does.
    fn skip(&mut self, unless: Operation, first: Place, second: Place, if_so: bool) -> usize {
        let (own, _) = Self::arithmetic(unless, Zero, first, second);
        self.all.push(Instruction {
            arithmetic: [own, NO_RESULT],
            numbers: [if if_so { IF_SO } else { 0 }, 0],
            ..Instruction::NOTHING
        });
        self.all.len() - 1
    }

    fn land(&mut self, skip: usize) {
        let distance = (self.all.len() - skip) as u16;
        self.all[skip].numbers[0] |= distance & DISTANCE;
    }

    fn go_back_to(&mut self, target: usize) {
        let own = self.skip(Operation::UnlessEqual, Zero, Zero, true);
        let distance = (target as u16).wrapping_sub(own as u16);
        self.all[own].numbers[0] |= distance & DISTANCE;
    }

    /// Has the next numbers come from memory.
    fn read(&mut self, [high, low]: [Place; 2], count: u16) {
        self.method(draw::MACRO_READS_FROM);
        self.send(&[high, low]);
        self.method(draw::MACRO_READS);
        self.send(&[Number(count)]);
        let (mut own, _) = Self::arithmetic(Operation::WaitForReads, Zero, Number(0x1000), Zero);
        own[3] = OTHER_NUMBER;
        self.all.push(Instruction {
            arithmetic: [own, NO_RESULT],
            numbers: [0x1000, 1],
            ..Instruction::NOTHING
        });
    }

    /// Writes a word to memory.
    fn write(&mut self, [high, low]: [Place; 2], value: Place) {
        const ONE_WORD: u32 = 1 << 28;
        self.method(draw::REPORT);
        self.send(&[high, low, value]);
        self.send_wide(ONE_WORD);
    }

    fn words(mut self) -> Vec<u32> {
        self.all.push(Instruction {
            ends_after_next: true,
            ..Instruction::NOTHING
        });
        self.all.push(Instruction::NOTHING);
        self.all.iter().flat_map(Instruction::words).collect()
    }
}

/// The operand that is the number of the other arithmetic.
const OTHER_NUMBER: u32 = 26;

/// What a list gives the programs for draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Draws {
    pub arguments: u64,
    /// Where how many draws there are is, or zero.
    pub count_at: u64,
    pub most: u32,
    pub stride: u32,
    /// Where in the constants the first vertex, the first instance and the number of the draw
    /// go.
    pub places: [u32; 3],
}

impl Draws {
    pub(super) fn values(&self) -> [u32; 9] {
        let [low, high] = halves(self.arguments);
        let [count_low, count_high] = halves(self.count_at);
        let [vertex, instance, draw] = self.places;
        [
            high,
            low,
            count_high,
            count_low,
            self.most,
            self.stride,
            vertex,
            instance,
            draw,
        ]
    }
}

/// How the engine starts a draw: with its first instance, and goes on to the others itself.
pub(super) const EVERY_INSTANCE: u32 = 1 << 9;

fn draws(has_indices: bool) -> Vec<u32> {
    const FROM: [Place; 2] = [Register(0), Register(1)];
    const COUNT_AT: [Place; 2] = [Register(2), Register(3)];
    const MOST: Place = Register(4);
    const STRIDE: Place = Register(5);
    const PLACES: [Place; 3] = [Register(6), Register(7), Register(8)];
    const DRAW: Place = Register(9);
    const COUNT: Place = Register(10);
    const INSTANCES: Place = Register(11);
    const FIRST: Place = Register(12);
    const BASE: Place = Register(13);
    const FIRST_INSTANCE: Place = Register(14);
    let mut own = Program::default();
    own.load(&FROM);
    own.load(&COUNT_AT);
    own.load(&[MOST, STRIDE]);
    own.load(&PLACES);
    own.compute(COUNT, Operation::Or, COUNT_AT[0], COUNT_AT[1]);
    let is_known = own.skip(Operation::UnlessEqual, COUNT, Zero, true);
    own.read(COUNT_AT, 1);
    own.load(&[COUNT]);
    let is_more = own.skip(Operation::UnlessLess, COUNT, MOST, false);
    own.compute(MOST, Operation::Add, COUNT, Zero);
    own.land(is_more);
    own.land(is_known);
    own.compute(DRAW, Operation::Add, Zero, Zero);
    let start = own.all.len();
    let is_over = own.skip(Operation::UnlessLessOrEqual, MOST, DRAW, true);
    let base = if has_indices { BASE } else { Zero };
    let first_vertex = if has_indices { BASE } else { FIRST };
    match has_indices {
        true => {
            own.read(FROM, 5);
            own.load(&[COUNT, INSTANCES, FIRST, BASE, FIRST_INSTANCE]);
        }
        false => {
            own.read(FROM, 4);
            own.load(&[COUNT, INSTANCES, FIRST, FIRST_INSTANCE]);
        }
    }
    own.method(draw::BASES);
    own.send(&[base, FIRST_INSTANCE]);
    own.method(draw::VERTEX_NUMBER_BASE);
    own.send(&[base]);
    for (place, value) in PLACES.into_iter().zip([first_vertex, FIRST_INSTANCE, DRAW]) {
        own.method(draw::CONSTANT_PLACE);
        own.send(&[place, value]);
    }
    own.method(draw::DRAW_CONTROL);
    own.send(&[Number(EVERY_INSTANCE as u16), INSTANCES]);
    if !has_indices {
        own.method(draw::DRAW_VERTICES);
    }
    own.send(&[FIRST, COUNT]);
    own.compute(DRAW, Operation::Add, DRAW, Number(1));
    let [high, low] = FROM;
    let sum = [Operation::Add, Operation::AddCarried];
    own.compute_wide([low, high], sum, [low, high], [STRIDE, Zero]);
    own.go_back_to(start);
    own.land(is_over);
    own.words()
}

/// Takes one number of 64 bits from another, both in memory, and writes what is left, or only
/// whether something is.
fn difference() -> Vec<u32> {
    const START: [Place; 2] = [Register(0), Register(1)];
    const END: [Place; 2] = [Register(2), Register(3)];
    const TO: [Place; 2] = [Register(4), Register(5)];
    const IS_TRUTH: Place = Register(6);
    const FIRST: [Place; 2] = [Register(7), Register(8)];
    const LAST: [Place; 2] = [Register(9), Register(10)];
    let mut own = Program::default();
    own.load(&START);
    own.load(&END);
    own.load(&TO);
    own.load(&[IS_TRUTH]);
    own.read(START, 2);
    own.load(&FIRST);
    own.read(END, 2);
    own.load(&LAST);
    let minus = [Operation::Subtract, Operation::SubtractBorrowed];
    own.compute_wide(LAST, minus, LAST, FIRST);
    let is_number = own.skip(Operation::UnlessEqual, IS_TRUTH, Zero, true);
    let [low, high] = LAST;
    own.compute(low, Operation::Or, low, high);
    own.compute(high, Operation::Add, Zero, Zero);
    let is_nothing = own.skip(Operation::UnlessEqual, low, Zero, true);
    own.compute(low, Operation::Add, Number(1), Zero);
    own.land(is_nothing);
    own.land(is_number);
    own.write(TO, low);
    let [to_high, to_low] = TO;
    own.compute(to_low, Operation::Add, to_low, Number(4));
    own.write([to_high, to_low], high);
    own.words()
}

const SUM: [Place; 2] = [Register(20), Register(21)];

fn load_dispatched(own: &mut Program) {
    for (to, from) in SUM.into_iter().zip([DISPATCHED_LOW, DISPATCHED_HIGH]) {
        let from = Number((from >> 2) as u16);
        own.compute(to, Operation::ReadState, from, Zero);
    }
}

fn add_dispatched(own: &mut Program, more: [Place; 2]) {
    load_dispatched(own);
    let sum = [Operation::Add, Operation::AddCarried];
    own.compute_wide(SUM, sum, SUM, more);
    own.method(DISPATCHED_LOW);
    own.send(&SUM);
}

fn add_known() -> Vec<u32> {
    const MORE: [Place; 2] = [Register(0), Register(1)];
    let mut own = Program::default();
    own.load(&MORE);
    add_dispatched(&mut own, MORE);
    own.words()
}

/// The groups along each axis are in memory; the list says how many invocations each has.
fn add_from_memory() -> Vec<u32> {
    const FROM: [Place; 2] = [Register(0), Register(1)];
    const EACH: Place = Register(2);
    const GROUPS: [Place; 3] = [Register(3), Register(4), Register(5)];
    const PRODUCT: [Place; 2] = [Register(6), Register(7)];
    const REST: Place = Register(8);
    const WHOLE: [Operation; 2] = [Operation::Multiply, Operation::MultiplyHigh];
    let mut own = Program::default();
    own.load(&FROM);
    own.load(&[EACH]);
    own.read(FROM, 3);
    own.load(&GROUPS);
    let [across, down, deep] = GROUPS;
    own.compute(EACH, Operation::Multiply, EACH, across);
    own.compute_wide(PRODUCT, WHOLE, [EACH, Zero], [down, Zero]);
    let [low, high] = PRODUCT;
    own.compute(REST, Operation::Multiply, high, deep);
    own.compute_wide(PRODUCT, WHOLE, [low, Zero], [deep, Zero]);
    own.compute(high, Operation::Add, high, REST);
    add_dispatched(&mut own, PRODUCT);
    own.words()
}

fn write_dispatched() -> Vec<u32> {
    const TO: [Place; 2] = [Register(0), Register(1)];
    let mut own = Program::default();
    own.load(&TO);
    load_dispatched(&mut own);
    let [low, high] = SUM;
    own.write(TO, low);
    let [to_high, to_low] = TO;
    own.compute(to_low, Operation::Add, to_low, Number(4));
    own.write([to_high, to_low], high);
    own.words()
}

/// Puts all programs into the unit.
pub(super) fn load_all(words: &mut Words) {
    let all = [
        draws(false),
        draws(true),
        difference(),
        add_known(),
        add_from_memory(),
        write_dispatched(),
    ];
    let mut at = 0;
    for (number, program) in (0..).zip(all) {
        words.run(Engine::Drawing, draw::MACRO_STARTS, &[number, at]);
        let mut values = alloc::vec![at];
        values.extend_from_slice(&program);
        words.feed(Engine::Drawing, draw::MACRO_CODE, &values);
        at += program.len() as u32;
    }
}

/// Has the programs find what was written before.
pub(super) fn see_memory(words: &mut Words) {
    words.one(Engine::Drawing, channel::REFERENCE, 0);
    words.one(Engine::Drawing, draw::MACRO_READS_WAIT, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};

    /// The unit, by the rules that the programs above count on.
    #[derive(Default)]
    struct Unit {
        registers: [u32; 24],
        given: VecDeque<u32>,
        read: VecDeque<u32>,
        memory: HashMap<u64, u32>,
        state: HashMap<u32, u32>,
        /// Every method with its value.
        sent: Vec<(u32, u32)>,
        method: u32,
    }

    impl Unit {
        fn send(&mut self, value: u32) {
            let method = self.method;
            self.sent.push((method, value));
            self.state.insert(method, value);
            self.method += 4;
            let at = |method: u32| u64::from(self.state.get(&method).copied().unwrap_or(0));
            if method == draw::MACRO_READS {
                let from = at(draw::MACRO_READS_FROM) << 32 | at(draw::MACRO_READS_FROM + 4);
                let words = (0..u64::from(value)).map(|word| self.memory[&(from + word * 4)]);
                self.read.extend(words);
            }
            if method == draw::REPORT + 12 {
                let to = at(draw::REPORT) << 32 | at(draw::REPORT + 4);
                self.memory.insert(to, at(draw::REPORT + 8) as u32);
            }
        }

        fn run(&mut self, code: &[u32], values: &[u32]) {
            self.given = values.iter().copied().collect();
            let mut at = 0;
            let mut ends = false;
            for _ in 0..10_000 {
                let own = &code[at * 3..at * 3 + 3];
                let all = u128::from(own[0]) << 64 | u128::from(own[1]) << 32 | u128::from(own[2]);
                let field = |at: u32, bits: u32| (all >> at) as u32 & ((1 << bits) - 1);
                let numbers = [field(30, 16), field(66, 16)];
                let is_last = ends;
                ends = field(0, 1) != 0;
                let mut next = at + 1;
                let mut carried = 0u64;
                let mut results = [0; 2];
                for (place, start) in [10, 46].into_iter().enumerate() {
                    let [operation, to, first, second] =
                        [0, 5, 10, 15].map(|at| field(start + at, 5));
                    let mut take = |code: u32| match code {
                        0..24 => self.registers[code as usize],
                        24 => 0,
                        25 => numbers[place] as u16 as i16 as i32 as u32,
                        26 => numbers[1 - place],
                        28 => match self.read.pop_front() {
                            Some(word) => word,
                            None => self.given.pop_front().unwrap(),
                        },
                        _ => panic!("operand {code}"),
                    };
                    let (a, b) = (take(first), take(second));
                    let [wide_a, wide_b] = [a, b].map(u64::from);
                    let result = match operation {
                        0 => wide_a + wide_b,
                        1 => wide_a + wide_b + (carried >> 32 & 1),
                        2 => wide_a.wrapping_sub(wide_b),
                        3 => wide_a.wrapping_sub(wide_b).wrapping_sub(carried >> 32 & 1),
                        6 => wide_a * wide_b,
                        5 => carried >> 32,
                        7 => 0,
                        14 => wide_a | wide_b,
                        22 => u64::from(self.state.get(&(a * 4)).copied().unwrap_or(0)),
                        26 | 28 | 29 => {
                            let holds = match operation {
                                26 => a < b,
                                28 => a <= b,
                                _ => a == b,
                            };
                            if holds == (numbers[0] >> 15 != 0) {
                                let distance = ((numbers[0] << 19) as i32) >> 19;
                                next = (at as i32 + distance) as usize;
                            }
                            0
                        }
                        _ => panic!("operation {operation}"),
                    };
                    carried = result;
                    results[place] = result as u32;
                    if to < 24 {
                        self.registers[to as usize] = result as u32;
                    }
                }
                match field(82, 3) {
                    out::NOTHING => {}
                    out::NUMBER => self.method = (numbers[0] & 0xFFF) << 2,
                    own => panic!("a method from {own}"),
                }
                match field(85, 4) {
                    out::NOTHING => {}
                    out::RESULT => self.send(results[0]),
                    out::NUMBER => self.send(numbers[0]),
                    out::WIDE_NUMBER => self.send(numbers[0] << 16 | numbers[1]),
                    own => panic!("a value from {own}"),
                }
                if is_last {
                    assert!(self.given.is_empty() && self.read.is_empty());
                    return;
                }
                at = next;
            }
            panic!("a program without an end");
        }

        fn write(&mut self, at: u64, words: &[u32]) {
            for (place, &word) in (0..).zip(words) {
                self.memory.insert(at + place * 4, word);
            }
        }

        fn values(&self, method: u32) -> Vec<u32> {
            let own = self.sent.iter().filter(|(at, _)| *at == method);
            own.map(|(_, value)| *value).collect()
        }
    }

    const ARGUMENTS: u64 = 0x7_FFFF_FFF0;

    fn some_draws(count_at: u64, most: u32) -> Draws {
        Draws {
            arguments: ARGUMENTS,
            count_at,
            most,
            stride: 20,
            places: [256, 260, 264],
        }
    }

    #[test]
    fn draws_come_from_memory_as_many_as_it_says() {
        let mut unit = Unit::default();
        for draw in 0..3 {
            let own = [3 + draw, 2, 10 * draw, 100 + draw];
            unit.write(ARGUMENTS + u64::from(draw) * 20, &own);
        }
        unit.write(0x9000, &[2]);
        unit.run(&draws(false), &some_draws(0x9000, 3).values());
        assert_eq!(unit.values(draw::DRAW_VERTICES), [0, 10]);
        assert_eq!(unit.values(draw::DRAW_VERTICES + 4), [3, 4]);
        assert_eq!(unit.values(draw::DRAW_CONTROL + 4), [2, 2]);
        assert_eq!(unit.values(draw::BASES + 4), [100, 101]);
        let constants = unit.values(draw::CONSTANT);
        assert_eq!(constants, [0, 100, 0, 10, 101, 1]);
        unit.sent.clear();
        unit.run(&draws(false), &some_draws(0, 3).values());
        assert_eq!(unit.values(draw::DRAW_VERTICES + 4), [3, 4, 5]);
        unit.sent.clear();
        unit.write(0x9000, &[7]);
        unit.run(&draws(false), &some_draws(0x9000, 1).values());
        assert_eq!(unit.values(draw::DRAW_VERTICES + 4), [3]);
        unit.sent.clear();
        unit.write(0x9000, &[0]);
        unit.run(&draws(false), &some_draws(0x9000, 3).values());
        assert!(unit.values(draw::DRAW_CONTROL).is_empty());
    }

    #[test]
    fn indexed_draws_have_a_base() {
        let mut unit = Unit::default();
        unit.write(ARGUMENTS, &[36, 1, 6, u32::MAX, 5]);
        unit.run(&draws(true), &some_draws(0, 1).values());
        assert_eq!(unit.values(draw::DRAW_INDICES), [6]);
        assert_eq!(unit.values(draw::DRAW_INDICES + 4), [36]);
        assert_eq!(unit.values(draw::BASES), [u32::MAX]);
        assert_eq!(unit.values(draw::VERTEX_NUMBER_BASE), [u32::MAX]);
        assert_eq!(unit.values(draw::CONSTANT), [u32::MAX, 5, 0]);
        assert_eq!(unit.values(draw::CONSTANT_PLACE), [256, 260, 264]);
    }

    #[test]
    fn differences_borrow_and_can_be_truths() {
        let mut unit = Unit::default();
        unit.write(0x1000, &[0xFFFF_FFFF, 1]);
        unit.write(0x1010, &[5, 4]);
        let code = difference();
        unit.run(&code, &[0, 0x1000, 0, 0x1010, 0, 0x2000, 0]);
        assert_eq!([unit.memory[&0x2000], unit.memory[&0x2004]], [6, 2]);
        unit.run(&code, &[0, 0x1000, 0, 0x1010, 0, 0x2000, 1]);
        assert_eq!([unit.memory[&0x2000], unit.memory[&0x2004]], [1, 0]);
        unit.run(&code, &[0, 0x1000, 0, 0x1000, 0, 0x2000, 1]);
        assert_eq!([unit.memory[&0x2000], unit.memory[&0x2004]], [0, 0]);
    }

    #[test]
    fn invocations_are_added_up() {
        let mut unit = Unit::default();
        unit.run(&add_known(), &[u32::MAX, 0]);
        unit.write(0x3000, &[1000, 2000, 3000]);
        unit.run(&add_from_memory(), &[0, 0x3000, 1024]);
        unit.run(&write_dispatched(), &[0, 0x4000]);
        let sum = u64::from(u32::MAX) + 1000 * 2000 * 3000 * 1024;
        assert_eq!([unit.memory[&0x4000], unit.memory[&0x4004]], halves(sum));
    }

    #[test]
    fn all_programs_fit() {
        let mut words = Words::default();
        load_all(&mut words);
        assert!(words.list.len() < 3 * 512);
    }
}
