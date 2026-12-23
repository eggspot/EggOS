//! Puts in the waits: for what memory and exports still owe a register, and for the pipeline
//! hazards AMD leaves to the compiler; and the hints that let the GPU run ahead.

use super::Generation;
use super::encode::is_filtered;
use super::glue::is_transcendental;
use super::instruction::{
    AmdInstruction, Details, EXEC, FLAGS, M0, NULL, Operand, SCALAR, SCC, VECTOR,
};
use super::opcodes::{Format, Opcode};
use crate::machine::{Instruction, Program, Register, Role, Step};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// What [`Opcode::PWaitMemory`] waits for, a bit each.
pub(super) const FOR_LOADS: i32 = 1;
pub(super) const FOR_STORES: i32 = 1 << 1;
pub(super) const FOR_SHARED: i32 = 1 << 2;

/// One unit of a register file.
type Unit = (u8, u16);

fn units(register: Register) -> impl Iterator<Item = Unit> {
    let first = register.at();
    (first..first + u16::from(register.size)).map(move |at| (register.file, at))
}

/// Something followed through the blocks of a program.
trait Follower: Clone {
    /// Takes in what is so when another block comes before as well; whether that changed it.
    fn meet(&mut self, other: &Self) -> bool;

    /// Goes past `own`, and puts what must come before it into `before`; whether it stays.
    fn pass(&mut self, own: &mut AmdInstruction, before: &mut Vec<AmdInstruction>) -> bool;
}

fn follow<F: Follower>(program: &mut Program<AmdInstruction>, start: F) {
    let mut entering: Vec<Option<F>> = alloc::vec![None; program.blocks.len()];
    entering[0] = Some(start);
    let mut is_changed = true;
    let mut ignored = Vec::new();
    while core::mem::take(&mut is_changed) {
        for index in 0..program.blocks.len() {
            let Some(mut state) = entering[index].clone() else {
                continue;
            };
            let block = &program.blocks[index];
            for step in &block.steps {
                if let Step::Own(own) = step {
                    state.pass(&mut own.clone(), &mut ignored);
                }
            }
            ignored.clear();
            for &next in block.next.iter().chain(&block.beside) {
                match &mut entering[next as usize] {
                    Some(known) => is_changed |= known.meet(&state),
                    unknown => {
                        *unknown = Some(state.clone());
                        is_changed = true;
                    }
                }
            }
        }
    }
    for (block, state) in program.blocks.iter_mut().zip(entering) {
        let Some(mut state) = state else {
            continue;
        };
        let mut steps = Vec::with_capacity(block.steps.len());
        let mut before = Vec::new();
        for step in core::mem::take(&mut block.steps) {
            let Step::Own(mut own) = step else {
                continue;
            };
            let stays = state.pass(&mut own, &mut before);
            steps.extend(before.drain(..).map(Step::Own));
            if stays {
                steps.push(Step::Own(own));
            }
        }
        block.steps = steps;
    }
}

/// The counters the hardware keeps, as generation 12 has them; earlier ones put some together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Counter {
    Load,
    Sample,
    Shared,
    Scalar,
    Store,
    Export,
}

const COUNTERS: usize = 6;
/// Further back than any counter counts.
const OLDEST: u8 = 60;

/// What a counter still owes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Owed {
    /// How many operations were started after the one that has to do with a unit, and whether
    /// that one only still reads it.
    units: BTreeMap<Unit, (u8, bool)>,
    /// The kinds of operations under way, a bit each: only those of one kind end in order.
    kinds: u8,
}

const UNORDERED: u8 = 1 << 7;

impl Owed {
    fn start(&mut self, kind: u8, registers: impl Iterator<Item = (Unit, bool)>) {
        for (age, _) in self.units.values_mut() {
            *age = (*age + 1).min(OLDEST);
        }
        self.kinds |= kind;
        for (unit, is_read) in registers {
            self.units.insert(unit, (0, is_read));
        }
    }

    /// How many operations may still be under way for `unit` to be ready.
    fn wait_for(&self, unit: Unit, is_written: bool) -> Option<u8> {
        let &(age, is_read) = self.units.get(&unit)?;
        if is_read && !is_written {
            return None;
        }
        let is_ordered = self.kinds.count_ones() <= 1 && self.kinds & UNORDERED == 0;
        Some(if is_ordered { age } else { 0 })
    }

    fn waited(&mut self, left: u8) {
        self.units.retain(|_, &mut (age, _)| age < left);
        if left == 0 {
            self.kinds = 0;
        }
    }

    fn meet(&mut self, other: &Self) -> bool {
        let mut is_changed = self.kinds | other.kinds != self.kinds;
        self.kinds |= other.kinds;
        for (&unit, &(age, is_read)) in &other.units {
            let known = self.units.entry(unit).or_insert_with(|| {
                is_changed = true;
                (age, is_read)
            });
            let both = (known.0.min(age), known.1 && is_read);
            is_changed |= both != *known;
            *known = both;
        }
        is_changed
    }
}

#[derive(Clone)]
struct Memory {
    generation: Generation,
    owed: [Owed; COUNTERS],
}

impl Memory {
    /// The counter that stands for `counter` on this generation.
    fn counter(&self, counter: Counter) -> usize {
        let is_joined = self.generation < Generation::Gfx12;
        let counter = match counter {
            Counter::Sample if is_joined => Counter::Load,
            Counter::Scalar if is_joined => Counter::Shared,
            Counter::Store if self.generation == Generation::Gfx9 => Counter::Load,
            other => other,
        };
        counter as usize
    }

    fn write_waits(&self, waits: [Option<u8>; COUNTERS], before: &mut Vec<AmdInstruction>) {
        let one = |opcode: Opcode, count: u8| AmdInstruction {
            details: Details::number(i32::from(count)),
            ..AmdInstruction::new(opcode, None, &[])
        };
        let [load, sample, shared, scalar, store, export] = waits;
        if self.generation == Generation::Gfx12 {
            let all = [
                (load, Opcode::SWaitLoadcnt),
                (sample, Opcode::SWaitSamplecnt),
                (shared, Opcode::SWaitDscnt),
                (scalar, Opcode::SWaitKmcnt),
                (store, Opcode::SWaitStorecnt),
                (export, Opcode::SWaitExpcnt),
            ];
            for (count, opcode) in all {
                if let Some(count) = count {
                    before.push(one(opcode, count));
                }
            }
            return;
        }
        if load.is_some() || shared.is_some() || export.is_some() {
            let most = |count: Option<u8>, most: u8| i32::from(count.unwrap_or(most).min(most));
            let load = most(load, 63);
            let export = most(export, 7);
            let number = match self.generation {
                Generation::Gfx11 | Generation::Gfx11_5 => {
                    load << 10 | most(shared, 63) << 4 | export
                }
                generation => {
                    let few = if generation == Generation::Gfx9 {
                        15
                    } else {
                        63
                    };
                    load >> 4 << 14 | most(shared, few) << 8 | export << 4 | load & 15
                }
            };
            before.push(AmdInstruction {
                details: Details::number(number),
                ..AmdInstruction::new(Opcode::SWaitcnt, None, &[])
            });
        }
        if let Some(count) = store {
            before.push(AmdInstruction {
                details: Details::number(i32::from(count)),
                ..AmdInstruction::new(Opcode::SWaitcntVscnt, None, &[])
            });
        }
    }

    fn started(&mut self, own: &AmdInstruction) {
        const SAMPLER: u8 = 1 << 1;
        const EXPORT: u8 = 1 << 2;
        const SHARED: u8 = 1 << 3;
        let results = |own: &AmdInstruction| -> Vec<(Unit, bool)> {
            own.result
                .into_iter()
                .flat_map(units)
                .map(|unit| (unit, false))
                .collect()
        };
        let (counter, kind, registers) = match own.opcode.format() {
            Format::Smem => (Counter::Scalar, UNORDERED, results(own)),
            Format::Sop1
                if matches!(own.opcode, Opcode::SSendmsgRtnB32 | Opcode::SSendmsgRtnB64) =>
            {
                (Counter::Scalar, UNORDERED, results(own))
            }
            Format::Ds => (Counter::Shared, SHARED, results(own)),
            Format::LdsDir => (Counter::Export, 1, results(own)),
            Format::Exp => {
                let read = own
                    .operands
                    .iter()
                    .filter_map(|operand| operand.register())
                    .flat_map(units)
                    .map(|unit| (unit, true))
                    .collect();
                (Counter::Export, EXPORT, read)
            }
            _ if !own.is_memory() => return,
            _ if own.result.is_none() => (Counter::Store, 1, Vec::new()),
            Format::Mimg if is_filtered(own.opcode) => {
                let kind = match self.generation {
                    Generation::Gfx9 => 1,
                    _ => SAMPLER,
                };
                (Counter::Sample, kind, results(own))
            }
            _ => (Counter::Load, 1, results(own)),
        };
        let counter = self.counter(counter);
        self.owed[counter].start(kind, registers.into_iter());
    }
}

impl Follower for Memory {
    fn meet(&mut self, other: &Self) -> bool {
        let mut is_changed = false;
        for (mine, theirs) in self.owed.iter_mut().zip(&other.owed) {
            is_changed |= mine.meet(theirs);
        }
        is_changed
    }

    fn pass(&mut self, own: &mut AmdInstruction, before: &mut Vec<AmdInstruction>) -> bool {
        let mut waits = [None; COUNTERS];
        let mut need = |counter: usize, left: u8| {
            let wait: &mut Option<u8> = &mut waits[counter];
            *wait = Some(wait.map_or(left, |known| known.min(left)));
        };
        let is_explicit = own.opcode == Opcode::PWaitMemory;
        if is_explicit {
            let asked = [
                (FOR_LOADS, Counter::Load),
                (FOR_LOADS, Counter::Sample),
                (FOR_STORES, Counter::Store),
                (FOR_SHARED, Counter::Shared),
            ];
            for (which, counter) in asked {
                let counter = self.counter(counter);
                if own.details.number & which != 0 && self.owed[counter].kinds != 0 {
                    need(counter, 0);
                }
            }
        }
        let waits_itself = own.opcode.format() == Format::Vinterp;
        own.registers(&mut |register, role| {
            let is_written = !matches!(role, Role::Use | Role::LateUse);
            for unit in units(register) {
                for (counter, owed) in self.owed.iter().enumerate() {
                    let is_done = waits_itself && counter == Counter::Export as usize;
                    if let Some(left) = owed.wait_for(unit, is_written)
                        && !(is_done && !is_written)
                    {
                        need(counter, left);
                    }
                }
            }
        });
        self.write_waits(waits, before);
        for (owed, wait) in self.owed.iter_mut().zip(waits) {
            if let Some(left) = wait {
                owed.waited(left);
            }
        }
        self.started(own);
        !is_explicit
    }
}

/// Why a later instruction may have to be kept away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    /// Written by the vector unit.
    ByVector,
    /// Data of a store of more than two words, still read.
    WideStore,
    M0,
    /// A mode register, by number.
    Mode,
}

/// The hazards of generation 9, which are a matter of counting instructions.
#[derive(Clone)]
struct Counted {
    since: BTreeMap<(Cause, Unit), u8>,
}

const LONGEST: u8 = 5;

impl Counted {
    fn need(&self, cause: Cause, unit: Unit, apart: u8) -> u8 {
        self.since
            .get(&(cause, unit))
            .map_or(0, |&since| apart.saturating_sub(since))
    }

    fn advance(&mut self, by: u8) {
        self.since.retain(|_, since| {
            *since += by;
            *since < LONGEST
        });
    }
}

const ANY: Unit = (u8::MAX, 0);

impl Follower for Counted {
    fn meet(&mut self, other: &Self) -> bool {
        let mut is_changed = false;
        for (&key, &since) in &other.since {
            let known = self.since.entry(key).or_insert_with(|| {
                is_changed = true;
                since
            });
            if since < *known {
                *known = since;
                is_changed = true;
            }
        }
        is_changed
    }

    fn pass(&mut self, own: &mut AmdInstruction, before: &mut Vec<AmdInstruction>) -> bool {
        let mut apart = 0;
        let reads_lane = matches!(own.opcode, Opcode::VReadlaneB32 | Opcode::VWritelaneB32);
        for (place, operand) in own.operands.iter().enumerate() {
            for unit in operand.register().into_iter().flat_map(units) {
                let is_scalar = unit.0 != VECTOR;
                apart = apart.max(match () {
                    () if own.details.across.is_some() && place == 0 => {
                        self.need(Cause::ByVector, unit, 2)
                    }
                    () if is_scalar && reads_lane && place == 1 => {
                        self.need(Cause::ByVector, unit, 4)
                    }
                    () if is_scalar && own.is_memory() => self.need(Cause::ByVector, unit, 5),
                    () => 0,
                });
            }
        }
        if own.opcode.format() == Format::Vintrp || own.opcode == Opcode::SSendmsg {
            apart = apart.max(self.need(Cause::M0, ANY, 1));
        }
        if matches!(own.opcode, Opcode::SGetregB32 | Opcode::SSetregB32) {
            apart = apart.max(self.need(Cause::Mode, ANY, 2));
        }
        let is_vector = own.is_vector_arithmetic();
        if is_vector {
            for unit in own.result.into_iter().flat_map(units) {
                apart = apart.max(self.need(Cause::WideStore, unit, 1));
            }
        }
        if apart > 0 {
            before.push(AmdInstruction {
                details: Details::number(i32::from(apart) - 1),
                ..AmdInstruction::new(Opcode::SNop, None, &[])
            });
            self.advance(apart);
        }
        self.advance(1);
        if is_vector {
            for unit in own.result.into_iter().chain(own.mask).flat_map(units) {
                self.since.insert((Cause::ByVector, unit), 0);
            }
        }
        if own.result == Some(M0) {
            self.since.insert((Cause::M0, ANY), 0);
        }
        if own.opcode == Opcode::SSetregB32 {
            self.since.insert((Cause::Mode, ANY), 0);
        }
        let data = own.operands.last().and_then(|operand| operand.register());
        if own.is_memory()
            && own.is_store()
            && let Some(data) = data
            && data.size > 2
        {
            for unit in units(data) {
                self.since.insert((Cause::WideStore, unit), 0);
            }
        }
        true
    }
}

/// Which registers earlier instructions left in a state that later ones must wait out, from
/// generation 10 on.
#[derive(Clone, PartialEq, Eq)]
struct Unsettled {
    generation: Generation,
    read_by_memory: BTreeSet<Unit>,
    read_by_scalar_memory: BTreeSet<Unit>,
    /// Shared or other memory was used; then a jump came.
    used_shared: bool,
    used_memory: bool,
    jumped_after_shared: bool,
    jumped_after_memory: bool,
    /// The instruction before changed the active lanes, or had a long list of addresses.
    has_changed_lanes: bool,
    had_long_address: bool,
    /// Vector registers written lately: how many vector and transcendental instructions ago,
    /// by which unit, and whether the active lanes changed since.
    written: BTreeMap<Unit, Written>,
    /// How many vector instructions ago each vector register was used.
    used: BTreeMap<Unit, u8>,
    /// Vector registers memory instructions may still be reading.
    given_to_memory: BTreeSet<Unit>,
    /// Scalar registers the vector unit read, and those written since, by each unit.
    read_by_vector: BTreeSet<Unit>,
    rewritten_by_scalar: BTreeSet<Unit>,
    rewritten_by_vector: BTreeSet<Unit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Written {
    vectors: u8,
    transcendentals: u8,
    is_transcendental: bool,
    is_before_change: bool,
}

/// `s_waitcnt_depctr` for all vector results, vector memory's sources, scalar results and
/// vector results in scalar registers.
const VECTOR_RESULTS: i32 = 0x0FFF;
const MEMORY_SOURCES: i32 = 0xFFE3;
const SCALAR_RESULTS: i32 = 0xFFFE;
const VECTOR_SCALAR_RESULTS: i32 = 0xF1FF;
/// The most vector instructions a result stays unsettled for.
const FORWARDED: u8 = 8;

impl Unsettled {
    fn new(generation: Generation) -> Self {
        Self {
            generation,
            read_by_memory: BTreeSet::new(),
            read_by_scalar_memory: BTreeSet::new(),
            used_shared: false,
            used_memory: false,
            jumped_after_shared: false,
            jumped_after_memory: false,
            has_changed_lanes: false,
            had_long_address: false,
            written: BTreeMap::new(),
            used: BTreeMap::new(),
            given_to_memory: BTreeSet::new(),
            read_by_vector: BTreeSet::new(),
            rewritten_by_scalar: BTreeSet::new(),
            rewritten_by_vector: BTreeSet::new(),
        }
    }

    fn settle(&mut self, what: i32, before: &mut Vec<AmdInstruction>) {
        before.push(AmdInstruction {
            details: Details::number(what),
            ..AmdInstruction::new(Opcode::SWaitcntDepctr, None, &[])
        });
        match what {
            VECTOR_RESULTS => self.written.clear(),
            MEMORY_SOURCES => {
                self.read_by_memory.clear();
                self.given_to_memory.clear();
            }
            SCALAR_RESULTS => self.rewritten_by_scalar.clear(),
            _ => self.rewritten_by_vector.clear(),
        }
    }

    fn first_of_ten(
        &mut self,
        own: &AmdInstruction,
        written: &[Unit],
        before: &mut Vec<AmdInstruction>,
    ) {
        let is_memory = own.is_memory();
        let is_shared = own.opcode.format() == Format::Ds;
        if !own.is_by_lane()
            && written
                .iter()
                .any(|unit| self.read_by_memory.contains(unit))
        {
            self.settle(MEMORY_SOURCES, before);
        }
        if own.is_vector_arithmetic() {
            let is_met = written
                .iter()
                .any(|unit| self.read_by_scalar_memory.contains(unit));
            if is_met {
                before.push(AmdInstruction::new(
                    Opcode::SMovB32,
                    Some(NULL),
                    &[Operand::small(0)],
                ));
                self.read_by_scalar_memory.clear();
            }
            self.read_by_memory.clear();
        }
        if is_memory && self.jumped_after_shared || is_shared && self.jumped_after_memory {
            before.push(AmdInstruction::new(Opcode::SWaitcntVscnt, None, &[]));
            self.used_shared = false;
            self.used_memory = false;
            self.jumped_after_shared = false;
            self.jumped_after_memory = false;
        }
        let reads_by = |own: &AmdInstruction| -> Vec<Unit> {
            let mut read = Vec::new();
            own.registers(&mut |register, role| {
                if role == Role::Use && register.file != VECTOR {
                    read.extend(units(register));
                }
            });
            read
        };
        if is_memory || is_shared {
            self.read_by_memory.extend(reads_by(own));
        }
        if own.opcode.format() == Format::Smem {
            self.read_by_scalar_memory.extend(reads_by(own));
        }
        self.used_memory |= is_memory;
        self.used_shared |= is_shared;
        if own.is_jump() {
            self.jumped_after_shared |= self.used_shared;
            self.jumped_after_memory |= self.used_memory;
        }
        let has_odd_offset = own.opcode.format() == Format::Mubuf && own.details.number & 6 != 0;
        if self.had_long_address && has_odd_offset {
            before.push(AmdInstruction::new(Opcode::SNop, None, &[]));
        }
    }

    fn vector_results(
        &mut self,
        own: &AmdInstruction,
        read: &[Unit],
        before: &mut Vec<AmdInstruction>,
    ) {
        let is_first = self.generation == Generation::Gfx11;
        if own.is_vector_arithmetic() && is_first {
            let known: Vec<Written> = read
                .iter()
                .filter_map(|unit| self.written.get(unit).copied())
                .collect();
            let is_late = known.iter().any(|written| {
                written.is_transcendental && written.vectors <= 5 && written.transcendentals <= 1
            });
            let is_split = known.iter().any(|written| written.is_before_change)
                && known.iter().any(|written| !written.is_before_change);
            if is_late || is_split {
                self.settle(VECTOR_RESULTS, before);
            }
        }
        if own.result == Some(EXEC) || own.opcode.changes_lanes() {
            for written in self.written.values_mut() {
                written.is_before_change = true;
            }
        }
    }

    fn scalar_results(
        &mut self,
        own: &AmdInstruction,
        read: &[Unit],
        written: &[Unit],
        before: &mut Vec<AmdInstruction>,
    ) {
        if read
            .iter()
            .any(|unit| self.rewritten_by_scalar.contains(unit))
        {
            self.settle(SCALAR_RESULTS, before);
        }
        if read
            .iter()
            .any(|unit| self.rewritten_by_vector.contains(unit))
        {
            self.settle(VECTOR_SCALAR_RESULTS, before);
        }
        let is_vector = own.is_vector_arithmetic() || own.is_by_lane();
        for &unit in written {
            if unit.0 != SCALAR || !self.read_by_vector.contains(&unit) {
                continue;
            }
            match is_vector {
                true => self.rewritten_by_vector.insert(unit),
                false => self.rewritten_by_scalar.insert(unit),
            };
        }
        if is_vector {
            let scalars = read.iter().filter(|unit| unit.0 == SCALAR);
            self.read_by_vector.extend(scalars.copied());
        }
    }

    fn count(&mut self, own: &AmdInstruction, read: &[Unit], written: &[Unit]) {
        let is_transcendental = is_transcendental(own.opcode);
        if !own.is_vector_arithmetic() {
            if own.is_memory() || own.opcode.format() == Format::Ds {
                let given = read.iter().filter(|unit| unit.0 == VECTOR);
                self.given_to_memory.extend(given.copied());
            }
            return;
        }
        for one in self.written.values_mut() {
            one.vectors += 1;
            one.transcendentals += u8::from(is_transcendental);
        }
        self.written.retain(|_, one| one.vectors <= FORWARDED);
        for since in self.used.values_mut() {
            *since += 1;
        }
        self.used.retain(|_, since| *since < 15);
        for &unit in read.iter().chain(written) {
            if unit.0 == VECTOR {
                self.used.insert(unit, 0);
            }
        }
        for &unit in written {
            let one = Written {
                vectors: 0,
                transcendentals: 0,
                is_transcendental,
                is_before_change: false,
            };
            if unit.0 == VECTOR {
                self.written.insert(unit, one);
            }
        }
    }
}

impl Follower for Unsettled {
    fn meet(&mut self, other: &Self) -> bool {
        let old = self.clone();
        self.read_by_memory.extend(&other.read_by_memory);
        self.read_by_scalar_memory
            .extend(&other.read_by_scalar_memory);
        self.used_shared |= other.used_shared;
        self.used_memory |= other.used_memory;
        self.jumped_after_shared |= other.jumped_after_shared;
        self.jumped_after_memory |= other.jumped_after_memory;
        self.has_changed_lanes |= other.has_changed_lanes;
        self.had_long_address |= other.had_long_address;
        for (&unit, &theirs) in &other.written {
            let mine = self.written.entry(unit).or_insert(theirs);
            mine.vectors = mine.vectors.min(theirs.vectors);
            mine.transcendentals = mine.transcendentals.min(theirs.transcendentals);
            mine.is_transcendental |= theirs.is_transcendental;
            mine.is_before_change |= theirs.is_before_change;
        }
        for (&unit, &theirs) in &other.used {
            let mine = self.used.entry(unit).or_insert(theirs);
            *mine = (*mine).min(theirs);
        }
        self.given_to_memory.extend(&other.given_to_memory);
        self.read_by_vector.extend(&other.read_by_vector);
        self.rewritten_by_scalar.extend(&other.rewritten_by_scalar);
        self.rewritten_by_vector.extend(&other.rewritten_by_vector);
        *self != old
    }

    fn pass(&mut self, own: &mut AmdInstruction, before: &mut Vec<AmdInstruction>) -> bool {
        const FEW_ADDRESSES: usize = 3 + 1 + 4;
        let mut read = Vec::new();
        let mut written = Vec::new();
        own.registers(&mut |register, role| {
            if role != Role::Define && role != Role::EarlyDefine {
                read.extend(units(register));
            }
            if role != Role::Use && role != Role::LateUse {
                written.extend(units(register));
            }
        });
        let has_long_address =
            own.opcode.format() == Format::Mimg && own.operands.len() > FEW_ADDRESSES;
        if has_long_address && self.has_changed_lanes && self.generation < Generation::Gfx11 {
            before.push(AmdInstruction::new(Opcode::SNop, None, &[]));
        }
        if self.generation == Generation::Gfx10 {
            self.first_of_ten(own, &written, before);
        }
        if self.generation >= Generation::Gfx11 {
            if own.opcode == Opcode::LdsParamLoad {
                let since = written
                    .iter()
                    .filter_map(|unit| self.used.get(unit).copied())
                    .min();
                own.details.distance = since.unwrap_or(15);
                if self.generation < Generation::Gfx12
                    && written
                        .iter()
                        .any(|unit| self.given_to_memory.contains(unit))
                {
                    self.settle(MEMORY_SOURCES, before);
                }
            }
            self.vector_results(own, &read, before);
            self.count(own, &read, &written);
        }
        if self.generation == Generation::Gfx12 {
            self.scalar_results(own, &read, &written, before);
        }
        let is_scalar = !own.is_by_lane();
        self.has_changed_lanes =
            is_scalar && (own.result == Some(EXEC) || own.opcode.changes_lanes());
        self.had_long_address = has_long_address;
        true
    }
}

/// Puts every wait into `program`, whose registers are allocated.
pub(super) fn add_waits(program: &mut Program<AmdInstruction>, generation: Generation) {
    let memory = Memory {
        generation,
        owed: Default::default(),
    };
    follow(program, memory);
    if generation == Generation::Gfx9 {
        let start = Counted {
            since: BTreeMap::new(),
        };
        follow(program, start);
        return;
    }
    follow(program, Unsettled::new(generation));
    for block in &mut program.blocks {
        add_groups(block);
        if generation >= Generation::Gfx11 {
            add_delays(block);
        }
    }
}

/// The kind of loads that may be started together.
fn group_of(step: &Step<AmdInstruction>) -> Option<Format> {
    let Step::Own(own) = step else {
        return None;
    };
    let is_load = own.result.is_some() && !own.is_atomic() && !own.is_store();
    match own.opcode.format() {
        Format::Smem if own.opcode != Opcode::SMemtime => Some(Format::Smem),
        format @ (Format::Mubuf | Format::Global | Format::Mimg) if is_load => Some(format),
        _ => None,
    }
}

/// Says which loads the GPU should start one right after another.
fn add_groups(block: &mut crate::machine::Block<AmdInstruction>) {
    const MOST: usize = 32;
    let steps = core::mem::take(&mut block.steps);
    let mut at = 0;
    while at < steps.len() {
        let group = group_of(&steps[at]);
        let count = match group {
            Some(_) => steps[at..]
                .iter()
                .take(MOST)
                .take_while(|step| group_of(step) == group)
                .count(),
            None => 1,
        };
        if count > 1 {
            block.steps.push(Step::Own(AmdInstruction {
                details: Details::number(count as i32 - 1),
                ..AmdInstruction::new(Opcode::SClause, None, &[])
            }));
        }
        block.steps.extend_from_slice(&steps[at..at + count]);
        at += count;
    }
}

/// Which instruction before made a register's value.
#[derive(Clone, Copy)]
enum Maker {
    Vector(u8),
    Transcendental(u8),
    Scalar(u8),
}

/// Tells the GPU how long a vector instruction waits for its arguments, so that it runs another
/// wave meanwhile.
fn add_delays(block: &mut crate::machine::Block<AmdInstruction>) {
    let mut makers: BTreeMap<Unit, Maker> = BTreeMap::new();
    let steps = core::mem::take(&mut block.steps);
    for step in steps {
        let Step::Own(own) = &step else {
            continue;
        };
        let is_vector = own.is_vector_arithmetic();
        let mut delays: Vec<i32> = Vec::new();
        if is_vector {
            own.registers(&mut |register, role| {
                if role == Role::Define || register.file == FLAGS && register != EXEC {
                    return;
                }
                for unit in units(register) {
                    let delay = match makers.get(&unit) {
                        Some(&Maker::Vector(since @ 0..=3)) => 1 + i32::from(since),
                        Some(&Maker::Transcendental(since @ 0..=2)) => 5 + i32::from(since),
                        Some(&Maker::Scalar(since @ 0..=2)) => 9 + i32::from(since),
                        _ => continue,
                    };
                    if !delays.contains(&delay) {
                        delays.push(delay);
                    }
                }
            });
        }
        delays.sort_unstable();
        let number = match delays[..] {
            [] => None,
            [one] => Some(one),
            [first, second, ..] => Some(first | second << 7),
        };
        if let Some(number) = number {
            block.steps.push(Step::Own(AmdInstruction {
                details: Details::number(number),
                ..AmdInstruction::new(Opcode::SDelayAlu, None, &[])
            }));
        }
        let is_slow = is_transcendental(own.opcode);
        let is_scalar = matches!(
            own.opcode.format(),
            Format::Sop1 | Format::Sop2 | Format::Sopc | Format::Sopk
        );
        makers.retain(|_, maker| {
            let since = match maker {
                Maker::Vector(since) if is_vector && !is_slow => since,
                Maker::Transcendental(since) if is_slow => since,
                Maker::Scalar(since) => since,
                _ => return true,
            };
            *since += 1;
            *since < 4
        });
        own.registers(&mut |register, role| {
            if matches!(role, Role::Use | Role::LateUse) || register == SCC {
                return;
            }
            for unit in units(register) {
                let maker = match (is_vector, is_slow, is_scalar) {
                    (true, true, _) => Maker::Transcendental(0),
                    (true, false, _) => Maker::Vector(0),
                    (false, _, true) => Maker::Scalar(0),
                    _ => {
                        makers.remove(&unit);
                        continue;
                    }
                };
                makers.insert(unit, maker);
            }
        });
        block.steps.push(step);
    }
}
