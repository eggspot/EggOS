//! Puts in what the hardware leaves to the compiler: the cycles between arithmetic and what
//! reads it, and the waits for everything that takes as long as it likes.

use super::Generation;
use super::instruction::{
    ADDRESS, AdrenoInstruction, NOWHERE, Opcode, Operand, PREDICATE, SHARED, Three, VECTOR,
};
use crate::machine::follow::{Follower, follow};
use crate::machine::{Instruction, Program, Register, Role, Step};
use alloc::vec::Vec;

const VECTOR_UNITS: usize = 256;
const SHARED_UNITS: usize = 32;
const NAMED_UNITS: usize = 4;
const UNITS: usize = VECTOR_UNITS + SHARED_UNITS + NAMED_UNITS * 2;

/// Whether a unit was last written as a word or as a half.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    Whole,
    Half,
    Either,
}

/// What is under way in one unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Unit {
    /// The cycles until arithmetic can read it, and until everything else can.
    quick: u8,
    others: u8,
    written: Written,
    /// Whether the slower arithmetic, or a texture or global memory, has yet to write it.
    is_slow: bool,
    is_far: bool,
    /// Whether something slow has yet to read it.
    is_read: bool,
}

impl Unit {
    const READY: Self = Self {
        quick: 0,
        others: 0,
        written: Written::Either,
        is_slow: false,
        is_far: false,
        is_read: false,
    };
}

#[derive(Clone)]
struct Board {
    /// Cycles from arithmetic to arithmetic, to everything else, and how many less the last
    /// operand of a product and a sum needs.
    quick: u8,
    others: u8,
    late: u8,
    units: Vec<Unit>,
}

fn units_of(register: Register) -> core::ops::Range<usize> {
    let start = match register.file {
        VECTOR => 0,
        SHARED => VECTOR_UNITS,
        PREDICATE => VECTOR_UNITS + SHARED_UNITS,
        _ => VECTOR_UNITS + SHARED_UNITS + NAMED_UNITS,
    };
    let first = start + usize::from(register.at());
    first..first + usize::from(register.size)
}

/// What an instruction must wait for.
#[derive(Default)]
struct Need {
    cycles: u8,
    for_slow: bool,
    for_far: bool,
}

impl Board {
    fn new(generation: Generation) -> Self {
        let (quick, others, late) = match generation {
            Generation::Adreno6 | Generation::Adreno6Late => (3, 6, 2),
            _ => (2, 5, 1),
        };
        Self {
            quick,
            others,
            late,
            units: alloc::vec![Unit::READY; UNITS],
        }
    }

    /// The cycles before `own` can read `operand`, its number `place`.
    fn cycles_for(&self, own: &AdrenoInstruction, place: usize, operand: Operand) -> u8 {
        let Some(register) = operand.register() else {
            return 0;
        };
        if own.opcode == Opcode::End {
            return 0;
        }
        let is_late = place == 2
            && matches!(
                own.opcode,
                Opcode::Three(Three::MultiplyAdd | Three::HalfMultiplyAdd | Three::AddUpperProduct)
            );
        let size = if operand.is_half {
            Written::Half
        } else {
            Written::Whole
        };
        units_of(register)
            .map(|at| {
                let unit = &self.units[at];
                if !own.opcode.is_quick() {
                    return unit.others;
                }
                let left = match unit.written == size {
                    true => unit.quick,
                    false => unit.others,
                };
                left.saturating_sub(if is_late { self.late } else { 0 })
            })
            .max()
            .unwrap_or(0)
    }

    fn need(&self, own: &AdrenoInstruction) -> Need {
        let mut need = Need::default();
        for (place, &operand) in own.operands.iter().enumerate() {
            need.cycles = need.cycles.max(self.cycles_for(own, place, operand));
        }
        own.registers(&mut |register, role| {
            for at in units_of(register) {
                let unit = &self.units[at];
                need.for_slow |= unit.is_slow;
                need.for_far |= unit.is_far;
                if !matches!(role, Role::Use | Role::LateUse) {
                    need.for_slow |= unit.is_read;
                }
                if matches!(register.file, PREDICATE | ADDRESS) && role == Role::Use {
                    need.cycles = need.cycles.max(unit.others);
                }
            }
        });
        match own.opcode {
            Opcode::EndOnce | Opcode::Fence(_) | Opcode::MeetWorkgroup | Opcode::DropCached => {
                need.for_slow = true;
                need.for_far = true;
            }
            _ => {}
        }
        need
    }

    fn wait_for_slow(&mut self) {
        for unit in &mut self.units {
            unit.is_slow = false;
            unit.is_read = false;
        }
    }

    fn wait_for_far(&mut self) {
        for unit in &mut self.units {
            unit.is_far = false;
        }
    }

    fn pass_cycles(&mut self, count: u8) {
        for unit in &mut self.units {
            unit.quick = unit.quick.saturating_sub(count);
            unit.others = unit.others.saturating_sub(count);
        }
    }

    /// Notes what `own` leaves under way.
    fn start(&mut self, own: &AdrenoInstruction) {
        let opcode = own.opcode;
        let (is_quick, is_far) = (opcode.is_quick(), opcode.is_far());
        let is_answer = matches!(opcode, Opcode::Swap | Opcode::ChangeTexel(..));
        own.registers(&mut |register, role| {
            for at in units_of(register) {
                let unit = &mut self.units[at];
                if matches!(role, Role::Use | Role::LateUse) {
                    unit.is_read |= !is_quick && !opcode.is_jump();
                    continue;
                }
                let is_shared = register.file == SHARED;
                *unit = Unit {
                    quick: if is_quick { self.quick } else { 0 },
                    others: if is_quick { self.others } else { 0 },
                    written: match own.is_half_result && !is_answer {
                        true => Written::Half,
                        false => Written::Whole,
                    },
                    is_slow: !is_far && (!is_quick || is_shared),
                    is_far,
                    is_read: false,
                };
            }
        });
    }
}

impl Follower<AdrenoInstruction> for Board {
    fn meet(&mut self, other: &Self) -> bool {
        let mut is_changed = false;
        for (unit, other) in self.units.iter_mut().zip(&other.units) {
            let met = Unit {
                quick: unit.quick.max(other.quick),
                others: unit.others.max(other.others),
                written: match unit.written == other.written {
                    true => unit.written,
                    false => Written::Either,
                },
                is_slow: unit.is_slow || other.is_slow,
                is_far: unit.is_far || other.is_far,
                is_read: unit.is_read || other.is_read,
            };
            is_changed |= met != *unit;
            *unit = met;
        }
        is_changed
    }

    fn pass(&mut self, own: &mut AdrenoInstruction, before: &mut Vec<AdrenoInstruction>) -> bool {
        const MOST_AT_ONCE: u8 = 6;
        let need = self.need(own);
        let mut left = need.cycles;
        while left > 0 {
            let now = left.min(MOST_AT_ONCE);
            before.push(AdrenoInstruction::new(Opcode::Nothing(now - 1), None, &[]));
            left -= now;
        }
        self.pass_cycles(need.cycles);
        if need.for_slow {
            if own.opcode.is_message() {
                let mut wait = AdrenoInstruction::new(Opcode::Nothing(0), None, &[]);
                wait.waits.for_slow = true;
                before.push(wait);
                self.pass_cycles(1);
            } else {
                own.waits.for_slow = true;
            }
            self.wait_for_slow();
        }
        if need.for_far {
            own.waits.for_far = true;
            self.wait_for_far();
        }
        self.pass_cycles(1);
        self.start(own);
        true
    }
}

/// Lets cycles pass within the arithmetic before them, which has room for three.
fn fold_rests(steps: &mut Vec<Step<AdrenoInstruction>>) {
    const MOST: u8 = 3;
    let mut kept: Vec<Step<AdrenoInstruction>> = Vec::with_capacity(steps.len());
    for step in steps.drain(..) {
        if let Step::Own(own) = &step
            && let Opcode::Nothing(more) = own.opcode
            && !own.waits.for_slow
            && let Some(Step::Own(last)) = kept.last_mut()
            && matches!(
                last.opcode,
                Opcode::Two(_) | Opcode::Compare(..) | Opcode::Three(_)
            )
            && last.waits.rest + more < MOST
        {
            last.waits.rest += more + 1;
            continue;
        }
        kept.push(step);
    }
    *steps = kept;
}

/// Waits right after each question for an image's size, whose answer comes in its own time.
fn wait_for_sizes(steps: &mut Vec<Step<AdrenoInstruction>>) {
    let mut kept = Vec::with_capacity(steps.len());
    for step in steps.drain(..) {
        let is_size = matches!(&step, Step::Own(own)
            if matches!(own.opcode, Opcode::ImageSize(_)));
        kept.push(step);
        if is_size {
            let mut wait = AdrenoInstruction::new(Opcode::Nothing(0), None, &[]);
            wait.waits.for_slow = true;
            kept.push(Step::Own(wait));
        }
    }
    *steps = kept;
}

/// Says after which input the hardware can let go of them all. An input that isn't
/// interpolated can't say so itself.
fn end_inputs(program: &mut Program<AdrenoInstruction>) {
    let is_input = |step: &Step<AdrenoInstruction>| {
        matches!(step, Step::Own(own)
            if matches!(own.opcode, Opcode::Interpolate | Opcode::Flat))
    };
    for block in program.blocks.iter_mut().rev() {
        let Some(last) = block.steps.iter().rposition(is_input) else {
            continue;
        };
        if let Step::Own(own) = &mut block.steps[last]
            && own.opcode == Opcode::Interpolate
        {
            own.is_last_input = true;
            return;
        }
        let weights = Operand::of(Register::fixed(VECTOR, 0, 2));
        let mut end = AdrenoInstruction::new(Opcode::Interpolate, Some(NOWHERE), &[weights]);
        end.is_last_input = true;
        block.steps.insert(last + 1, Step::Own(end));
        return;
    }
}

/// Marks where lanes that went another way may join.
fn mark_meetings(program: &mut Program<AdrenoInstruction>) {
    let goals: Vec<u32> = program
        .blocks
        .iter()
        .flat_map(|block| &block.steps)
        .filter_map(|step| match step {
            Step::Own(own) => own.goal,
            Step::Moves(_) => None,
        })
        .collect();
    for goal in goals {
        let mut after = program.blocks[goal as usize..].iter_mut();
        let first = after.find_map(|block| block.steps.first_mut());
        if let Some(Step::Own(own)) = first {
            own.waits.is_met = true;
        }
    }
}

/// Has every instruction of `program`, whose registers are allocated, wait for what it needs.
pub(super) fn put_waits(program: &mut Program<AdrenoInstruction>, generation: Generation) {
    end_inputs(program);
    follow(program, Board::new(generation));
    for block in &mut program.blocks {
        fold_rests(&mut block.steps);
        wait_for_sizes(&mut block.steps);
    }
    mark_meetings(program);
}

/// How many places lanes can wait at to join at the same time, at most: for each block, those
/// ahead that a jump from before it goes to.
pub(super) fn most_parted(program: &Program<AdrenoInstruction>) -> u8 {
    let mut jumps: Vec<(u32, u32)> = Vec::new();
    for (from, block) in (0..).zip(&program.blocks) {
        for step in &block.steps {
            if let Step::Own(own) = step
                && let Some(goal) = own.goal
            {
                jumps.push((from, goal));
            }
        }
    }
    let rounds: Vec<(u32, u32)> = jumps
        .iter()
        .filter(|(from, goal)| goal <= from)
        .map(|&(from, goal)| (goal, from))
        .collect();
    let mut is_changed = true;
    while core::mem::take(&mut is_changed) {
        for (from, goal) in &mut jumps {
            for &(head, end) in &rounds {
                if head < *from && *from <= end && end < *goal {
                    *from = head;
                    is_changed = true;
                }
            }
        }
    }
    let most = (0..crate::ir::number(program.blocks.len()))
        .map(|block| {
            let mut ahead: Vec<u32> = jumps
                .iter()
                .filter(|(from, goal)| *goal > block && *from <= block)
                .map(|&(_, goal)| goal)
                .collect();
            ahead.sort_unstable();
            ahead.dedup();
            ahead.len()
        })
        .max()
        .unwrap_or(0);
    most.min(u8::MAX.into()) as u8
}
