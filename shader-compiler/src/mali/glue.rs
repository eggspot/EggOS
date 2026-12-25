//! What the shared register allocator and scheduler need to know about Mali's GPUs.

use super::instruction::{
    Clamp, Data, From, Logic, MaliInstruction, Memory, Number, Opcode, Operand, Shift, Special, Two,
};
use crate::machine::allocate::{Mover, Scratch};
use crate::machine::clean::{count_reads, virtual_of};
use crate::machine::schedule::{Order, Timing};
use crate::machine::{File, Program, Register, Source, Step};
use alloc::vec::Vec;

/// The bytes of scratch memory a stored register can be named in.
pub(super) const MOST_SCRATCH: u32 = 1 << 15;

pub(super) const fn files(units: u16) -> [File; 1] {
    [File {
        units,
        is_uniform: false,
    }]
}

/// Moves, stores and loads registers.
pub(super) struct MaliMover {
    /// Where in an invocation's scratch memory the stored registers start.
    pub scratch_start: u32,
}

impl MaliMover {
    /// The parts of a register that one message moves each, and where they are stored.
    fn parts(&self, slot: u32, register: Register) -> impl Iterator<Item = (Register, i32)> {
        const MOST: u8 = 4;
        let start = self.scratch_start + slot * 4;
        (0..register.size).step_by(MOST.into()).map(move |first| {
            let count = MOST.min(register.size - first);
            let place = start + u32::from(first) * 4;
            (register.part(first, count), place as i32)
        })
    }
}

/// A word put in a register.
fn moved(to: Register, from: Source) -> MaliInstruction {
    match from {
        Source::Register(from) => {
            MaliInstruction::new(Opcode::Move, Some(to), &[Operand::of(from)])
        }
        Source::Bits(bits) => match super::instruction::small_constant(bits) {
            Some(_) => MaliInstruction::new(Opcode::Move, Some(to), &[Operand::word(bits)]),
            None => {
                MaliInstruction::new(Opcode::AddImmediate, Some(to), &[Operand::ZERO]).with(bits)
            }
        },
    }
}

const PLACE: Operand = Operand::special(Special::Scratch);

impl Mover<MaliInstruction> for MaliMover {
    fn move_to(&mut self, to: Register, from: Source, steps: &mut Vec<MaliInstruction>) {
        for at in 0..to.size {
            let from = match from {
                Source::Register(from) => Source::Register(from.part(at, 1)),
                Source::Bits(bits) if at == 0 => Source::Bits(bits),
                Source::Bits(_) => Source::Bits(0),
            };
            steps.push(moved(to.part(at, 1), from));
        }
    }

    fn swap(&mut self, a: Register, b: Register, steps: &mut Vec<MaliInstruction>) {
        let differ = Opcode::Logic {
            logic: Logic::Xor,
            shift: Shift::Left,
            is_wide: false,
            turns_last: false,
            turns_result: false,
        };
        let operands = [Operand::of(a), Operand::count(0), Operand::of(b)];
        for to in [a, b, a] {
            steps.push(MaliInstruction::new(differ, Some(to), &operands));
        }
    }

    fn store(
        &mut self,
        slot: u32,
        from: Register,
        _virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<MaliInstruction>>,
    ) {
        steps.extend(self.parts(slot, from).map(|(part, place)| {
            let opcode = Opcode::Store(Memory::Scratch, Data::Words);
            let own = MaliInstruction::new(opcode, None, &[PLACE]);
            Step::Own(own.at(place).handing(part))
        }));
    }

    fn load(
        &mut self,
        slot: u32,
        to: Register,
        _virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<MaliInstruction>>,
    ) {
        steps.extend(self.parts(slot, to).map(|(part, place)| {
            let opcode = Opcode::Load(Memory::Scratch, Data::Words);
            Step::Own(MaliInstruction::new(opcode, Some(part), &[PLACE]).at(place))
        }));
    }
}

/// How long instructions take, roughly, and which keep their order.
pub(super) struct MaliTiming;

const GLOBAL: u8 = 1;
const SHARED: u8 = 1 << 1;
const SCRATCH: u8 = 1 << 2;
const LIVE_LANES: u8 = 1 << 3;
const INPUTS: u8 = 1 << 4;

const fn kind_of(memory: Memory) -> u8 {
    match memory {
        Memory::Global => GLOBAL,
        Memory::Shared => SHARED,
        Memory::Scratch => SCRATCH,
        Memory::Placing | Memory::Varying => 0,
    }
}

impl Timing<MaliInstruction> for MaliTiming {
    fn latency(&self, instruction: &MaliInstruction) -> u32 {
        const TEXTURE: u32 = 40;
        const MESSAGE: u32 = 20;
        match instruction.opcode {
            Opcode::Sample(_) => TEXTURE,
            opcode if opcode.is_message() => MESSAGE,
            _ => 1,
        }
    }

    fn order(&self, instruction: &MaliInstruction) -> Order {
        let reads = |kind: u8| Order {
            reads: kind,
            writes: 0,
        };
        let writes = |kind: u8| Order {
            reads: LIVE_LANES,
            writes: kind,
        };
        match instruction.opcode {
            Opcode::Load(memory, _) => reads(kind_of(memory)),
            Opcode::Store(memory, _) | Opcode::Atomic { memory, .. } => writes(kind_of(memory)),
            Opcode::ReadTexel(_) | Opcode::LoadConverted(_) => reads(GLOBAL),
            Opcode::Sample(_) => reads(GLOBAL),
            Opcode::StoreConverted(_) => writes(GLOBAL),
            Opcode::GiveUp(_) => Order {
                reads: GLOBAL,
                writes: LIVE_LANES,
            },
            Opcode::Ballot => reads(LIVE_LANES),
            opcode if opcode.is_input() => writes(INPUTS),
            opcode if opcode.is_test() => Order::FENCE,
            Opcode::Nothing | Opcode::MeetWorkgroup | Opcode::Clock => Order::FENCE,
            _ => Order::default(),
        }
    }

    fn is_jump(&self, instruction: &MaliInstruction) -> bool {
        instruction.opcode.is_jump()
    }
}

/// Has the instruction that computes a number keep it between two others itself, where the next
/// one did only that.
pub(super) fn fold_clamps(program: &mut Program<MaliInstruction>) {
    let reads = count_reads(program);
    for block in &mut program.blocks {
        let mut index = 0;
        while index < block.steps.len() {
            if let Some((from, result, number)) = clamped_copy(&block.steps[index])
                && let Some(place) = virtual_of(from)
                && reads[place] == 1
                && let Some(maker) = block.steps[..index].iter_mut().rev().find_map(|step| {
                    let Step::Own(own) = step else {
                        return None;
                    };
                    (own.result == Some(from)).then_some(own)
                })
                && maker.clamp == Clamp::None
                && !maker.is_half_result
                && computes(maker.opcode, number)
            {
                maker.clamp = Clamp::BetweenZeroAndOne;
                maker.result = Some(result);
                block.steps.remove(index);
                continue;
            }
            index += 1;
        }
    }
}

/// The register an instruction only clamps, what it writes, and what kind of numbers these are.
fn clamped_copy(step: &Step<MaliInstruction>) -> Option<(Register, Register, Number)> {
    let Step::Own(own) = step else {
        return None;
    };
    let Opcode::Two(Two::Add, number @ (Number::Float | Number::Halves)) = own.opcode else {
        return None;
    };
    let [one, other] = own.operands[..] else {
        return None;
    };
    let From::Register(from) = one.from else {
        return None;
    };
    let is_copy = other == Operand::MINUS_ZERO && !one.is_negated && !one.is_absolute;
    let is_clamp = own.clamp == Clamp::BetweenZeroAndOne && !own.is_half_result;
    (is_copy && is_clamp).then_some((from, own.result?, number))
}

fn computes(opcode: Opcode, wanted: Number) -> bool {
    match opcode {
        Opcode::Two(Two::Add, number) | Opcode::MultiplyAdd(number) => number == wanted,
        _ => false,
    }
}
