//! Reads, writes and atomic operations.

use super::instruction::{
    Atomic, Data, MaliInstruction, Memory, Opcode, Operand, Part, Special, Wide,
};
use super::select::{Held, Selector, words_of};
use super::{CompileError, PUSH_CONSTANT_WORDS, UserData};
use crate::ir::{Alu, AtomicOperation, Resource, Results, Space, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

/// The most words one message moves.
const MOST_WORDS: usize = 4;
const WORD_BYTES: i64 = 4;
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

/// Where an access goes: an address of 64 bits, and the bytes that are added to it.
pub(super) struct Target {
    memory: Memory,
    address: Operand,
    offset: i64,
}

const fn data_of(width: Width) -> Data {
    match width {
        Width::Bool | Width::W8 => Data::Byte,
        Width::W16 => Data::Half,
        _ => Data::Words,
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
        AtomicOperation::Exchange | AtomicOperation::CompareExchange => Atomic::Exchange,
        _ => return None,
    })
}

impl Selector<'_> {
    /// `address` and `more` bytes after `start`, with what is known of it kept apart.
    fn target(
        &mut self,
        memory: Memory,
        (address, more): (Value, u32),
        start: Option<Operand>,
    ) -> Target {
        const REACH: i64 = 0x7F00;
        let is_wide = self.width(address) == Width::W64;
        let mut number = i64::from(more);
        let mut rest = Some(address);
        while let Some(value) = rest {
            if let Some(bits) = self.known[value.index()] {
                number = number.wrapping_add(match is_wide {
                    true => bits as i64,
                    false => i64::from(bits as u32 as i32),
                });
                rest = None;
                break;
            }
            let Some(maker) = self.makers[value.index()].filter(|maker| maker.alu == Alu::IAdd)
            else {
                break;
            };
            let &[a, b] = maker.arguments.as_slice() else {
                break;
            };
            let known = |value: Value| self.known[value.index()].map(|_| value);
            let Some((part, other)) = known(a)
                .map(|part| (part, b))
                .or_else(|| known(b).map(|part| (part, a)))
            else {
                break;
            };
            let bits = self.known[part.index()].unwrap_or(0);
            number = number.wrapping_add(match is_wide {
                true => bits as i64,
                false => i64::from(bits as u32 as i32),
            });
            rest = Some(other);
        }
        let own = rest.map(|value| match is_wide {
            true => self.read_wide(value),
            false => {
                let word = self.read(value);
                self.in_even(word).part(Part::Widened)
            }
        });
        let halves = |number: i64| [number as u32, (number >> 32) as u32];
        let address = match (start, own) {
            (Some(start), Some(own)) => Operand::of(self.wide_sum(Wide::Add, start, own, !is_wide)),
            (Some(one), None) | (None, Some(one)) => one,
            (None, None) => {
                let address = self.wide_literal(halves(number));
                number = 0;
                address
            }
        };
        let is_near = (-REACH..=REACH).contains(&number);
        let (address, offset) = match is_near {
            true => (address, number),
            false => {
                let more = self.wide_literal(halves(number));
                let sum = self.wide_sum(Wide::Add, address, more, false);
                (Operand::of(sum), 0)
            }
        };
        Target {
            memory,
            address,
            offset,
        }
    }

    /// Where `more` bytes after `address` in `space` is; none for what isn't memory here.
    fn target_in(&mut self, space: &Space, address: Value, more: u32) -> Option<Target> {
        let (memory, start) = match *space {
            Space::Global => (Memory::Global, None),
            Space::Table(table) => {
                let start = self.user_address(|is_high| UserData::Table { table, is_high });
                (Memory::Global, Some(start))
            }
            Space::Constants => {
                let start = self.user_address(|is_high| UserData::Constants { is_high });
                (Memory::Global, Some(start))
            }
            Space::PushConstant => {
                let start = self.user_address(|is_high| UserData::PushConstants { is_high });
                (Memory::Global, Some(start))
            }
            Space::Shared => (Memory::Shared, Some(Operand::special(Special::Shared))),
            Space::Scratch => (Memory::Scratch, Some(Operand::special(Special::Scratch))),
            Space::Buffer(_) => {
                self.error.get_or_insert(CompileError::NoLayout);
                return None;
            }
            _ => {
                self.unsupported("memory of a stage written out before");
                return None;
            }
        };
        Some(self.target(memory, (address, more), start))
    }

    /// Where an address that is in registers already is.
    pub(super) const fn target_at(memory: Memory, address: Register) -> Target {
        Target {
            memory,
            address: Operand::of(address),
            offset: 0,
        }
    }

    fn load_words(&mut self, target: &Target, count: usize) -> Vec<Operand> {
        let mut words = Vec::with_capacity(count);
        while words.len() < count {
            let now = (count - words.len()).min(MOST_WORDS);
            let result = self.register(now as u8);
            let opcode = Opcode::Load(target.memory, Data::Words);
            let offset = target.offset + words.len() as i64 * WORD_BYTES;
            let own = MaliInstruction::new(opcode, Some(result), &[target.address]);
            self.push(own.at(offset as i32));
            words.extend(Self::all_words(result));
        }
        words
    }

    pub(super) fn store_words(&mut self, target: &Target, words: &[Operand]) {
        for (index, words) in words.chunks(MOST_WORDS).enumerate() {
            let data = self.in_vector(words);
            let opcode = Opcode::Store(target.memory, Data::Words);
            let offset = target.offset + (index * MOST_WORDS) as i64 * WORD_BYTES;
            let own = MaliInstruction::new(opcode, None, &[target.address]);
            self.push(own.at(offset as i32).handing(data));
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
        let Some(target) = self.target_in(&Space::Table(table), offset, byte) else {
            return alloc::vec![Operand::ZERO; count];
        };
        let words = self.load_words(&target, count);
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
            let shift = super::instruction::Shift::Right;
            let by = (within * BITS_IN_BYTE) as u8;
            let moved = self.shifted_by(shift, Operand::uniform(word), by);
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
            let words = if let Space::Table(table) = *space {
                self.table_words((table, address), 0, count)
            } else {
                let Some(target) = self.target_in(space, address, 0) else {
                    return;
                };
                self.load_words(&target, count)
            };
            self.keep_words(results, &words);
            return;
        }
        let mut at = 0;
        for (value, width) in results.iter().zip(widths) {
            let Some(target) = self.target_in(space, address, at) else {
                return;
            };
            at += width.bytes();
            let data = data_of(width);
            if data == Data::Words {
                let words = self.load_words(&target, words_of(width).into());
                self.keep_all(value, &words);
                continue;
            }
            let result = self.register(1);
            let opcode = Opcode::Load(target.memory, data);
            let own = MaliInstruction::new(opcode, Some(result), &[target.address]);
            self.push(own.at(target.offset as i32));
            self.hold(value, Held::Vector(result));
        }
    }

    /// Stores one value, however small.
    pub(super) fn store_value(&mut self, target: &Target, value: Value) {
        let data = data_of(self.width(value));
        let words = self.words(value);
        if data == Data::Words {
            self.store_words(target, &words);
            return;
        }
        let handed = self.in_vector(&words);
        let opcode = Opcode::Store(target.memory, data);
        let own = MaliInstruction::new(opcode, None, &[target.address]);
        self.push(own.at(target.offset as i32).handing(handed));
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
            if let Some(target) = self.target_in(space, address, 0) {
                self.store_words(&target, &words);
            }
            return;
        }
        let mut at = 0;
        for (&value, width) in values.iter().zip(widths) {
            let Some(target) = self.target_in(space, address, at) else {
                return;
            };
            at += width.bytes();
            self.store_value(&target, value);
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
        let Some(target) = self.target_in(space, address, 0) else {
            return;
        };
        match operation {
            AtomicOperation::Load => {
                let words = words_of(self.width(value));
                let loaded = self.load_words(&target, words.into());
                if let Some(result) = result {
                    self.keep_all(result, &loaded);
                }
            }
            AtomicOperation::Store => {
                let data = self.words(value);
                self.store_words(&target, &data);
            }
            _ if target.memory == Memory::Scratch => {
                self.unsupported("an atomic operation on a lane's own memory");
            }
            _ => self.change(result, &target, operation, (value, compare)),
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
        let address = match target.offset {
            0 => target.address,
            offset => {
                let more = self.wide_literal([offset as u32, (offset >> 32) as u32]);
                Operand::of(self.wide_sum(Wide::Add, target.address, more, false))
            }
        };
        let is_compared = operation == AtomicOperation::CompareExchange;
        let mut data = self.words(value);
        if is_compared {
            let Some(compare) = compare else {
                self.unsupported("an exchange with nothing to compare");
                return;
            };
            data.extend(self.words(compare));
        }
        let data = self.in_vector(&data);
        let old = self.register(words_of(self.width(value)));
        let opcode = Opcode::Atomic {
            memory: target.memory,
            atomic,
            is_compared,
        };
        self.push(MaliInstruction::new(opcode, Some(old), &[address]).handing(data));
        if let Some(result) = result {
            self.hold(result, Held::Vector(old));
        }
    }
}
