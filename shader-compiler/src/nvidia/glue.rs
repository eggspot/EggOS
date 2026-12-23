//! What the shared register allocator and scheduler need to know about NVIDIA's GPUs.

use super::instruction::{
    From, Memory, NvidiaInstruction, Opcode, Operand, Reach, SHARED_TRUTH, Size, TRUTH, Truth,
    VECTOR,
};
use super::{TRUTH_BYTES, waits};
use crate::ir::Width;
use crate::machine::allocate::{Mover, Scratch};
use crate::machine::clean::{count_reads, virtual_of};
use crate::machine::schedule::{Order, Timing};
use crate::machine::{File, Program, Register, Source, Step};
use alloc::vec::Vec;

/// The answers of three truths' functions, by the bits of the first, second and third.
pub(super) mod table {
    pub(in super::super) const FIRST: u8 = 0xF0;
    pub(in super::super) const SECOND: u8 = 0xCC;
    pub(in super::super) const THIRD: u8 = 0xAA;
    pub(in super::super) const AND: u8 = FIRST & SECOND;
    pub(in super::super) const OR: u8 = FIRST | SECOND;
    pub(in super::super) const XOR: u8 = FIRST ^ SECOND;
    pub(in super::super) const NOT: u8 = !FIRST;
    pub(in super::super) const AND_NOT: u8 = FIRST & !SECOND;
    pub(in super::super) const AND_AND: u8 = AND & THIRD;
    pub(in super::super) const CHOOSE: u8 = FIRST & SECOND | !FIRST & THIRD;
}

/// The files values can be in; one register of each is the hardware's zero or truth.
pub(super) const fn files() -> [File; 4] {
    const fn file(units: u16) -> File {
        File {
            units,
            is_uniform: false,
        }
    }
    [file(63), file(253), file(7), file(7)]
}

/// Moves, stores and loads registers.
pub(super) struct NvidiaMover {
    /// Where in an invocation's scratch memory the stored registers start.
    pub scratch_start: u32,
    /// Whether something couldn't be stored.
    pub is_out_of_room: bool,
}

impl NvidiaMover {
    /// Where a stored truth is.
    fn truth_place(&mut self, slot: u32) -> i32 {
        let place = slot * 4;
        self.is_out_of_room |= place >= TRUTH_BYTES;
        (self.scratch_start + place) as i32
    }

    const fn word_place(&self, slot: u32) -> i32 {
        (self.scratch_start + TRUTH_BYTES + slot * 4) as i32
    }
}

fn store_word(from: Register, place: i32) -> Step<NvidiaInstruction> {
    let opcode = Opcode::Store(Memory::Scratch, Size::One, Reach::Near);
    Step::Own(NvidiaInstruction {
        offset: place,
        ..NvidiaInstruction::new(opcode, None, &[Operand::ZERO, Operand::of(from)])
    })
}

fn load_word(to: Register, place: i32) -> Step<NvidiaInstruction> {
    let opcode = Opcode::Load(Memory::Scratch, Size::One, Reach::Near);
    Step::Own(NvidiaInstruction {
        offset: place,
        ..NvidiaInstruction::new(opcode, Some(to), &[Operand::ZERO])
    })
}

/// 1 where `truth` holds and 0 where it doesn't.
pub(super) fn word_of_truth(to: Register, truth: Truth) -> NvidiaInstruction {
    NvidiaInstruction::new(Opcode::Select, Some(to), &[Operand::ZERO, Operand::word(1)])
        .with(&[truth.not()])
}

/// A copy of one truth.
pub(super) fn copy_truth(to: Register, from: Truth) -> NvidiaInstruction {
    let opcode = Opcode::Truths(table::THIRD, 0);
    let conditions = [Truth::ALWAYS, Truth::ALWAYS, from];
    NvidiaInstruction::asking(opcode, to, &[]).with(&conditions)
}

impl Mover<NvidiaInstruction> for NvidiaMover {
    fn move_to(&mut self, to: Register, from: Source, steps: &mut Vec<NvidiaInstruction>) {
        for at in 0..to.size {
            let unit = to.part(at, 1);
            if matches!(to.file, TRUTH | SHARED_TRUTH) {
                let from = match from {
                    Source::Register(from) => Truth::of(from.part(at, 1)),
                    Source::Bits(bits) if bits & 1 != 0 => Truth::ALWAYS,
                    Source::Bits(_) => Truth::NEVER,
                };
                steps.push(copy_truth(unit, from));
                continue;
            }
            let from = match from {
                Source::Register(from) => Operand::of(from.part(at, 1)),
                Source::Bits(bits) if at == 0 => Operand::word(bits),
                Source::Bits(_) => Operand::ZERO,
            };
            steps.push(NvidiaInstruction::new(Opcode::Move, Some(unit), &[from]));
        }
    }

    fn swap(&mut self, a: Register, b: Register, steps: &mut Vec<NvidiaInstruction>) {
        if matches!(a.file, TRUTH | SHARED_TRUTH) {
            let mut both =
                NvidiaInstruction::asking(Opcode::Truths(table::SECOND, table::FIRST), a, &[])
                    .with(&[Truth::of(a), Truth::of(b), Truth::ALWAYS]);
            both.truths[1] = Some(b);
            steps.push(both);
            return;
        }
        for (to, with) in [(a, b), (b, a), (a, b)] {
            let operands = [Operand::of(to), Operand::of(with), Operand::ZERO];
            steps.push(NvidiaInstruction::new(
                Opcode::Logic(table::XOR),
                Some(to),
                &operands,
            ));
        }
    }

    fn store(
        &mut self,
        slot: u32,
        from: Register,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<NvidiaInstruction>>,
    ) {
        match from.file {
            VECTOR => steps.extend(
                (0..from.size)
                    .map(|at| store_word(from.part(at, 1), self.word_place(slot + u32::from(at)))),
            ),
            TRUTH => {
                let place = self.truth_place(slot);
                let word = virtuals.define(VECTOR, 1, 1);
                steps.push(Step::Own(word_of_truth(word, Truth::of(from))));
                steps.push(store_word(word, place));
            }
            _ => self.is_out_of_room = true,
        }
    }

    fn load(
        &mut self,
        slot: u32,
        to: Register,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<NvidiaInstruction>>,
    ) {
        match to.file {
            VECTOR => steps.extend(
                (0..to.size)
                    .map(|at| load_word(to.part(at, 1), self.word_place(slot + u32::from(at)))),
            ),
            TRUTH => {
                let place = self.truth_place(slot);
                let word = virtuals.define(VECTOR, 1, 1);
                steps.push(load_word(word, place));
                steps.push(Step::Own(is_not_zero(to, Operand::of(word))));
            }
            _ => self.is_out_of_room = true,
        }
    }
}

/// Whether a word is anything but zero.
pub(super) fn is_not_zero(truth: Register, word: Operand) -> NvidiaInstruction {
    let opcode = Opcode::Compare {
        condition: super::instruction::Condition::NotEqual,
        meeting: super::instruction::Meeting::And,
        is_signed: false,
        has_lower: false,
    };
    NvidiaInstruction::asking(opcode, truth, &[word, Operand::ZERO])
}

/// How long instructions take, roughly, and which keep their order.
pub(super) struct NvidiaTiming;

const GLOBAL: u8 = 1;
const IMAGES: u8 = 1 << 1;
const SHARED: u8 = 1 << 2;
const SCRATCH: u8 = 1 << 3;
const OUTPUTS: u8 = 1 << 4;
const LIVE_LANES: u8 = 1 << 5;

const fn kind_of(memory: Memory) -> u8 {
    match memory {
        Memory::Global => GLOBAL,
        Memory::Shared => SHARED,
        Memory::Scratch => SCRATCH,
    }
}

impl Timing<NvidiaInstruction> for NvidiaTiming {
    fn latency(&self, instruction: &NvidiaInstruction) -> u32 {
        const TEXTURE: u32 = 60;
        const MEMORY: u32 = 40;
        const NEAR_MEMORY: u32 = 25;
        const SLOW: u32 = 14;
        match instruction.opcode {
            Opcode::Sample(_) => TEXTURE,
            Opcode::Load(Memory::Global, ..)
            | Opcode::AtomicChange(..)
            | Opcode::AtomicExchangeIf(..)
            | Opcode::ReadTexel(..)
            | Opcode::TexelChange(..)
            | Opcode::TexelExchangeIf(..) => MEMORY,
            Opcode::Load(..) | Opcode::LoadConstant(_) | Opcode::LoadShared(_) => NEAR_MEMORY,
            Opcode::Interpolate(..) | Opcode::ReadAttribute | Opcode::ReadVertices(_) => SLOW,
            _ if waits::ends_when_it_likes(instruction, super::Generation::Turing) => SLOW,
            _ => 6,
        }
    }

    fn order(&self, instruction: &NvidiaInstruction) -> Order {
        let reads = |kind: u8| Order {
            reads: kind,
            writes: 0,
        };
        let writes = |kind: u8| Order {
            reads: LIVE_LANES,
            writes: kind,
        };
        match instruction.opcode {
            Opcode::Load(_, _, Reach::Constant) => Order::default(),
            Opcode::Load(memory, ..) => reads(kind_of(memory)),
            Opcode::Store(memory, ..)
            | Opcode::AtomicChange(memory, ..)
            | Opcode::AtomicExchangeIf(memory, _) => writes(kind_of(memory)),
            Opcode::ReadTexel(..) => reads(IMAGES),
            Opcode::Sample(texture) => match texture.look {
                super::instruction::Look::Fetch => reads(IMAGES),
                _ => Order::default(),
            },
            Opcode::WriteTexel(..) | Opcode::TexelChange(..) | Opcode::TexelExchangeIf(..) => {
                writes(IMAGES)
            }
            Opcode::WriteAttribute => writes(OUTPUTS),
            Opcode::GiveUp => Order {
                reads: GLOBAL | IMAGES,
                writes: LIVE_LANES,
            },
            Opcode::ReadSystem(_) | Opcode::ReadPixel(_) => reads(LIVE_LANES),
            Opcode::Fence(_)
            | Opcode::WriteBack
            | Opcode::DropCached
            | Opcode::MeetWorkgroup
            | Opcode::ReadClock => Order::FENCE,
            _ => Order::default(),
        }
    }

    fn is_jump(&self, instruction: &NvidiaInstruction) -> bool {
        instruction.opcode.is_jump()
    }
}

/// How many of each lane's own registers a program has.
pub(super) fn registers_used(program: &Program<NvidiaInstruction>) -> u16 {
    let mut most = 0;
    for step in program.blocks.iter().flat_map(|block| &block.steps) {
        step.registers(&mut |register, _| {
            if register.file == VECTOR {
                most = most.max(register.at() + u16::from(register.size));
            }
        });
    }
    most
}

/// Has the instruction that computes a number keep it between 0 and 1 itself, where the next
/// one did only that.
pub(super) fn fold_clamps(program: &mut Program<NvidiaInstruction>) {
    let reads = count_reads(program);
    for block in &mut program.blocks {
        let mut index = 0;
        while index < block.steps.len() {
            if let Some((from, result, width)) = clamped_copy(&block.steps[index])
                && let Some(number) = virtual_of(from)
                && reads[number] == 1
                && let Some(maker) = block.steps[..index].iter_mut().rev().find_map(|step| {
                    let Step::Own(own) = step else {
                        return None;
                    };
                    (own.results[0] == Some(from)).then_some(own)
                })
                && float_made_by(maker.opcode) == Some(width)
                && maker.guard == Truth::ALWAYS
            {
                maker.modes.is_clamped = true;
                maker.results[0] = Some(result);
                block.steps.remove(index);
                continue;
            }
            index += 1;
        }
    }
}

/// The register an instruction only clamps, what it writes, and the float's width.
fn clamped_copy(step: &Step<NvidiaInstruction>) -> Option<(Register, Register, Width)> {
    let Step::Own(own) = step else {
        return None;
    };
    let width = match own.opcode {
        Opcode::FAdd => Width::W32,
        Opcode::HAdd => Width::W16,
        _ => return None,
    };
    let [from, added] = own.operands[..] else {
        return None;
    };
    let is_copy = own.modes.is_clamped
        && own.guard == Truth::ALWAYS
        && added.from == From::Zero
        && from.is_plain();
    is_copy
        .then(|| Some((from.register()?, own.results[0]?, width)))
        .flatten()
}

/// The width of the float an instruction gives, where it can clamp it.
const fn float_made_by(opcode: Opcode) -> Option<Width> {
    match opcode {
        Opcode::FAdd | Opcode::FMul | Opcode::FMulZero | Opcode::FMultiplyAdd => Some(Width::W32),
        Opcode::HAdd | Opcode::HMul | Opcode::HMultiplyAdd => Some(Width::W16),
        _ => None,
    }
}
