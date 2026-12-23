//! Runs the instructions chosen for a compute shader as one thread of the GPU would, with its
//! registers as bytes, and fails where a wait the hardware needs is missing.

use super::super::instruction::{
    ADDRESS, Across, FLAG, IntelInstruction, Message, Operand, Region, Stride, Type, named,
};
use super::super::memory::{STATELESS, lsc, lsc_atomic, port, port_atomic};
use super::super::opcodes::{Condition, Opcode, Unit, function};
use super::super::{Generation, REGISTERS, Shape};
use super::watch::Watch;
use crate::fold::{double_to_half, half_to_double};
use crate::ir::AtomicOperation;
use crate::machine::{Program, Register, Step};

const MOST_STEPS: u32 = 4_000_000;
const LANES: usize = 16;
/// Where the thread's scratch memory is.
pub(super) const SCRATCH_AT: u32 = 0x2_0000;
const SHARED_SURFACE: u32 = 254;

/// A number while it is computed with.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Number {
    Whole(i128),
    Float(f64),
}

impl Number {
    fn whole(self) -> i128 {
        match self {
            Self::Whole(value) => value,
            Self::Float(_) => panic!("a whole number is expected"),
        }
    }

    fn float(self) -> f64 {
        match self {
            Self::Float(value) => value,
            Self::Whole(value) => value as f64,
        }
    }
}

fn unsigned(from: &[u8]) -> u64 {
    from.iter()
        .rev()
        .fold(0, |bits, &byte| bits << 8 | u64::from(byte))
}

fn number_of(bits: u64, kind: Type) -> Number {
    let count = u32::from(kind.bytes()) * 8;
    match kind {
        Type::F16 => Number::Float(half_to_double(bits as u16)),
        Type::F32 => Number::Float(f32::from_bits(bits as u32).into()),
        Type::F64 => Number::Float(f64::from_bits(bits)),
        _ if kind.is_signed() => {
            Number::Whole(((bits << (64 - count)) as i64 >> (64 - count)).into())
        }
        _ => Number::Whole(bits.into()),
    }
}

/// The least and greatest numbers of a whole type.
fn range_of(kind: Type) -> (i128, i128) {
    let count = u32::from(kind.bytes()) * 8;
    match kind.is_signed() {
        true => (-(1 << (count - 1)), (1 << (count - 1)) - 1),
        false => (0, (1 << count) - 1),
    }
}

fn bits_of(number: Number, kind: Type, is_clamped: bool) -> u64 {
    if !kind.is_float() {
        let (least, greatest) = range_of(kind);
        let value = match number {
            Number::Whole(value) if is_clamped => value.clamp(least, greatest),
            Number::Whole(value) => value,
            Number::Float(value) => (value as i128).clamp(least, greatest),
        };
        let mask = u64::MAX >> (64 - u32::from(kind.bytes()) * 8);
        return value as u64 & mask;
    }
    if let (Number::Whole(value), Type::F32, false) = (number, kind, is_clamped) {
        return (value as f32).to_bits().into();
    }
    let value = match (number.float(), is_clamped) {
        (value, true) if value.is_nan() => 0.0,
        (value, true) => value.clamp(0.0, 1.0),
        (value, false) => value,
    };
    match kind {
        Type::F16 => double_to_half(value).into(),
        Type::F32 => (value as f32).to_bits().into(),
        _ => value.to_bits(),
    }
}

fn holds(condition: Condition, a: Number, b: Number) -> bool {
    let order = match (a, b) {
        (Number::Whole(a), Number::Whole(b)) => Some(a.cmp(&b)),
        _ => a.float().partial_cmp(&b.float()),
    };
    match condition {
        Condition::Equal => order.is_some_and(|order| order.is_eq()),
        Condition::NotEqual => order.is_none_or(|order| order.is_ne()),
        Condition::Greater => order.is_some_and(|order| order.is_gt()),
        Condition::GreaterEqual => order.is_some_and(|order| order.is_ge()),
        Condition::Less => order.is_some_and(|order| order.is_lt()),
        Condition::LessEqual => order.is_some_and(|order| order.is_le()),
    }
}

/// Which memory a message is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Area {
    Global,
    Shared,
    Scratch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    Load,
    Store,
    Atomic(AtomicOperation),
    /// Words one after another for the whole thread.
    LoadRun,
}

/// A message to memory, whichever unit it is for.
#[derive(Debug, Clone, Copy)]
struct Access {
    work: Work,
    area: Area,
    address_bytes: usize,
    /// The bytes of each component in memory, and in the registers.
    bytes: usize,
    slot_bytes: usize,
    count: usize,
}

pub(super) struct Thread<'a> {
    shape: Shape,
    registers: Vec<u8>,
    flags: [u8; 16],
    address: [u8; 32],
    accumulator: [i128; LANES],
    control: u32,
    ticks: u32,
    /// The memory of the 4 GiB whose addresses have the high half `memory_high`.
    memory: &'a mut Vec<u8>,
    memory_high: u32,
    shared: Vec<u8>,
    scratch: Vec<u8>,
    watch: Watch,
    live: u32,
    waiting: [Option<usize>; LANES],
}

const EVERY_ATOMIC: [AtomicOperation; 14] = [
    AtomicOperation::IAdd,
    AtomicOperation::UMin,
    AtomicOperation::UMax,
    AtomicOperation::SMin,
    AtomicOperation::SMax,
    AtomicOperation::And,
    AtomicOperation::Or,
    AtomicOperation::Xor,
    AtomicOperation::Exchange,
    AtomicOperation::CompareExchange,
    AtomicOperation::FAdd,
    AtomicOperation::FMin,
    AtomicOperation::FMax,
    AtomicOperation::Load,
];

/// What memory holds after an atomic operation of `bytes`.
fn changed(operation: AtomicOperation, old: u64, given: &[u64], bytes: usize) -> u64 {
    let last = given.last().copied().unwrap_or(0);
    let signed = |bits: u64| match bytes {
        4 => i64::from(bits as u32 as i32),
        _ => bits as i64,
    };
    let float = |bits: u64| f32::from_bits(bits as u32);
    let by_order = |is_new: bool| if is_new { last } else { old };
    let new = match operation {
        AtomicOperation::IAdd => old.wrapping_add(last),
        AtomicOperation::UMin => old.min(last),
        AtomicOperation::UMax => old.max(last),
        AtomicOperation::SMin => by_order(signed(last) < signed(old)),
        AtomicOperation::SMax => by_order(signed(last) > signed(old)),
        AtomicOperation::And => old & last,
        AtomicOperation::Or => old | last,
        AtomicOperation::Xor => old ^ last,
        AtomicOperation::Exchange | AtomicOperation::Store => last,
        AtomicOperation::CompareExchange => by_order(old == given[0]),
        AtomicOperation::FAdd => (float(old) + float(last)).to_bits().into(),
        AtomicOperation::FMin => float(old).min(float(last)).to_bits().into(),
        AtomicOperation::FMax => float(old).max(float(last)).to_bits().into(),
        AtomicOperation::Load => old,
    };
    match bytes {
        4 => new & u64::from(u32::MAX),
        _ => new,
    }
}

impl<'a> Thread<'a> {
    pub(super) fn new(
        shape: Shape,
        memory: &'a mut Vec<u8>,
        memory_high: u32,
        scratch_bytes: u32,
        shared_bytes: u32,
    ) -> Self {
        const NOT_WRITTEN: u8 = 0xA5;
        let size = usize::from(shape.generation.register_bytes());
        Self {
            shape,
            registers: vec![NOT_WRITTEN; usize::from(REGISTERS) * size],
            flags: [NOT_WRITTEN; 16],
            address: [NOT_WRITTEN; 32],
            accumulator: [0; LANES],
            control: 0,
            ticks: 0,
            memory,
            memory_high,
            shared: vec![0; shared_bytes as usize],
            scratch: vec![NOT_WRITTEN; scratch_bytes as usize],
            watch: Watch::new(shape),
            live: u32::MAX >> (32 - u32::from(shape.lanes)),
            waiting: [None; LANES],
        }
    }

    /// Puts words into the registers it starts with, from this one of the hardware's on.
    pub(super) fn give(&mut self, register: u16, words: &[u32]) {
        let size = usize::from(self.shape.generation.register_bytes());
        let first = usize::from(register) * size;
        for (at, word) in (first..).step_by(4).zip(words) {
            self.registers[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    /// Runs until the thread ends itself.
    pub(super) fn run(&mut self, program: &Program<IntelInstruction>) {
        let mut starts = Vec::new();
        let mut code: Vec<&IntelInstruction> = Vec::new();
        for block in &program.blocks {
            let steps: Vec<&IntelInstruction> = block
                .steps
                .iter()
                .map(|step| match step {
                    Step::Own(own) => own,
                    Step::Moves(_) => panic!("moves were left"),
                })
                .collect();
            let meeting = steps.iter().position(|own| own.opcode.is_meeting());
            starts.push(code.len() + meeting.unwrap_or(0));
            code.extend(steps);
        }
        let mut at = 0;
        for _ in 0..MOST_STEPS {
            for lane in 0..LANES {
                if let Some(place) = self.waiting[lane] {
                    assert!(
                        place >= at,
                        "lane {lane} was left behind at {place}, now {at}"
                    );
                    if place == at {
                        self.waiting[lane] = None;
                        self.live |= 1 << lane;
                    }
                }
            }
            let own = code[at];
            self.ticks += 1;
            self.check_shape(own);
            let through = self.reached(own);
            self.watch.pass(own, &through);
            if own.opcode.is_jump() {
                at = self.jump(own, at, &starts);
                continue;
            }
            if let Some(message) = &own.message {
                self.send(own, message);
                if message.is_last {
                    self.watch.end();
                    return;
                }
            } else {
                self.compute(own);
            }
            at += 1;
        }
        panic!("the thread doesn't end");
    }

    /// Fails for what the hardware has no words for.
    fn check_shape(&self, own: &IntelInstruction) {
        assert!(own.lanes.is_power_of_two(), "{own:?}");
        assert!(own.first + own.lanes <= 16, "{own:?}");
        if own.opcode.is_send() || own.opcode.is_jump() {
            return;
        }
        let size = u32::from(self.shape.generation.register_bytes());
        for operand in own.operands.iter().chain([&own.result]) {
            let covered = IntelInstruction::bytes_of(operand, own.lanes, self.shape);
            if let Some((first, end)) = covered {
                let count = end.div_ceil(size) - first / size;
                assert!(count <= 2, "{count} registers at once in {own:?}");
            }
        }
        match own.operands[..] {
            [first, _] => assert!(!first.is_bits(), "{own:?}"),
            [first, second, third] => {
                let has_bits = first.is_bits() || third.is_bits();
                let is_new = self.shape.generation >= Generation::Gfx11;
                assert!(!second.is_bits() && (is_new || !has_bits), "{own:?}");
                let is_small = |operand: Operand| !operand.is_bits() || operand.kind().bytes() == 2;
                assert!(is_small(first) && is_small(third), "{own:?}");
            }
            _ => {}
        }
    }

    /// The registers an operand reaches through the address register.
    fn reached(&self, own: &IntelInstruction) -> Vec<u32> {
        let size = u32::from(self.shape.generation.register_bytes());
        let mut reached = Vec::new();
        for operand in &own.operands {
            if let Operand::Indirect { .. } = operand {
                for lane in 0..own.lanes {
                    reached.push(self.indirect(operand, lane) as u32 / size);
                }
            }
        }
        reached
    }

    fn indirect(&self, operand: &Operand, lane: u8) -> usize {
        let &Operand::Indirect {
            word, is_by_lane, ..
        } = operand
        else {
            panic!("an operand by address");
        };
        let word = usize::from(word) + if is_by_lane { usize::from(lane) } else { 0 };
        unsigned(&self.address[word * 2..word * 2 + 2]) as usize
    }

    /// The first byte of the value for `lane`, in the bytes of its file.
    fn element(region: &Region, first: usize, lanes: u8, lane: u8) -> usize {
        let Stride {
            vertical,
            width,
            across,
        } = region.stride.within(lanes);
        let [vertical, width, across, lane] = [vertical, width, across, lane].map(usize::from);
        let elements = lane / width * vertical + lane % width * across;
        first + usize::from(region.byte) + elements * usize::from(region.kind.bytes())
    }

    fn file(&mut self, file: u8) -> &mut [u8] {
        match file {
            FLAG => &mut self.flags,
            ADDRESS => &mut self.address,
            _ => &mut self.registers,
        }
    }

    fn first_byte(&self, register: Register) -> usize {
        self.shape.byte_of(register) as usize
    }

    fn read(&mut self, operand: &Operand, own: &IntelInstruction, lane: u8) -> Number {
        let kind = operand.kind();
        let bytes = usize::from(kind.bytes());
        match operand {
            Operand::Region(region) => {
                let first = self.first_byte(region.register);
                let at = Self::element(region, first, own.lanes, lane);
                let bits = unsigned(&self.file(region.register.file)[at..at + bytes]);
                let number = number_of(bits, kind);
                let is_logic = matches!(
                    own.opcode,
                    Opcode::And | Opcode::Or | Opcode::Xor | Opcode::Not
                );
                match number {
                    Number::Whole(value) if is_logic && region.is_negated => Number::Whole(!value),
                    Number::Whole(value) => {
                        let value = if region.is_absolute {
                            value.abs()
                        } else {
                            value
                        };
                        Number::Whole(if region.is_negated { -value } else { value })
                    }
                    Number::Float(value) => {
                        let value = if region.is_absolute {
                            value.abs()
                        } else {
                            value
                        };
                        Number::Float(if region.is_negated { -value } else { value })
                    }
                }
            }
            Operand::Indirect { .. } => {
                let at = self.indirect(operand, lane);
                number_of(unsigned(&self.registers[at..at + bytes]), kind)
            }
            &Operand::Bits(bits, Type::U4s) => Number::Whole((bits >> (lane % 8 * 4) & 0xF).into()),
            &Operand::Bits(bits, Type::S4s) => {
                let four = (bits >> (lane % 8 * 4) & 0xF) as i32;
                Number::Whole((four << 28 >> 28).into())
            }
            &Operand::Bits(bits, _) => number_of(bits.into(), kind),
            Operand::Named { number, .. } => match *number {
                named::CONTROL => Number::Whole(self.control.into()),
                named::TIMESTAMP => Number::Whole(if lane == 0 { self.ticks.into() } else { 0 }),
                named::ACCUMULATOR => Number::Whole(self.accumulator[usize::from(lane)]),
                _ => Number::Whole(0),
            },
            Operand::None => Number::Whole(0),
        }
    }

    fn write(&mut self, own: &IntelInstruction, lane: u8, number: Number) {
        let kind = own.result.kind();
        match own.result {
            Operand::Region(region) => {
                let bits = bits_of(number, kind, own.is_clamped).to_le_bytes();
                let first = self.first_byte(region.register);
                let at = Self::element(&region, first, own.lanes, lane);
                let bytes = usize::from(kind.bytes());
                self.file(region.register.file)[at..at + bytes].copy_from_slice(&bits[..bytes]);
            }
            Operand::Named { number: place, .. } => match place {
                named::ACCUMULATOR => self.accumulator[usize::from(lane)] = number.whole(),
                named::CONTROL => self.control = number.whole() as u32,
                _ => {}
            },
            _ => panic!("{own:?} writes nothing"),
        }
    }

    fn flag(&self, register: Register) -> u32 {
        let at = usize::from(register.at()) * 2;
        unsigned(&self.flags[at..at + 2]) as u32
    }

    fn set_flag(&mut self, register: Register, bit: u8, is_set: bool) {
        let at = usize::from(register.at()) * 2;
        let bits = self.flag(register) & !(1 << bit) | u32::from(is_set) << bit;
        self.flags[at..at + 2].copy_from_slice(&(bits as u16).to_le_bytes());
    }

    /// The lanes, by their own numbers, whose bit of the predicate holds.
    fn chosen(&self, own: &IntelInstruction) -> u32 {
        let Some(predicate) = own.predicate else {
            return u32::MAX;
        };
        let bits = self.flag(predicate.flag);
        let lanes = match own.lanes {
            8 => 0xFF << own.first,
            _ => 0xFFFF,
        };
        let is_new = self.shape.generation >= Generation::Xe2;
        assert!(
            predicate.across == Across::Each || own.lanes == 16 || !is_new && own.lanes == 8,
            "{own:?}"
        );
        let all = |is_set: bool| if is_set { u32::MAX } else { 0 };
        let holds = match predicate.across {
            Across::Each => bits,
            Across::Any => all(bits & lanes != 0),
            Across::All => all(bits & lanes == lanes),
            Across::AnyOfQuad => (0..4)
                .map(|quad| 0xF << (quad * 4))
                .filter(|quad| bits & quad != 0)
                .sum(),
        };
        if predicate.is_inverted { !holds } else { holds }
    }

    /// The lanes an instruction runs for, by their own numbers.
    fn running(&self, own: &IntelInstruction) -> u32 {
        let live = if own.is_whole { u32::MAX } else { self.live };
        let lanes = (u32::MAX >> (32 - u32::from(own.lanes))) << own.first;
        live & lanes
    }

    fn jump(&mut self, own: &IntelInstruction, at: usize, starts: &[usize]) -> usize {
        let jump = own.jump.expect("a jump goes somewhere");
        let [near, far] = [jump.near, jump.far].map(|block| starts[block as usize]);
        let taken = self.running(own) & self.chosen(own);
        let (leaving, goal) = match own.opcode {
            Opcode::If => (self.live & !taken, near),
            Opcode::Else | Opcode::Continue | Opcode::Halt => (taken, far),
            Opcode::Break => (taken, far + 1),
            Opcode::While if taken != 0 => return near,
            _ => (0, 0),
        };
        self.live &= !leaving;
        for (lane, waiting) in self.waiting.iter_mut().enumerate() {
            if leaving >> lane & 1 != 0 {
                *waiting = Some(goal);
            }
        }
        let next = at + 1;
        let is_met = self.live != 0 || self.waiting.contains(&Some(next));
        match is_met || own.opcode == Opcode::While {
            true => next,
            false => near,
        }
    }

    /// Computes in the parts the hardware does, one for each register of the result: what a
    /// part writes, the next one reads.
    fn compute(&mut self, own: &IntelInstruction) {
        if matches!(own.opcode, Opcode::Sync | Opcode::Nop | Opcode::Wait) {
            return;
        }
        let size = u32::from(self.shape.generation.register_bytes());
        let covered = IntelInstruction::bytes_of(&own.result, own.lanes, self.shape);
        let parts = covered.map_or(1, |(first, end)| end.div_ceil(size) - first / size) as u8;
        let run = (own.lanes / parts).max(1);
        let (running, chosen) = (self.running(own), self.chosen(own));
        for first in (0..own.lanes).step_by(run.into()) {
            let mut results = Vec::new();
            for lane in first..first + run {
                let bit = own.first + lane;
                let is_chosen = chosen >> bit & 1 != 0;
                if running >> bit & 1 == 0 || !is_chosen && own.opcode != Opcode::Sel {
                    continue;
                }
                let operands: Vec<Number> = own
                    .operands
                    .iter()
                    .map(|operand| self.read(operand, own, lane))
                    .collect();
                results.push((lane, self.result(own, lane, &operands, is_chosen)));
            }
            for (lane, number) in results {
                if own.opcode != Opcode::Sel
                    && let Some(compared) = own.compared
                {
                    let is_set = self.compares(own, compared.condition, number, lane);
                    self.set_flag(compared.flag, own.first + lane, is_set);
                }
                self.write(own, lane, number);
            }
        }
    }

    fn compares(
        &mut self,
        own: &IntelInstruction,
        condition: Condition,
        number: Number,
        lane: u8,
    ) -> bool {
        if own.opcode == Opcode::Cmp {
            let [a, b] = [0, 1].map(|index: usize| self.read(&own.operands[index], own, lane));
            return holds(condition, a, b);
        }
        let kind = own.result.kind();
        let written = number_of(bits_of(number, kind, own.is_clamped), kind);
        holds(condition, written, Number::Whole(0))
    }

    fn result(
        &self,
        own: &IntelInstruction,
        lane: u8,
        operands: &[Number],
        is_chosen: bool,
    ) -> Number {
        let float = |index: usize| operands[index].float();
        let whole = |index: usize| operands[index].whole();
        let is_float = operands
            .iter()
            .any(|number| matches!(number, Number::Float(_)));
        let kind = own.operands.first().map_or(Type::U32, |first| first.kind());
        let by = || whole(1) as u32 & (u32::from(kind.bytes()) * 8 - 1).max(31);
        let word = || whole(0) as u32;
        match own.opcode {
            Opcode::Mov => operands[0],
            Opcode::Not => Number::Whole(!whole(0)),
            Opcode::Sel => {
                let is_first = match own.compared {
                    None => is_chosen,
                    Some(_) if is_float && float(1).is_nan() => true,
                    Some(compared) => holds(compared.condition, operands[0], operands[1]),
                };
                operands[usize::from(!is_first)]
            }
            Opcode::And => Number::Whole(whole(0) & whole(1)),
            Opcode::Or => Number::Whole(whole(0) | whole(1)),
            Opcode::Xor => Number::Whole(whole(0) ^ whole(1)),
            Opcode::Shl => Number::Whole(whole(0) << by()),
            Opcode::Shr => {
                assert!(!kind.is_signed(), "{own:?}");
                Number::Whole(whole(0) >> by())
            }
            Opcode::Asr => {
                assert!(kind.is_signed(), "{own:?}");
                Number::Whole(whole(0) >> by())
            }
            Opcode::Cmp => Number::Whole(0),
            Opcode::Bfrev => Number::Whole(word().reverse_bits().into()),
            Opcode::Bfe => {
                let [count, first] = [whole(0), whole(1)].map(|value| value as u32 & 31);
                let value = whole(2);
                if count == 0 {
                    return Number::Whole(0);
                }
                let count = count.min(32 - first);
                let left = value << (128 - first - count);
                Number::Whole(match kind.is_signed() {
                    true => left >> (128 - count),
                    false => ((left as u128) >> (128 - count)) as i128,
                })
            }
            Opcode::Add if is_float => Number::Float(float(0) + float(1)),
            Opcode::Add => Number::Whole(whole(0) + whole(1)),
            Opcode::Mul if is_float => Number::Float(float(0) * float(1)),
            Opcode::Mul => Number::Whole(whole(0) * whole(1)),
            Opcode::Mach => {
                let upper = whole(0) * (whole(1) >> 16) << 16;
                Number::Whole(upper + self.accumulator[usize::from(lane)] >> 32)
            }
            Opcode::Mad if !is_float => Number::Whole(whole(0) + whole(1) * whole(2)),
            Opcode::Mad if own.result.kind() == Type::F32 => {
                let [a, b, c] = [0, 1, 2].map(|index| float(index) as f32);
                Number::Float(b.mul_add(c, a).into())
            }
            Opcode::Mad => Number::Float(float(1).mul_add(float(2), float(0))),
            Opcode::Frc => Number::Float(float(0) - float(0).floor()),
            Opcode::Rndu => Number::Float(float(0).ceil()),
            Opcode::Rndd => Number::Float(float(0).floor()),
            Opcode::Rnde => Number::Float(float(0).round_ties_even()),
            Opcode::Rndz => Number::Float(float(0).trunc()),
            Opcode::Lzd => Number::Whole(word().leading_zeros().into()),
            Opcode::Fbl => Number::Whole(match word() {
                0 => u32::MAX.into(),
                bits => bits.trailing_zeros().into(),
            }),
            Opcode::Cbit => Number::Whole(word().count_ones().into()),
            Opcode::Math => Number::Float(match own.function {
                function::RECIPROCAL => 1.0 / float(0),
                function::LOG2 => float(0).log2(),
                function::EXP2 => float(0).exp2(),
                function::SQUARE_ROOT => float(0).sqrt(),
                function::INVERSE_SQUARE_ROOT => 1.0 / float(0).sqrt(),
                function::SINE => float(0).sin(),
                function::COSINE => float(0).cos(),
                other => panic!("no function {other}"),
            }),
            other => panic!("{other:?} was left"),
        }
    }

    /// What a message to one of the units for memory asks for, or none for one that only waits.
    fn access(&self, own: &IntelInstruction, message: &Message) -> Option<Access> {
        let words = message.descriptor;
        if matches!(message.unit, Unit::Memory | Unit::Shared) {
            assert!(self.shape.generation.has_lsc(), "{message:?}");
            return self.lsc_access(message);
        }
        assert!(!self.shape.generation.has_lsc(), "{message:?}");
        let kind = words >> port::KIND_AT & 0x1F;
        let control = words >> port::CONTROL_AT & 0x3F;
        let surface = words & 0xFF;
        let near = match surface {
            SHARED_SURFACE => Area::Shared,
            STATELESS => Area::Scratch,
            _ => Area::Global,
        };
        let small = |work, area, address_bytes, is_sixteen: bool| {
            assert_eq!(is_sixteen, own.lanes == 16, "{message:?}");
            Access {
                work,
                area,
                address_bytes,
                bytes: 1 << (control >> 2 & 3),
                slot_bytes: 4,
                count: 1,
            }
        };
        let plain = |work, area, address_bytes| {
            let lanes = if control >> 4 & 3 == 1 { 16 } else { 8 };
            assert_eq!(lanes, own.lanes, "{message:?}");
            Access {
                work,
                area,
                address_bytes,
                bytes: 4,
                slot_bytes: 4,
                count: (!control & 0xF).count_ones() as usize,
            }
        };
        let atomic = |area, address_bytes, is_float, bytes| {
            let is_same = |&operation: &AtomicOperation| {
                port_atomic(operation) == Some((control & 0xF, is_float))
            };
            let gives = !matches!(own.result, Operand::Named { .. });
            assert_eq!(control >> 5 & 1 != 0, gives, "{message:?}");
            Access {
                work: Work::Atomic(EVERY_ATOMIC.into_iter().find(is_same).unwrap()),
                area,
                address_bytes,
                bytes,
                slot_bytes: bytes,
                count: 1,
            }
        };
        if message.unit == Unit::Data0 {
            return match kind {
                port::FENCE => None,
                port::BYTE_READ => Some(small(Work::Load, near, 4, control & 1 != 0)),
                port::BYTE_WRITE => Some(small(Work::Store, near, 4, control & 1 != 0)),
                other => panic!("no message {other} of the first data port"),
            };
        }
        let is_sixteen = control >> 4 & 1 != 0;
        let wide_bytes = if is_sixteen { 8 } else { 4 };
        Some(match kind {
            port::UNTYPED_READ => plain(Work::Load, near, 4),
            port::UNTYPED_WRITE => plain(Work::Store, near, 4),
            port::GLOBAL_READ => plain(Work::Load, Area::Global, 8),
            port::GLOBAL_WRITE => plain(Work::Store, Area::Global, 8),
            port::GLOBAL_BYTE_READ => small(Work::Load, Area::Global, 8, is_sixteen),
            port::GLOBAL_BYTE_WRITE => small(Work::Store, Area::Global, 8, is_sixteen),
            port::UNTYPED_ATOMIC => atomic(near, 4, false, 4),
            port::UNTYPED_FLOAT_ATOMIC => atomic(near, 4, true, 4),
            port::GLOBAL_ATOMIC => atomic(Area::Global, 8, false, wide_bytes),
            port::GLOBAL_FLOAT_ATOMIC => atomic(Area::Global, 8, true, 4),
            port::GLOBAL_BLOCK_READ => {
                assert!(message.has_header, "{message:?}");
                Access {
                    work: Work::LoadRun,
                    area: Area::Global,
                    address_bytes: 8,
                    bytes: 4,
                    slot_bytes: 4,
                    count: match control & 7 {
                        0 => 4,
                        2 => 8,
                        3 => 16,
                        other => panic!("a block of size {other}"),
                    },
                }
            }
            other => panic!("no message {other} of the second data port"),
        })
    }

    fn lsc_access(&self, message: &Message) -> Option<Access> {
        const SURFACE: u32 = 3 << 29;
        let words = message.descriptor;
        let operation = words & lsc::OPERATION;
        if operation == lsc::FENCE {
            return None;
        }
        let (address_bytes, area) = match (words & 3 << 7, message.unit, words & SURFACE) {
            (lsc::ADDRESS_64, Unit::Memory, 0) => (8, Area::Global),
            (lsc::ADDRESS_32, Unit::Shared, 0) => (4, Area::Shared),
            (lsc::ADDRESS_32, Unit::Memory, lsc::SURFACE_STATE) => {
                let by = message.extended_by.expect("scratch memory has a surface");
                let at = self.first_byte(by);
                let surface = unsigned(&self.address[at..at + 4]) as u32;
                assert_eq!(surface << 4, SCRATCH_AT, "{message:?}");
                (4, Area::Scratch)
            }
            other => panic!("addresses of {other:?}"),
        };
        let (bytes, slot_bytes) = match words & 7 << 9 {
            lsc::DATA_32 => (4, 4),
            lsc::DATA_64 => (8, 8),
            lsc::DATA_8 => (1, 4),
            lsc::DATA_16 => (2, 4),
            other => panic!("data of size {other:#x}"),
        };
        let code = (words >> 12 & 7) as usize;
        let is_run = words & lsc::TRANSPOSED != 0;
        let work = match operation {
            lsc::LOAD if is_run => Work::LoadRun,
            lsc::LOAD => Work::Load,
            lsc::STORE => Work::Store,
            _ => {
                let is_same = |&one: &AtomicOperation| lsc_atomic(one) == operation;
                Work::Atomic(EVERY_ATOMIC.into_iter().find(is_same).unwrap())
            }
        };
        assert!(is_run || code < 4, "{message:?}");
        Some(Access {
            work,
            area,
            address_bytes,
            bytes,
            slot_bytes,
            count: [1, 2, 3, 4, 8, 16, 32, 64][code],
        })
    }

    /// Bytes added to every address by the message itself.
    fn offset(&self, message: &Message) -> i64 {
        if !self.shape.generation.is_xe2() || message.unit != Unit::Memory {
            return message.offset.into();
        }
        match message.is_surface_alone {
            true => message.offset.into(),
            false => i64::from(message.extended as i32 >> 12),
        }
    }

    fn memory_at(&mut self, area: Area, address: u64, bytes: usize) -> &mut [u8] {
        let (memory, at) = match area {
            Area::Global => {
                let high = (address >> 32) as u32;
                assert_eq!(high, self.memory_high, "{address:#x} is no memory");
                (&mut *self.memory, address as u32)
            }
            Area::Shared => (&mut self.shared, address as u32),
            Area::Scratch if self.shape.generation.has_lsc() => (&mut self.scratch, address as u32),
            Area::Scratch => (&mut self.scratch, address as u32 - SCRATCH_AT),
        };
        let at = at as usize;
        &mut memory[at..at + bytes]
    }

    fn send(&mut self, own: &IntelInstruction, message: &Message) {
        match message.unit {
            Unit::Gateway | Unit::ThreadSpawner => return,
            Unit::Sampler | Unit::RenderCache | Unit::Urb | Unit::Images => {
                panic!("{message:?} from a compute shader without images")
            }
            _ => {}
        }
        let first_of = |this: &Self, operand: &Operand| {
            operand.register().map(|register| this.first_byte(register))
        };
        let addresses = first_of(self, &own.operands[0]).unwrap();
        let given = first_of(self, &own.operands[1]);
        let result = first_of(self, &own.result);
        let Some(access) = self.access(own, message) else {
            return;
        };
        let Access {
            work,
            area,
            address_bytes,
            bytes,
            slot_bytes,
            count,
        } = access;
        let offset = self.offset(message);
        let address_of = |this: &Self, lane: usize| {
            let at = addresses + lane * address_bytes;
            let address = unsigned(&this.registers[at..at + address_bytes]);
            address.wrapping_add_signed(offset)
        };
        if work == Work::LoadRun {
            let address = address_of(self, 0);
            let run = self.memory_at(area, address, count * bytes).to_vec();
            let to = result.unwrap();
            self.registers[to..to + run.len()].copy_from_slice(&run);
            return;
        }
        let size = usize::from(self.shape.generation.register_bytes());
        let row = (usize::from(own.lanes) * slot_bytes).next_multiple_of(size);
        let slot = |first: usize, component: usize, lane: usize| {
            first + component * row + lane * slot_bytes
        };
        let running = self.running(own) & self.chosen(own);
        for lane in 0..usize::from(own.lanes) {
            if running >> (usize::from(own.first) + lane) & 1 == 0 {
                continue;
            }
            let address = address_of(self, lane);
            if let Work::Atomic(operation) = work {
                let parts = if operation == AtomicOperation::CompareExchange {
                    2
                } else {
                    1
                };
                let data: Vec<u64> = given.map_or(Vec::new(), |given| {
                    (0..parts)
                        .map(|part| {
                            let at = slot(given, part, lane);
                            unsigned(&self.registers[at..at + slot_bytes])
                        })
                        .collect()
                });
                let place = self.memory_at(area, address, bytes);
                let old = unsigned(place);
                let new = changed(operation, old, &data, bytes);
                place.copy_from_slice(&new.to_le_bytes()[..bytes]);
                if let Some(to) = result {
                    let at = slot(to, 0, lane);
                    self.registers[at..at + bytes].copy_from_slice(&old.to_le_bytes()[..bytes]);
                }
                continue;
            }
            for component in 0..count {
                let address = address + (component * bytes) as u64;
                if work == Work::Load {
                    let word = unsigned(self.memory_at(area, address, bytes));
                    let at = slot(result.unwrap(), component, lane);
                    let word = word.to_le_bytes();
                    self.registers[at..at + slot_bytes].copy_from_slice(&word[..slot_bytes]);
                } else {
                    let at = slot(given.unwrap(), component, lane);
                    let word = self.registers[at..at + bytes].to_vec();
                    self.memory_at(area, address, bytes).copy_from_slice(&word);
                }
            }
        }
    }
}
