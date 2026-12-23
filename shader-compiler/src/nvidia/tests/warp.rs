//! Runs a program's instructions for the lanes of one warp, each with its own place in the
//! program, and watches that nothing is read before the waits say it is there.

use super::super::instruction::{
    Atom, Atomic, Condition, From, Function, Meeting, Memory, NvidiaInstruction, Opcode, Operand,
    Partner, Reduction, Rounding, SCALAR, SHARED_TRUTH, Size, TRUTH, Truth, VECTOR, Vote,
};
use super::super::prepare::system;
use crate::fold::{double_to_half, half_to_double};
use crate::ir::Width;
use crate::machine::{Program, Register, Step};

pub(super) const LANES: usize = 32;
const UNITS: usize = 384;
const MOST_STEPS: usize = 4_000_000;
/// What small numbers have above their own bits.
const STRAY: u32 = 0xA5A5_0000;

/// Where a lane is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    Runs(usize, usize),
    /// At a meeting point, and where that is.
    Waits(u8, usize, usize),
    Ended,
}

/// What a lane has under way.
struct Watch {
    now: u64,
    ready: [u64; UNITS],
    /// The counters that say when each unit is written, and when it is read, a bit each.
    written_by: [u8; UNITS],
    read_by: [u8; UNITS],
}

impl Watch {
    const fn new() -> Self {
        Self {
            now: 0,
            ready: [0; UNITS],
            written_by: [0; UNITS],
            read_by: [0; UNITS],
        }
    }
}

pub(super) struct Warp<'a> {
    /// Global memory, whose addresses all have `high` above them.
    pub memory: &'a mut [u8],
    pub high: u32,
    /// Constant buffer 0.
    pub constants: Vec<u8>,
    scratch: Vec<Vec<u8>>,
    shared: Vec<u8>,
    vectors: Vec<[u32; LANES]>,
    scalars: [u32; 64],
    truths: [[bool; LANES]; 8],
    shared_truths: [bool; 8],
    meetings: [u32; 16],
    lanes: [Lane; LANES],
    watches: Vec<Watch>,
}

/// What an instruction gives one lane.
#[derive(Default)]
struct Given {
    words: Vec<u32>,
    truths: [bool; 2],
}

impl Given {
    fn word(word: u32) -> Self {
        Self::words(vec![word])
    }

    fn words(words: Vec<u32>) -> Self {
        Self {
            words,
            truths: [false; 2],
        }
    }

    fn wide(number: u64) -> Self {
        Self::words(vec![number as u32, (number >> 32) as u32])
    }

    fn truth(truth: bool) -> Self {
        Self {
            words: Vec::new(),
            truths: [truth, false],
        }
    }
}

fn units_of(register: Register) -> std::ops::Range<usize> {
    let start = match register.file {
        VECTOR => 0,
        SCALAR => 256,
        TRUTH => 320,
        SHARED_TRUTH => 328,
        other => panic!("no file {other}"),
    };
    let first = start + usize::from(register.at());
    first..first + usize::from(register.size)
}

fn by_table(table: u8, a: u32, b: u32, c: u32) -> u32 {
    (0..8)
        .filter(|row| table >> row & 1 != 0)
        .fold(0, |bits, row: u32| {
            let is = |word: u32, at: u32| if row >> at & 1 != 0 { word } else { !word };
            bits | is(a, 2) & is(b, 1) & is(c, 0)
        })
}

fn holds<T: PartialOrd>(condition: Condition, a: &T, b: &T) -> bool {
    match condition {
        Condition::Less => a < b,
        Condition::Equal => a == b,
        Condition::LessEqual => a <= b,
        Condition::Greater => a > b,
        Condition::GreaterEqual => a >= b,
        Condition::NotEqual => a < b || a > b,
        Condition::NotEqualOrUnordered => a != b,
        Condition::Unordered => a.partial_cmp(b).is_none(),
    }
}

fn met(meeting: Meeting, holds: bool, before: bool) -> bool {
    match meeting {
        Meeting::And => holds && before,
        Meeting::Or => holds || before,
    }
}

fn flushed(number: f64, is_flushed: bool) -> f64 {
    let is_small = number != 0.0 && number.abs() < f64::from(f32::MIN_POSITIVE);
    match is_flushed && is_small {
        true => 0.0f64.copysign(number),
        false => number,
    }
}

fn rounded(number: f64, rounding: Rounding) -> f64 {
    match rounding {
        Rounding::Nearest => number.round_ties_even(),
        Rounding::Down => number.floor(),
        Rounding::Up => number.ceil(),
        Rounding::ToZero => number.trunc(),
    }
}

/// The smaller or greater of two numbers, and the number where one isn't.
fn extreme(a: f64, b: f64, is_least: bool) -> f64 {
    match (a.is_nan(), b.is_nan(), is_least) {
        (true, ..) => b,
        (_, true, _) => a,
        (_, _, true) => a.min(b),
        _ => a.max(b),
    }
}

/// A float of `width` as the words of a register, its small numbers with stray bits above.
fn float_words(number: f64, width: Width) -> Vec<u32> {
    match width {
        Width::W64 => {
            let bits = number.to_bits();
            vec![bits as u32, (bits >> 32) as u32]
        }
        Width::W16 => vec![u32::from(double_to_half(number)) | STRAY],
        _ => vec![(number as f32).to_bits()],
    }
}

fn function_of(function: Function, x: f32) -> f32 {
    let turn = std::f32::consts::TAU;
    match function {
        Function::Cosine => (x * turn).cos(),
        Function::Sine => (x * turn).sin(),
        Function::Exponential => x.exp2(),
        Function::Logarithm => x.log2(),
        Function::Reciprocal => x.recip(),
        Function::InverseSquareRoot => x.sqrt().recip(),
        Function::SquareRoot => x.sqrt(),
    }
}

fn changed(atomic: Atomic, atom: Atom, old: u64, data: u64) -> u64 {
    let is_wide = atom.words() == 2;
    let signed = |number: u64| match is_wide {
        true => number as i64,
        false => i64::from(number as u32 as i32),
    };
    let is_signed = matches!(atom, Atom::Signed | Atom::WideSigned);
    let order = match is_signed {
        true => signed(old).cmp(&signed(data)),
        false => old.cmp(&data),
    };
    match (atomic, atom) {
        (Atomic::Add, Atom::Float) => {
            let sum = f32::from_bits(old as u32) + f32::from_bits(data as u32);
            sum.to_bits().into()
        }
        (Atomic::Add, Atom::WideFloat) => (f64::from_bits(old) + f64::from_bits(data)).to_bits(),
        (Atomic::Add, _) => old.wrapping_add(data),
        (Atomic::Least, _) => {
            if order.is_le() {
                old
            } else {
                data
            }
        }
        (Atomic::Most, _) => {
            if order.is_ge() {
                old
            } else {
                data
            }
        }
        (Atomic::And, _) => old & data,
        (Atomic::Or, _) => old | data,
        (Atomic::Xor, _) => old ^ data,
        (Atomic::Exchange, _) => data,
    }
}

const fn bytes_of(size: Size) -> usize {
    match size {
        Size::Byte => 1,
        Size::Half => 2,
        _ => size.words() as usize * 4,
    }
}

impl<'a> Warp<'a> {
    pub(super) fn new(
        memory: &'a mut [u8],
        high: u32,
        constants: Vec<u8>,
        scratch_bytes: u32,
        shared_bytes: u32,
    ) -> Self {
        Self {
            memory,
            high,
            constants,
            scratch: vec![vec![0; scratch_bytes as usize]; LANES],
            shared: vec![0; shared_bytes as usize],
            vectors: vec![[0xDEAD_BEEF; LANES]; 256],
            scalars: [0xDEAD_BEEF; 64],
            truths: [[false; LANES]; 8],
            shared_truths: [false; 8],
            meetings: [0; 16],
            lanes: [Lane::Runs(0, 0); LANES],
            watches: (0..LANES).map(|_| Watch::new()).collect(),
        }
    }

    /// Runs the program until every lane has ended.
    pub(super) fn run(&mut self, program: &Program<NvidiaInstruction>) {
        for _ in 0..MOST_STEPS {
            for lane in &mut self.lanes {
                if let Lane::Runs(block, step) = lane {
                    while *step == program.blocks[*block].steps.len() {
                        (*block, *step) = (*block + 1, 0);
                    }
                }
            }
            let next = self.lanes.iter().filter_map(|lane| match *lane {
                Lane::Runs(block, step) => Some((block, step)),
                _ => None,
            });
            let Some((block, step)) = next.min() else {
                let has_ended = self.lanes.iter().all(|lane| *lane == Lane::Ended);
                assert!(has_ended, "lanes wait for each other for ever");
                return;
            };
            let group: Vec<usize> = (0..LANES)
                .filter(|&lane| self.lanes[lane] == Lane::Runs(block, step))
                .collect();
            let Step::Own(own) = &program.blocks[block].steps[step] else {
                panic!("moves are left");
            };
            self.step(own, &group, (block, step));
            self.release();
        }
        panic!("the program does not end");
    }

    /// Lets the lanes go on that all wait at one meeting point.
    fn release(&mut self) {
        for number in 0..self.meetings.len() {
            let named = self.meetings[number];
            let all: Vec<usize> = (0..LANES).filter(|lane| named >> lane & 1 != 0).collect();
            let is_there = |lane: &usize| match self.lanes[*lane] {
                Lane::Waits(at, ..) => usize::from(at) == number,
                _ => false,
            };
            if all.is_empty() || !all.iter().all(is_there) {
                continue;
            }
            for lane in all {
                if let Lane::Waits(_, block, step) = self.lanes[lane] {
                    self.lanes[lane] = Lane::Runs(block, step + 1);
                }
            }
            self.meetings[number] = 0;
        }
    }

    fn is(&self, truth: Truth, lane: usize) -> bool {
        let is = truth
            .register
            .is_none_or(|register| match (register.file, register.at()) {
                (TRUTH, at) => self.truths[usize::from(at)][lane],
                (_, at) => self.shared_truths[usize::from(at)],
            });
        is != truth.is_inverted
    }

    fn step(&mut self, own: &NvidiaInstruction, group: &[usize], (block, at): (usize, usize)) {
        let active: Vec<usize> = group
            .iter()
            .copied()
            .filter(|&lane| self.is(own.guard, lane))
            .collect();
        self.watch(own, group);
        let bits = |lanes: &[usize]| lanes.iter().fold(0u32, |bits, lane| bits | 1 << lane);
        for &lane in group {
            self.lanes[lane] = Lane::Runs(block, at + 1);
        }
        match own.opcode {
            Opcode::Jump => {
                let goal = own.goal.expect("a jump goes somewhere") as usize;
                for lane in active {
                    self.lanes[lane] = Lane::Runs(goal, 0);
                }
            }
            Opcode::Open(number) => self.meetings[usize::from(number)] = bits(&active),
            Opcode::Meet(number) => {
                for lane in active {
                    if self.meetings[usize::from(number)] >> lane & 1 != 0 {
                        self.lanes[lane] = Lane::Waits(number, block, at);
                    }
                }
            }
            Opcode::Leave(number) => self.meetings[usize::from(number)] &= !bits(&active),
            Opcode::End => {
                for &lane in &active {
                    self.lanes[lane] = Lane::Ended;
                }
                for meeting in &mut self.meetings {
                    *meeting &= !bits(&active);
                }
            }
            _ => self.compute(own, &active),
        }
    }

    /// Fails where an instruction reads or writes what is still under way, and notes what it
    /// starts itself.
    fn watch(&mut self, own: &NvidiaInstruction, group: &[usize]) {
        const FEWEST_CYCLES: u64 = 5;
        let guard = own.guard.register;
        let operands = own.operands.iter().filter_map(|operand| operand.register());
        let conditions = own.conditions.iter().filter_map(|truth| truth.register);
        let read: Vec<usize> = guard
            .into_iter()
            .chain(operands)
            .chain(conditions)
            .flat_map(units_of)
            .collect();
        let written = own.results.iter().chain(&own.truths).flatten();
        let written: Vec<usize> = written.copied().flat_map(units_of).collect();
        for &lane in group {
            let watch = &mut self.watches[lane];
            for unit in 0..UNITS {
                watch.written_by[unit] &= !own.waits.needs;
                watch.read_by[unit] &= !own.waits.needs;
            }
            for &unit in &read {
                assert_eq!(watch.written_by[unit], 0, "{own:?} reads unit {unit}");
                assert!(watch.ready[unit] <= watch.now, "{own:?} reads {unit} early");
            }
            for &unit in &written {
                let under_way = watch.written_by[unit] | watch.read_by[unit];
                assert_eq!(under_way, 0, "{own:?} writes unit {unit}");
            }
            for &unit in &written {
                match own.waits.on_written {
                    Some(counter) => watch.written_by[unit] |= 1 << counter,
                    None => watch.ready[unit] = watch.now + FEWEST_CYCLES,
                }
            }
            if let Some(counter) = own.waits.on_read {
                for &unit in &read {
                    watch.read_by[unit] |= 1 << counter;
                }
            }
            watch.now += u64::from(own.waits.delay);
        }
    }

    fn word(&self, operand: Operand, lane: usize, word: usize) -> u32 {
        match operand.from {
            From::Zero => 0,
            From::Bits(bits) => bits,
            From::Constant(byte) => {
                let at = usize::from(byte) + word * 4;
                u32::from_le_bytes(self.constants[at..at + 4].try_into().unwrap())
            }
            From::Register(register) => {
                let at = usize::from(register.at()) + word;
                match register.file {
                    SCALAR => self.scalars[at],
                    _ => self.vectors[at][lane],
                }
            }
        }
    }

    fn wide(&self, operand: Operand, lane: usize) -> u64 {
        match operand.from {
            From::Bits(high) => u64::from(high) << 32,
            _ => {
                let [low, high] = [0, 1].map(|word| u64::from(self.word(operand, lane, word)));
                high << 32 | low
            }
        }
    }

    fn float(&self, operand: Operand, lane: usize, width: Width) -> f64 {
        let mut number = match width {
            Width::W64 => f64::from_bits(self.wide(operand, lane)),
            Width::W16 => half_to_double(self.word(operand, lane, 0) as u16),
            _ => f64::from(f32::from_bits(self.word(operand, lane, 0))),
        };
        if operand.is_absolute {
            number = number.abs();
        }
        if operand.is_negated { -number } else { number }
    }

    /// Runs what gives results or changes memory for the lanes it runs for.
    fn compute(&mut self, own: &NvidiaInstruction, active: &[usize]) {
        let is_shared = own.is_shared();
        if is_shared {
            let running = self.lanes.iter().filter(|lane| **lane != Lane::Ended);
            assert_eq!(active.len(), running.count(), "{own:?} runs for some lanes");
        }
        if self.touch_memory(own, active) {
            return;
        }
        let given: Vec<Given> = active
            .iter()
            .map(|&lane| self.given(own, lane, active))
            .collect();
        for (&lane, given) in active.iter().zip(&given) {
            self.take(own, lane, given);
        }
        if is_shared && let Some(first) = given.first() {
            for other in &given {
                assert_eq!(first.words, other.words, "{own:?} differs by lane");
                assert_eq!(first.truths, other.truths, "{own:?} differs by lane");
            }
        }
    }

    /// Puts what an instruction gives in its registers.
    fn take(&mut self, own: &NvidiaInstruction, lane: usize, given: &Given) {
        if let Some(register) = own.results[0] {
            let at = usize::from(register.at());
            assert!(given.words.len() <= register.size.into(), "{own:?}");
            for (at, &word) in (at..).zip(&given.words) {
                match register.file {
                    SCALAR => self.scalars[at] = word,
                    _ => self.vectors[at][lane] = word,
                }
            }
        }
        for (register, truth) in own.truths.iter().zip(given.truths) {
            if let Some(register) = register {
                let at = usize::from(register.at());
                match register.file {
                    SHARED_TRUTH => self.shared_truths[at] = truth,
                    _ => self.truths[at][lane] = truth,
                }
            }
        }
    }

    fn given(&self, own: &NvidiaInstruction, lane: usize, active: &[usize]) -> Given {
        let word = |index: usize| self.word(own.operands[index], lane, 0);
        let condition = |index: usize, otherwise: bool| {
            let given = own.conditions.get(index);
            given.map_or(otherwise, |&truth| self.is(truth, lane))
        };
        let holding = || {
            let truth = own.conditions[0];
            active.iter().filter(move |&&lane| self.is(truth, lane))
        };
        match own.opcode {
            Opcode::Add3 { has_carry } => {
                let mut sum = u64::from(has_carry && condition(0, false));
                for operand in &own.operands {
                    let word = self.word(*operand, lane, 0);
                    sum += match (operand.is_negated, has_carry) {
                        (true, true) => u64::from(!word),
                        (true, false) => u64::from(!word) + 1,
                        _ => u64::from(word),
                    };
                }
                Given {
                    words: vec![sum as u32],
                    truths: [sum >> 32 != 0, false],
                }
            }
            Opcode::MultiplyAdd => {
                assert!(own.operands.iter().all(|operand| operand.is_plain()));
                Given::word(word(0).wrapping_mul(word(1)).wrapping_add(word(2)))
            }
            Opcode::MultiplyAddWide { is_signed } => {
                let product = match is_signed {
                    true => i64::from(word(0) as i32) * i64::from(word(1) as i32),
                    false => (u64::from(word(0)) * u64::from(word(1))) as i64,
                };
                Given::wide((product as u64).wrapping_add(self.wide(own.operands[2], lane)))
            }
            Opcode::Extreme { is_signed } => {
                let [a, b] = [word(0), word(1)];
                let is_less = if is_signed {
                    (a as i32) < b as i32
                } else {
                    a < b
                };
                Given::word(if is_less == condition(0, true) { a } else { b })
            }
            Opcode::Compare {
                condition: asked,
                meeting,
                is_signed,
                has_lower,
            } => {
                let [a, b] = [word(0), word(1)];
                let is_so = match is_signed {
                    _ if has_lower && a == b => condition(1, true),
                    true => holds(asked, &(a as i32), &(b as i32)),
                    false => holds(asked, &a, &b),
                };
                Given::truth(met(meeting, is_so, condition(0, true)))
            }
            Opcode::Logic(table) => {
                assert!(own.operands.iter().all(|operand| operand.is_plain()));
                Given::word(by_table(table, word(0), word(1), word(2)))
            }
            Opcode::CountBits => Given::word(word(0).count_ones()),
            Opcode::ReverseBits => Given::word(word(0).reverse_bits()),
            Opcode::FindHighest {
                is_signed,
                gives_distance,
            } => {
                let word = match word(0) {
                    word if is_signed && word >> 31 != 0 => !word,
                    word => word,
                };
                Given::word(match word.checked_ilog2() {
                    None => u32::MAX,
                    Some(at) if gives_distance => 31 - at,
                    Some(at) => at,
                })
            }
            Opcode::Shift(shift) => {
                let [low, by, high] = [word(0), word(1), word(2)];
                let whole = u64::from(high) << 32 | u64::from(low);
                let moved = match (shift.is_wide, shift.is_right, shift.is_signed) {
                    (true, false, _) => whole << (by % 64),
                    (true, true, false) => whole >> (by % 64),
                    (true, true, true) => (whole as i64 >> (by % 64)) as u64,
                    (false, false, _) => u64::from(low << (by % 32)),
                    (false, true, false) => u64::from(high >> (by % 32)) << 32,
                    (false, true, true) => u64::from((high as i32 >> (by % 32)) as u32) << 32,
                };
                Given::word(if shift.gives_high {
                    (moved >> 32) as u32
                } else {
                    moved as u32
                })
            }
            Opcode::FieldMask => {
                let ones = 1u32.checked_shl(word(1)).map_or(u32::MAX, |bit| bit - 1);
                Given::word(ones.checked_shl(word(0)).unwrap_or(0))
            }
            Opcode::SignExtend => Given::word(match word(1) {
                0 => 0,
                count => {
                    let above = 32 - count.min(32);
                    ((word(0) << above) as i32 >> above) as u32
                }
            }),
            Opcode::Select => Given::word(if condition(0, true) { word(0) } else { word(1) }),
            Opcode::Move => Given::word(word(0)),
            Opcode::Truths(first, second) => {
                let bits = [0, 1, 2].map(|index| u32::from(condition(index, true)));
                let is = |table| by_table(table, bits[0], bits[1], bits[2]) & 1 != 0;
                Given {
                    words: Vec::new(),
                    truths: [is(first), is(second)],
                }
            }
            Opcode::ReadSystem(number) => Given::word(match number {
                system::LANE | system::LOCAL_ID => lane as u32,
                system::LANES_BEFORE => (1 << lane) - 1,
                _ => 0,
            }),
            Opcode::ReadClock => Given::wide(self.watches[lane].now),
            Opcode::ToShared => Given::word(word(0)),
            Opcode::Shuffle(partner) => {
                let among = word(2);
                let group = lane as u32 & among >> 8;
                let last = group | among & 0x1F & !(among >> 8);
                let other = match partner {
                    Partner::Named => group | word(1) & 0x1F & !(among >> 8),
                    Partner::Across => lane as u32 ^ word(1),
                };
                let is_within = other <= last;
                let from = if is_within { other as usize } else { lane };
                Given {
                    words: vec![self.word(own.operands[0], from, 0)],
                    truths: [is_within, false],
                }
            }
            Opcode::Vote(vote) => {
                let bits = holding().fold(0, |bits, lane| bits | 1u32 << lane);
                let is_so = match vote {
                    Vote::All => holding().count() == active.len(),
                    Vote::Any => bits != 0,
                };
                Given {
                    words: vec![bits],
                    truths: [is_so, false],
                }
            }
            Opcode::MatchAll { is_wide } => {
                let read = |lane: usize| match is_wide {
                    true => self.wide(own.operands[0], lane),
                    false => self.word(own.operands[0], lane, 0).into(),
                };
                Given::truth(active.iter().all(|&other| read(other) == read(lane)))
            }
            Opcode::ReduceShared {
                reduction,
                is_signed,
            } => {
                let words = active
                    .iter()
                    .map(|&lane| self.word(own.operands[0], lane, 0));
                let ordered = |word: u32| if is_signed { word ^ 1 << 31 } else { word };
                let total = match reduction {
                    Reduction::And => words.reduce(|a, b| a & b),
                    Reduction::Or => words.reduce(|a, b| a | b),
                    Reduction::Xor => words.reduce(|a, b| a ^ b),
                    Reduction::Sum => words.reduce(u32::wrapping_add),
                    Reduction::Least => words.map(ordered).min().map(ordered),
                    Reduction::Most => words.map(ordered).max().map(ordered),
                };
                Given::word(total.unwrap_or(0))
            }
            Opcode::Fence(_)
            | Opcode::WriteBack
            | Opcode::DropCached
            | Opcode::MeetWorkgroup
            | Opcode::Nothing => Given::default(),
            _ => self.given_float(own, lane, condition(0, true)),
        }
    }

    fn given_float(&self, own: &NvidiaInstruction, lane: usize, condition: bool) -> Given {
        let modes = own.modes;
        let all = |width: Width| -> Vec<f64> {
            let number = |operand: &Operand| {
                let is_flushed = modes.flushes && width == Width::W32;
                flushed(self.float(*operand, lane, width), is_flushed)
            };
            own.operands.iter().map(number).collect()
        };
        let float = |number: f64, width: Width| {
            let number = match modes.is_clamped {
                true if number.is_nan() => 0.0,
                true => number.clamp(0.0, 1.0),
                false => number,
            };
            let is_flushed = modes.flushes && width == Width::W32;
            Given::words(float_words(flushed(number, is_flushed), width))
        };
        match own.opcode {
            Opcode::FAdd | Opcode::HAdd | Opcode::DAdd => {
                let width = width_of(own.opcode);
                let numbers = all(width);
                float(numbers[0] + numbers[1], width)
            }
            Opcode::FMul | Opcode::HMul | Opcode::DMul => {
                let width = width_of(own.opcode);
                let numbers = all(width);
                float(numbers[0] * numbers[1], width)
            }
            Opcode::FMulZero => {
                let numbers = all(Width::W32);
                let is_zero = numbers.contains(&0.0);
                let product = if is_zero {
                    0.0
                } else {
                    numbers[0] * numbers[1]
                };
                float(product, Width::W32)
            }
            Opcode::FMultiplyAdd => {
                let [a, b, c] = [0, 1, 2].map(|index| all(Width::W32)[index] as f32);
                float(a.mul_add(b, c).into(), Width::W32)
            }
            Opcode::HMultiplyAdd | Opcode::DMultiplyAdd => {
                let width = width_of(own.opcode);
                let numbers = all(width);
                float(numbers[0].mul_add(numbers[1], numbers[2]), width)
            }
            Opcode::FExtreme | Opcode::HExtreme => {
                let width = width_of(own.opcode);
                let numbers = all(width);
                float(extreme(numbers[0], numbers[1], condition), width)
            }
            Opcode::FCompare(asked, meeting)
            | Opcode::HCompare(asked, meeting)
            | Opcode::DCompare(asked, meeting) => {
                let numbers = all(width_of(own.opcode));
                let is_so = holds(asked, &numbers[0], &numbers[1]);
                Given::truth(met(meeting, is_so, condition))
            }
            Opcode::FQuadDifference(is_vertical) => {
                let numbers = all(Width::W32);
                let is_second = lane >> u32::from(is_vertical) & 1 != 0;
                let change = numbers[0] - numbers[1];
                float(if is_second { -change } else { change }, Width::W32)
            }
            Opcode::Math(function) => {
                let number = all(Width::W32)[0] as f32;
                float(function_of(function, number).into(), Width::W32)
            }
            Opcode::Round(width) => float(rounded(all(width)[0], modes.rounding), width),
            Opcode::FloatToFloat { from, to } => float(all(from)[0], to),
            Opcode::FloatToWhole {
                from,
                to,
                is_signed,
            } => {
                let number = rounded(all(from)[0], modes.rounding);
                match (to, is_signed) {
                    (Width::W64, true) => Given::wide(number as i64 as u64),
                    (Width::W64, false) => Given::wide(number as u64),
                    (_, true) => Given::word(number as i32 as u32),
                    (_, false) => Given::word(number as u32),
                }
            }
            Opcode::WholeToFloat {
                from,
                to,
                is_signed,
            } => {
                let operand = own.operands[0];
                let word = self.word(operand, lane, 0);
                let number = match (from, to, is_signed) {
                    (Width::W64, Width::W32, true) => {
                        f64::from(self.wide(operand, lane) as i64 as f32)
                    }
                    (Width::W64, Width::W32, false) => f64::from(self.wide(operand, lane) as f32),
                    (Width::W64, _, true) => self.wide(operand, lane) as i64 as f64,
                    (Width::W64, _, false) => self.wide(operand, lane) as f64,
                    (_, _, true) => f64::from(word as i32),
                    (_, _, false) => f64::from(word),
                };
                float(number, to)
            }
            other => panic!("a compute shader has no {other:?}"),
        }
    }

    /// The byte an access starts at.
    fn place(&self, own: &NvidiaInstruction, memory: Memory, lane: usize, bytes: usize) -> usize {
        let address = own.operands[0];
        let place = match memory {
            Memory::Global => {
                let place = self
                    .wide(address, lane)
                    .wrapping_add_signed(own.offset.into());
                assert_eq!((place >> 32) as u32, self.high, "{own:?} at {place:#x}");
                place as u32
            }
            _ => self.word(address, lane, 0).wrapping_add_signed(own.offset),
        };
        assert!(
            (place as usize).is_multiple_of(bytes),
            "{own:?} at {place:#x}"
        );
        place as usize
    }

    fn bytes_in(&mut self, memory: Memory, lane: usize) -> &mut [u8] {
        match memory {
            Memory::Global => self.memory,
            Memory::Shared => &mut self.shared,
            Memory::Scratch => &mut self.scratch[lane],
        }
    }

    fn load(&mut self, memory: Memory, lane: usize, at: usize, bytes: usize) -> Vec<u32> {
        self.bytes_in(memory, lane)[at..at + bytes]
            .chunks(4)
            .map(|chunk| {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                u32::from_le_bytes(word)
            })
            .collect()
    }

    fn store(&mut self, memory: Memory, lane: usize, at: usize, bytes: usize, words: &[u32]) {
        let given: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.bytes_in(memory, lane)[at..at + bytes].copy_from_slice(&given[..bytes]);
    }

    fn data(&self, operand: Operand, lane: usize, words: u8) -> Vec<u32> {
        let words = 0..usize::from(words);
        words.map(|word| self.word(operand, lane, word)).collect()
    }

    /// Runs an instruction of the memory unit; whether it is one.
    fn touch_memory(&mut self, own: &NvidiaInstruction, active: &[usize]) -> bool {
        match own.opcode {
            Opcode::Load(memory, size, _) => {
                for &lane in active {
                    let bytes = bytes_of(size);
                    let at = self.place(own, memory, lane, bytes);
                    let words = self.load(memory, lane, at, bytes);
                    self.take(own, lane, &Given::words(words));
                }
            }
            Opcode::LoadShared(size) => {
                let bytes = bytes_of(size);
                let at = self.place(own, Memory::Global, 0, bytes);
                let words = self.load(Memory::Global, 0, at, bytes);
                self.take(own, 0, &Given::words(words));
            }
            Opcode::LoadConstant(size) => {
                for &lane in active {
                    let bytes = bytes_of(size);
                    let from = own.operands.first();
                    let from = from.map_or(0, |&operand| self.word(operand, lane, 0));
                    let at = from.wrapping_add_signed(own.offset) as usize;
                    let chunks = self.constants[at..at + bytes].chunks(4);
                    let words = chunks.map(|chunk| {
                        let mut word = [0; 4];
                        word[..chunk.len()].copy_from_slice(chunk);
                        u32::from_le_bytes(word)
                    });
                    let words = words.collect();
                    self.take(own, lane, &Given::words(words));
                }
            }
            Opcode::Store(memory, size, _) => {
                for &lane in active {
                    let bytes = bytes_of(size);
                    let at = self.place(own, memory, lane, bytes);
                    let words = self.data(own.operands[1], lane, size.words());
                    self.store(memory, lane, at, bytes, &words);
                }
            }
            Opcode::AtomicChange(memory, _, atom) | Opcode::AtomicExchangeIf(memory, atom) => {
                for &lane in active {
                    self.change(own, memory, atom, lane);
                }
            }
            _ => return false,
        }
        true
    }

    fn change(&mut self, own: &NvidiaInstruction, memory: Memory, atom: Atom, lane: usize) {
        let bytes = usize::from(atom.words()) * 4;
        let at = self.place(own, memory, lane, bytes);
        let number = |words: &[u32]| {
            let high = words.get(1).copied().unwrap_or(0);
            u64::from(high) << 32 | u64::from(words[0])
        };
        let old = self.load(memory, lane, at, bytes);
        let given: Vec<u64> = own.operands[1..]
            .iter()
            .map(|&operand| number(&self.data(operand, lane, atom.words())))
            .collect();
        let new = match own.opcode {
            Opcode::AtomicChange(_, atomic, _) => changed(atomic, atom, number(&old), given[0]),
            _ if number(&old) == given[0] => given[1],
            _ => number(&old),
        };
        let words = [new as u32, (new >> 32) as u32];
        self.store(memory, lane, at, bytes, &words);
        self.take(own, lane, &Given::words(old));
    }
}

const fn width_of(opcode: Opcode) -> Width {
    match opcode {
        Opcode::DAdd | Opcode::DMul | Opcode::DMultiplyAdd | Opcode::DCompare(..) => Width::W64,
        Opcode::HAdd
        | Opcode::HMul
        | Opcode::HMultiplyAdd
        | Opcode::HExtreme
        | Opcode::HCompare(..) => Width::W16,
        _ => Width::W32,
    }
}
