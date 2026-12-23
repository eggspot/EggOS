//! Reads, writes and atomic operations.

use super::instruction::{AdrenoInstruction, Atomic, INDEX, Memory, Opcode, Operand, Two, Type};
use super::preamble::TableWord;
use super::select::{Held, Selector, words_of};
use super::{CompileError, PUSH_CONSTANT_WORDS, UserData};
use crate::ir::{Alu, AtomicOperation, Resource, Results, Space, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

/// The most words one message moves.
const MOST_WORDS: usize = 4;
const WORD_BYTES: i64 = 4;

/// Where an access goes: an address in registers, and the bytes that are added to it.
struct Target {
    memory: Memory,
    address: Register,
    offset: i64,
}

impl Target {
    /// The offset `bytes` further on as a message with whole words has it, which counts words
    /// of global memory and bytes of the others.
    const fn after(&self, bytes: i64) -> i32 {
        let offset = self.offset + bytes;
        match self.memory {
            Memory::Global => (offset / WORD_BYTES) as i32,
            _ => offset as i32,
        }
    }
}

/// What a memory's messages can add to an address: `is_words` where all of them move words.
const fn can_add(memory: Memory, offset: i64, is_words: bool) -> bool {
    const MOST: i64 = 4000;
    match memory {
        Memory::Global => {
            let words = offset / WORD_BYTES;
            offset == 0 || is_words && offset % WORD_BYTES == 0 && words >= -MOST && words <= MOST
        }
        _ => offset >= 0 && offset <= MOST,
    }
}

const fn small_type(width: Width) -> Type {
    match width {
        Width::Bool | Width::W8 => Type::U8,
        Width::W16 => Type::U16,
        _ => Type::U32,
    }
}

/// What the hardware does for an operation, and whether its numbers have signs.
pub(super) const fn change_of(operation: AtomicOperation) -> Option<(Atomic, bool)> {
    Some(match operation {
        AtomicOperation::IAdd => (Atomic::Add, false),
        AtomicOperation::UMin => (Atomic::Least, false),
        AtomicOperation::UMax => (Atomic::Most, false),
        AtomicOperation::SMin => (Atomic::Least, true),
        AtomicOperation::SMax => (Atomic::Most, true),
        AtomicOperation::And => (Atomic::And, false),
        AtomicOperation::Or => (Atomic::Or, false),
        AtomicOperation::Xor => (Atomic::Xor, false),
        AtomicOperation::Exchange => (Atomic::Exchange, false),
        AtomicOperation::CompareExchange => (Atomic::ExchangeIf, false),
        _ => return None,
    })
}

/// How the hardware reads the numbers an atomic operation changes.
pub(super) const fn changed_type(width: Width, is_signed: bool) -> Type {
    match (width, is_signed) {
        (Width::W64, _) => Type::U8,
        (_, true) => Type::S32,
        _ => Type::U32,
    }
}

impl Selector<'_> {
    /// `address` and `more` bytes after `start`, with what is known of it kept apart.
    fn target(
        &mut self,
        memory: Memory,
        (address, more): (Value, u32),
        start: Option<[Operand; 2]>,
        is_words: bool,
    ) -> Target {
        let is_wide = self.width(address) == Width::W64;
        let is_pair = memory == Memory::Global;
        let mut number = i64::from(more);
        let mut left = alloc::vec![address];
        let mut words: Option<Vec<Operand>> = start.map(|words| words.to_vec());
        while let Some(value) = left.pop() {
            if let Some(bits) = self.known[value.index()] {
                number = number.wrapping_add(match is_wide {
                    true => bits as i64,
                    false => i64::from(bits as u32),
                });
                continue;
            }
            if let Some(maker) = self.makers[value.index()]
                && maker.alu == Alu::IAdd
                && start.is_none()
                && maker
                    .arguments
                    .as_slice()
                    .iter()
                    .any(|part| self.known[part.index()].is_some())
            {
                left.extend_from_slice(maker.arguments.as_slice());
                continue;
            }
            let own = self.words(value);
            words = Some(match words {
                None => own,
                Some(before) => self.sum_words(&before, &own),
            });
        }
        if !is_pair {
            number = i64::from(number as u32);
        }
        let mut words = words.unwrap_or_else(|| {
            let known = [number as u32, (number >> 32) as u32].map(Operand::word);
            number = 0;
            known[..if is_pair { 2 } else { 1 }].to_vec()
        });
        if !can_add(memory, number, is_words) {
            let more = [number as u32, (number >> 32) as u32].map(Operand::word);
            let count = words.len();
            words = self.sum_words(&words, &more[..count]);
            number = 0;
        }
        Target {
            memory,
            address: self.in_vector(&words),
            offset: number,
        }
    }

    /// The sum of two numbers, as wide as the first.
    fn sum_words(&mut self, a: &[Operand], b: &[Operand]) -> Vec<Operand> {
        let b_high = b.get(1).copied().unwrap_or(Operand::ZERO);
        match *a {
            [low, high] => self.wide_sum([low, high], [b[0], b_high]).to_vec(),
            _ => alloc::vec![self.two(Two::Add, a[0], b[0])],
        }
    }

    /// Where `more` bytes after `address` in `space` is; none for what isn't memory here.
    fn target_in(
        &mut self,
        space: &Space,
        address: Value,
        more: u32,
        is_words: bool,
    ) -> Option<Target> {
        let halves = |selector: &mut Self, of: &dyn Fn(bool) -> UserData| {
            [false, true].map(|is_high| selector.user_word(of(is_high)))
        };
        let (memory, start) = match *space {
            Space::Global => (Memory::Global, None),
            Space::Table(table) => {
                let start = halves(self, &|is_high| UserData::Table { table, is_high });
                (Memory::Global, Some(start))
            }
            Space::Constants => {
                let start = halves(self, &|is_high| UserData::Constants { is_high });
                (Memory::Global, Some(start))
            }
            Space::Shared => (Memory::Shared, None),
            Space::Scratch => (Memory::Scratch, None),
            Space::Buffer(_) => {
                self.error.get_or_insert(CompileError::NoLayout);
                return None;
            }
            _ => {
                self.unsupported("memory of a stage written out before");
                return None;
            }
        };
        Some(self.target(memory, (address, more), start, is_words))
    }

    fn load_words(&mut self, target: &Target, count: usize) -> Vec<Operand> {
        let mut words = Vec::with_capacity(count);
        while words.len() < count {
            let now = (count - words.len()).min(MOST_WORDS);
            let result = self.register(now as u8);
            let opcode = Opcode::Load(target.memory, Type::U32);
            let operands = [Operand::of(target.address)];
            let offset = target.after(words.len() as i64 * WORD_BYTES);
            self.push(AdrenoInstruction::new(opcode, Some(result), &operands).at(offset));
            words.extend(Self::all_words(result));
        }
        words
    }

    fn store_words(&mut self, target: &Target, words: &[Operand]) {
        for (index, words) in words.chunks(MOST_WORDS).enumerate() {
            let data = self.in_vector(words);
            let opcode = Opcode::Store(target.memory, Type::U32);
            let operands = [Operand::of(target.address), Operand::of(data)];
            let offset = target.after((index * MOST_WORDS) as i64 * WORD_BYTES);
            self.push(AdrenoInstruction::new(opcode, None, &operands).at(offset));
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
        let Some(target) = self.target_in(&Space::Table(table), offset, byte, true) else {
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
        let word = self.descriptor_word(resource, super::preamble::BUFFER_SIZE_AT);
        self.keep_one(result, word);
    }

    fn read_push_constants(&mut self, results: Results, address: Value) {
        const BITS_IN_BYTE: u32 = 8;
        let Some(start) = self.known[address.index()] else {
            self.find_push_constants(results, address);
            return;
        };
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
            if within == 0 && width.bits() >= 32 {
                self.hold(value, Held::Word(word));
                continue;
            }
            let word = Operand::constant(word);
            let moved = match within {
                0 => word,
                _ => {
                    let by = Operand::word(within * BITS_IN_BYTE);
                    self.two(Two::ShiftRight, word, by)
                }
            };
            self.keep_one(value, moved);
        }
    }

    /// Reads push constants at a place only the running shader knows.
    fn find_push_constants(&mut self, results: Results, address: Value) {
        const TO_WORDS: Operand = Operand::word(2);
        const TO_BITS: Operand = Operand::word(3);
        const WITHIN_WORD: Operand = Operand::word(3);
        let start = self.read(address);
        let mut at = 0;
        for value in results.iter() {
            let width = self.width(value);
            let byte = self.two(Two::Add, start, Operand::word(at));
            at += width.bytes();
            let place = self.two(Two::ShiftRight, byte, TO_WORDS);
            let place = self.half_of(place);
            let place = self.in_register(place);
            self.push(AdrenoInstruction::new(
                Opcode::SetIndex,
                Some(INDEX),
                &[place],
            ));
            let words: Vec<Operand> = (0..words_of(width))
                .map(|word| {
                    let found = self.register(1);
                    let own = AdrenoInstruction::new(Opcode::ReadConstant, Some(found), &[]);
                    self.push(own.at(word.into()));
                    Operand::of(found)
                })
                .collect();
            if width.bits() >= 32 {
                self.keep_all(value, &words);
                continue;
            }
            let within = self.two(Two::And, byte, WITHIN_WORD);
            let by = self.two(Two::ShiftLeft, within, TO_BITS);
            let moved = self.two(Two::ShiftRight, words[0], by);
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
        if matches!(space, Space::PushConstant) {
            self.read_push_constants(results, address);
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
                let Some(target) = self.target_in(space, address, 0, true) else {
                    return;
                };
                self.load_words(&target, count)
            };
            self.keep_words(results, &words);
            return;
        }
        let mut at = 0;
        for (value, width) in results.iter().zip(widths) {
            let kind = small_type(width);
            let Some(target) = self.target_in(space, address, at, false) else {
                return;
            };
            at += width.bytes();
            if !kind.is_half() {
                let words = self.load_words(&target, words_of(width).into());
                self.keep_all(value, &words);
                continue;
            }
            let result = self.halved_register();
            let opcode = Opcode::Load(target.memory, kind);
            let operands = [Operand::of(target.address)];
            let own = AdrenoInstruction::new(opcode, Some(result), &operands);
            self.push(own.at(target.after(0)).halved());
            self.keep(value, result);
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
            if let Some(target) = self.target_in(space, address, 0, true) {
                self.store_words(&target, &words);
            }
            return;
        }
        let mut at = 0;
        for (&value, width) in values.iter().zip(widths) {
            let kind = small_type(width);
            let Some(target) = self.target_in(space, address, at, false) else {
                return;
            };
            at += width.bytes();
            if !kind.is_half() {
                let words = self.words(value);
                self.store_words(&target, &words);
                continue;
            }
            let data = self.read_half(value);
            let data = self.in_register(data);
            let opcode = Opcode::Store(target.memory, kind);
            let operands = [Operand::of(target.address), data];
            self.push(AdrenoInstruction::new(opcode, None, &operands).at(target.after(0)));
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
        let width = self.width(value);
        let words = words_of(width);
        let is_plain = matches!(operation, AtomicOperation::Load | AtomicOperation::Store);
        let Some(mut target) = self.target_in(space, address, 0, is_plain) else {
            return;
        };
        match operation {
            AtomicOperation::Load => {
                let loaded = self.load_words(&target, words.into());
                if let Some(result) = result {
                    self.keep_all(result, &loaded);
                }
                return;
            }
            AtomicOperation::Store => {
                let data = self.words(value);
                self.store_words(&target, &data);
                return;
            }
            _ => {}
        }
        if target.memory == Memory::Scratch {
            self.unsupported("an atomic operation on a lane's own memory");
            return;
        }
        if target.offset != 0 {
            let more = [Operand::word(target.offset as u32), Operand::ZERO];
            let sum = self.sum_words(&Self::all_words(target.address), &more);
            target.address = self.in_vector(&sum);
        }
        let Some((change, is_signed)) = change_of(operation) else {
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
        let data = self.in_vector(&data);
        let old = self.register(words);
        let opcode = Opcode::Atomic(target.memory, change, changed_type(width, is_signed));
        let operands = [Operand::of(target.address), Operand::of(data)];
        self.push(AdrenoInstruction::new(opcode, Some(old), &operands));
        if let Some(result) = result {
            self.keep(result, old);
        }
    }
}
