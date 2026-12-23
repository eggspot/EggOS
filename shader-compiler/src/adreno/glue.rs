//! What the shared register allocator and scheduler need to know about Adreno's GPUs.

use super::instruction::{
    AdrenoInstruction, From, HALVED_WORDS, Look, Memory, Opcode, Operand, SHARED, Three, Two, Type,
    VECTOR,
};
use crate::machine::allocate::{Mover, Scratch};
use crate::machine::clean::{count_reads, virtual_of};
use crate::machine::schedule::{Order, Timing};
use crate::machine::{File, Program, Register, Source, Step};
use alloc::vec::Vec;

/// How many words each of `lanes` lanes has.
pub(super) const fn words_for(lanes: u8) -> u16 {
    match lanes {
        128 => HALVED_WORDS,
        _ => HALVED_WORDS * 2,
    }
}

pub(super) const fn files(units: u16) -> [File; 1] {
    [File {
        units,
        is_uniform: false,
    }]
}

/// Moves, stores and loads registers.
pub(super) struct AdrenoMover {
    /// Where in an invocation's scratch memory the stored registers start.
    pub scratch_start: u32,
}

impl AdrenoMover {
    /// The register that holds where a slot is, and the step that sets it.
    fn place(&self, slot: u32, virtuals: &mut Scratch<'_>) -> (Register, Step<AdrenoInstruction>) {
        let place = virtuals.define(VECTOR, 1, 1);
        let bits = Operand::word(self.scratch_start + slot * 4);
        let own = AdrenoInstruction::new(Opcode::Move, Some(place), &[bits]);
        (place, Step::Own(own))
    }
}

/// The parts of a register that one message moves, and how many bytes in each starts.
fn parts(register: Register) -> impl Iterator<Item = (Register, i32)> {
    const MOST: u8 = 4;
    (0..register.size).step_by(MOST.into()).map(move |first| {
        let count = MOST.min(register.size - first);
        (register.part(first, count), i32::from(first) * 4)
    })
}

impl Mover<AdrenoInstruction> for AdrenoMover {
    fn move_to(&mut self, to: Register, from: Source, steps: &mut Vec<AdrenoInstruction>) {
        for at in 0..to.size {
            let from = match from {
                Source::Register(from) => Operand::of(from.part(at, 1)),
                Source::Bits(bits) if at == 0 => Operand::word(bits),
                Source::Bits(_) => Operand::ZERO,
            };
            let unit = to.part(at, 1);
            steps.push(AdrenoInstruction::new(Opcode::Move, Some(unit), &[from]));
        }
    }

    fn swap(&mut self, a: Register, b: Register, steps: &mut Vec<AdrenoInstruction>) {
        let both = [Operand::of(a), Operand::of(b)];
        steps.push(AdrenoInstruction::new(Opcode::Swap, None, &both));
    }

    fn store(
        &mut self,
        slot: u32,
        from: Register,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<AdrenoInstruction>>,
    ) {
        let (place, set) = self.place(slot, virtuals);
        steps.push(set);
        steps.extend(parts(from).map(|(part, offset)| {
            let opcode = Opcode::Store(Memory::Scratch, Type::U32);
            let operands = [Operand::of(place), Operand::of(part)];
            Step::Own(AdrenoInstruction::new(opcode, None, &operands).at(offset))
        }));
    }

    fn load(
        &mut self,
        slot: u32,
        to: Register,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<AdrenoInstruction>>,
    ) {
        let (place, set) = self.place(slot, virtuals);
        steps.push(set);
        steps.extend(parts(to).map(|(part, offset)| {
            let opcode = Opcode::Load(Memory::Scratch, Type::U32);
            let operands = [Operand::of(place)];
            Step::Own(AdrenoInstruction::new(opcode, Some(part), &operands).at(offset))
        }));
    }
}

/// How long instructions take, roughly, and which keep their order.
pub(super) struct AdrenoTiming;

const GLOBAL: u8 = 1;
const IMAGES: u8 = 1 << 1;
const SHARED_MEMORY: u8 = 1 << 2;
const SCRATCH: u8 = 1 << 3;
const LIVE_LANES: u8 = 1 << 4;
const CONSTANTS: u8 = 1 << 5;

const fn kind_of(memory: Memory) -> u8 {
    match memory {
        Memory::Global => GLOBAL,
        Memory::Shared => SHARED_MEMORY,
        Memory::Scratch => SCRATCH,
    }
}

impl Timing<AdrenoInstruction> for AdrenoTiming {
    fn latency(&self, instruction: &AdrenoInstruction) -> u32 {
        const TEXTURE: u32 = 60;
        const MEMORY: u32 = 40;
        const SLOW: u32 = 10;
        const QUICK: u32 = 3;
        match instruction.opcode {
            Opcode::Sample(_) | Opcode::ReadTexel(_) => TEXTURE,
            opcode if opcode.is_far() => MEMORY,
            opcode if opcode.is_quick() => QUICK,
            _ => SLOW,
        }
    }

    fn order(&self, instruction: &AdrenoInstruction) -> Order {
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
            Opcode::Store(memory, _) | Opcode::Atomic(memory, ..) => writes(kind_of(memory)),
            Opcode::ReadTexel(_) => reads(IMAGES),
            Opcode::Sample(texture) => match texture.look {
                Look::Fetch | Look::FetchLevel | Look::FetchSample => reads(IMAGES),
                _ => Order::default(),
            },
            Opcode::WriteTexel(_) | Opcode::ChangeTexel(..) => writes(IMAGES),
            Opcode::GiveUp => Order {
                reads: GLOBAL | IMAGES,
                writes: LIVE_LANES,
            },
            Opcode::StoreConstant => writes(CONSTANTS),
            Opcode::RunningLanes => reads(LIVE_LANES),
            Opcode::Fence(_) | Opcode::DropCached | Opcode::MeetWorkgroup => Order::FENCE,
            _ => Order::default(),
        }
    }

    fn is_jump(&self, instruction: &AdrenoInstruction) -> bool {
        instruction.opcode.is_jump()
    }
}

/// How many of each lane's own words a program has, from the first on.
pub(super) fn words_used(program: &Program<AdrenoInstruction>) -> u16 {
    let mut most = 0;
    for step in program.blocks.iter().flat_map(|block| &block.steps) {
        step.registers(&mut |register, _| {
            if register.file == VECTOR && register != super::instruction::NOWHERE {
                most = most.max(register.at() + u16::from(register.size));
            }
        });
    }
    most
}

/// Has the instruction that computes a number keep it between 0 and 1 itself, where the next
/// one did only that.
pub(super) fn fold_clamps(program: &mut Program<AdrenoInstruction>) {
    const READS_OF_A_CLAMP: u32 = 2;
    let reads = count_reads(program);
    for block in &mut program.blocks {
        let mut index = 0;
        while index < block.steps.len() {
            if let Some((from, result, is_half)) = clamped_copy(&block.steps[index])
                && let Some(number) = virtual_of(from)
                && reads[number] == READS_OF_A_CLAMP
                && let Some(maker) = block.steps[..index].iter_mut().rev().find_map(|step| {
                    let Step::Own(own) = step else {
                        return None;
                    };
                    (own.result == Some(from)).then_some(own)
                })
                && can_clamp(maker.opcode)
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
fn clamped_copy(step: &Step<AdrenoInstruction>) -> Option<(Register, Register, bool)> {
    let Step::Own(own) = step else {
        return None;
    };
    if own.opcode != Opcode::Two(Two::FMax) || !own.is_clamped {
        return None;
    }
    let [one, other] = own.operands[..] else {
        return None;
    };
    let (From::Register(from), false, false) = (one.from, one.is_negated, one.is_absolute) else {
        return None;
    };
    (one == other && from.file != SHARED).then_some((from, own.result?, one.is_half))
}

const fn can_clamp(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::Two(Two::FAdd | Two::FMul)
            | Opcode::Three(Three::MultiplyAdd | Three::HalfMultiplyAdd)
    )
}
