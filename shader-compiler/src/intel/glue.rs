//! What the shared register allocator and scheduler need to know about Intel's GPUs.

use super::instruction::{
    FLAG, IntelInstruction, Message, Operand, Piece, Predicate, SCALAR, Stride, Type, VECTOR,
};
use super::memory::lsc;
use super::opcodes::{Opcode, Unit};
use super::{Generation, Shape};
use crate::machine::allocate::{Mover, Scratch};
use crate::machine::clean::{count_reads, virtual_of};
use crate::machine::schedule::{Order, Timing};
use crate::machine::{File, Program, Register, Source, Step};
use alloc::vec::Vec;

/// The shared words at the end of their file that hold stored flags, and what scratch memory
/// is reached with.
pub(super) const RESERVED_WORDS: u16 = 16;
const WORDS_FOR_FLAGS: u16 = 8;
/// The most bytes added to an address by the message itself.
const MOST_OFFSET: u32 = 1 << 16;

/// The word that names the thread's scratch memory.
pub(super) fn scratch_surface(shape: Shape) -> Register {
    Register::fixed(SCALAR, shape.words() - RESERVED_WORDS + WORDS_FOR_FLAGS, 1)
}

/// Each lane's number times four, from where the thread's scratch memory is addressed.
pub(super) fn scratch_lanes(shape: Shape) -> Register {
    let row = shape.row();
    Register::fixed(VECTOR, shape.rows() - u16::from(row), row)
}

/// The flag with the lanes that still draw.
pub(super) fn live_flag(shape: Shape) -> Register {
    Register::fixed(FLAG, shape.flags() - 1, 1)
}

/// The files values can be in.
pub(super) fn files(shape: Shape, has_scratch: bool) -> [File; 3] {
    let kept = if has_scratch {
        u16::from(shape.row())
    } else {
        0
    };
    [
        File {
            units: shape.words() - RESERVED_WORDS,
            is_uniform: true,
        },
        File {
            units: shape.rows() - kept,
            is_uniform: false,
        },
        File {
            units: shape.flags() - 1,
            is_uniform: true,
        },
    ]
}

/// One move of `count` shared words.
pub(super) fn move_words(to: Register, from: Register, count: u8) -> IntelInstruction {
    IntelInstruction::whole(
        Opcode::Mov,
        count,
        Operand::at(to, 0, Type::U32, Stride::every(1)),
        &[Operand::at(from, 0, Type::U32, Stride::every(1))],
    )
}

/// The word of a flag.
pub(super) const fn flag_bits(flag: Register) -> Operand {
    Operand::at(flag, 0, Type::U16, Stride::ONE)
}

/// Moves, stores and loads registers.
pub(super) struct IntelMover {
    pub shape: Shape,
    /// Where in the thread's scratch memory the stored registers start.
    pub scratch_start: u32,
    /// Whether something couldn't be stored.
    pub is_out_of_room: bool,
    /// Whether scratch memory is ready to be used.
    pub has_scratch: bool,
}

impl IntelMover {
    /// The lanes one unit of each lane's own registers has, and the first of them.
    fn lanes_of(&self, unit: Register) -> (u8, u8) {
        let row = self.shape.row();
        let lanes = self.shape.lanes / row;
        (lanes, (unit.at() % u16::from(row)) as u8 * lanes)
    }

    fn by_lane(&self, opcode: Opcode, to: Register, operands: &[Operand]) -> IntelInstruction {
        let (lanes, first) = self.lanes_of(to);
        IntelInstruction {
            first,
            ..IntelInstruction::new(opcode, lanes, Operand::of(to, Type::U32), operands)
        }
    }

    /// The word a stored flag is in.
    fn flag_word(&mut self, slot: u32) -> Operand {
        self.is_out_of_room |= slot >= u32::from(WORDS_FOR_FLAGS) * 2;
        let slot = slot.min(u32::from(WORDS_FOR_FLAGS) * 2 - 1) as u16;
        let first = self.shape.words() - RESERVED_WORDS;
        Operand::at(
            Register::fixed(SCALAR, first + slot / 2, 1),
            slot % 2 * 2,
            Type::U16,
            Stride::ONE,
        )
    }

    /// The message for one row of stored registers, with the register its addresses are in.
    fn message(
        &mut self,
        slot: u32,
        is_store: bool,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<IntelInstruction>>,
    ) -> (Message, Register) {
        self.is_out_of_room |= !self.has_scratch;
        let shape = self.shape;
        let generation = shape.generation;
        let place = self.scratch_start + slot * u32::from(generation.register_bytes());
        let lanes = scratch_lanes(shape);
        let mut message = scratch_message(shape, is_store);
        if generation >= Generation::Xe2 && place < MOST_OFFSET {
            message.offset = place as i32;
            return (message, lanes);
        }
        if place == 0 {
            return (message, lanes);
        }
        let row = shape.row();
        let address = virtuals.define(VECTOR, row, row);
        steps.push(Step::Own(IntelInstruction::new(
            Opcode::Add,
            shape.lanes,
            Operand::of(address, Type::U32),
            &[Operand::of(lanes, Type::U32), Operand::word(place)],
        )));
        (message, address)
    }
}

/// Reads or writes one word for each lane in the thread's scratch memory.
pub(super) fn scratch_message(shape: Shape, is_store: bool) -> Message {
    if shape.generation.has_lsc() {
        let operation = if is_store { lsc::STORE } else { lsc::LOAD };
        return Message {
            extended_by: Some(scratch_surface(shape)),
            is_surface_alone: true,
            ..Message::new(
                Unit::Memory,
                operation
                    | lsc::ADDRESS_32
                    | lsc::DATA_32
                    | lsc::SURFACE_STATE
                    | lsc::cache(shape.generation, lsc::Reach::Near),
            )
        };
    }
    super::memory::untyped_words(shape, super::memory::STATELESS, 1, is_store)
}

impl Mover<IntelInstruction> for IntelMover {
    fn move_to(&mut self, to: Register, from: Source, steps: &mut Vec<IntelInstruction>) {
        let from = match from {
            Source::Register(from) => from,
            Source::Bits(bits) => {
                match to.file {
                    VECTOR => {
                        let row = self.shape.row();
                        for at in (0..to.size).step_by(row.into()) {
                            let value = if at == 0 { bits } else { 0 };
                            steps.push(IntelInstruction::new(
                                Opcode::Mov,
                                self.shape.lanes,
                                Operand::of(to.part(at, row), Type::U32),
                                &[Operand::word(value)],
                            ));
                        }
                    }
                    SCALAR => {
                        for at in 0..to.size {
                            let value = if at == 0 { bits } else { 0 };
                            steps.push(IntelInstruction::whole(
                                Opcode::Mov,
                                1,
                                Operand::of(to.part(at, 1), Type::U32),
                                &[Operand::word(value)],
                            ));
                        }
                    }
                    _ => steps.push(IntelInstruction::whole(
                        Opcode::Mov,
                        1,
                        flag_bits(to),
                        &[Operand::half(bits as u16)],
                    )),
                }
                return;
            }
        };
        match (to.file, from.file) {
            (SCALAR, SCALAR) => {
                let most = u16::from(self.shape.generation.register_bytes()) / 4;
                let mut at = 0u8;
                while at < to.size {
                    let left = u16::from(to.size - at);
                    let room = |register: Register| most - (register.at() + u16::from(at)) % most;
                    let count = left.min(room(to)).min(room(from));
                    let count = 1 << count.ilog2();
                    steps.push(move_words(to.part(at, count), from.part(at, count), count));
                    at += count;
                }
            }
            (VECTOR, VECTOR) => {
                let row = self.shape.row();
                let mut at = 0;
                while at < to.size {
                    let rows = u16::from(row);
                    let is_aligned = (to.at() + u16::from(at)).is_multiple_of(rows)
                        && (from.at() + u16::from(at)).is_multiple_of(rows)
                        && to.size - at >= row;
                    if is_aligned {
                        steps.push(IntelInstruction::new(
                            Opcode::Mov,
                            self.shape.lanes,
                            Operand::of(to.part(at, row), Type::U32),
                            &[Operand::of(from.part(at, row), Type::U32)],
                        ));
                        at += row;
                    } else {
                        let from = Operand::of(from.part(at, 1), Type::U32);
                        steps.push(self.by_lane(Opcode::Mov, to.part(at, 1), &[from]));
                        at += 1;
                    }
                }
            }
            (VECTOR, _) => {
                for at in 0..to.size {
                    let from = Operand::of(from.part(at, 1), Type::U32);
                    steps.push(self.by_lane(Opcode::Mov, to.part(at, 1), &[from]));
                }
            }
            _ => {
                for at in 0..to.size {
                    let half = |register: Register| flag_bits(register.part(at, 1));
                    let to = match to.file {
                        FLAG => half(to),
                        _ => Operand::of(to.part(at, 1), Type::U32),
                    };
                    steps.push(IntelInstruction::whole(Opcode::Mov, 1, to, &[half(from)]));
                }
            }
        }
    }

    fn swap(&mut self, a: Register, b: Register, steps: &mut Vec<IntelInstruction>) {
        for (to, with) in [(a, b), (b, a), (a, b)] {
            let read = |register: Register| match register.file {
                FLAG => flag_bits(register),
                _ => Operand::of(register, Type::U32),
            };
            let operands = [read(to), read(with)];
            steps.push(match to.file {
                VECTOR => self.by_lane(Opcode::Xor, to, &operands),
                _ => IntelInstruction::whole(Opcode::Xor, 1, read(to), &operands),
            });
        }
    }

    fn store(
        &mut self,
        slot: u32,
        from: Register,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<IntelInstruction>>,
    ) {
        match from.file {
            VECTOR => {
                let row = self.shape.row();
                for at in (0..from.size).step_by(row.into()) {
                    let (message, address) =
                        self.message(slot + u32::from(at), true, virtuals, steps);
                    steps.push(Step::Own(IntelInstruction::send(
                        self.shape.lanes,
                        message,
                        None,
                        address,
                        Some(from.part(at, row)),
                    )));
                }
            }
            FLAG => {
                let to = self.flag_word(slot);
                steps.push(Step::Own(IntelInstruction::whole(
                    Opcode::Mov,
                    1,
                    to,
                    &[flag_bits(from)],
                )));
            }
            _ => self.is_out_of_room = true,
        }
    }

    fn load(
        &mut self,
        slot: u32,
        to: Register,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<IntelInstruction>>,
    ) {
        match to.file {
            VECTOR => {
                let row = self.shape.row();
                for at in (0..to.size).step_by(row.into()) {
                    let (message, address) =
                        self.message(slot + u32::from(at), false, virtuals, steps);
                    steps.push(Step::Own(IntelInstruction::send(
                        self.shape.lanes,
                        message,
                        Some(to.part(at, row)),
                        address,
                        None,
                    )));
                }
            }
            FLAG => {
                let from = self.flag_word(slot);
                steps.push(Step::Own(IntelInstruction::whole(
                    Opcode::Mov,
                    1,
                    flag_bits(to),
                    &[from],
                )));
            }
            _ => self.is_out_of_room = true,
        }
    }
}

/// How long instructions take, roughly, and which keep their order.
pub(super) struct IntelTiming;

const MEMORY: u8 = 1;
const IMAGES: u8 = 1 << 1;
const SHARED: u8 = 1 << 2;
const OUTSIDE: u8 = 1 << 3;
const LIVE_LANES: u8 = 1 << 4;

impl Timing<IntelInstruction> for IntelTiming {
    fn latency(&self, instruction: &IntelInstruction) -> u32 {
        match (instruction.opcode, &instruction.message) {
            (_, Some(message)) => match message.unit {
                Unit::Sampler => 50,
                Unit::Shared => 15,
                Unit::Images | Unit::Memory | Unit::Data0 | Unit::Data1 => 35,
                _ => 10,
            },
            (Opcode::Math, _) => 10,
            (Opcode::Mul | Opcode::Mad | Opcode::PMulHigh, _) => 4,
            (Opcode::PShuffle | Opcode::PPickLane, _) => 4,
            _ => 2,
        }
    }

    fn order(&self, instruction: &IntelInstruction) -> Order {
        let Some(message) = &instruction.message else {
            if instruction.is_fence() {
                return Order::FENCE;
            }
            let changes_live = instruction
                .compared
                .is_some_and(|compared| compared.is_kept);
            return match (changes_live, instruction.reads_changing()) {
                (true, _) => Order {
                    reads: 0,
                    writes: LIVE_LANES,
                },
                (_, true) => Order::FENCE,
                _ => Order::default(),
            };
        };
        if message.is_last || super::memory::is_fence(message) {
            return Order::FENCE;
        }
        let kind = match message.unit {
            Unit::Memory => MEMORY,
            Unit::Data0 | Unit::Data1 => MEMORY | IMAGES | SHARED,
            Unit::Images => IMAGES,
            Unit::Shared => SHARED,
            Unit::Sampler => {
                return Order {
                    reads: IMAGES,
                    writes: 0,
                };
            }
            Unit::RenderCache | Unit::Urb => OUTSIDE,
            Unit::Gateway | Unit::ThreadSpawner => return Order::FENCE,
        };
        let is_write = instruction.is_effect() || super::memory::is_atomic(message);
        let reads = match instruction.predicate {
            Some(_) => LIVE_LANES,
            None => 0,
        };
        match is_write {
            true => Order {
                reads,
                writes: kind,
            },
            false => Order {
                reads: reads | kind,
                writes: 0,
            },
        }
    }

    fn is_jump(&self, instruction: &IntelInstruction) -> bool {
        instruction.opcode.is_jump()
    }
}

/// Has the instruction that computes a number keep it between 0 and 1 itself, where the next
/// one did only that.
pub(super) fn fold_clamps(program: &mut Program<IntelInstruction>) {
    let reads = count_reads(program);
    for block in &mut program.blocks {
        let mut index = 0;
        while index < block.steps.len() {
            if let Some((from, result)) = clamped_copy(&block.steps[index])
                && let Some(number) = virtual_of(from)
                && reads[number] == 1
                && let Some(maker) = block.steps[..index].iter_mut().rev().find_map(|step| {
                    let Step::Own(own) = step else {
                        return None;
                    };
                    (own.result.register() == Some(from)).then_some(own)
                })
                && keeps_float(maker, result.kind())
            {
                maker.is_clamped = true;
                maker.result = result;
                block.steps.remove(index);
                continue;
            }
            index += 1;
        }
    }
}

/// The register an instruction only clamps, and what it writes.
fn clamped_copy(step: &Step<IntelInstruction>) -> Option<(Register, Operand)> {
    let Step::Own(own) = step else {
        return None;
    };
    let from = own.operands.first()?;
    let is_copy = own.opcode == Opcode::Mov
        && own.is_clamped
        && own.predicate.is_none()
        && own.result.kind() == from.kind();
    let register = from.register()?;
    let is_plain = *from == Operand::of(register, from.kind());
    let is_same_size = own.result.register()?.size == register.size;
    (is_copy && is_plain && is_same_size).then_some((register, own.result))
}

/// Whether its result is a float it can clamp.
fn keeps_float(own: &IntelInstruction, kind: Type) -> bool {
    matches!(
        own.opcode,
        Opcode::Add | Opcode::Mul | Opcode::Mad | Opcode::Math
    ) && own.result.kind() == kind
        && kind.is_float()
        && !own.is_updated
        && own.predicate.is_none()
}

/// Puts the parts of a message, or of anything not laid out by lane, together in `result`.
pub(super) fn gather(
    result: Register,
    parts: impl IntoIterator<Item = (Piece, Operand)>,
) -> IntelInstruction {
    let (pieces, operands): (Vec<Piece>, Vec<Operand>) = parts.into_iter().unzip();
    let kind = Type::U32;
    IntelInstruction {
        pieces,
        is_early: true,
        ..IntelInstruction::whole(
            Opcode::PGather,
            1,
            Operand::at(result, 0, kind, Stride::every(1)),
            &operands,
        )
    }
}

/// The same instruction, only for the lanes of `flag`.
pub(super) fn only(own: IntelInstruction, flag: Option<Register>) -> IntelInstruction {
    match flag {
        Some(flag) => own.with(Predicate::on(flag)),
        None => own,
    }
}
