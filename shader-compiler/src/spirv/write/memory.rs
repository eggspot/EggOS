//! Memory: by address, or as arrays of words for what only the shader itself reaches.

use super::module::Id;
use super::number::{capability, code, function};
use super::{Root, Unwritable, Writer};
use crate::ir::{
    Access, AtomicOperation, Few, Kind, Operation, Results, Shader, Space, Stage, Value, Width,
};
use crate::spirv::module::decoration;
use crate::spirv::types::class;
use alloc::vec::Vec;

/// How far an access is seen, by SPIR-V's numbers.
pub(super) mod scope {
    pub const WORKGROUP: u32 = 2;
    pub const SUBGROUP: u32 = 3;
    pub const INVOCATION: u32 = 4;
    pub const QUEUE_FAMILY: u32 = 5;
}

const VOLATILE: u32 = 1;
const ALIGNED: u32 = 2;
const MAKE_AVAILABLE: u32 = 8;
const MAKE_VISIBLE: u32 = 0x10;
const NON_PRIVATE: u32 = 0x20;
/// The bytes a hit's attributes may have at most, in words.
const MOST_HIT_WORDS: u32 = 8;

/// Memory that is an array of words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Area {
    Shared,
    /// The same memory in steps of 64 bits.
    SharedWide,
    Scratch,
    Pushed,
    Constants,
    TaskPayload,
    RayPayload,
    HitAttribute,
    ShaderRecord,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Words {
    id: Id,
    class: u32,
    /// Whether the array is inside a block.
    is_block: bool,
    count: u32,
}

/// Whether `kind` is an atomic operation on 64 bits of the workgroup's memory.
pub(super) fn is_wide_shared(shader: &Shader, kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::Atomic { space: Space::Shared, value, .. } if shader.width(*value) == Width::W64
    )
}

/// How many words of the hit's attributes `operation` reaches.
pub(super) fn hit_words(known: &[Option<u64>], operation: &Operation) -> u32 {
    let (address, count) = match &operation.kind {
        Kind::Read {
            space: Space::HitAttribute,
            address,
            ..
        } => (*address, operation.results.count),
        Kind::Write {
            space: Space::HitAttribute,
            address,
            values,
            ..
        } => (*address, values.as_slice().len() as u32),
        _ => return 0,
    };
    match known[address.index()] {
        Some(bytes) if bytes < u64::from(4 * MOST_HIT_WORDS) => bytes as u32 / 4 + count,
        _ => MOST_HIT_WORDS,
    }
}

fn atomic_code(operation: AtomicOperation) -> u16 {
    match operation {
        AtomicOperation::IAdd => code::ATOMIC_I_ADD,
        AtomicOperation::UMin => code::ATOMIC_U_MIN,
        AtomicOperation::UMax => code::ATOMIC_U_MAX,
        AtomicOperation::SMin => code::ATOMIC_S_MIN,
        AtomicOperation::SMax => code::ATOMIC_S_MAX,
        AtomicOperation::And => code::ATOMIC_AND,
        AtomicOperation::Or => code::ATOMIC_OR,
        AtomicOperation::Xor => code::ATOMIC_XOR,
        AtomicOperation::Exchange => code::ATOMIC_EXCHANGE,
        AtomicOperation::CompareExchange => code::ATOMIC_COMPARE_EXCHANGE,
        AtomicOperation::FAdd => code::ATOMIC_F_ADD,
        AtomicOperation::FMin => code::ATOMIC_F_MIN,
        AtomicOperation::FMax => code::ATOMIC_F_MAX,
        AtomicOperation::Load => code::ATOMIC_LOAD,
        AtomicOperation::Store => code::ATOMIC_STORE,
    }
}

impl Writer<'_> {
    fn area(&mut self, area: Area) -> Words {
        if let Some(&words) = self.words.get(&area) {
            return words;
        }
        let words = self.declare_area(area);
        self.words.insert(area, words);
        words
    }

    fn declare_area(&mut self, area: Area) -> Words {
        let shader = self.shader;
        let word = self.module.word();
        let in_words = |bytes: u32| bytes.div_ceil(4).max(1);
        let is_callable = shader.stage == Stage::Callable;
        let (class, count) = match area {
            Area::Shared => (class::WORKGROUP, in_words(shader.shared_bytes)),
            Area::SharedWide => (class::WORKGROUP, shader.shared_bytes.div_ceil(8).max(1)),
            Area::Scratch => (class::FUNCTION, in_words(shader.scratch_bytes)),
            Area::Pushed => (
                class::PUSH_CONSTANT,
                in_words(self.host.push_constant_bytes),
            ),
            Area::Constants => (
                class::PRIVATE,
                shader.constant_data.len().div_ceil(4) as u32 + 1,
            ),
            Area::TaskPayload => (class::TASK_PAYLOAD, in_words(shader.payload_bytes)),
            Area::RayPayload if is_callable => (
                class::INCOMING_CALLABLE_DATA,
                in_words(shader.payload_bytes),
            ),
            Area::RayPayload => (class::INCOMING_RAY_PAYLOAD, in_words(shader.payload_bytes)),
            Area::HitAttribute => (class::HIT_ATTRIBUTE, self.hit_words.max(1)),
            Area::ShaderRecord => (class::SHADER_RECORD, 2),
        };
        let is_block = match area {
            Area::Pushed | Area::ShaderRecord | Area::SharedWide => true,
            Area::Shared => self.has_wide_shared,
            _ => false,
        };
        let id = match area {
            Area::Scratch => {
                let array = self.module.array(word, count);
                self.local(array)
            }
            Area::Constants => {
                let mut bytes = shader.constant_data.clone();
                bytes.resize(4 * count as usize, 0);
                let parts: Vec<Id> = bytes
                    .chunks_exact(4)
                    .map(|word| {
                        let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
                        self.module.word_constant(word)
                    })
                    .collect();
                let array = self.module.array(word, count);
                let initial = self.module.composite(array, &parts);
                self.module.variable(class, array, Some(initial))
            }
            Area::SharedWide => {
                let wide = self.module.integer(Width::W64, false);
                let block = self.module.block(wide, 8, count);
                self.module.variable(class, block, None)
            }
            _ if is_block => {
                let block = self.module.block(word, 4, count);
                self.module.variable(class, block, None)
            }
            _ => {
                let array = self.module.array(word, count);
                self.module.variable(class, array, None)
            }
        };
        if is_block && class == class::WORKGROUP {
            self.module.need_extension(
                capability::WORKGROUP_MEMORY_EXPLICIT_LAYOUT,
                "SPV_KHR_workgroup_memory_explicit_layout",
            );
            self.module.decorate(id, decoration::ALIASED, &[]);
        }
        Words {
            id,
            class,
            is_block,
            count,
        }
    }

    /// A pointer to element `index`, whose type is `of`.
    fn element(&mut self, words: Words, of: Id, index: Id) -> Id {
        let pointer = self.module.pointer(words.class, of);
        let zero = self.module.word_constant(0);
        let operands: &[Id] = match words.is_block {
            true => &[words.id, zero, index],
            false => &[words.id, index],
        };
        self.step(code::ACCESS_CHAIN, pointer, operands)
    }

    /// The element `further` after the one the byte `address` is in, each `1 << shift` bytes;
    /// kept below `limit` when there is one.
    fn index(&mut self, address: Value, further: u32, shift: u32, limit: Option<u32>) -> Id {
        let last = limit.map_or(u32::MAX, |limit| limit - 1);
        if let Some(bytes) = self.known[address.index()] {
            let index = (bytes as u32 >> shift).saturating_add(further);
            return self.module.word_constant(index.min(last));
        }
        let word = self.module.word();
        let address = self.bits(address);
        let shift = self.module.word_constant(shift);
        let mut index = self.step(code::SHIFT_RIGHT_LOGICAL, word, &[address, shift]);
        if further != 0 {
            let further = self.module.word_constant(further);
            index = self.step(code::I_ADD, word, &[index, further]);
        }
        if limit.is_some() {
            let last = self.module.word_constant(last);
            index = self.function(function::U_MIN, word, &[index, last]);
        }
        index
    }

    /// What says how an access behaves beside others; `alignment` for an address, `scope` for
    /// memory others see too.
    fn terms(
        &mut self,
        alignment: Option<u32>,
        scope: Option<u32>,
        access: Access,
        is_write: bool,
    ) -> Vec<u32> {
        let mut mask = 0;
        let mut rest = Vec::new();
        if access.volatile {
            mask |= VOLATILE;
        }
        if let Some(alignment) = alignment {
            mask |= ALIGNED;
            rest.push(alignment);
        }
        if let Some(scope) = scope
            && !access.constant
        {
            mask |= NON_PRIVATE;
            if access.coherent {
                mask |= match is_write {
                    true => MAKE_AVAILABLE,
                    false => MAKE_VISIBLE,
                };
                rest.push(self.module.word_constant(scope));
            }
        }
        match mask {
            0 => Vec::new(),
            _ => core::iter::once(mask).chain(rest).collect(),
        }
    }

    fn small_access(&mut self, width: Width) {
        match width {
            Width::W8 => self.module.need(capability::STORAGE_BUFFER8_BIT_ACCESS),
            Width::W16 => self.module.need(capability::STORAGE_BUFFER16_BIT_ACCESS),
            _ => {}
        }
    }

    /// A pointer to a value of `of` at the 64-bit address `address`.
    fn pointer_at(&mut self, address: Id, of: Id) -> Id {
        let pointer = self.module.pointer(class::PHYSICAL_STORAGE_BUFFER, of);
        self.step(code::CONVERT_U_TO_PTR, pointer, &[address])
    }

    /// `address` and `bytes` more.
    pub(super) fn address_after(&mut self, address: Id, bytes: u32) -> Id {
        if bytes == 0 {
            return address;
        }
        let wide = self.module.integer(Width::W64, false);
        let bytes = self.module.constant(u64::from(bytes), Width::W64);
        self.step(code::I_ADD, wide, &[address, bytes])
    }

    /// The constant value of `width` at `address`, which is a multiple of its size.
    pub(super) fn constant_at(&mut self, address: Id, width: Width) -> Id {
        let of = self.module.integer(width, false);
        let pointer = self.pointer_at(address, of);
        self.step(code::LOAD, of, &[pointer, ALIGNED, width.bytes()])
    }

    fn wide_from_words(&mut self, words: Words, first: u32) -> Id {
        let word = self.module.word();
        let halves = [first, first + 1].map(|index| {
            let index = self.module.word_constant(index);
            let pointer = self.element(words, word, index);
            self.step(code::LOAD, word, &[pointer])
        });
        let both = self.compose(word, &halves);
        let wide = self.module.integer(Width::W64, false);
        self.step(code::BITCAST, wide, &[both])
    }

    /// The address of the memory the program's push constants and table addresses are in.
    fn root(&mut self) -> Id {
        if self.root == 0 {
            let pushed = self.area(Area::Pushed);
            self.root = self.at_start(|writer| writer.wide_from_words(pushed, 0));
        }
        self.root
    }

    fn table(&mut self, table: u8) -> Id {
        if let Some(&address) = self.tables.get(&table) {
            return address;
        }
        let address = match self.host.root {
            Root::Pushed { tables } => {
                let pushed = self.area(Area::Pushed);
                let first = tables / 4 + 2 * u32::from(table);
                self.at_start(|writer| writer.wide_from_words(pushed, first))
            }
            Root::InMemory { tables } => {
                let root = self.root();
                self.at_start(|writer| {
                    let place = writer.address_after(root, tables + 8 * u32::from(table));
                    writer.constant_at(place, Width::W64)
                })
            }
        };
        self.tables.insert(table, address);
        address
    }

    /// The address `offset` bytes into `table`.
    pub(super) fn table_address(&mut self, table: u8, offset: Value) -> Id {
        let start = self.table(table);
        self.offset_address(start, offset)
    }

    fn offset_address(&mut self, start: Id, offset: Value) -> Id {
        if let Some(bytes) = self.known[offset.index()] {
            return self.address_after(start, bytes as u32);
        }
        let wide = self.module.integer(Width::W64, false);
        let offset = self.bits(offset);
        let offset = self.step(code::U_CONVERT, wide, &[offset]);
        self.step(code::I_ADD, wide, &[start, offset])
    }

    /// The address of the shader's own data, which its record holds after its handle.
    pub(super) fn shader_record(&mut self, half: u8) -> Id {
        let record = self.area(Area::ShaderRecord);
        self.at_start(|writer| {
            let word = writer.module.word();
            let index = writer.module.word_constant(u32::from(half & 1));
            let pointer = writer.element(record, word, index);
            writer.step(code::LOAD, word, &[pointer])
        })
    }

    pub(super) fn memory(&mut self, kind: &Kind, results: Results) {
        match *kind {
            Kind::ReadLocal { local, index } => {
                let (pointer, of) = self.local_element(local.0, index);
                let id = self.step(code::LOAD, of, &[pointer]);
                self.set_bits(results.first, id);
            }
            Kind::WriteLocal {
                local,
                index,
                value,
            } => {
                let (pointer, _) = self.local_element(local.0, index);
                let id = self.bits(value);
                self.act(code::STORE, &[pointer, id]);
            }
            Kind::Read {
                space,
                address,
                alignment,
                access,
            } => self.read(space, address, alignment, access, results),
            Kind::Write {
                space,
                address,
                values,
                alignment,
                access,
            } => self.write(space, address, alignment, access, values),
            Kind::Atomic {
                space,
                operation,
                address,
                value,
                compare,
            } => {
                let Some((pointer, scope)) = self.atomic_place(space, address, operation, value)
                else {
                    return self.fail(Unwritable::Unplaced);
                };
                self.atomic(pointer, scope, operation, value, compare, results);
            }
            _ => {}
        }
    }

    /// A pointer into the local array `local` and its elements' type.
    fn local_element(&mut self, local: u32, index: Value) -> (Id, Id) {
        let array = self.shader.locals[local as usize];
        let of = self.bits_type(array.width);
        if self.arrays.is_empty() {
            self.arrays = alloc::vec![0; self.shader.locals.len()];
        }
        if self.arrays[local as usize] == 0 {
            let whole = self.module.array(of, array.length.max(1));
            self.arrays[local as usize] = self.local(whole);
        }
        let words = Words {
            id: self.arrays[local as usize],
            class: class::FUNCTION,
            is_block: false,
            count: array.length.max(1),
        };
        let index = self.index(index, 0, 0, Some(words.count));
        (self.element(words, of, index), of)
    }

    fn read(
        &mut self,
        space: Space,
        address: Value,
        alignment: u32,
        access: Access,
        results: Results,
    ) {
        let constant = Access {
            constant: true,
            ..Access::default()
        };
        match space {
            Space::Global => {
                let address = self.bits(address);
                self.read_at(address, alignment, access, results);
            }
            Space::Table(table) => {
                let address = self.table_address(table, address);
                self.read_at(address, alignment, constant, results);
            }
            Space::PushConstant if matches!(self.host.root, Root::InMemory { .. }) => {
                let root = self.root();
                let address = self.offset_address(root, address);
                self.read_at(address, alignment, constant, results);
            }
            Space::Buffer(_) => self.fail(Unwritable::Unplaced),
            _ => self.read_words(space, address, access, results),
        }
    }

    /// Reads values one after another from an address, those of one width together.
    fn read_at(&mut self, address: Id, alignment: u32, access: Access, results: Results) {
        let values: Vec<Value> = results.iter().collect();
        let mut at = 0;
        for run in values.chunk_by(|&a, &b| self.shader.width(a) == self.shader.width(b)) {
            for four in run.chunks(4) {
                let width = self.width(four[0]);
                self.small_access(width);
                let of = self.module.integer(width, false);
                let vector = self.module.vector(of, four.len());
                let place = self.address_after(address, at);
                let pointer = self.pointer_at(place, vector);
                let alignment = match at {
                    0 => alignment,
                    _ => alignment.min(1 << at.trailing_zeros()),
                };
                let terms = self.terms(Some(alignment), Some(scope::QUEUE_FAMILY), access, false);
                let whole = self.step(code::LOAD, vector, &[&[pointer], &*terms].concat());
                self.set_parts(four, of, whole);
                at += width.bytes() * four.len() as u32;
            }
        }
    }

    /// Makes `values` the elements of the vector `whole`, or the only one of them that value.
    fn set_parts(&mut self, values: &[Value], of: Id, whole: Id) {
        if let &[only] = values {
            return self.set_bits(only, whole);
        }
        for (place, &value) in (0..).zip(values) {
            let id = self.extract(of, whole, &[place]);
            self.set_bits(value, id);
        }
    }

    fn area_of(space: Space) -> Option<Area> {
        Some(match space {
            Space::Shared => Area::Shared,
            Space::Scratch => Area::Scratch,
            Space::PushConstant => Area::Pushed,
            Space::Constants => Area::Constants,
            Space::TaskPayload => Area::TaskPayload,
            Space::RayPayload => Area::RayPayload,
            Space::HitAttribute => Area::HitAttribute,
            Space::Global | Space::Buffer(_) | Space::Table(_) => return None,
        })
    }

    /// How many words an index is kept below, for memory it must not leave.
    fn limit(space: Space, words: Words) -> Option<u32> {
        match space {
            Space::Shared => None,
            _ => Some(words.count),
        }
    }

    fn shared_scope(space: Space) -> Option<u32> {
        matches!(space, Space::Shared).then_some(scope::WORKGROUP)
    }

    fn read_words(&mut self, space: Space, address: Value, access: Access, results: Results) {
        let Some(area) = Self::area_of(space) else {
            return self.fail(Unwritable::Unplaced);
        };
        let words = self.area(area);
        let word = self.module.word();
        let limit = Self::limit(space, words);
        let access = Access {
            volatile: access.volatile && space == Space::Shared,
            ..access
        };
        for (further, value) in (0..).zip(results.iter()) {
            let index = self.index(address, further, 2, limit);
            let pointer = self.element(words, word, index);
            let terms = self.terms(None, Self::shared_scope(space), access, false);
            let id = self.step(code::LOAD, word, &[&[pointer], &*terms].concat());
            self.set_bits(value, id);
        }
    }

    fn write(&mut self, space: Space, address: Value, alignment: u32, access: Access, values: Few) {
        if space == Space::Global {
            let address = self.bits(address);
            return self.write_at(address, alignment, access, values.as_slice());
        }
        let Some(area) = Self::area_of(space) else {
            return self.fail(Unwritable::Unplaced);
        };
        let words = self.area(area);
        let word = self.module.word();
        let limit = Self::limit(space, words);
        let access = Access {
            volatile: access.volatile && space == Space::Shared,
            ..access
        };
        for (further, &value) in (0..).zip(values.as_slice()) {
            let index = self.index(address, further, 2, limit);
            let pointer = self.element(words, word, index);
            let id = self.bits(value);
            let terms = self.terms(None, Self::shared_scope(space), access, true);
            self.act(code::STORE, &[&[pointer, id], &*terms].concat());
        }
    }

    fn write_at(&mut self, address: Id, alignment: u32, access: Access, values: &[Value]) {
        let mut at = 0;
        for run in values.chunk_by(|&a, &b| self.shader.width(a) == self.shader.width(b)) {
            let width = self.width(run[0]);
            self.small_access(width);
            let of = self.module.integer(width, false);
            let vector = self.module.vector(of, run.len());
            let ids: Vec<Id> = run.iter().map(|&value| self.bits(value)).collect();
            let whole = self.compose(of, &ids);
            let place = self.address_after(address, at);
            let pointer = self.pointer_at(place, vector);
            let alignment = match at {
                0 => alignment,
                _ => alignment.min(1 << at.trailing_zeros()),
            };
            let terms = self.terms(Some(alignment), Some(scope::QUEUE_FAMILY), access, true);
            self.act(code::STORE, &[&[pointer, whole], &*terms].concat());
            at += width.bytes() * run.len() as u32;
        }
    }

    /// What an atomic operation works on, and how far it is seen.
    fn atomic_place(
        &mut self,
        space: Space,
        address: Value,
        operation: AtomicOperation,
        value: Value,
    ) -> Option<(Id, u32)> {
        let width = self.width(value);
        let of = match is_float(operation) {
            true => self.module.float(width),
            false => self.module.integer(width, false),
        };
        match space {
            Space::Global => {
                let address = self.bits(address);
                Some((self.pointer_at(address, of), scope::QUEUE_FAMILY))
            }
            Space::Shared => {
                let (area, shift) = match width {
                    Width::W64 => (Area::SharedWide, 3),
                    _ => (Area::Shared, 2),
                };
                let words = self.area(area);
                let index = self.index(address, 0, shift, None);
                Some((self.element(words, of, index), scope::WORKGROUP))
            }
            _ => None,
        }
    }

    /// Does `operation` on what `pointer` points to, a float for the float operations.
    pub(super) fn atomic(
        &mut self,
        pointer: Id,
        scope: u32,
        operation: AtomicOperation,
        value: Value,
        compare: Option<Value>,
        results: Results,
    ) {
        let width = self.width(value);
        let is_float = is_float(operation);
        self.need_atomic(operation, width);
        let (of, given) = match is_float {
            true => (self.module.float(width), self.float(value)),
            false => (self.module.integer(width, false), self.bits(value)),
        };
        let [scope, relaxed] = [scope, 0].map(|number| self.module.word_constant(number));
        let opcode = atomic_code(operation);
        let id = match operation {
            AtomicOperation::Store => {
                return self.act(opcode, &[pointer, scope, relaxed, given]);
            }
            AtomicOperation::Load => self.step(opcode, of, &[pointer, scope, relaxed]),
            AtomicOperation::CompareExchange => {
                let compare = compare.map_or(given, |compare| self.bits(compare));
                let operands = [pointer, scope, relaxed, relaxed, given, compare];
                self.step(opcode, of, &operands)
            }
            _ => self.step(opcode, of, &[pointer, scope, relaxed, given]),
        };
        for result in results.iter() {
            match is_float {
                true => self.set_float(result, id),
                false => self.set_bits(result, id),
            }
        }
    }

    fn need_atomic(&mut self, operation: AtomicOperation, width: Width) {
        const ADD: &str = "SPV_EXT_shader_atomic_float_add";
        const EXTREMES: &str = "SPV_EXT_shader_atomic_float_min_max";
        let is_wide = width == Width::W64;
        match (operation, is_wide) {
            (AtomicOperation::FAdd, false) => {
                self.module
                    .need_extension(capability::ATOMIC_FLOAT32_ADD, ADD);
            }
            (AtomicOperation::FAdd, true) => {
                self.module
                    .need_extension(capability::ATOMIC_FLOAT64_ADD, ADD);
            }
            (AtomicOperation::FMin | AtomicOperation::FMax, false) => {
                self.module
                    .need_extension(capability::ATOMIC_FLOAT32_MIN_MAX, EXTREMES);
            }
            (AtomicOperation::FMin | AtomicOperation::FMax, true) => {
                self.module
                    .need_extension(capability::ATOMIC_FLOAT64_MIN_MAX, EXTREMES);
            }
            (_, true) => self.module.need(capability::INT64_ATOMICS),
            (_, false) => {}
        }
    }

    /// Copies `count` words between scratch memory at `data` and the array `other`.
    pub(super) fn copy_words(&mut self, data: Value, other: Words, is_back: bool) {
        let scratch = self.area(Area::Scratch);
        let word = self.module.word();
        for further in 0..other.count {
            let index = self.index(data, further, 2, Some(scratch.count));
            let place = self.element(scratch, word, index);
            let index = self.module.word_constant(further);
            let beside = self.element(other, word, index);
            let (from, to) = match is_back {
                true => (beside, place),
                false => (place, beside),
            };
            let id = self.step(code::LOAD, word, &[from]);
            self.act(code::STORE, &[to, id]);
        }
    }

    /// The variable that hands `bytes` to the shaders a ray or a call runs.
    pub(super) fn handed(&mut self, class: u32, bytes: u32) -> Words {
        let count = bytes.div_ceil(4).max(1);
        let id = match self.payloads.get(&(class, count)) {
            Some(&id) => id,
            None => {
                let word = self.module.word();
                let array = self.module.array(word, count);
                let id = self.module.variable(class, array, None);
                let location = self.payloads.len() as u32;
                self.module.decorate(id, decoration::LOCATION, &[location]);
                self.payloads.insert((class, count), id);
                id
            }
        };
        Words {
            id,
            class,
            is_block: false,
            count,
        }
    }

    /// The payload a task shader hands on, when it has one.
    pub(super) fn task_payload(&self) -> Option<Id> {
        self.words.get(&Area::TaskPayload).map(|words| words.id)
    }
}

impl Words {
    pub(super) fn id(self) -> Id {
        self.id
    }
}

pub(super) fn is_float(operation: AtomicOperation) -> bool {
    matches!(
        operation,
        AtomicOperation::FAdd | AtomicOperation::FMin | AtomicOperation::FMax
    )
}
