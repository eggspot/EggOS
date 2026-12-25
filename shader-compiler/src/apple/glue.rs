//! What the shared register allocator and scheduler need to know about Apple's GPUs.

use super::encode::half_of;
use super::instruction::{
    AppleInstruction, From, Look, MemoryFormat, Opcode, Operand, Part, Sum, VECTOR, special, table,
};
use crate::machine::allocate::{Mover, Scratch};
use crate::machine::clean::{count_reads, virtual_of};
use crate::machine::schedule::{Order, Timing};
use crate::machine::{File, Program, Register, Source, Step};
use alloc::vec::Vec;

/// The bytes of scratch memory an instruction can name.
pub(super) const MOST_SCRATCH: u32 = 1 << 14;

/// All registers but the first two.
pub(super) const FILES: [File; 1] = [File {
    units: 126,
    is_uniform: false,
}];

/// Moves, stores and loads registers.
pub(super) struct AppleMover {
    /// Where in an invocation's scratch memory the stored registers start.
    pub scratch_start: u32,
}

impl AppleMover {
    /// The parts of a register that one message moves each, and where they are stored.
    fn parts(&self, slot: u32, register: Register) -> impl Iterator<Item = (Register, Operand)> {
        const MOST: u8 = 4;
        let start = self.scratch_start + slot * 4;
        (0..register.size).step_by(MOST.into()).map(move |first| {
            let count = MOST.min(register.size - first);
            let place = Operand::word(start + u32::from(first) * 4);
            (register.part(first, count), place)
        })
    }
}

/// A word put in a register.
fn moved(to: Register, from: Source) -> AppleInstruction {
    match from {
        Source::Register(from) => {
            let operands = [Operand::of(from), Operand::ZERO];
            AppleInstruction::new(Opcode::Logic(table::FIRST), Some(to), &operands)
        }
        Source::Bits(bits) => {
            AppleInstruction::new(Opcode::MoveImmediate, Some(to), &[]).with(bits)
        }
    }
}

impl Mover<AppleInstruction> for AppleMover {
    fn move_to(&mut self, to: Register, from: Source, steps: &mut Vec<AppleInstruction>) {
        for at in 0..to.size {
            let from = match from {
                Source::Register(from) => Source::Register(from.part(at, 1)),
                Source::Bits(bits) if at == 0 => Source::Bits(bits),
                Source::Bits(_) => Source::Bits(0),
            };
            steps.push(moved(to.part(at, 1), from));
        }
    }

    fn swap(&mut self, a: Register, b: Register, steps: &mut Vec<AppleInstruction>) {
        let differ = Opcode::Logic(table::XOR);
        let operands = [Operand::of(a), Operand::of(b)];
        for to in [a, b, a] {
            steps.push(AppleInstruction::new(differ, Some(to), &operands));
        }
    }

    fn store(
        &mut self,
        slot: u32,
        from: Register,
        _virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<AppleInstruction>>,
    ) {
        steps.extend(self.parts(slot, from).map(|(part, place)| {
            let opcode = Opcode::StoreStack(MemoryFormat::Whole32);
            let operands = [Operand::of(part), place];
            Step::Own(AppleInstruction::new(opcode, None, &operands))
        }));
    }

    fn load(
        &mut self,
        slot: u32,
        to: Register,
        _virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<AppleInstruction>>,
    ) {
        steps.extend(self.parts(slot, to).map(|(part, place)| {
            let opcode = Opcode::LoadStack(MemoryFormat::Whole32);
            Step::Own(AppleInstruction::new(opcode, Some(part), &[place]))
        }));
    }
}

/// How long instructions take, roughly, and which keep their order.
pub(super) struct AppleTiming;

const GLOBAL: u8 = 1;
const SHARED: u8 = 1 << 1;
const SCRATCH: u8 = 1 << 2;
const LIVE_LANES: u8 = 1 << 3;
const TILE: u8 = 1 << 4;

impl Timing<AppleInstruction> for AppleTiming {
    fn latency(&self, instruction: &AppleInstruction) -> u32 {
        const TEXTURE: u32 = 30;
        const MEMORY: u32 = 20;
        const FUNCTION: u32 = 4;
        match instruction.opcode {
            Opcode::Sample(_) => TEXTURE,
            opcode if opcode.is_message() => MEMORY,
            Opcode::Function(_) => FUNCTION,
            _ => 1,
        }
    }

    fn order(&self, instruction: &AppleInstruction) -> Order {
        let reads = |kind: u8| Order {
            reads: kind,
            writes: 0,
        };
        let writes = |kind: u8| Order {
            reads: LIVE_LANES,
            writes: kind,
        };
        match instruction.opcode {
            Opcode::Load(..) => reads(GLOBAL),
            Opcode::Store(..) | Opcode::Atomic(_) | Opcode::WriteTexel(_) => writes(GLOBAL),
            Opcode::Sample(texture) if matches!(texture.look, Look::Fetch { .. }) => reads(GLOBAL),
            Opcode::LoadShared(_) => reads(SHARED),
            Opcode::StoreShared(_) | Opcode::AtomicShared(_) => writes(SHARED),
            Opcode::LoadStack(_) => reads(SCRATCH),
            Opcode::StoreStack(_) => writes(SCRATCH),
            Opcode::Special(special::IS_ACTIVE | special::LANES_BEFORE)
            | Opcode::Ballot(_)
            | Opcode::Combine { .. }
            | Opcode::Function(_) => reads(LIVE_LANES),
            Opcode::LoadTile { .. } => reads(TILE),
            Opcode::StoreTile { .. } => writes(TILE),
            Opcode::Wait(_)
            | Opcode::Else
            | Opcode::Pop(_)
            | Opcode::TakeStack
            | Opcode::Fence(_)
            | Opcode::MeetWorkgroup
            | Opcode::HandOn { .. }
            | Opcode::WaitForPixels(_)
            | Opcode::TestSamples
            | Opcode::WriteDepth(_) => Order::FENCE,
            _ => Order::default(),
        }
    }

    fn is_jump(&self, instruction: &AppleInstruction) -> bool {
        instruction.opcode.is_jump()
    }
}

/// How many words of registers a program has, from the first on.
pub(super) fn words_used(program: &Program<AppleInstruction>) -> u16 {
    const HARDWARE_WORDS: u16 = 2;
    let mut most = HARDWARE_WORDS;
    for step in program.blocks.iter().flat_map(|block| &block.steps) {
        step.registers(&mut |register, _| {
            if register.file == VECTOR {
                most = most.max(half_of(register) / 2 + u16::from(register.size));
            }
        });
    }
    most
}

/// Has the instruction that computes a number keep it between 0 and 1 itself, where the next
/// one did only that.
pub(super) fn fold_clamps(program: &mut Program<AppleInstruction>) {
    let reads = count_reads(program);
    for block in &mut program.blocks {
        let mut index = 0;
        while index < block.steps.len() {
            if let Some((from, result, is_half)) = clamped_copy(&block.steps[index])
                && let Some(place) = virtual_of(from)
                && reads[place] == 1
                && let Some(maker) = block.steps[..index].iter_mut().rev().find_map(|step| {
                    let Step::Own(own) = step else {
                        return None;
                    };
                    (own.result == Some(from)).then_some(own)
                })
                && matches!(maker.opcode, Opcode::Sum(_))
                && maker.is_half_result == is_half
            {
                maker.is_clamped = true;
                maker.result = Some(result);
                block.steps.remove(index);
                continue;
            }
            index += 1;
        }
    }
}

/// The register an instruction only clamps, what it writes, and whether both are halves.
fn clamped_copy(step: &Step<AppleInstruction>) -> Option<(Register, Register, bool)> {
    let Step::Own(own) = step else {
        return None;
    };
    let [one, other] = own.operands[..] else {
        return None;
    };
    let From::Register(from) = one.from else {
        return None;
    };
    let is_sum = own.opcode == Opcode::Sum(Sum::Add) && own.is_clamped;
    let is_copy = other == Operand::MINUS_ZERO && !one.is_negated && !one.is_absolute;
    let is_half = own.is_half_result;
    let is_same_size = is_half == (one.part != Part::Whole);
    (is_sum && is_copy && is_same_size).then_some((from, own.result?, is_half))
}
