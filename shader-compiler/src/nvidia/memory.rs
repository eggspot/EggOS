//! Reads, writes and atomic operations.

use super::encode::{atom_of, size_for};
use super::instruction::{
    Atomic, Memory, NvidiaInstruction, Opcode, Operand, Reach, SCALAR, Size, VECTOR,
};
use super::placement::is_fixed;
use super::select::{Held, Pointed, Selector, side_by_side, words_of};
use super::{CompileError, PUSH_CONSTANT_BYTES};
use crate::ir::{Access, Alu, AtomicOperation, Resource, Results, Space, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

/// The furthest an instruction reaches from the address it is given.
const MOST_OFFSET: i64 = (1 << 23) - 64;

/// Where an access goes: an address in registers, if there is one, and what is added to it.
struct Target {
    memory: Memory,
    base: Option<Register>,
    offset: i32,
}

impl Target {
    fn address(&self) -> Operand {
        self.base.map_or(Operand::ZERO, Operand::of)
    }

    /// What the address `bytes` further on is known to be a multiple of.
    fn alignment(&self, given: u32, bytes: u32) -> u32 {
        const MOST: u32 = 16;
        let lowest_bit = |number: u32| match number {
            0 => MOST,
            _ => 1 << number.trailing_zeros().min(4),
        };
        match self.base {
            None => lowest_bit(self.offset as u32 + bytes),
            Some(_) => given.min(lowest_bit(bytes)),
        }
    }

    const fn after(&self, bytes: u32) -> i32 {
        self.offset + bytes as i32
    }
}

/// Who has to see an access.
pub(super) const fn reach_of(access: Access) -> Reach {
    if access.volatile {
        return Reach::Everywhere;
    }
    match (access.constant, access.coherent) {
        (true, _) => Reach::Constant,
        (_, true) => Reach::Far,
        _ => Reach::Near,
    }
}

const fn small_size(width: Width) -> Size {
    match width {
        Width::Bool | Width::W8 => Size::Byte,
        Width::W16 => Size::Half,
        Width::W32 => Size::One,
        Width::W64 => Size::Two,
    }
}

/// What the hardware does for an operation that only changes memory, and whether its numbers
/// are floats and have signs.
pub(super) const fn change_of(operation: AtomicOperation) -> Option<(Atomic, bool, bool)> {
    Some(match operation {
        AtomicOperation::IAdd => (Atomic::Add, false, false),
        AtomicOperation::UMin => (Atomic::Least, false, false),
        AtomicOperation::UMax => (Atomic::Most, false, false),
        AtomicOperation::SMin => (Atomic::Least, false, true),
        AtomicOperation::SMax => (Atomic::Most, false, true),
        AtomicOperation::And => (Atomic::And, false, false),
        AtomicOperation::Or => (Atomic::Or, false, false),
        AtomicOperation::Xor => (Atomic::Xor, false, false),
        AtomicOperation::Exchange => (Atomic::Exchange, false, false),
        AtomicOperation::FAdd => (Atomic::Add, true, false),
        _ => return None,
    })
}

impl Selector<'_> {
    /// The sum of two numbers of one or two words.
    fn sum_words(&mut self, file: u8, a: &[Operand], b: &[Operand]) -> Vec<Operand> {
        let sum = match (a, b) {
            (&[a_low, a_high], &[b_low, b_high]) => {
                self.wide_sum(file, [a_low, a_high], [b_low, b_high])
            }
            _ => self.sum_of(file, [a[0], b[0], Operand::ZERO]),
        };
        Self::all_words(sum)
    }

    /// The file a sum of numbers may go to that all lanes have, or don't.
    fn sum_file(&self, is_shared: bool) -> u8 {
        match is_shared && self.can_share() {
            true => SCALAR,
            false => VECTOR,
        }
    }

    /// `address` and `more` words of the same size, taken apart into what is known, what all
    /// lanes have and what each has of its own.
    fn target(
        &mut self,
        memory: Memory,
        address: Value,
        start: Option<Register>,
        more: u32,
    ) -> Target {
        let mut number = i64::from(more);
        let mut shared = start
            .filter(|start| start.file == SCALAR)
            .map(Self::all_words);
        let mut own = start
            .filter(|start| start.file == VECTOR)
            .map(Self::all_words);
        let is_wide = self.width(address) == Width::W64;
        let signed = |bits: u64| match (is_wide, start) {
            (true, _) => bits as i64,
            (false, Some(_)) => i64::from(bits as u32),
            (false, None) => i64::from(bits as u32 as i32),
        };
        let mut left = alloc::vec![address];
        while let Some(value) = left.pop() {
            if let Some(bits) = self.known[value.index()] {
                number = number.wrapping_add(signed(bits));
                continue;
            }
            let is_shared = self.is_scalar[value.index()];
            if let Some(maker) = self.makers[value.index()]
                && maker.alu == Alu::IAdd
                && (is_wide || start.is_none())
            {
                let parts = maker.arguments;
                let parts = parts.as_slice();
                let has_known = parts.iter().any(|&part| self.known[part.index()].is_some());
                if !is_shared || has_known {
                    left.extend_from_slice(parts);
                    continue;
                }
            }
            let mut words = self.words(value);
            if start.is_some() {
                words.resize(2, Operand::ZERO);
            }
            let stays_shared = is_shared && (shared.is_none() || self.can_share());
            let file = self.sum_file(stays_shared);
            let sum = if stays_shared { &mut shared } else { &mut own };
            let before = sum.take();
            let total = match before {
                None => words,
                Some(before) => self.sum_words(file, &before, &words),
            };
            match stays_shared {
                true => shared = Some(total),
                false => own = Some(total),
            }
        }
        let is_pair = memory == Memory::Global;
        if !(-MOST_OFFSET..=MOST_OFFSET).contains(&number) {
            let words = [number as u32, (number >> 32) as u32].map(Operand::word);
            let words = if is_pair { &words[..] } else { &words[..1] };
            let is_shared = own.is_none();
            let file = self.sum_file(is_shared);
            let total = match own.take().or_else(|| shared.take()) {
                None => words.to_vec(),
                Some(before) => self.sum_words(file, &before, words),
            };
            match is_shared {
                true => shared = Some(total),
                false => own = Some(total),
            }
            number = 0;
        }
        let words = match (shared, own) {
            (Some(shared), Some(own)) => Some((self.sum_words(VECTOR, &own, &shared), false)),
            (Some(shared), None) => Some((shared, memory != Memory::Shared)),
            (None, Some(own)) => Some((own, false)),
            (None, None) => None,
        };
        let base = words.map(|(words, is_shared)| self.address_register(&words, is_shared));
        Target {
            memory,
            base,
            offset: number as i32,
        }
    }

    /// The words of an address in one register, shared where that needs nothing new.
    fn address_register(&mut self, words: &[Operand], is_shared: bool) -> Register {
        if is_shared {
            if let Some(register) = side_by_side(words)
                && register.file == SCALAR
            {
                return register;
            }
            if self.can_share() {
                return self.join(SCALAR, words);
            }
        }
        self.in_vector(words)
    }

    /// Where `more` bytes after `address` in `space` is; none for what isn't memory here.
    fn target_in(&mut self, space: &Space, address: Value, more: u32) -> Option<Target> {
        let (memory, start) = match *space {
            Space::Global => (Memory::Global, None),
            Space::Table(table) => (Memory::Global, Some(self.pointer(Pointed::Table(table)))),
            Space::Constants => (Memory::Global, Some(self.pointer(Pointed::Constants))),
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
        Some(self.target(memory, address, start, more))
    }

    /// Loads `count` words, in as few instructions as the alignment lets.
    fn load_words(
        &mut self,
        target: &Target,
        (count, file): (u8, u8),
        alignment: u32,
        reach: Reach,
    ) -> Vec<Operand> {
        let is_shared =
            file == SCALAR && target.base.is_none_or(|register| register.file == SCALAR);
        let mut address = target.address();
        if is_shared && target.base.is_none() {
            address = Operand::of(self.join(SCALAR, &[Operand::ZERO; 2]));
        }
        let mut words = Vec::with_capacity(count.into());
        while words.len() < usize::from(count) {
            let bytes = crate::ir::number(words.len()) * 4;
            let size = size_for(
                count - words.len() as u8,
                target.alignment(alignment, bytes),
            );
            let (opcode, file) = match is_shared {
                true => (Opcode::LoadShared(size), SCALAR),
                false => (Opcode::Load(target.memory, size, reach), VECTOR),
            };
            let result = self.register(file, size.words());
            self.push(NvidiaInstruction {
                offset: target.after(bytes),
                ..NvidiaInstruction::new(opcode, Some(result), &[address])
            });
            words.extend(Self::all_words(result));
        }
        words
    }

    fn store(&mut self, target: &Target, bytes: u32, size: Size, words: &[Operand], reach: Reach) {
        let data = Operand::of(self.in_vector(words));
        let opcode = Opcode::Store(target.memory, size, reach);
        self.push(NvidiaInstruction {
            offset: target.after(bytes),
            ..NvidiaInstruction::new(opcode, None, &[target.address(), data])
        });
    }

    fn store_words(&mut self, target: &Target, words: &[Operand], alignment: u32, reach: Reach) {
        let mut at = 0;
        while at < words.len() {
            let bytes = crate::ir::number(at) * 4;
            let left = (words.len() - at) as u8;
            let size = size_for(left, target.alignment(alignment, bytes));
            let end = at + usize::from(size.words());
            self.store(target, bytes, size, &words[at..end], reach);
            at = end;
        }
    }

    /// Notes that each of `results` is in the next of `words`.
    pub(super) fn keep_words(&mut self, results: Results, words: &[Operand]) {
        let mut left = words;
        for value in results.iter() {
            let count = usize::from(words_of(self.width(value)));
            if left.len() < count {
                return;
            }
            let (own, rest) = left.split_at(count);
            left = rest;
            let register = match side_by_side(own) {
                Some(register) => register,
                None => self.join(self.file_of(value), own),
            };
            self.keep(value, register);
        }
    }

    /// Words of a descriptor table, those loaded before from where they are.
    fn table_words(
        &mut self,
        (table, offset): (u8, Value),
        byte: u32,
        count: u8,
        alignment: u32,
    ) -> Vec<Operand> {
        let place = |word: u8| (table, offset, byte + u32::from(word) * 4);
        let known: Option<Vec<Operand>> = (0..count)
            .map(|word| {
                let key = place(word);
                let found = self.loaded.iter().find(|(known, _)| *known == key);
                found.map(|&(_, operand)| operand)
            })
            .collect();
        if let Some(words) = known {
            return words;
        }
        let Some(target) = self.target_in(&Space::Table(table), offset, byte) else {
            return alloc::vec![Operand::ZERO; count.into()];
        };
        let file = self.sum_file(true);
        let words = self.load_words(&target, (count, file), alignment, Reach::Constant);
        for (word, &operand) in (0..count).zip(&words) {
            self.loaded.push((place(word), operand));
        }
        words
    }

    /// The word at `byte` of what a table says about `resource`.
    pub(super) fn descriptor_word(&mut self, resource: &Resource, byte: u32) -> Operand {
        const ALIGNMENT: u32 = 4;
        let Resource::Table { table, offset, .. } = *resource else {
            self.error.get_or_insert(CompileError::NoLayout);
            return Operand::ZERO;
        };
        self.table_words((table, offset), byte, 1, ALIGNMENT)[0]
    }

    pub(super) fn buffer_size(&mut self, result: Value, resource: &Resource) {
        const SIZE_AT: u32 = 8;
        let word = self.descriptor_word(resource, SIZE_AT);
        self.keep_one(result, word);
    }

    /// Notes that `value` is this one word.
    pub(super) fn keep_one(&mut self, value: Value, word: Operand) {
        let register = match word.register() {
            Some(register) if word.is_plain() => register,
            _ => self.join(self.file_of(value), &[word]),
        };
        self.keep(value, register);
    }

    fn read_push_constants(&mut self, results: Results, address: Value, alignment: u32) {
        const BITS_IN_BYTE: u32 = 8;
        let widths: Vec<Width> = results.iter().map(|value| self.width(value)).collect();
        let Some(start) = self.known[address.index()] else {
            let place = Operand::of(self.read_vector(address));
            let is_words = widths.iter().all(|width| width.bits() >= 32);
            if is_words {
                let count = widths.iter().map(|&width| words_of(width)).sum::<u8>();
                let mut words = Vec::new();
                while words.len() < usize::from(count) {
                    let bytes = crate::ir::number(words.len()) * 4;
                    let place_alignment = match bytes {
                        0 => alignment,
                        _ => alignment.min(1 << bytes.trailing_zeros()),
                    };
                    let size = size_for(count - words.len() as u8, place_alignment);
                    words.extend(self.load_constant(size, place, bytes));
                }
                self.keep_words(results, &words);
                return;
            }
            let mut at = 0;
            for (value, width) in results.iter().zip(widths) {
                let words = self.load_constant(small_size(width), place, at);
                at += width.bytes();
                self.keep_one(value, words[0]);
            }
            return;
        };
        let bytes: u32 = widths.iter().map(|width| width.bytes()).sum();
        if start + u64::from(bytes) > u64::from(PUSH_CONSTANT_BYTES) {
            self.unsupported("more push constants than the driver keeps");
            return;
        }
        let mut at = start as u32;
        for (value, width) in results.iter().zip(widths) {
            let word = (at & !3) as u16;
            let within = at % 4;
            at += width.bytes();
            if within == 0 {
                self.hold(value, Held::Word(word));
                continue;
            }
            let by = Operand::word(within * BITS_IN_BYTE);
            let file = self.sum_file(true);
            let moved = self.shift_word(file, Operand::constant(word), by, true, false);
            self.hold(
                value,
                match file {
                    SCALAR => Held::Scalar(moved),
                    _ => Held::Vector(moved),
                },
            );
        }
    }

    fn load_constant(&mut self, size: Size, place: Operand, bytes: u32) -> Vec<Operand> {
        let result = self.vector_register(size.words());
        self.push(NvidiaInstruction {
            offset: bytes as i32,
            ..NvidiaInstruction::new(Opcode::LoadConstant(size), Some(result), &[place])
        });
        Self::all_words(result)
    }

    pub(super) fn read_memory(
        &mut self,
        results: Results,
        space: &Space,
        address: Value,
        alignment: u32,
        access: Access,
    ) {
        if matches!(space, Space::PushConstant) {
            self.read_push_constants(results, address, alignment);
            return;
        }
        let is_kept = is_fixed(space, access.constant && !access.volatile);
        let reach = if is_kept {
            Reach::Constant
        } else {
            reach_of(access)
        };
        let widths: Vec<Width> = results.iter().map(|value| self.width(value)).collect();
        let is_words = widths.iter().all(|width| width.bits() >= 32) && alignment >= 4;
        if is_words {
            let count = widths.iter().map(|&width| words_of(width)).sum::<u8>();
            let words = if let Space::Table(table) = *space {
                self.table_words((table, address), 0, count, alignment)
            } else {
                let Some(target) = self.target_in(space, address, 0) else {
                    return;
                };
                let file = self.file_of(results.first);
                self.load_words(&target, (count, file), alignment, reach)
            };
            self.keep_words(results, &words);
            return;
        }
        let mut at = 0;
        let Some(target) = self.target_in(space, address, 0) else {
            return;
        };
        for (value, width) in results.iter().zip(widths) {
            let size = small_size(width);
            let result = self.vector_register(size.words());
            let opcode = Opcode::Load(target.memory, size, reach);
            self.push(NvidiaInstruction {
                offset: target.after(at),
                ..NvidiaInstruction::new(opcode, Some(result), &[target.address()])
            });
            at += width.bytes();
            self.keep(value, result);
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
        let Some(target) = self.target_in(space, address, 0) else {
            return;
        };
        let reach = reach_of(Access {
            constant: false,
            ..access
        });
        let widths: Vec<Width> = values.iter().map(|&value| self.width(value)).collect();
        if widths.iter().all(|width| width.bits() >= 32) && alignment >= 4 {
            let mut words = Vec::new();
            for &value in values {
                words.extend(self.words(value));
            }
            self.store_words(&target, &words, alignment, reach);
            return;
        }
        let mut at = 0;
        for (&value, width) in values.iter().zip(widths) {
            let words = self.words(value);
            self.store(&target, at, small_size(width), &words, reach);
            at += width.bytes();
        }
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
        let Some(mut target) = self.target_in(space, address, 0) else {
            return;
        };
        if target.memory == Memory::Scratch {
            self.unsupported("an atomic operation on a lane's own memory");
            return;
        }
        let width = self.width(value);
        let words = words_of(width);
        let wanted = result.filter(|result| self.uses[result.index()] > 0);
        match operation {
            AtomicOperation::Load => {
                if let Some(result) = wanted {
                    let count = (words, VECTOR);
                    let loaded = self.load_words(&target, count, width.bytes(), Reach::Far);
                    let results = Results {
                        first: result,
                        count: 1,
                    };
                    self.keep_words(results, &loaded);
                }
                return;
            }
            AtomicOperation::Store => {
                let data = self.words(value);
                self.store_words(&target, &data, width.bytes(), Reach::Far);
                return;
            }
            _ => {}
        }
        let data = Operand::of(self.read_vector(value));
        let own = if operation == AtomicOperation::CompareExchange {
            let Some(compare) = compare else {
                self.unsupported("an exchange with nothing to compare");
                return;
            };
            if let Some(base) = target.base {
                target.base = Some(self.in_vector(&Self::all_words(base)));
            }
            let compare = Operand::of(self.read_vector(compare));
            let atom = atom_of(width, false, false);
            let opcode = Opcode::AtomicExchangeIf(target.memory, atom);
            NvidiaInstruction::new(opcode, None, &[target.address(), compare, data])
        } else {
            let Some((atomic, is_float, is_signed)) = change_of(operation) else {
                self.unsupported("an atomic operation written out before");
                return;
            };
            let atom = atom_of(width, is_float, is_signed);
            let opcode = Opcode::AtomicChange(target.memory, atomic, atom);
            NvidiaInstruction::new(opcode, None, &[target.address(), data])
        };
        let needs_old = wanted.is_some()
            || matches!(
                operation,
                AtomicOperation::Exchange | AtomicOperation::CompareExchange
            );
        let old = needs_old.then(|| self.vector_register(words));
        self.push(NvidiaInstruction {
            offset: target.offset,
            results: [old, None],
            ..own
        });
        if let Some(result) = wanted
            && let Some(old) = old
        {
            self.keep(result, old);
        }
    }
}
