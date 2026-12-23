//! What the shared register allocator and scheduler need to know about AMD's GPUs, and the
//! dropping of what nothing uses.

use super::Generation;
use super::instruction::{
    AmdInstruction, Details, FLAGS, Operand, SCALAR, SCC, VCC_LOW, VECTOR, WHOLE,
};
use super::opcodes::{Format, Opcode};
use crate::machine::allocate::{Mover, Scratch};
use crate::machine::schedule::{Order, Timing};
use crate::machine::{Place, Program, Register, Role, Source, Step};
use alloc::vec::Vec;

/// The registers of [`WHOLE`] a shader's own instructions may use; those after them hold the
/// scalar registers that don't fit, a lane each.
pub(super) const WHOLE_FOR_VALUES: u16 = 8;
const WHOLE_FOR_SPILLS: u16 = 8;
/// The vector registers left when all of [`WHOLE`] is used.
pub(super) const VECTOR_UNITS: u16 = 256 - WHOLE_FOR_VALUES - WHOLE_FOR_SPILLS;

/// Moves, stores and loads registers.
pub(super) struct AmdMover {
    pub generation: Generation,
    pub lanes: u16,
    /// Where in each lane's scratch memory the stored registers start.
    pub scratch_start: u32,
    /// Whether something couldn't be stored.
    pub is_out_of_room: bool,
}

pub(super) const fn reaches_scratch(generation: Generation, offset: i32) -> bool {
    match generation {
        Generation::Gfx9 | Generation::Gfx10 => false,
        Generation::Gfx10_3 => offset < 1 << 11,
        Generation::Gfx11 | Generation::Gfx11_5 => offset < 1 << 12,
        Generation::Gfx12 => offset < 1 << 23,
    }
}

impl AmdMover {
    /// The lane of a whole register a stored scalar unit is in.
    fn lane_of(&mut self, slot: u32) -> (Register, Operand) {
        let lanes = u32::from(self.lanes);
        let number = slot / lanes;
        self.is_out_of_room |= number >= u32::from(WHOLE_FOR_SPILLS);
        let place = WHOLE_FOR_VALUES + number.min(u32::from(WHOLE_FOR_SPILLS) - 1) as u16;
        (
            Register::fixed(WHOLE, place, 1),
            Operand::small((slot % lanes) as i16),
        )
    }

    /// Calls `visit` with each run of up to four of `register`'s units, and the scalar address
    /// and the number that name where it is in scratch memory.
    fn runs(
        &self,
        slot: u32,
        register: Register,
        steps: &mut Vec<Step<AmdInstruction>>,
        visit: &mut dyn FnMut(Register, Operand, i32, &mut Vec<Step<AmdInstruction>>),
    ) {
        const MOST: u8 = 4;
        let mut at = 0;
        while at < register.size {
            let count = (register.size - at).min(MOST);
            let offset = self.scratch_start + (slot + u32::from(at)) * 4;
            let part = register.part(at, count);
            match i32::try_from(offset) {
                Ok(offset) if reaches_scratch(self.generation, offset) => {
                    visit(part, Operand::None, offset, steps);
                }
                _ => {
                    let to_register = AmdInstruction::new(
                        Opcode::SMovB32,
                        Some(VCC_LOW),
                        &[Operand::Literal(offset)],
                    );
                    steps.push(Step::Own(to_register));
                    visit(part, VCC_LOW.into(), 0, steps);
                }
            }
            at += count;
        }
    }
}

/// The scratch instructions for one to four words.
pub(super) const SCRATCH_STORES: [Opcode; 4] = [
    Opcode::ScratchStoreDword,
    Opcode::ScratchStoreDwordx2,
    Opcode::ScratchStoreDwordx3,
    Opcode::ScratchStoreDwordx4,
];
pub(super) const SCRATCH_LOADS: [Opcode; 4] = [
    Opcode::ScratchLoadDword,
    Opcode::ScratchLoadDwordx2,
    Opcode::ScratchLoadDwordx3,
    Opcode::ScratchLoadDwordx4,
];

/// The instruction that copies one word to a register of `to`'s file.
pub(super) fn copy(to: Register, from: Operand) -> AmdInstruction {
    let is_scalar = to.file == SCALAR || to.file == FLAGS;
    let opcode = match (is_scalar, from.is_vector()) {
        (true, true) => Opcode::VReadfirstlaneB32,
        (true, false) => Opcode::SMovB32,
        (false, _) => Opcode::VMovB32,
    };
    AmdInstruction::new(opcode, Some(to), &[from])
}

/// A number of 32 bits as an operand of an integer instruction.
pub(super) const fn word(bits: u32) -> Operand {
    let signed = bits as i32;
    match signed {
        -16..=64 => Operand::small(signed as i16),
        _ => Operand::Literal(bits),
    }
}

impl Mover<AmdInstruction> for AmdMover {
    fn move_to(&mut self, to: Register, from: Source, steps: &mut Vec<AmdInstruction>) {
        for unit in 0..to.size {
            let from = match from {
                Source::Register(from) => Operand::Register(from.part(unit, 1)),
                Source::Bits(bits) if unit == 0 => word(bits),
                Source::Bits(_) => word(0),
            };
            steps.push(copy(to.part(unit, 1), from));
        }
    }

    fn swap(&mut self, a: Register, b: Register, steps: &mut Vec<AmdInstruction>) {
        if a.file == SCALAR {
            steps.push(copy(VCC_LOW, a.into()));
            steps.push(copy(a, b.into()));
            steps.push(copy(b, VCC_LOW.into()));
            return;
        }
        let mut swap = AmdInstruction::new(Opcode::VSwapB32, Some(a), &[b.into()]);
        swap.details.is_updated = true;
        steps.push(swap);
    }

    fn store(
        &mut self,
        slot: u32,
        from: Register,
        _: &mut Scratch<'_>,
        steps: &mut Vec<Step<AmdInstruction>>,
    ) {
        match from.file {
            SCALAR => {
                for unit in 0..from.size {
                    let (register, lane) = self.lane_of(slot + u32::from(unit));
                    let mut store = AmdInstruction::new(
                        Opcode::VWritelaneB32,
                        Some(register),
                        &[from.part(unit, 1).into(), lane],
                    );
                    store.details.is_updated = true;
                    steps.push(Step::Own(store));
                }
            }
            VECTOR => self.runs(slot, from, steps, &mut |part, address, number, steps| {
                let mut store = AmdInstruction::new(
                    SCRATCH_STORES[usize::from(part.size) - 1],
                    None,
                    &[Operand::None, address, part.into()],
                );
                store.details = Details::number(number);
                steps.push(Step::Own(store));
            }),
            _ => self.is_out_of_room = true,
        }
    }

    fn load(
        &mut self,
        slot: u32,
        to: Register,
        _: &mut Scratch<'_>,
        steps: &mut Vec<Step<AmdInstruction>>,
    ) {
        match to.file {
            SCALAR => {
                for unit in 0..to.size {
                    let (register, lane) = self.lane_of(slot + u32::from(unit));
                    steps.push(Step::Own(AmdInstruction::new(
                        Opcode::VReadlaneB32,
                        Some(to.part(unit, 1)),
                        &[register.into(), lane],
                    )));
                }
            }
            VECTOR => self.runs(slot, to, steps, &mut |part, address, number, steps| {
                let mut load = AmdInstruction::new(
                    SCRATCH_LOADS[usize::from(part.size) - 1],
                    Some(part),
                    &[Operand::None, address],
                );
                load.details = Details::number(number);
                steps.push(Step::Own(load));
            }),
            _ => self.is_out_of_room = true,
        }
    }
}

/// How long instructions take, roughly, and which keep their order.
pub(super) struct AmdTiming;

const MEMORY: u8 = 1;
const IMAGES: u8 = 1 << 1;
const SHARED: u8 = 1 << 2;
const OWN_SCRATCH: u8 = 1 << 3;
const OUTSIDE: u8 = 1 << 4;

/// Whether the unit for roots, logarithms and the like computes it.
pub(super) const fn is_transcendental(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::VExpF32
            | Opcode::VLogF32
            | Opcode::VRcpF32
            | Opcode::VRsqF32
            | Opcode::VSqrtF32
            | Opcode::VSinF32
            | Opcode::VCosF32
            | Opcode::VExpF16
            | Opcode::VLogF16
            | Opcode::VRcpF16
            | Opcode::VRsqF16
            | Opcode::VSqrtF16
            | Opcode::VSinF16
            | Opcode::VCosF16
    )
}

impl Timing<AmdInstruction> for AmdTiming {
    fn latency(&self, instruction: &AmdInstruction) -> u32 {
        match instruction.opcode.format() {
            Format::Mimg => 40,
            Format::Mubuf | Format::Global | Format::Scratch => 30,
            Format::Smem => 20,
            Format::Ds | Format::LdsDir => 10,
            Format::Sop1 | Format::Sop2 | Format::Sopc | Format::Sopk => 1,
            _ if is_transcendental(instruction.opcode) => 6,
            _ => 3,
        }
    }

    fn order(&self, instruction: &AmdInstruction) -> Order {
        let kind = match instruction.opcode.format() {
            Format::Mubuf | Format::Global => MEMORY,
            Format::Mimg => IMAGES,
            Format::Ds => SHARED,
            Format::Scratch => OWN_SCRATCH,
            Format::Exp => OUTSIDE,
            Format::Sopp | Format::Pseudo => return Order::FENCE,
            Format::Sopk if instruction.opcode != Opcode::SMovkI32 => return Order::FENCE,
            _ => {
                return match instruction.opcode {
                    Opcode::SMemtime
                    | Opcode::SSendmsgRtnB32
                    | Opcode::SSendmsgRtnB64
                    | Opcode::SBarrierSignal => Order::FENCE,
                    _ => Order::default(),
                };
            }
        };
        let is_seen = instruction.details.reach != super::instruction::Reach::Near;
        if instruction.is_store()
            || instruction.is_atomic()
            || instruction.result.is_none()
            || is_seen
        {
            Order {
                reads: 0,
                writes: kind,
            }
        } else {
            Order {
                reads: kind,
                writes: 0,
            }
        }
    }

    fn is_jump(&self, instruction: &AmdInstruction) -> bool {
        instruction.is_jump()
    }
}

fn virtual_of(register: Register) -> Option<usize> {
    match register.place {
        Place::Virtual { number, .. } => Some(number as usize),
        Place::Fixed(_) => None,
    }
}

/// How often each virtual register is read.
pub(super) fn count_reads(program: &Program<AmdInstruction>) -> Vec<u32> {
    let mut reads = alloc::vec![0; program.virtuals.len()];
    for step in program.blocks.iter().flat_map(|block| &block.steps) {
        step.registers(&mut |register, role| {
            if let Some(number) = virtual_of(register)
                && matches!(role, Role::Use | Role::LateUse | Role::Update)
            {
                reads[number] += 1;
            }
        });
    }
    reads
}

/// Whether a result is read by anything but the instruction itself.
fn is_read(register: Register, reads: &[u32], by_itself: u32) -> bool {
    virtual_of(register).is_none_or(|number| reads[number] > by_itself)
}

/// Drops the instructions and moves whose results nothing reads.
pub(super) fn drop_unused(program: &mut Program<AmdInstruction>) {
    let mut reads = count_reads(program);
    let mut is_changed = true;
    while core::mem::take(&mut is_changed) {
        for block in &mut program.blocks {
            let mut needs_condition = false;
            let mut kept = Vec::with_capacity(block.steps.len());
            for mut step in core::mem::take(&mut block.steps).into_iter().rev() {
                let forget = |step: &Step<AmdInstruction>, reads: &mut [u32]| {
                    step.registers(&mut |register, role| {
                        if let Some(number) = virtual_of(register)
                            && matches!(role, Role::Use | Role::LateUse | Role::Update)
                        {
                            reads[number] -= 1;
                        }
                    });
                };
                match &mut step {
                    Step::Moves(moves) => {
                        let unused: Vec<_> = moves
                            .iter()
                            .filter(|one| !is_read(one.to, &reads, 0))
                            .copied()
                            .collect();
                        if !unused.is_empty() {
                            is_changed = true;
                            moves.retain(|one| is_read(one.to, &reads, 0));
                            forget(&Step::Moves(unused), &mut reads);
                        }
                        if moves.is_empty() {
                            continue;
                        }
                    }
                    Step::Own(own) => {
                        let by_itself = u32::from(own.details.is_updated);
                        let mut is_used = own.is_effect();
                        for register in own.result.into_iter().chain(own.mask) {
                            is_used |= match register == SCC {
                                true => needs_condition,
                                false => is_read(register, &reads, by_itself),
                            };
                        }
                        is_used |= own.opcode.writes_condition() && needs_condition;
                        if !is_used {
                            is_changed = true;
                            forget(&step, &mut reads);
                            continue;
                        }
                        if own.opcode.writes_condition() {
                            needs_condition = false;
                        }
                        needs_condition |= own.opcode.reads_condition();
                    }
                }
                kept.push(step);
            }
            kept.reverse();
            block.steps = kept;
        }
    }
}

/// Has the instruction that computes a number keep it between 0 and 1 itself, where the next
/// one did only that.
pub(super) fn fold_clamps(program: &mut Program<AmdInstruction>) {
    let reads = count_reads(program);
    for block in &mut program.blocks {
        let mut index = 0;
        while index < block.steps.len() {
            if let Some((from, result)) = clamped_copy(&block.steps[index])
                && let Some(number) = virtual_of(from)
                && reads[number] == 2
                && let Some(maker) = block.steps[..index].iter_mut().rev().find_map(|step| {
                    let Step::Own(own) = step else {
                        return None;
                    };
                    (own.result == Some(from)).then_some(own)
                })
                && keeps_float(maker.opcode)
                && !maker.details.is_updated
                && maker.details.across.is_none()
            {
                maker.details.is_clamped = true;
                maker.result = Some(result);
                block.steps.remove(index);
                continue;
            }
            index += 1;
        }
    }
}

/// The register an instruction only clamps, and where it puts it.
fn clamped_copy(step: &Step<AmdInstruction>) -> Option<(Register, Register)> {
    let Step::Own(own) = step else {
        return None;
    };
    let is_maximum = matches!(
        own.opcode,
        Opcode::VMaxF32 | Opcode::VMaxF16 | Opcode::VMaxF64
    );
    let from = own.operands.first()?.register()?;
    let is_copy = is_maximum
        && own.operands.get(1) == Some(&Operand::Register(from))
        && own.details.is_clamped
        && own.details.negated == 0
        && own.details.absolute == 0;
    (is_copy && from.size == own.result?.size).then_some((from, own.result?))
}

/// Whether its result is a float it can clamp.
const fn keeps_float(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::VAddF32
            | Opcode::VSubF32
            | Opcode::VSubrevF32
            | Opcode::VMulF32
            | Opcode::VMulLegacyF32
            | Opcode::VMinF32
            | Opcode::VMaxF32
            | Opcode::VMadF32
            | Opcode::VFmaF32
            | Opcode::VAddF16
            | Opcode::VSubF16
            | Opcode::VMulF16
            | Opcode::VMinF16
            | Opcode::VMaxF16
            | Opcode::VFmaF16
            | Opcode::VAddF64
            | Opcode::VMulF64
            | Opcode::VFmaF64
            | Opcode::VRcpF32
            | Opcode::VRsqF32
            | Opcode::VSqrtF32
            | Opcode::VExpF32
            | Opcode::VLogF32
            | Opcode::VSinF32
            | Opcode::VCosF32
    )
}
