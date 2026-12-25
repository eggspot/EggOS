//! Reads, writes and atomic operations.

use super::instruction::{AppleInstruction, Atomic, MemoryFormat, Opcode, Operand, Part};
use super::select::{Held, Selector, words_of};
use super::{CompileError, PUSH_CONSTANT_WORDS, UserData};
use crate::ir::{Alu, AtomicOperation, Resource, Results, Space, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

/// The most words one message moves.
const MOST_WORDS: usize = 4;
const WORD_BYTES: u32 = 4;
/// The byte of a buffer's descriptor its size is at.
const BUFFER_SIZE_AT: u32 = 8;

/// A word of a descriptor table: the byte it is at, after an offset if that isn't known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TableWord {
    table: u8,
    offset: Option<Value>,
    byte: u32,
}

impl TableWord {
    fn at(known: &[Option<u64>], table: u8, offset: Value, byte: u32) -> Self {
        match known[offset.index()] {
            Some(start) => Self {
                table,
                offset: None,
                byte: byte.wrapping_add(start as u32),
            },
            None => Self {
                table,
                offset: Some(offset),
                byte,
            },
        }
    }
}

/// Where an access goes.
pub(super) enum Target {
    /// An address of 64 bits, and an index in elements moved up by a few bits.
    Global {
        base: Operand,
        index: Operand,
        by: u8,
    },
    /// A place in the workgroup's memory, in the lower half of a register.
    Shared(Operand),
    /// A place in the lane's own memory.
    Stack(Operand),
}

/// The first index that an instruction has no room for.
const INDEX_LIMIT: u32 = 1 << 16;

const fn format_of(width: Width) -> MemoryFormat {
    match width {
        Width::Bool | Width::W8 => MemoryFormat::Whole8,
        Width::W16 => MemoryFormat::Whole16,
        _ => MemoryFormat::Whole32,
    }
}

/// What the hardware does for an operation.
const fn change_of(operation: AtomicOperation) -> Option<Atomic> {
    Some(match operation {
        AtomicOperation::IAdd => Atomic::Add,
        AtomicOperation::UMin => Atomic::Least,
        AtomicOperation::UMax => Atomic::Most,
        AtomicOperation::SMin => Atomic::LeastSigned,
        AtomicOperation::SMax => Atomic::MostSigned,
        AtomicOperation::And => Atomic::And,
        AtomicOperation::Or => Atomic::Or,
        AtomicOperation::Xor => Atomic::Xor,
        AtomicOperation::Exchange => Atomic::Exchange,
        AtomicOperation::CompareExchange => Atomic::ExchangeIf,
        _ => return None,
    })
}

impl Selector<'_> {
    /// `address` and `more` bytes further, in 32 bits.
    fn place(&mut self, address: Value, more: u32) -> Operand {
        match self.known[address.index()] {
            Some(bits) => Operand::word((bits as u32).wrapping_add(more)),
            None if more == 0 => self.read(address),
            None => {
                let address = self.read(address);
                self.add(address, Operand::word(more))
            }
        }
    }

    /// `address` and `more` bytes further as an index in elements of `bytes`, moved up by a few
    /// bits.
    fn index(&mut self, address: Value, more: u32, bytes: u32) -> (Operand, u8) {
        const MOST_MOVED: u32 = 2;
        let order = bytes.ilog2();
        if more == 0
            && self.known[address.index()].is_none()
            && let Some(maker) = self.makers[address.index()]
            && maker.alu == Alu::ShiftLeft
            && let &[number, by] = maker.arguments.as_slice()
            && let Some(by) = self.known[by.index()]
            && (u64::from(order)..=u64::from(order + MOST_MOVED)).contains(&by)
        {
            let number = self.read(number);
            return (self.in_register(number), (by as u32 - order) as u8);
        }
        let place = self.place(address, more);
        let index = match place.from {
            super::instruction::From::Bits(bits) if bits >> order < INDEX_LIMIT => {
                return (Operand::word(bits >> order), 0);
            }
            _ if order == 0 => place,
            _ => self.field(place, Operand::word(order), 0),
        };
        (self.in_register(index), 0)
    }

    /// The target `more` bytes after an address of 64 bits, with what is added to it as the
    /// index where it can be.
    fn global(&mut self, address: Value, more: u32, bytes: u32) -> Target {
        let known = |selector: &Self, value: Value| selector.known[value.index()];
        let parts = self.makers[address.index()]
            .filter(|maker| maker.alu == Alu::IAdd && known(self, address).is_none())
            .and_then(|maker| match *maker.arguments.as_slice() {
                [a, b] => Some([(a, b), (b, a)]),
                _ => None,
            });
        for (base, added) in parts.into_iter().flatten() {
            if let Some((word, is_signed)) = self.widened(added)
                && known(self, base).is_none()
                && more == 0
            {
                let (index, by) = self.index(word, 0, bytes);
                let base = self.read_wide(base);
                let index = index.signed(is_signed);
                return Target::Global { base, index, by };
            }
            let Some(number) = known(self, added).and_then(|bits| u32::try_from(bits).ok()) else {
                continue;
            };
            let place = number.wrapping_add(more);
            if place.is_multiple_of(bytes) && place / bytes < INDEX_LIMIT && place >= number {
                return Target::Global {
                    base: self.read_wide(base),
                    index: Operand::word(place / bytes),
                    by: 0,
                };
            }
        }
        Target::Global {
            base: self.read_wide(address),
            index: Operand::word(more / bytes),
            by: 0,
        }
    }

    /// Where `more` bytes after `address` in `space` is, for elements of `bytes` bytes; none for
    /// what isn't memory here.
    fn target_in(
        &mut self,
        space: &Space,
        address: Value,
        more: u32,
        bytes: u32,
    ) -> Option<Target> {
        let base = match *space {
            Space::Global => return Some(self.global(address, more, bytes)),
            Space::Table(table) => self.user_address(|is_high| UserData::Table { table, is_high }),
            Space::Constants => self.user_address(|is_high| UserData::Constants { is_high }),
            Space::PushConstant => self.user_address(|is_high| UserData::PushConstants { is_high }),
            Space::Shared => {
                let place = self.place(address, more);
                let place = match place.from {
                    super::instruction::From::Bits(0) => place,
                    _ => self.in_register(place).part(Part::Low),
                };
                return Some(Target::Shared(place));
            }
            Space::Scratch => {
                let place = self.place(address, more);
                let place = match place.from {
                    super::instruction::From::Bits(bits) if bits < INDEX_LIMIT => place,
                    _ => self.in_register(place),
                };
                return Some(Target::Stack(place));
            }
            Space::Buffer(_) => {
                self.error.get_or_insert(CompileError::NoLayout);
                return None;
            }
            _ => {
                self.unsupported("memory of a stage written out before");
                return None;
            }
        };
        let (index, by) = self.index(address, more, bytes);
        Some(Target::Global { base, index, by })
    }

    /// Loads as much as one message can.
    fn load(&mut self, target: &Target, format: MemoryFormat, own: AppleInstruction) {
        let (opcode, operands) = match *target {
            Target::Global { base, index, by } => {
                (Opcode::Load(format, by), alloc::vec![base, index])
            }
            Target::Shared(place) => (Opcode::LoadShared(format), alloc::vec![place]),
            Target::Stack(place) => (Opcode::LoadStack(format), alloc::vec![place]),
        };
        self.push(AppleInstruction {
            opcode,
            operands,
            ..own
        });
    }

    fn store(&mut self, target: &Target, format: MemoryFormat, data: Operand) {
        let (opcode, operands) = match *target {
            Target::Global { base, index, by } => {
                (Opcode::Store(format, by), alloc::vec![data, base, index])
            }
            Target::Shared(place) => (Opcode::StoreShared(format), alloc::vec![data, place]),
            Target::Stack(place) => (Opcode::StoreStack(format), alloc::vec![data, place]),
        };
        self.push(AppleInstruction::new(opcode, None, &operands));
    }

    /// Loads `count` words that start `more` bytes after `address`.
    fn load_words(
        &mut self,
        space: &Space,
        address: Value,
        more: u32,
        count: usize,
    ) -> Vec<Operand> {
        let mut words = Vec::with_capacity(count);
        while words.len() < count {
            let now = (count - words.len()).min(MOST_WORDS);
            let more = more + crate::ir::number(words.len()) * WORD_BYTES;
            let Some(target) = self.target_in(space, address, more, WORD_BYTES) else {
                return alloc::vec![Operand::ZERO; count];
            };
            let result = self.register(now as u8);
            let own = AppleInstruction::new(Opcode::Stop, Some(result), &[]);
            self.load(&target, MemoryFormat::Whole32, own);
            words.extend(Self::all_words(result));
        }
        words
    }

    fn store_words(&mut self, space: &Space, address: Value, more: u32, words: &[Operand]) {
        for (at, words) in (0..).step_by(MOST_WORDS).zip(words.chunks(MOST_WORDS)) {
            let more = more + at * WORD_BYTES;
            let Some(target) = self.target_in(space, address, more, WORD_BYTES) else {
                return;
            };
            let data = self.in_vector(words);
            self.store(&target, MemoryFormat::Whole32, Operand::of(data));
        }
    }

    /// Words of a descriptor table, those loaded before from where they are.
    pub(super) fn table_words(
        &mut self,
        (table, offset): (u8, Value),
        byte: u32,
        count: usize,
    ) -> Vec<Operand> {
        let places: Vec<TableWord> = (0..count)
            .map(|word| {
                let byte = byte + crate::ir::number(word) * 4;
                TableWord::at(&self.known, table, offset, byte)
            })
            .collect();
        let known: Option<Vec<Operand>> = places
            .iter()
            .map(|place| {
                let found = self.loaded.iter().find(|(known, _)| known == place);
                found.map(|&(_, operand)| operand)
            })
            .collect();
        if let Some(words) = known {
            return words;
        }
        let words = self.load_words(&Space::Table(table), offset, byte, count);
        self.loaded
            .extend(places.into_iter().zip(words.iter().copied()));
        words
    }

    /// The word at `byte` of what a table says about `resource`.
    pub(super) fn descriptor_word(&mut self, resource: &Resource, byte: u32) -> Operand {
        let Resource::Table { table, offset, .. } = *resource else {
            self.error.get_or_insert(CompileError::NoLayout);
            return Operand::ZERO;
        };
        self.table_words((table, offset), byte, 1)[0]
    }

    pub(super) fn buffer_size(&mut self, result: Value, resource: &Resource) {
        let word = self.descriptor_word(resource, BUFFER_SIZE_AT);
        self.keep_one(result, word);
    }

    /// Takes push constants at `start` from the uniforms.
    fn take_push_constants(&mut self, results: Results, start: u64) {
        const BITS_IN_BYTE: u32 = 8;
        let widths: Vec<Width> = results.iter().map(|value| self.width(value)).collect();
        let bytes: u32 = widths.iter().map(|width| width.bytes()).sum();
        if start + u64::from(bytes) > u64::from(PUSH_CONSTANT_WORDS) * 4 {
            self.unsupported("more push constants than the driver keeps");
            return;
        }
        let mut at = start as u32;
        for (value, width) in results.iter().zip(widths) {
            let word = (at / 4) as u16;
            let within = at % 4;
            at += width.bytes();
            if within == 0 {
                self.hold(value, Held::Word(word));
                continue;
            }
            let by = Operand::word(within * BITS_IN_BYTE);
            let moved = self.field(Operand::uniform(word), by, 0);
            self.keep_one(value, moved);
        }
    }

    pub(super) fn read_memory(
        &mut self,
        results: Results,
        space: &Space,
        address: Value,
        alignment: u32,
    ) {
        if matches!(space, Space::PushConstant)
            && let Some(start) = self.known[address.index()]
        {
            self.take_push_constants(results, start);
            return;
        }
        let widths: Vec<Width> = results.iter().map(|value| self.width(value)).collect();
        if widths.iter().all(|width| width.bits() >= 32) && alignment >= 4 {
            let count = widths
                .iter()
                .map(|&width| usize::from(words_of(width)))
                .sum();
            let words = match *space {
                Space::Table(table) => self.table_words((table, address), 0, count),
                _ => self.load_words(space, address, 0, count),
            };
            self.keep_words(results, &words);
            return;
        }
        let mut at = 0;
        for (value, width) in results.iter().zip(widths) {
            let place = at;
            at += width.bytes();
            if width.bits() >= 32 {
                let words = self.load_words(space, address, place, words_of(width).into());
                self.keep_all(value, &words);
                continue;
            }
            let Some(target) = self.target_in(space, address, place, width.bytes()) else {
                return;
            };
            let result = self.register(1);
            let own = AppleInstruction::new(Opcode::Stop, Some(result), &[]);
            self.load(&target, format_of(width), own.halved());
            self.hold(value, Held::Vector(result));
        }
    }

    pub(super) fn write_memory(
        &mut self,
        space: &Space,
        address: Value,
        values: &[Value],
        alignment: u32,
    ) {
        let widths: Vec<Width> = values.iter().map(|&value| self.width(value)).collect();
        if widths.iter().all(|width| width.bits() >= 32) && alignment >= 4 {
            let mut words = Vec::new();
            for &value in values {
                words.extend(self.words(value));
            }
            self.store_words(space, address, 0, &words);
            return;
        }
        let mut at = 0;
        for (&value, width) in values.iter().zip(widths) {
            let place = at;
            at += width.bytes();
            let words = self.words(value);
            if width.bits() >= 32 {
                self.store_words(space, address, place, &words);
                continue;
            }
            let Some(target) = self.target_in(space, address, place, width.bytes()) else {
                return;
            };
            let data = self.in_vector(&words);
            let data = Operand::of(data).part(Part::Low);
            self.store(&target, format_of(width), data);
        }
    }

    pub(super) fn atomic(
        &mut self,
        result: Option<Value>,
        space: &Space,
        operation: AtomicOperation,
        address: Value,
        (value, compare): (Value, Option<Value>),
    ) {
        match operation {
            AtomicOperation::Load => {
                let words = words_of(self.width(value));
                let loaded = self.load_words(space, address, 0, words.into());
                if let Some(result) = result {
                    self.keep_all(result, &loaded);
                }
            }
            AtomicOperation::Store => {
                let data = self.words(value);
                self.store_words(space, address, 0, &data);
            }
            _ => {
                if let Some(target) = self.target_in(space, address, 0, WORD_BYTES) {
                    self.change(result, &target, operation, (value, compare));
                }
            }
        }
    }

    /// Changes memory in one step and gives what was there before.
    pub(super) fn change(
        &mut self,
        result: Option<Value>,
        target: &Target,
        operation: AtomicOperation,
        (value, compare): (Value, Option<Value>),
    ) {
        let Some(atomic) = change_of(operation) else {
            self.unsupported("an atomic operation written out before");
            return;
        };
        let mut data = self.words(value);
        if operation == AtomicOperation::CompareExchange {
            let Some(compare) = compare else {
                self.unsupported("an exchange with nothing to compare");
                return;
            };
            data.extend(self.words(compare));
        }
        let data = Operand::of(self.in_vector(&data));
        let (opcode, operands) = match *target {
            Target::Global { base, index, by } => {
                let index = match by {
                    0 => index,
                    _ => {
                        let moved = self.moved_up(index, Operand::word(by.into()));
                        moved.signed(index.is_signed)
                    }
                };
                (Opcode::Atomic(atomic), alloc::vec![data, base, index])
            }
            Target::Shared(place) => (Opcode::AtomicShared(atomic), alloc::vec![data, place]),
            Target::Stack(_) => {
                self.unsupported("an atomic operation on a lane's own memory");
                return;
            }
        };
        let old = self.register(1);
        self.push(AppleInstruction::new(opcode, Some(old), &operands));
        if let Some(result) = result {
            self.hold(result, Held::Vector(old));
        }
    }
}

/// A target for a register that has an address and one that has an index in words.
pub(super) const fn indexed(base: Register, index: Operand) -> Target {
    Target::Global {
        base: Operand::of(base),
        index,
        by: 0,
    }
}
