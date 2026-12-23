//! Puts in the waits the hardware leaves to the compiler: the cycles until a result of known
//! length can be read, and counters for everything that ends when it likes.

use super::Generation;
use super::instruction::{
    From, Memory, NvidiaInstruction, Opcode, SCALAR, SHARED_TRUTH, TRUTH, Truth, VECTOR, Waits,
};
use crate::machine::follow::{Follower, follow};
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

const COUNTERS: usize = 6;
const MOST_DELAY: u8 = 15;

/// Everything an instruction may have to wait for, each with a bit: the registers of all files
/// and what the nearest cache holds.
const UNITS: usize = 384;
const CACHE: usize = UNITS - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Units([u64; UNITS / 64]);

impl Units {
    fn insert(&mut self, unit: usize) {
        self.0[unit / 64] |= 1 << (unit % 64);
    }

    fn meets(&self, other: &Self) -> bool {
        self.0
            .iter()
            .zip(&other.0)
            .any(|(own, other)| own & other != 0)
    }

    /// Takes in `other`; whether that added any.
    fn join(&mut self, other: &Self) -> bool {
        let before = *self;
        for (own, other) in self.0.iter_mut().zip(&other.0) {
            *own |= other;
        }
        *self != before
    }

    fn count(&self) -> u32 {
        self.0.iter().map(|word| word.count_ones()).sum()
    }

    fn iter(self) -> impl Iterator<Item = usize> {
        (0..UNITS).filter(move |&unit| self.0[unit / 64] >> (unit % 64) & 1 != 0)
    }
}

fn units_of(register: Register) -> core::ops::Range<usize> {
    let start = match register.file {
        VECTOR => 0,
        SCALAR => 256,
        TRUTH => 320,
        _ => 328,
    };
    let first = start + usize::from(register.at());
    first..first + usize::from(register.size)
}

/// The part of the hardware an operand is read by; each sees a new result at another time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reader {
    /// The arithmetic of each lane.
    Lanes,
    /// Units that take their operands when they like.
    Outside,
    /// The arithmetic done once for all lanes.
    Shared,
    /// What decides whether and where an instruction runs.
    Steering,
}

const READERS: usize = 4;

/// Whether an instruction ends when it likes, so that a counter must say when.
pub(super) fn ends_when_it_likes(own: &NvidiaInstruction, generation: Generation) -> bool {
    let is_new = generation == Generation::Blackwell;
    let is_shared = own.is_shared();
    match own.opcode {
        Opcode::CountBits | Opcode::ReverseBits | Opcode::FindHighest { .. } => !is_shared,
        Opcode::Move => {
            let is_loaded = matches!(own.operands[0].from, From::Constant(_));
            is_shared && is_loaded && is_new
        }
        Opcode::HAdd
        | Opcode::HMul
        | Opcode::HMultiplyAdd
        | Opcode::HExtreme
        | Opcode::HCompare(..)
        | Opcode::LoadShared(_) => is_new,
        Opcode::LoadConstant(_) => !is_shared || is_new,
        Opcode::Math(_)
        | Opcode::DAdd
        | Opcode::DMul
        | Opcode::DMultiplyAdd
        | Opcode::DCompare(..)
        | Opcode::FloatToFloat { .. }
        | Opcode::FloatToWhole { .. }
        | Opcode::WholeToFloat { .. }
        | Opcode::Round(_)
        | Opcode::ReadSystem(_)
        | Opcode::ToShared
        | Opcode::Shuffle(_)
        | Opcode::MatchAll { .. }
        | Opcode::ReduceShared { .. }
        | Opcode::Load(..)
        | Opcode::Store(..)
        | Opcode::AtomicChange(..)
        | Opcode::AtomicExchangeIf(..)
        | Opcode::WriteBack
        | Opcode::DropCached
        | Opcode::Sample(_)
        | Opcode::ReadTexel(..)
        | Opcode::WriteTexel(..)
        | Opcode::TexelChange(..)
        | Opcode::TexelExchangeIf(..)
        | Opcode::ReadAttribute
        | Opcode::WriteAttribute
        | Opcode::Interpolate(..)
        | Opcode::ReadVertices(_)
        | Opcode::ReadPixel(_) => true,
        _ => false,
    }
}

/// Whether it reads or changes memory through the nearest cache.
const fn is_cached(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::Load(Memory::Global, ..)
            | Opcode::Store(Memory::Global, ..)
            | Opcode::AtomicChange(Memory::Global, ..)
            | Opcode::AtomicExchangeIf(Memory::Global, _)
            | Opcode::Fence(_)
    )
}

fn reader_of(own: &NvidiaInstruction, generation: Generation) -> Reader {
    match own.opcode {
        Opcode::LoadConstant(_) | Opcode::LoadShared(_) => Reader::Steering,
        _ if own.opcode.is_jump() => Reader::Steering,
        _ if own.is_shared() && !ends_when_it_likes(own, generation) => Reader::Shared,
        _ if ends_when_it_likes(own, generation) => Reader::Outside,
        _ => Reader::Lanes,
    }
}

/// The cycles from the start of an instruction until each reader sees what it writes to `file`,
/// and until something else may write there.
fn latencies(own: &NvidiaInstruction, file: u8, generation: Generation) -> [u8; READERS + 1] {
    if generation == Generation::Blackwell {
        return match file {
            VECTOR => [14, 14, 14, 14, 14],
            _ => [20; READERS + 1],
        };
    }
    let is_half = matches!(
        own.opcode,
        Opcode::HAdd
            | Opcode::HMul
            | Opcode::HMultiplyAdd
            | Opcode::HExtreme
            | Opcode::HCompare(..)
    );
    match (file, is_half) {
        (VECTOR, false) => [6, 6, 6, 6, 2],
        (VECTOR, true) => [8, 8, 8, 8, 4],
        (TRUTH, false) => [6, 13, 13, 13, 4],
        (TRUTH, true) => [8, 15, 15, 15, 6],
        (SHARED_TRUTH, _) => [6, 11, 5, 11, 7],
        _ => [6, 9, 5, 12, 7],
    }
}

/// The cycles after an instruction reads `file` until something else may write there.
const fn free_after(file: u8) -> u8 {
    match file {
        VECTOR => 1,
        _ => 3,
    }
}

/// The fewest cycles until the next instruction.
const fn least_delay(opcode: Opcode) -> u8 {
    match opcode {
        Opcode::MeetWorkgroup | Opcode::Fence(_) => 6,
        Opcode::WriteBack | Opcode::DropCached => 11,
        Opcode::GiveUp => 5,
        _ if opcode.is_jump() => 5,
        _ => 1,
    }
}

/// What a counter still stands for.
#[derive(Debug, Clone, Copy, Default)]
struct Counted {
    written: Units,
    read: Units,
    is_held: bool,
}

#[derive(Clone)]
struct Pending {
    generation: Generation,
    counters: [Counted; COUNTERS],
    /// The cycles left for each unit until each reader sees it, and until it may be written.
    left: Vec<[u8; READERS + 1]>,
}

/// The units an instruction reads, by who reads them, and those it writes.
struct Touched {
    read: Vec<(Register, Reader)>,
    written: Vec<Register>,
}

impl Touched {
    fn by(own: &NvidiaInstruction, generation: Generation) -> Self {
        let reader = reader_of(own, generation);
        let mut read = Vec::new();
        read.extend(own.guard.register.map(|truth| (truth, Reader::Steering)));
        let operands = own.operands.iter().filter_map(|operand| operand.register());
        read.extend(operands.map(|register| (register, reader)));
        let conditions = own.conditions.iter().filter_map(|truth| truth.register);
        read.extend(conditions.map(|register| (register, reader)));
        let written = own.results.iter().chain(&own.truths).flatten();
        Self {
            read,
            written: written.copied().collect(),
        }
    }

    fn units<'a>(registers: impl IntoIterator<Item = &'a Register>) -> Units {
        let mut units = Units::default();
        for &register in registers {
            for unit in units_of(register) {
                units.insert(unit);
            }
        }
        units
    }
}

impl Pending {
    fn new(generation: Generation) -> Self {
        Self {
            generation,
            counters: [Counted::default(); COUNTERS],
            left: alloc::vec![[0; READERS + 1]; UNITS],
        }
    }

    fn advance(&mut self, cycles: u8) {
        for unit in &mut self.left {
            for left in unit {
                *left = left.saturating_sub(cycles);
            }
        }
    }

    /// The counters `own` must find at zero.
    fn needed(&self, own: &NvidiaInstruction, read: &Units, written: &Units) -> u8 {
        let waits_for_all = matches!(
            own.opcode,
            Opcode::Jump
                | Opcode::Meet(_)
                | Opcode::End
                | Opcode::Fence(_)
                | Opcode::WriteBack
                | Opcode::DropCached
                | Opcode::MeetWorkgroup
        );
        let mut needs = 0;
        for (bit, counter) in self.counters.iter().enumerate() {
            let is_needed = waits_for_all
                || counter.written.meets(read)
                || counter.written.meets(written)
                || counter.read.meets(written);
            if counter.is_held && is_needed {
                needs |= 1 << bit;
            }
        }
        needs
    }

    /// The counter that stands for the least, but not `taken`.
    fn emptiest(&self, taken: Option<u8>) -> u8 {
        let load = |counter: &Counted| {
            u32::from(counter.is_held) + counter.written.count() + counter.read.count()
        };
        (0..COUNTERS as u8)
            .filter(|&number| Some(number) != taken)
            .min_by_key(|&number| load(&self.counters[usize::from(number)]))
            .unwrap_or(0)
    }

    fn hold(&mut self, number: u8, written: &Units, read: &Units) {
        let counter = &mut self.counters[usize::from(number)];
        counter.is_held = true;
        counter.written.join(written);
        counter.read.join(read);
    }
}

impl Follower<NvidiaInstruction> for Pending {
    fn meet(&mut self, other: &Self) -> bool {
        let mut is_changed = false;
        for (own, other) in self.counters.iter_mut().zip(&other.counters) {
            is_changed |= other.is_held && !own.is_held;
            own.is_held |= other.is_held;
            is_changed |= own.written.join(&other.written);
            is_changed |= own.read.join(&other.read);
        }
        for (own, other) in self.left.iter_mut().zip(&other.left) {
            for (own, other) in own.iter_mut().zip(other) {
                is_changed |= other > own;
                *own = (*own).max(*other);
            }
        }
        is_changed
    }

    fn pass(&mut self, own: &mut NvidiaInstruction, before: &mut Vec<NvidiaInstruction>) -> bool {
        let generation = self.generation;
        let touched = Touched::by(own, generation);
        let mut read = Touched::units(touched.read.iter().map(|(register, _)| register));
        let mut written = Touched::units(&touched.written);
        let changes_cache = matches!(own.opcode, Opcode::WriteBack | Opcode::DropCached);
        if changes_cache {
            written.insert(CACHE);
        }
        let mut looked_at = read;
        if is_cached(own.opcode) {
            looked_at.insert(CACHE);
        }
        let needs = self.needed(own, &looked_at, &written);
        for (number, counter) in self.counters.iter_mut().enumerate() {
            if needs >> number & 1 != 0 {
                *counter = Counted::default();
            }
        }
        let mut wait = 0;
        for &(register, reader) in &touched.read {
            for unit in units_of(register) {
                wait = wait.max(self.left[unit][reader as usize]);
            }
        }
        for unit in written.iter() {
            wait = wait.max(self.left[unit][READERS]);
        }
        self.advance(wait);
        while wait > 0 {
            let delay = wait.min(MOST_DELAY);
            before.push(NvidiaInstruction::pause(delay));
            wait -= delay;
        }
        let is_open_ended = ends_when_it_likes(own, generation);
        let mut waits = Waits {
            delay: least_delay(own.opcode),
            needs,
            ..Waits::NONE
        };
        if is_open_ended {
            if written.count() > 0 {
                let number = self.emptiest(None);
                waits.on_written = Some(number);
                self.hold(number, &written, &Units::default());
            }
            if read.count() > 0 {
                read = Touched::units(
                    touched
                        .read
                        .iter()
                        .filter(|(_, reader)| *reader != Reader::Steering)
                        .map(|(register, _)| register),
                );
                let number = self.emptiest(waits.on_written);
                waits.on_read = Some(number);
                self.hold(number, &Units::default(), &read);
            }
            const TO_RAISE_A_COUNTER: u8 = 2;
            waits.delay = waits.delay.max(TO_RAISE_A_COUNTER);
        } else {
            for &register in &touched.written {
                let cycles = latencies(own, register.file, generation);
                for unit in units_of(register) {
                    for (left, cycles) in self.left[unit].iter_mut().zip(cycles) {
                        *left = (*left).max(cycles);
                    }
                }
            }
        }
        for &(register, _) in &touched.read {
            for unit in units_of(register) {
                let left = &mut self.left[unit][READERS];
                *left = (*left).max(free_after(register.file));
            }
        }
        own.waits = waits;
        self.advance(waits.delay);
        true
    }
}

/// Puts the waits into a program whose registers are allocated.
pub(super) fn put_waits(program: &mut Program<NvidiaInstruction>, generation: Generation) {
    follow(program, Pending::new(generation));
    for block in &mut program.blocks {
        let mut steps: Vec<Step<NvidiaInstruction>> = Vec::with_capacity(block.steps.len());
        for step in core::mem::take(&mut block.steps) {
            let Step::Own(mut own) = step else {
                continue;
            };
            let is_pause = own.opcode == Opcode::Nothing && own.guard == Truth::ALWAYS;
            if is_pause && let Some(Step::Own(last)) = steps.last_mut() {
                let more = own.waits.delay.min(MOST_DELAY - last.waits.delay);
                last.waits.delay += more;
                own.waits.delay -= more;
                if own.waits.delay == 0 {
                    continue;
                }
            }
            steps.push(Step::Own(own));
        }
        block.steps = steps;
    }
}
