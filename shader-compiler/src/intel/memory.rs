//! Reads, writes and atomic operations, by the memory unit of generation 12.5 and later and by
//! the data port before.

use super::glue::{gather, scratch_lanes, scratch_message};
use super::instruction::{
    IntelInstruction, Message, Operand, Piece, SCALAR, Stride, Type, VECTOR, named,
};
use super::opcodes::{Opcode, Unit};
use super::select::{Pointed, Selector, words_of};
use super::{Generation, Shape};
use crate::ir::{Access, Alu, AtomicOperation, Ordered, Resource, Results, Space, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

/// The number that stands for all of memory in the data port's messages, without a surface.
pub(super) const STATELESS: u32 = 253;
const SHARED_SURFACE: u32 = 254;
/// The most words one message has for a lane.
const MOST_WORDS: u8 = 4;

/// The memory unit's messages.
pub(super) mod lsc {
    use super::Generation;

    pub(in super::super) const LOAD: u32 = 0;
    pub(in super::super) const LOAD_MASKED: u32 = 2;
    pub(in super::super) const STORE: u32 = 4;
    pub(in super::super) const STORE_MASKED: u32 = 6;
    pub(in super::super) const FENCE: u32 = 31;
    pub(in super::super) const OPERATION: u32 = 0x3F;
    pub(in super::super) const ADDRESS_32: u32 = 2 << 7;
    pub(in super::super) const ADDRESS_64: u32 = 3 << 7;
    pub(in super::super) const DATA_32: u32 = 2 << 9;
    pub(in super::super) const DATA_64: u32 = 3 << 9;
    /// A byte, and half a word, in the low bits of a word.
    pub(in super::super) const DATA_8: u32 = 4 << 9;
    pub(in super::super) const DATA_16: u32 = 5 << 9;
    /// One address, with its words one after another.
    pub(in super::super) const TRANSPOSED: u32 = 1 << 15;
    pub(in super::super) const BINDLESS: u32 = 1 << 29;
    pub(in super::super) const SURFACE_STATE: u32 = 2 << 29;

    /// Who sees what is written, and whose writes are seen.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(in super::super) enum Reach {
        /// The lanes near by, until a fence.
        Near,
        /// Every shader on the GPU.
        Far,
        /// Everyone.
        Everywhere,
    }

    pub(in super::super) const fn cache(generation: Generation, reach: Reach) -> u32 {
        const THROUGH_FIRST: u32 = 2;
        const UNCACHED: u32 = 1;
        let is_new = generation.is_xe2();
        let mode = match reach {
            Reach::Near => 0,
            Reach::Everywhere if !is_new => UNCACHED,
            Reach::Far | Reach::Everywhere => THROUGH_FIRST,
        };
        match is_new {
            true => (mode * 2) << 16,
            false => mode << 17,
        }
    }

    /// So many words for each lane, or for the one address.
    pub(in super::super) const fn count(words: u8) -> u32 {
        let code = match words {
            1..=4 => words as u32 - 1,
            5..=8 => 4,
            9..=16 => 5,
            17..=32 => 6,
            _ => 7,
        };
        code << 12
    }
}

/// The kinds of message of the data port.
pub(super) mod port {
    pub(in super::super) const KIND_AT: u32 = 14;
    pub(in super::super) const CONTROL_AT: u32 = 8;
    pub(in super::super) const BYTE_READ: u32 = 4;
    pub(in super::super) const FENCE: u32 = 7;
    pub(in super::super) const BYTE_WRITE: u32 = 12;
    pub(in super::super) const UNTYPED_READ: u32 = 1;
    pub(in super::super) const UNTYPED_ATOMIC: u32 = 2;
    pub(in super::super) const TYPED_READ: u32 = 5;
    pub(in super::super) const TYPED_ATOMIC: u32 = 6;
    pub(in super::super) const UNTYPED_WRITE: u32 = 9;
    pub(in super::super) const TYPED_WRITE: u32 = 0xD;
    pub(in super::super) const GLOBAL_BYTE_READ: u32 = 0x10;
    pub(in super::super) const GLOBAL_READ: u32 = 0x11;
    pub(in super::super) const GLOBAL_ATOMIC: u32 = 0x12;
    pub(in super::super) const GLOBAL_HALF_ATOMIC: u32 = 0x13;
    pub(in super::super) const GLOBAL_BLOCK_READ: u32 = 0x14;
    pub(in super::super) const GLOBAL_WRITE: u32 = 0x19;
    pub(in super::super) const GLOBAL_BYTE_WRITE: u32 = 0x1A;
    pub(in super::super) const UNTYPED_FLOAT_ATOMIC: u32 = 0x1B;
    pub(in super::super) const GLOBAL_FLOAT_ATOMIC: u32 = 0x1D;
    pub(in super::super) const GLOBAL_HALF_FLOAT_ATOMIC: u32 = 0x1E;

    pub(in super::super) const fn message(kind: u32, control: u32, surface: u32) -> u32 {
        kind << KIND_AT | control << CONTROL_AT | surface
    }
}

/// The message that reads or writes up to four words for each lane through the data port.
pub(super) fn untyped_words(shape: Shape, surface: u32, count: u8, is_store: bool) -> Message {
    let kind = match is_store {
        true => port::UNTYPED_WRITE,
        false => port::UNTYPED_READ,
    };
    let control = words_control(shape.lanes, count);
    Message::new(Unit::Data1, port::message(kind, control, surface))
}

/// The components left out and how many lanes there are.
pub(super) const fn words_control(lanes: u8, count: u8) -> u32 {
    let missing = 0xF & 0xF << count;
    let lanes = if lanes == 16 { 1 } else { 2 };
    missing | lanes << 4
}

/// Whether a message both reads and writes, other than a fence.
pub(super) const fn is_atomic(message: &Message) -> bool {
    match message.unit {
        Unit::Memory | Unit::Shared | Unit::Images => {
            matches!(message.descriptor & lsc::OPERATION, 8..=26)
        }
        Unit::Data1 => matches!(
            message.descriptor >> port::KIND_AT & 0x1F,
            port::UNTYPED_ATOMIC
                | port::TYPED_ATOMIC
                | port::GLOBAL_ATOMIC
                | port::GLOBAL_HALF_ATOMIC
                | port::UNTYPED_FLOAT_ATOMIC
                | port::GLOBAL_FLOAT_ATOMIC
                | port::GLOBAL_HALF_FLOAT_ATOMIC
        ),
        _ => false,
    }
}

/// Whether a message only waits for others.
pub(super) const fn is_fence(message: &Message) -> bool {
    match message.unit {
        Unit::Memory | Unit::Shared | Unit::Images => {
            message.descriptor & lsc::OPERATION == lsc::FENCE
        }
        Unit::Data0 => message.descriptor >> port::KIND_AT & 0x1F == port::FENCE,
        _ => false,
    }
}

/// The memory unit's number for an atomic operation.
pub(super) const fn lsc_atomic(operation: AtomicOperation) -> u32 {
    match operation {
        AtomicOperation::Load => 10,
        AtomicOperation::Store | AtomicOperation::Exchange => 11,
        AtomicOperation::IAdd => 12,
        AtomicOperation::SMin => 14,
        AtomicOperation::SMax => 15,
        AtomicOperation::UMin => 16,
        AtomicOperation::UMax => 17,
        AtomicOperation::CompareExchange => 18,
        AtomicOperation::FAdd => 19,
        AtomicOperation::FMin => 21,
        AtomicOperation::FMax => 22,
        AtomicOperation::And => 24,
        AtomicOperation::Or => 25,
        AtomicOperation::Xor => 26,
    }
}

/// The data port's number for an atomic operation, and whether it is one on floats.
pub(super) const fn port_atomic(operation: AtomicOperation) -> Option<(u32, bool)> {
    Some(match operation {
        AtomicOperation::And => (1, false),
        AtomicOperation::Or | AtomicOperation::Load => (2, false),
        AtomicOperation::Xor => (3, false),
        AtomicOperation::Exchange | AtomicOperation::Store => (4, false),
        AtomicOperation::IAdd => (7, false),
        AtomicOperation::SMax => (10, false),
        AtomicOperation::SMin => (11, false),
        AtomicOperation::UMax => (12, false),
        AtomicOperation::UMin => (13, false),
        AtomicOperation::CompareExchange => (14, false),
        AtomicOperation::FMax => (1, true),
        AtomicOperation::FMin => (2, true),
        AtomicOperation::FAdd => return None,
    })
}

pub(super) const fn reach_of(access: Access) -> lsc::Reach {
    match (access.volatile, access.coherent) {
        (true, _) => lsc::Reach::Everywhere,
        (_, true) => lsc::Reach::Far,
        _ => lsc::Reach::Near,
    }
}

/// Which memory an address is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Global,
    /// Global, within the 4 GiB the high half names.
    Near,
    Shared,
    Scratch,
}

/// Where an access goes: a sum of words each lane may have its own of and a number.
#[derive(Debug, Clone, Copy)]
struct Target {
    place: Place,
    low: Operand,
    high: Operand,
    number: i64,
}

/// A run of lanes: the first, and how many.
pub(super) type Lanes = (u8, u8);

impl Selector<'_> {
    pub(super) const fn all_lanes(&self) -> Lanes {
        (0, self.shape.lanes)
    }

    /// The lanes in runs of at most eight.
    pub(super) fn halves(&self) -> impl Iterator<Item = Lanes> + use<> {
        const EIGHT: u8 = 8;
        (0..self.shape.lanes)
            .step_by(EIGHT.into())
            .map(|first| (first, EIGHT))
    }

    /// The parts of a message that put a number of one or two words for each of `lanes` at
    /// `byte`.
    pub(super) fn number_parts(
        &self,
        byte: u16,
        number: &[Operand],
        (first, count): Lanes,
    ) -> Vec<(Piece, Operand)> {
        let every = number.len() as u8;
        let run = (self.generation().register_bytes() / 2 / every).min(count);
        let mut parts = Vec::new();
        for (word, operand) in (0..).zip(number) {
            for from in (0..count).step_by(run.into()) {
                let piece = Piece {
                    byte: byte + u16::from(from) * u16::from(every) * 4 + word * 4,
                    kind: Type::U32,
                    every,
                    first: from,
                    lanes: run,
                };
                parts.push((piece, operand.from_lane(first + from)));
            }
        }
        parts
    }

    /// Puts numbers of one or two words for `lanes` in `result`, one number after another as a
    /// message has them.
    pub(super) fn fill_payload(
        &mut self,
        result: Register,
        numbers: &[Vec<Operand>],
        lanes: Lanes,
    ) {
        let mut parts = Vec::new();
        let mut byte = 0;
        for number in numbers {
            parts.extend(self.number_parts(byte, number, lanes));
            byte += number.len() as u16 * u16::from(lanes.1) * 4;
        }
        self.push(gather(result, parts));
    }

    /// The same in new registers.
    pub(super) fn payload(&mut self, numbers: &[Vec<Operand>], lanes: Lanes) -> Register {
        let words: u8 = numbers.iter().map(|words| words.len() as u8).sum();
        let result = self.aligned_register(words * lanes.1);
        self.fill_payload(result, numbers, lanes);
        result
    }

    /// Takes numbers of two words out of a message, for the lanes that run.
    pub(super) fn take_wide(&mut self, from: Register, to: Register, (first, count): Lanes) {
        let run = (self.generation().register_bytes() / 4).min(count);
        for word in 0..2 {
            let to = Operand::of(self.word_of(to, word), Type::U32);
            for lane in (0..count).step_by(run.into()) {
                let byte = u16::from(lane) * 8 + u16::from(word) * 4;
                let from = Operand::at(from, byte, Type::U32, Stride::every(2));
                self.push(IntelInstruction {
                    first: first + lane,
                    is_updated: true,
                    ..IntelInstruction::new(Opcode::Mov, run, to.from_lane(first + lane), &[from])
                });
            }
        }
    }

    /// The part of the extended descriptor with a number to add to a flat address, where the
    /// message takes it.
    const fn flat_offset(&self, number: i64) -> Option<u32> {
        const REACH: i64 = 1 << 19;
        let fits = number >= -REACH && number < REACH;
        if number == 0 {
            Some(0)
        } else if self.shape.generation.is_xe2() && fits {
            Some((number as u32) << 12)
        } else {
            None
        }
    }

    /// Adds `number` to an address, for all lanes at once or for each.
    fn moved(&mut self, file: u8, target: &Target, number: i64) -> [Operand; 2] {
        let Target {
            place, low, high, ..
        } = *target;
        if number == 0 {
            return [low, high];
        }
        let bits = [number as u32, (number >> 32) as u32].map(Operand::word);
        if place == Place::Global {
            let sum = self.wide_sum(file, [low, high], bits);
            return [0, 1].map(|word| Operand::of(self.word_of(sum, word), Type::U32));
        }
        let low = match low {
            Operand::Bits(known, _) => Operand::word(known.wrapping_add(bits_of(bits[0]))),
            _ => Operand::of(
                self.compute(Opcode::Add, Type::U32, file, &[low, bits[0]]),
                Type::U32,
            ),
        };
        [low, high]
    }

    /// The addresses of `target` and `after` bytes on for `lanes`, as a message has them, with
    /// what is left for the message to add.
    fn address(&mut self, target: &Target, after: i64, lanes: Lanes) -> (Register, u32) {
        let number = target.number + after;
        let (number, rest) = match (target.place, self.flat_offset(number)) {
            (Place::Scratch, _) | (_, None) => (number, 0),
            (_, Some(offset)) => (0, offset),
        };
        let file = match (target.low, target.high) {
            (Operand::Region(low), _) if low.register.file == VECTOR => VECTOR,
            (_, Operand::Region(high)) if high.register.file == VECTOR => VECTOR,
            _ => SCALAR,
        };
        let [low, high] = self.moved(file, target, number);
        let register = match target.place {
            Place::Global | Place::Near => self.payload(&[alloc::vec![low, high]], lanes),
            Place::Shared => self.payload_row(low, lanes),
            Place::Scratch => {
                let start = Operand::of(scratch_lanes(self.shape), Type::U32);
                match low {
                    Operand::Bits(0, _) => self.payload_row(start, lanes),
                    _ => {
                        let sum = self.by_lane(Opcode::Add, &[start, low]);
                        self.payload_row(Operand::of(sum, Type::U32), lanes)
                    }
                }
            }
        };
        (register, rest)
    }

    /// One word for each of `lanes`, as a message has them.
    fn payload_row(&mut self, word: Operand, lanes: Lanes) -> Register {
        match word {
            Operand::Region(region)
                if region.register.file == VECTOR
                    && word == Operand::of(region.register, Type::U32)
                    && lanes == self.all_lanes() =>
            {
                region.register
            }
            _ => self.payload(&[alloc::vec![word]], lanes),
        }
    }

    /// The message for `count` words of each lane, or for `bytes` of a small number.
    fn words_message(
        &self,
        place: Place,
        (count, bytes): (u8, u8),
        is_store: bool,
        reach: lsc::Reach,
    ) -> Message {
        let shape = self.shape;
        if shape.generation.has_lsc() {
            let data = match bytes {
                1 => lsc::DATA_8,
                2 => lsc::DATA_16,
                _ => lsc::DATA_32,
            };
            let operation = if is_store { lsc::STORE } else { lsc::LOAD };
            let common = operation | data | lsc::count(count);
            let cache = lsc::cache(shape.generation, reach);
            return match place {
                Place::Global | Place::Near => {
                    Message::new(Unit::Memory, common | lsc::ADDRESS_64 | cache)
                }
                Place::Shared => Message::new(Unit::Shared, common | lsc::ADDRESS_32),
                Place::Scratch => Message {
                    descriptor: common | lsc::ADDRESS_32 | lsc::SURFACE_STATE,
                    ..scratch_message(shape, is_store)
                },
            };
        }
        let is_global = matches!(place, Place::Global | Place::Near);
        let surface = match place {
            Place::Shared => SHARED_SURFACE,
            _ => STATELESS,
        };
        if bytes < 4 {
            let size = u32::from(bytes / 2) << 2;
            let is_sixteen = u32::from(shape.lanes == 16);
            return match (is_global, is_store) {
                (true, _) => {
                    let kind = match is_store {
                        true => port::GLOBAL_BYTE_WRITE,
                        false => port::GLOBAL_BYTE_READ,
                    };
                    let control = size | is_sixteen << 4;
                    Message::new(Unit::Data1, port::message(kind, control, surface))
                }
                (false, _) => {
                    let kind = match is_store {
                        true => port::BYTE_WRITE,
                        false => port::BYTE_READ,
                    };
                    let control = size | is_sixteen;
                    Message::new(Unit::Data0, port::message(kind, control, surface))
                }
            };
        }
        if !is_global {
            return untyped_words(shape, surface, count, is_store);
        }
        let kind = match is_store {
            true => port::GLOBAL_WRITE,
            false => port::GLOBAL_READ,
        };
        let control = words_control(shape.lanes, count);
        Message::new(Unit::Data1, port::message(kind, control, surface))
    }

    /// How far apart two words of a lane are.
    fn word_bytes(&self, place: Place) -> i64 {
        match place {
            Place::Scratch => 4 * i64::from(self.shape.lanes),
            _ => 4,
        }
    }

    fn load_words(&mut self, target: &Target, count: u8, reach: lsc::Reach) -> Vec<Operand> {
        let most = match target.place {
            Place::Scratch => 1,
            _ => MOST_WORDS,
        };
        let step = self.word_bytes(target.place);
        let mut words = Vec::with_capacity(count.into());
        while (words.len() as u8) < count {
            let at = words.len() as u8;
            let run = most.min(count - at);
            let (address, rest) = self.address(target, i64::from(at) * step, self.all_lanes());
            let to = self.vector_register(run);
            let mut message = self.words_message(target.place, (run, 4), false, reach);
            message.extended |= rest;
            self.push(IntelInstruction::send(
                self.lanes(),
                message,
                Some(to),
                address,
                None,
            ));
            words.extend((0..run).map(|word| Operand::of(self.word_of(to, word), Type::U32)));
        }
        words
    }

    fn store_words(&mut self, target: &Target, words: &[Operand], reach: lsc::Reach) {
        let most = match target.place {
            Place::Scratch => 1,
            _ => MOST_WORDS,
        };
        let step = self.word_bytes(target.place);
        for (place, run) in (0i64..).zip(words.chunks(most.into())) {
            let after = place * i64::from(most) * step;
            let (address, rest) = self.address(target, after, self.all_lanes());
            let data = match run {
                &[only] => self.payload_row(only, self.all_lanes()),
                _ => self.join(VECTOR, run),
            };
            let count = run.len() as u8;
            let mut message = self.words_message(target.place, (count, 4), true, reach);
            message.extended |= rest;
            let store = IntelInstruction::send(self.lanes(), message, None, address, Some(data));
            let store = self.in_live_lanes(store);
            self.push(store);
        }
    }

    /// Adds up a 64-bit address, its known part apart.
    fn global(&mut self, address: Value) -> Target {
        let mut number = 0u64;
        let mut shared: Option<[Operand; 2]> = None;
        let mut own: Option<[Operand; 2]> = None;
        let mut left = alloc::vec![address];
        while let Some(value) = left.pop() {
            if let Some(bits) = self.known[value.index()] {
                number = number.wrapping_add(bits);
                continue;
            }
            let is_shared = self.is_scalar[value.index()];
            if let Some(maker) = self.makers[value.index()]
                && maker.alu == Alu::IAdd
            {
                let parts = maker.arguments;
                let parts = parts.as_slice();
                let has_known = parts.iter().any(|&part| self.known[part.index()].is_some());
                if !is_shared || has_known {
                    left.extend_from_slice(parts);
                    continue;
                }
            }
            let words = self.words(value);
            let words = [words[0], words[1]];
            let (file, sum) = match is_shared {
                true => (SCALAR, &mut shared),
                false => (VECTOR, &mut own),
            };
            let before = *sum;
            let total = match before {
                None => words,
                Some(before) => self.sum_words(file, before, words),
            };
            match is_shared {
                true => shared = Some(total),
                false => own = Some(total),
            }
        }
        let [low, high] = match (shared, own) {
            (Some(shared), Some(own)) => self.sum_words(VECTOR, own, shared),
            (Some(only), None) | (None, Some(only)) => only,
            (None, None) => [Operand::ZERO; 2],
        };
        Target {
            place: Place::Global,
            low,
            high,
            number: number as i64,
        }
    }

    fn sum_words(&mut self, file: u8, a: [Operand; 2], b: [Operand; 2]) -> [Operand; 2] {
        let sum = self.wide_sum(file, a, b);
        [0, 1].map(|word| Operand::of(self.word_of(sum, word), Type::U32))
    }

    /// The address a space with 32-bit addresses starts at.
    fn start_of(&mut self, space: &Space) -> Option<Register> {
        match space {
            Space::Table(table) => Some(self.pointer(Pointed::Table(*table))),
            Space::PushConstant => Some(self.pointer(Pointed::PushConstants)),
            Space::Constants => Some(self.pointer(Pointed::Constants)),
            _ => None,
        }
    }

    /// Where `more` bytes after `address` in `space` are, for words or for a small number.
    fn target(
        &mut self,
        space: &Space,
        address: Value,
        more: u32,
        is_word: bool,
    ) -> Option<Target> {
        let known = self.known[address.index()];
        let high = Operand::ZERO;
        Some(match space {
            Space::Global => {
                let target = self.global(address);
                Target {
                    number: target.number + i64::from(more),
                    ..target
                }
            }
            Space::Shared => {
                let (low, number) = match known {
                    Some(number) => (Operand::ZERO, number as i64),
                    None => (self.read(address, Type::U32), 0),
                };
                Target {
                    place: Place::Shared,
                    low,
                    high,
                    number: number + i64::from(more),
                }
            }
            Space::Scratch => self.scratch(address, known, more, is_word),
            _ => {
                let Some(start) = self.start_of(space) else {
                    self.unsupported("memory of a stage written out before");
                    return None;
                };
                let [low, high] = [0, 1].map(|word| Operand::of(start.part(word, 1), Type::U32));
                let (low, number) = match known {
                    Some(number) => (low, number as i64),
                    None => {
                        let file = match self.is_scalar[address.index()] {
                            true => SCALAR,
                            false => VECTOR,
                        };
                        let offset = self.read(address, Type::U32);
                        let sum = self.compute(Opcode::Add, Type::U32, file, &[low, offset]);
                        (Operand::of(sum, Type::U32), 0)
                    }
                };
                Target {
                    place: Place::Near,
                    low,
                    high,
                    number: number + i64::from(more),
                }
            }
        })
    }

    /// A place in each lane's own memory, whose words lie between those of the others.
    fn scratch(&mut self, address: Value, known: Option<u64>, more: u32, is_word: bool) -> Target {
        const IN_WORD: u32 = 3;
        let lanes = u32::from(self.shape.lanes);
        let spread = |byte: u32| (byte & !IN_WORD) * lanes + (byte & IN_WORD);
        let (low, number) = match known {
            Some(byte) => (Operand::ZERO, spread(byte as u32 + more)),
            None => {
                let mut byte = self.read(address, Type::U32);
                let by = Operand::word(lanes.ilog2());
                if is_word {
                    let low = self.by_lane(Opcode::Shl, &[byte, by]);
                    (Operand::of(low, Type::U32), spread(more))
                } else {
                    if more > 0 {
                        let sum = self.by_lane(Opcode::Add, &[byte, Operand::word(more)]);
                        byte = Operand::of(sum, Type::U32);
                    }
                    let word = self.by_lane(Opcode::And, &[byte, Operand::word(!IN_WORD)]);
                    let word = self.by_lane(Opcode::Shl, &[Operand::of(word, Type::U32), by]);
                    let within = self.by_lane(Opcode::And, &[byte, Operand::word(IN_WORD)]);
                    let both = [word, within].map(|part| Operand::of(part, Type::U32));
                    let sum = self.by_lane(Opcode::Or, &both);
                    (Operand::of(sum, Type::U32), 0)
                }
            }
        };
        Target {
            place: Place::Scratch,
            low,
            high: Operand::ZERO,
            number: number.into(),
        }
    }

    /// Loads `count` words all lanes share.
    fn load_shared(&mut self, target: &Target, count: u8) -> Vec<Operand> {
        const EIGHT: u8 = 8;
        let has_lsc = self.generation().has_lsc();
        let mut words = Vec::with_capacity(count.into());
        while (words.len() as u8) < count {
            let at = words.len() as u8;
            let left = count - at;
            let run = match left {
                16.. if has_lsc => 16,
                EIGHT.. => EIGHT,
                4.. if has_lsc => 4,
                _ => left,
            };
            let number = target.number + i64::from(at) * 4;
            let (number, rest) = match self.flat_offset(number) {
                Some(offset) if has_lsc => (0, offset),
                _ => (number, 0),
            };
            let words_of_address = self.moved(SCALAR, target, number);
            let address = self.aligned_register(2);
            self.fill(address.part(0, 2), &words_of_address);
            let to = self.aligned_register(run);
            let (lanes, message) = match has_lsc {
                true => {
                    let cache = lsc::cache(self.generation(), lsc::Reach::Near);
                    let kind = lsc::LOAD | lsc::ADDRESS_64 | lsc::DATA_32 | lsc::TRANSPOSED;
                    let mut message = Message::new(Unit::Memory, kind | lsc::count(run) | cache);
                    message.extended = rest;
                    (1, message)
                }
                false => {
                    const UNALIGNED: u32 = 1 << 3;
                    let size = if run > 4 { 2 } else { 0 };
                    let descriptor =
                        port::message(port::GLOBAL_BLOCK_READ, UNALIGNED | size, STATELESS);
                    let mut message = Message::new(Unit::Data1, descriptor);
                    message.has_header = true;
                    (EIGHT, message)
                }
            };
            self.push(IntelInstruction {
                is_whole: true,
                ..IntelInstruction::send(lanes, message, Some(to), address, None)
            });
            let taken: Vec<Operand> = (0..run)
                .map(|word| Operand::of(to.part(word, 1), Type::U32))
                .collect();
            let kept = self.join(SCALAR, &taken);
            words.extend((0..run).map(|word| Operand::of(kept.part(word, 1), Type::U32)));
        }
        words
    }

    /// The first `count` words at the address in `start`.
    pub(super) fn load_from(&mut self, start: Register, count: u8) -> Vec<Operand> {
        let [low, high] = [0, 1].map(|word| Operand::of(start.part(word, 1), Type::U32));
        let target = Target {
            place: Place::Near,
            low,
            high,
            number: 0,
        };
        self.load_shared(&target, count)
    }

    /// Hands out the words read to the values they are.
    pub(super) fn keep_words(&mut self, results: Results, words: &[Operand]) {
        let mut at = 0;
        for value in results.iter() {
            let count = usize::from(words_of(self.width(value)));
            let part = &words[at..at + count];
            at += count;
            let register = match part {
                &[Operand::Region(only)] => only.register,
                _ => {
                    let file = match self.is_scalar[value.index()] {
                        true => SCALAR,
                        false => VECTOR,
                    };
                    self.join(file, part)
                }
            };
            self.keep(value, register);
        }
    }

    pub(super) fn read_memory(
        &mut self,
        results: Results,
        space: &Space,
        address: Value,
        alignment: u32,
        access: Access,
    ) {
        let widths: Vec<Width> = results.iter().map(|value| self.width(value)).collect();
        let is_words = widths.iter().all(|width| width.bits() >= 32) && alignment >= 4;
        if is_words {
            let count = widths.iter().map(|&width| words_of(width)).sum();
            let Some(target) = self.target(space, address, 0, true) else {
                return;
            };
            let words = match self.is_scalar[results.first.index()] {
                true => self.load_shared(&target, count),
                false => self.load_words(&target, count, reach_of(access)),
            };
            self.keep_words(results, &words);
            return;
        }
        let mut at = 0;
        for (value, width) in results.iter().zip(widths) {
            let bytes = width.bytes();
            let Some(target) = self.target(space, address, at, false) else {
                return;
            };
            at += bytes;
            let (from, rest) = self.address(&target, 0, self.all_lanes());
            let to = self.vector_register(1);
            let shape = (1, bytes as u8);
            let mut message = self.words_message(target.place, shape, false, reach_of(access));
            message.extended |= rest;
            self.push(IntelInstruction::send(
                self.lanes(),
                message,
                Some(to),
                from,
                None,
            ));
            self.keep(value, to);
        }
    }

    pub(super) fn write_memory(
        &mut self,
        space: &Space,
        address: Value,
        values: &[Value],
        alignment: u32,
        access: Access,
    ) {
        let widths: Vec<Width> = values.iter().map(|&value| self.width(value)).collect();
        let is_words = widths.iter().all(|width| width.bits() >= 32) && alignment >= 4;
        if is_words {
            let Some(target) = self.target(space, address, 0, true) else {
                return;
            };
            let words: Vec<Operand> = values.iter().flat_map(|&value| self.words(value)).collect();
            self.store_words(&target, &words, reach_of(access));
            return;
        }
        let mut at = 0;
        for (&value, width) in values.iter().zip(widths) {
            let bytes = width.bytes();
            let Some(target) = self.target(space, address, at, false) else {
                return;
            };
            at += bytes;
            let (to, rest) = self.address(&target, 0, self.all_lanes());
            let word = self.read(value, Type::U32);
            let data = self.payload_row(word, self.all_lanes());
            let shape = (1, bytes as u8);
            let mut message = self.words_message(target.place, shape, true, reach_of(access));
            message.extended |= rest;
            let store = IntelInstruction::send(self.lanes(), message, None, to, Some(data));
            let store = self.in_live_lanes(store);
            self.push(store);
        }
    }

    /// The numbers an atomic operation is given, what is compared first.
    pub(super) fn atomic_data(
        &mut self,
        operation: AtomicOperation,
        value: Value,
        compare: Option<Value>,
    ) -> Vec<Vec<Operand>> {
        let is_plain_load = operation == AtomicOperation::Load;
        if is_plain_load && self.generation().has_lsc() {
            return Vec::new();
        }
        if is_plain_load {
            let count = words_of(self.width(value));
            return alloc::vec![alloc::vec![Operand::ZERO; count.into()]];
        }
        compare
            .into_iter()
            .chain([value])
            .map(|value| self.words(value))
            .collect()
    }

    pub(super) fn atomic(
        &mut self,
        result: Option<Value>,
        space: &Space,
        operation: AtomicOperation,
        address: Value,
        value: Value,
        compare: Option<Value>,
    ) {
        let Some(target) = self.target(space, address, 0, true) else {
            return;
        };
        let is_shared = match target.place {
            Place::Shared => true,
            Place::Global | Place::Near => false,
            Place::Scratch => {
                self.unsupported("an atomic operation on a lane's own memory");
                return;
            }
        };
        let is_wide = self.width(value) == Width::W64;
        let data = self.atomic_data(operation, value, compare);
        let wanted = result.filter(|result| self.uses[result.index()] > 0);
        let old = wanted.map(|_| self.vector_register(if is_wide { 2 } else { 1 }));
        let has_lsc = self.generation().has_lsc();
        let runs: Vec<Lanes> = match has_lsc || is_shared {
            true => alloc::vec![self.all_lanes()],
            false => self.halves().collect(),
        };
        for lanes in runs {
            let (from, rest) = self.address(&target, 0, lanes);
            let given = match data.is_empty() {
                true => None,
                false => Some(self.payload(&data, lanes)),
            };
            let message = match has_lsc {
                true => self.lsc_atomic_message(is_shared, is_wide, operation, rest),
                false => {
                    let has_old = old.is_some();
                    self.port_atomic_message(is_shared, is_wide, operation, has_old)
                }
            };
            let Some(message) = message else {
                self.unsupported("an atomic operation the generation lacks");
                return;
            };
            let to = old.map(|old| match (is_wide, lanes == self.all_lanes()) {
                (true, _) => self.aligned_register(lanes.1 * 2),
                (false, true) => old,
                (false, false) => old.part(lanes.0 / 8, 1),
            });
            let own = IntelInstruction {
                first: lanes.0,
                ..IntelInstruction::send(lanes.1, message, to, from, given)
            };
            let own = self.in_live_lanes(own);
            self.push(own);
            if is_wide
                && let Some(old) = old
                && let Some(to) = to
            {
                self.take_wide(to, old, lanes);
            }
        }
        if let Some(result) = wanted
            && let Some(old) = old
        {
            self.keep(result, old);
        }
    }

    fn lsc_atomic_message(
        &self,
        is_shared: bool,
        is_wide: bool,
        operation: AtomicOperation,
        rest: u32,
    ) -> Option<Message> {
        let data = if is_wide { lsc::DATA_64 } else { lsc::DATA_32 };
        let common = lsc_atomic(operation) | data;
        Some(match is_shared {
            true => Message {
                extended: rest,
                ..Message::new(Unit::Shared, common | lsc::ADDRESS_32)
            },
            false => {
                let cache = lsc::cache(self.generation(), lsc::Reach::Far);
                Message {
                    extended: rest,
                    ..Message::new(Unit::Memory, common | lsc::ADDRESS_64 | cache)
                }
            }
        })
    }

    fn port_atomic_message(
        &self,
        is_shared: bool,
        is_wide: bool,
        operation: AtomicOperation,
        has_old: bool,
    ) -> Option<Message> {
        let (number, is_float) = port_atomic(operation)?;
        let gives = u32::from(has_old) << 5;
        let (kind, surface, more) = match is_shared {
            true => {
                let kind = match is_float {
                    true => port::UNTYPED_FLOAT_ATOMIC,
                    false => port::UNTYPED_ATOMIC,
                };
                let is_eight = u32::from(self.shape.lanes == 8) << 4;
                (kind, SHARED_SURFACE, is_eight)
            }
            false => {
                let kind = match is_float {
                    true => port::GLOBAL_FLOAT_ATOMIC,
                    false => port::GLOBAL_ATOMIC,
                };
                (kind, STATELESS, u32::from(is_wide) << 4)
            }
        };
        Some(Message::new(
            Unit::Data1,
            port::message(kind, number | gives | more, surface),
        ))
    }

    /// The word of a descriptor table that `resource` names, whose offset all lanes share.
    fn descriptor(&mut self, resource: &Resource, count: u8) -> Register {
        let Resource::Table { table, offset, .. } = *resource else {
            self.unsupported("a resource outside the tables");
            return self.scalar_register(count);
        };
        let key = (table, offset, count);
        if let Some(&(_, register)) = self.loaded.iter().find(|(known, _)| *known == key) {
            return register;
        }
        let place = match self.known[offset.index()] {
            Some(_) => None,
            None => Some(self.read_shared(offset)),
        };
        let number = self.known[offset.index()].unwrap_or(0);
        let register = self.load_descriptor(table, place, number, count);
        self.loaded.push((key, register));
        register
    }

    fn load_descriptor(
        &mut self,
        table: u8,
        place: Option<Register>,
        number: u64,
        count: u8,
    ) -> Register {
        let start = self.pointer(Pointed::Table(table));
        let [mut low, high] = [0, 1].map(|word| Operand::of(start.part(word, 1), Type::U32));
        if let Some(place) = place {
            let sum = self.shared(Opcode::Add, &[low, Operand::of(place, Type::U32)]);
            low = Operand::of(sum, Type::U32);
        }
        let target = Target {
            place: Place::Near,
            low,
            high,
            number: number as i64,
        };
        let words = self.load_shared(&target, count);
        match words[..] {
            [Operand::Region(only)] => only.register,
            _ => self.join(SCALAR, &words),
        }
    }

    /// Runs `body` with the word that stands for each of `resources`, once for each different
    /// set of them where lanes name different ones.
    pub(super) fn with_descriptors(
        &mut self,
        resources: &[&Resource],
        body: impl FnOnce(&mut Self, &[Register]),
    ) {
        let apart: Vec<Value> = resources
            .iter()
            .filter_map(|resource| match **resource {
                Resource::Table {
                    offset,
                    divergent: true,
                    ..
                } => Some(offset),
                _ => None,
            })
            .filter(|&offset| self.divergence.differs(offset))
            .collect();
        if apart.is_empty() {
            let descriptors: Vec<Register> = resources
                .iter()
                .map(|resource| self.descriptor(resource, 1))
                .collect();
            body(self, &descriptors);
            return;
        }
        self.for_each_alike(&apart, |this, offsets| {
            let descriptors: Vec<Register> = resources
                .iter()
                .map(|resource| {
                    let own = match **resource {
                        Resource::Table { table, offset, .. } => apart
                            .iter()
                            .position(|&one| one == offset)
                            .map(|place| (table, offsets[place])),
                        _ => None,
                    };
                    match own {
                        Some((table, offset)) => this.load_descriptor(table, Some(offset), 0, 1),
                        None => this.descriptor(resource, 1),
                    }
                })
                .collect();
            body(this, &descriptors);
        });
    }

    pub(super) fn buffer_size(&mut self, result: Value, resource: &Resource) {
        const BUFFER_WORDS: u8 = 4;
        const SIZE_WORD: u8 = 2;
        let descriptor = self.descriptor(resource, BUFFER_WORDS);
        self.keep(result, descriptor.part(SIZE_WORD, 1));
    }

    /// Has everything before be seen by the others before anything after; `is_near` when only
    /// the lanes of the workgroup are.
    pub(super) fn fence(&mut self, ordered: Ordered, is_near: bool) {
        self.fence_by(Opcode::Send, ordered, is_near);
    }

    /// The same by a send that waits for something itself.
    pub(super) fn fence_by(&mut self, opcode: Opcode, ordered: Ordered, is_near: bool) {
        let mut messages = Vec::new();
        if self.generation().has_lsc() {
            const SCOPE_AT: u32 = 9;
            const FLUSH_AT: u32 = 12;
            const WHOLE_GPU: u32 = 3;
            const PUT_OUT: u32 = 1;
            let common = lsc::FENCE | lsc::ADDRESS_32;
            let far = match is_near {
                true => common,
                false => common | WHOLE_GPU << SCOPE_AT | PUT_OUT << FLUSH_AT,
            };
            if ordered.buffers {
                messages.push(Message::new(Unit::Memory, far));
            }
            if ordered.images {
                messages.push(Message::new(Unit::Images, far));
            }
            if ordered.shared {
                messages.push(Message::new(Unit::Shared, common));
            }
        } else {
            const SAYS_WHEN_DONE: u32 = 1 << 5;
            let mut surfaces = Vec::new();
            let has_own_shared = self.generation() >= Generation::Gfx11;
            if ordered.buffers || ordered.images || ordered.shared && !has_own_shared {
                surfaces.push(0);
            }
            if ordered.shared && has_own_shared {
                surfaces.push(SHARED_SURFACE);
            }
            messages.extend(surfaces.into_iter().map(|surface| {
                let descriptor = port::message(port::FENCE, SAYS_WHEN_DONE, surface);
                let mut message = Message::new(Unit::Data0, descriptor);
                message.has_header = true;
                message
            }));
        }
        for message in messages {
            let header = self.zeroed_header();
            let done = self.aligned_register(1);
            self.push(IntelInstruction {
                opcode,
                is_whole: true,
                ..IntelInstruction::send(8, message, Some(done), header, None)
            });
            self.await_register(done);
        }
    }

    /// One of the hardware's registers full of zeros.
    pub(super) fn zeroed_header(&mut self) -> Register {
        let header = self.aligned_register(1);
        self.push(gather(header, [zeroes(header.size)]));
        header
    }

    /// Goes on only once `register` is written.
    pub(super) fn await_register(&mut self, register: Register) {
        let accumulator = Operand::Named {
            number: named::ACCUMULATOR,
            byte: 0,
            kind: Type::U32,
            stride: Stride::every(1),
        };
        self.push(IntelInstruction::whole(
            Opcode::Mov,
            8,
            accumulator,
            &[Operand::at(register, 0, Type::U32, Stride::every(1))],
        ));
    }
}

const fn bits_of(operand: Operand) -> u32 {
    match operand {
        Operand::Bits(bits, _) => bits,
        _ => 0,
    }
}

/// The part of a gathered register that clears its first `words`.
pub(super) const fn zeroes(words: u8) -> (Piece, Operand) {
    let piece = Piece {
        byte: 0,
        kind: Type::U32,
        every: 1,
        first: 0,
        lanes: words,
    };
    (piece, Operand::ZERO)
}

/// The part of a gathered register that puts one word at `word`.
pub(super) const fn word_at(word: u16, operand: Operand) -> (Piece, Operand) {
    let piece = Piece {
        byte: word * 4,
        kind: Type::U32,
        every: 1,
        first: 0,
        lanes: 1,
    };
    (piece, operand)
}
