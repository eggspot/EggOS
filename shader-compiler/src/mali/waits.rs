//! Puts in what the hardware leaves to the compiler: the waits for what other units do in their
//! own time, and where lanes that went different ways meet.

use super::instruction::{After, MaliInstruction, Memory, Opcode, VECTOR};
use crate::machine::follow::{Follower, follow};
use crate::machine::{Instruction, Program, Register, Step};
use alloc::vec::Vec;

const UNITS: usize = 64;
/// The slots that messages of all kinds are counted in.
const SLOTS: u8 = 3;
const ALL_SLOTS: u8 = (1 << SLOTS) - 1;
/// The slot of the tests a fragment ends with.
const TEST_SLOT: u8 = 0;
const BARRIER_SLOT: u8 = 7;
/// Stands for a wait for the inputs still under way, before it is known which slots these have.
const WAIT_FOR_INPUTS: After = After::Wait(0);

/// The kinds of memory whose accesses are kept in order.
const KINDS: usize = 3;

const fn kind_of(memory: Memory) -> Option<usize> {
    match memory {
        Memory::Global => Some(0),
        Memory::Shared => Some(1),
        Memory::Scratch => Some(2),
        Memory::Placing | Memory::Varying => None,
    }
}

/// The memory an instruction touches, and whether it changes it.
const fn touched(opcode: Opcode) -> Option<(usize, bool)> {
    let (memory, changes) = match opcode {
        Opcode::Load(memory, _) => (memory, false),
        Opcode::Store(memory, _) | Opcode::Atomic { memory, .. } => (memory, true),
        Opcode::ReadTexel(_) | Opcode::LoadConverted(_) | Opcode::Sample(_) => {
            (Memory::Global, false)
        }
        Opcode::StoreConverted(_) => (Memory::Global, true),
        _ => return None,
    };
    match kind_of(memory) {
        Some(kind) => Some((kind, changes)),
        None => None,
    }
}

/// Which slots have something under way: a bit each.
#[derive(Clone, PartialEq, Eq)]
struct Board {
    units: [u8; UNITS],
    loads: [u8; KINDS],
    stores: [u8; KINDS],
    inputs: u8,
}

fn units_of(register: Register) -> core::ops::Range<usize> {
    debug_assert_eq!(register.file, VECTOR);
    let first = usize::from(register.at());
    first..first + usize::from(register.size)
}

impl Board {
    const IDLE: Self = Self {
        units: [0; UNITS],
        loads: [0; KINDS],
        stores: [0; KINDS],
        inputs: 0,
    };

    fn masks(&mut self) -> impl Iterator<Item = &mut u8> {
        self.units
            .iter_mut()
            .chain(&mut self.loads)
            .chain(&mut self.stores)
            .chain(core::iter::once(&mut self.inputs))
    }

    fn wait_for(&mut self, slots: u8) {
        for mask in self.masks() {
            *mask &= !slots;
        }
    }

    /// The slots `own` must wait for.
    fn need(&self, own: &MaliInstruction) -> u8 {
        let mut need = 0;
        own.registers(&mut |register, _| {
            for unit in units_of(register) {
                need |= self.units[unit];
            }
        });
        if let Some((kind, changes)) = touched(own.opcode) {
            need |= self.stores[kind];
            if changes {
                need |= self.loads[kind];
            }
        }
        if own.opcode.is_input() {
            need |= self.inputs;
        }
        need
    }

    fn start(&mut self, own: &MaliInstruction) {
        let slot = 1 << own.slot;
        if let Some(result) = own.result {
            for unit in units_of(result) {
                self.units[unit] |= slot;
            }
        }
        if let Some((kind, changes)) = touched(own.opcode) {
            match changes {
                true => self.stores[kind] |= slot,
                false => self.loads[kind] |= slot,
            }
        }
        if own.opcode.is_input() {
            self.inputs |= slot;
        }
    }
}

impl Follower<MaliInstruction> for Board {
    fn meet(&mut self, other: &Self) -> bool {
        let before = self.clone();
        let mut other = other.clone();
        for (mask, more) in self.masks().zip(other.masks()) {
            *mask |= *more;
        }
        *self != before
    }

    fn pass(&mut self, own: &mut MaliInstruction, before: &mut Vec<MaliInstruction>) -> bool {
        if own.opcode == Opcode::Nothing && own.after == WAIT_FOR_INPUTS {
            let inputs = self.inputs;
            own.after = After::Wait(inputs);
            self.wait_for(inputs);
            return inputs != 0;
        }
        let drained = match own.opcode {
            Opcode::TestCoverage | Opcode::WriteDepth { .. } => Some(After::WaitForTests),
            Opcode::Blend { .. } | Opcode::MeetWorkgroup => Some(After::WaitForAll),
            _ => None,
        };
        if let Some(after) = drained {
            before.push(MaliInstruction::pause(after));
            self.wait_for(ALL_SLOTS);
        }
        let need = self.need(own);
        if need != 0 {
            before.push(MaliInstruction::pause(After::Wait(need)));
            self.wait_for(need);
        }
        match own.opcode {
            Opcode::Nothing if own.after != After::Nothing => self.wait_for(ALL_SLOTS),
            Opcode::MeetWorkgroup => own.after = After::WaitForAll,
            Opcode::TestCoverage | Opcode::WriteDepth { .. } => {
                own.after = After::Wait(1 << TEST_SLOT);
            }
            Opcode::Blend { .. } => {}
            opcode if opcode.is_message() => self.start(own),
            _ => {}
        }
        true
    }
}

/// Gives each message a slot.
fn give_slots(program: &mut Program<MaliInstruction>) {
    let mut next = 0;
    for step in program.blocks.iter_mut().flat_map(|block| &mut block.steps) {
        let Step::Own(own) = step else {
            continue;
        };
        match own.opcode {
            Opcode::MeetWorkgroup => own.slot = BARRIER_SLOT,
            opcode if opcode.is_test() => own.slot = TEST_SLOT,
            opcode if opcode.is_message() => {
                own.slot = next;
                next = (next + 1) % SLOTS;
            }
            _ => {}
        }
    }
}

fn is_jump(step: &Step<MaliInstruction>) -> bool {
    matches!(step, Step::Own(own) if own.opcode.is_jump())
}

/// Has every block with inputs wait for them before it ends.
fn end_inputs(program: &mut Program<MaliInstruction>) {
    let is_input =
        |step: &Step<MaliInstruction>| matches!(step, Step::Own(own) if own.opcode.is_input());
    for block in &mut program.blocks {
        if !block.steps.iter().any(is_input) {
            continue;
        }
        let end = match block.steps.last() {
            Some(last) if is_jump(last) => block.steps.len() - 1,
            _ => block.steps.len(),
        };
        let wait = MaliInstruction::pause(WAIT_FOR_INPUTS);
        block.steps.insert(end, Step::Own(wait));
    }
}

/// One wait for two, where there is one.
const fn both(a: After, b: After) -> Option<After> {
    Some(match (a, b) {
        (After::Nothing, other) | (other, After::Nothing) => other,
        (After::Wait(a), After::Wait(b)) => After::Wait(a | b),
        (After::WaitForAll, After::Wait(_) | After::WaitForTests | After::WaitForAll)
        | (After::Wait(_) | After::WaitForTests, After::WaitForAll) => After::WaitForAll,
        (After::WaitForTests, After::Wait(_) | After::WaitForTests)
        | (After::Wait(_), After::WaitForTests) => After::WaitForTests,
        _ => return None,
    })
}

/// Has the instruction before a pause wait itself.
fn fold_pauses(steps: &mut Vec<Step<MaliInstruction>>) {
    let mut kept: Vec<Step<MaliInstruction>> = Vec::with_capacity(steps.len());
    for step in steps.drain(..) {
        if let Step::Own(own) = &step
            && own.opcode == Opcode::Nothing
            && let Some(Step::Own(last)) = kept.last_mut()
            && last.opcode.length() == 1
            && let Some(after) = both(last.after, own.after)
        {
            last.after = after;
            continue;
        }
        kept.push(step);
    }
    *steps = kept;
}

/// Ends the lanes where nothing follows, and has them meet where others come from elsewhere.
fn mark_ends(program: &mut Program<MaliInstruction>) {
    let mut comers = alloc::vec![0u32; program.blocks.len()];
    for next in program.blocks.iter().flat_map(|block| &block.next) {
        comers[*next as usize] += 1;
    }
    for block in &mut program.blocks {
        let after = match block.next.is_empty() {
            true => After::End,
            false if block.next.iter().any(|&next| comers[next as usize] > 1) => After::Meet,
            false => continue,
        };
        match block.steps.last_mut() {
            Some(Step::Own(last)) if last.after == After::Nothing => last.after = after,
            _ => block.steps.push(Step::Own(MaliInstruction::pause(after))),
        }
    }
}

/// Has every instruction of `program`, whose registers are allocated, wait for what it needs.
pub(super) fn put_waits(program: &mut Program<MaliInstruction>) {
    give_slots(program);
    end_inputs(program);
    follow(program, Board::IDLE);
    for block in &mut program.blocks {
        fold_pauses(&mut block.steps);
    }
    mark_ends(program);
}
