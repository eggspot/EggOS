//! Reads, writes and atomic operations, and the descriptors they go by.

use super::glue::{SCRATCH_LOADS, SCRATCH_STORES, reaches_scratch, word};
use super::instruction::{AmdInstruction, Details, NULL, Operand, Reach, SCALAR, VECTOR};
use super::opcodes::Opcode;
use super::placement::is_fixed;
use super::select::{Selector, units};
use super::{Generation, Pointed};
use crate::ir::{Access, Alu, AtomicOperation, Resource, Results, Space, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

const ZERO: Operand = Operand::small(0);
const BUFFER_WORDS: u8 = 4;
/// The word of a buffer's descriptor with its size.
const BUFFER_SIZE_WORD: u8 = 2;
/// The bytes the values of one operation may take after its address.
const MOST_AFTER: i64 = 64;

/// Where an access goes, up to a number of bytes.
#[derive(Debug, Clone, Copy)]
enum Target {
    /// A scalar address and a lane's 32 bits, or a lane's own whole address.
    Global {
        base: Option<Register>,
        lane: Register,
        number: i32,
    },
    Buffer {
        descriptor: Register,
        lane: Option<Register>,
        number: i32,
    },
    Shared {
        lane: Register,
        number: i32,
    },
    Scratch {
        lane: Option<Register>,
        base: Option<Register>,
        number: i32,
    },
}

const GLOBAL_LOADS: [Opcode; 4] = [
    Opcode::GlobalLoadDword,
    Opcode::GlobalLoadDwordx2,
    Opcode::GlobalLoadDwordx3,
    Opcode::GlobalLoadDwordx4,
];
const GLOBAL_STORES: [Opcode; 4] = [
    Opcode::GlobalStoreDword,
    Opcode::GlobalStoreDwordx2,
    Opcode::GlobalStoreDwordx3,
    Opcode::GlobalStoreDwordx4,
];
const BUFFER_LOADS: [Opcode; 4] = [
    Opcode::BufferLoadDword,
    Opcode::BufferLoadDwordx2,
    Opcode::BufferLoadDwordx3,
    Opcode::BufferLoadDwordx4,
];
const BUFFER_STORES: [Opcode; 4] = [
    Opcode::BufferStoreDword,
    Opcode::BufferStoreDwordx2,
    Opcode::BufferStoreDwordx3,
    Opcode::BufferStoreDwordx4,
];

/// The loads of a byte, half a word, and one to four words.
fn load_opcode(target: &Target, bytes: u8) -> Opcode {
    let (small, large) = match target {
        Target::Global { .. } => (
            [Opcode::GlobalLoadUbyte, Opcode::GlobalLoadUshort],
            GLOBAL_LOADS,
        ),
        Target::Buffer { .. } => (
            [Opcode::BufferLoadUbyte, Opcode::BufferLoadUshort],
            BUFFER_LOADS,
        ),
        Target::Scratch { .. } => (
            [Opcode::ScratchLoadUbyte, Opcode::ScratchLoadUshort],
            SCRATCH_LOADS,
        ),
        Target::Shared { .. } => (
            [Opcode::DsReadU8, Opcode::DsReadU16],
            [
                Opcode::DsReadB32,
                Opcode::DsReadB64,
                Opcode::DsReadB128,
                Opcode::DsReadB128,
            ],
        ),
    };
    match bytes {
        1 | 2 => small[usize::from(bytes) - 1],
        _ => large[usize::from(bytes / 4) - 1],
    }
}

fn store_opcode(target: &Target, bytes: u8) -> Opcode {
    let (small, large) = match target {
        Target::Global { .. } => (
            [Opcode::GlobalStoreByte, Opcode::GlobalStoreShort],
            GLOBAL_STORES,
        ),
        Target::Buffer { .. } => (
            [Opcode::BufferStoreByte, Opcode::BufferStoreShort],
            BUFFER_STORES,
        ),
        Target::Scratch { .. } => (
            [Opcode::ScratchStoreByte, Opcode::ScratchStoreShort],
            SCRATCH_STORES,
        ),
        Target::Shared { .. } => (
            [Opcode::DsWriteB8, Opcode::DsWriteB16],
            [
                Opcode::DsWriteB32,
                Opcode::DsWriteB64,
                Opcode::DsWriteB128,
                Opcode::DsWriteB128,
            ],
        ),
    };
    match bytes {
        1 | 2 => small[usize::from(bytes) - 1],
        _ => large[usize::from(bytes / 4) - 1],
    }
}

/// An atomic operation's instructions for 32 and 64 bits: shared memory's, a buffer's and a
/// global address's.
const fn atomic_opcodes(operation: AtomicOperation) -> Option<[[Opcode; 2]; 3]> {
    use Opcode as O;
    Some(match operation {
        AtomicOperation::IAdd => [
            [O::DsAddRtnU32, O::DsAddRtnU64],
            [O::BufferAtomicAdd, O::BufferAtomicAddX2],
            [O::GlobalAtomicAdd, O::GlobalAtomicAddX2],
        ],
        AtomicOperation::UMin => [
            [O::DsMinRtnU32, O::DsMinRtnU64],
            [O::BufferAtomicUmin, O::BufferAtomicUminX2],
            [O::GlobalAtomicUmin, O::GlobalAtomicUminX2],
        ],
        AtomicOperation::UMax => [
            [O::DsMaxRtnU32, O::DsMaxRtnU64],
            [O::BufferAtomicUmax, O::BufferAtomicUmaxX2],
            [O::GlobalAtomicUmax, O::GlobalAtomicUmaxX2],
        ],
        AtomicOperation::SMin => [
            [O::DsMinRtnI32, O::DsMinRtnI64],
            [O::BufferAtomicSmin, O::BufferAtomicSminX2],
            [O::GlobalAtomicSmin, O::GlobalAtomicSminX2],
        ],
        AtomicOperation::SMax => [
            [O::DsMaxRtnI32, O::DsMaxRtnI64],
            [O::BufferAtomicSmax, O::BufferAtomicSmaxX2],
            [O::GlobalAtomicSmax, O::GlobalAtomicSmaxX2],
        ],
        AtomicOperation::And => [
            [O::DsAndRtnB32, O::DsAndRtnB64],
            [O::BufferAtomicAnd, O::BufferAtomicAndX2],
            [O::GlobalAtomicAnd, O::GlobalAtomicAndX2],
        ],
        AtomicOperation::Or => [
            [O::DsOrRtnB32, O::DsOrRtnB64],
            [O::BufferAtomicOr, O::BufferAtomicOrX2],
            [O::GlobalAtomicOr, O::GlobalAtomicOrX2],
        ],
        AtomicOperation::Xor => [
            [O::DsXorRtnB32, O::DsXorRtnB64],
            [O::BufferAtomicXor, O::BufferAtomicXorX2],
            [O::GlobalAtomicXor, O::GlobalAtomicXorX2],
        ],
        AtomicOperation::Exchange => [
            [O::DsWrxchgRtnB32, O::DsWrxchgRtnB64],
            [O::BufferAtomicSwap, O::BufferAtomicSwapX2],
            [O::GlobalAtomicSwap, O::GlobalAtomicSwapX2],
        ],
        AtomicOperation::CompareExchange => [
            [O::DsCmpstRtnB32, O::DsCmpstRtnB64],
            [O::BufferAtomicCmpswap, O::BufferAtomicCmpswapX2],
            [O::GlobalAtomicCmpswap, O::GlobalAtomicCmpswapX2],
        ],
        AtomicOperation::FAdd => [
            [O::DsAddRtnF32; 2],
            [O::BufferAtomicFadd; 2],
            [O::GlobalAtomicFadd; 2],
        ],
        AtomicOperation::FMin => [
            [O::DsMinRtnF32; 2],
            [O::BufferAtomicFmin; 2],
            [O::GlobalAtomicFmin; 2],
        ],
        AtomicOperation::FMax => [
            [O::DsMaxRtnF32; 2],
            [O::BufferAtomicFmax; 2],
            [O::GlobalAtomicFmax; 2],
        ],
        AtomicOperation::Load | AtomicOperation::Store => return None,
    })
}

/// A buffer's own atomic instruction for 32 or 64 bits.
pub(super) fn buffer_atomic(operation: AtomicOperation, is_wide: bool) -> Option<Opcode> {
    atomic_opcodes(operation).map(|opcodes| opcodes[1][usize::from(is_wide)])
}

const fn reach_of(access: Access) -> Reach {
    match access.coherent || access.volatile {
        true => Reach::Device,
        false => Reach::Near,
    }
}

impl Selector<'_> {
    /// Loads `count` words all lanes share from a scalar address, 1, 2, 4, 8 or 16.
    fn load_shared(&mut self, base: Register, offset: Offset, count: u8) -> Register {
        let opcode = match count {
            1 => Opcode::SLoadDword,
            2 => Opcode::SLoadDwordx2,
            4 => Opcode::SLoadDwordx4,
            8 => Opcode::SLoadDwordx8,
            _ => Opcode::SLoadDwordx16,
        };
        self.load_by_scalar(opcode, base, offset, count)
    }

    fn load_by_scalar(
        &mut self,
        opcode: Opcode,
        base: Register,
        offset: Offset,
        count: u8,
    ) -> Register {
        const LAST_NUMBER: u32 = (1 << 20) - 1;
        let (register, number) = match offset {
            Offset::Known(number) if number <= LAST_NUMBER => (None, number),
            Offset::Known(number) => {
                let register = self.scalar(Opcode::SMovB32, 1, &[Operand::Literal(number)]);
                (Some(register), 0)
            }
            Offset::In(register) => (Some(register), 0),
        };
        let to = self.scalar_register(count);
        let mut operands = alloc::vec![Operand::Register(base)];
        operands.extend(register.map(Operand::from));
        self.push(AmdInstruction {
            details: Details::number(number as i32),
            ..AmdInstruction::new(opcode, Some(to), &operands)
        });
        to
    }

    /// A 32-bit offset all lanes share.
    fn shared_offset(&mut self, value: Value, more: u32) -> Offset {
        if let Some(bits) = self.known[value.index()] {
            return Offset::Known((bits as u32).wrapping_add(more));
        }
        let operand = self.read_shared(value);
        let register = self.first_lane(operand);
        Offset::In(match more {
            0 => register,
            _ => self.scalar(Opcode::SAddU32, 1, &[register.into(), word(more)]),
        })
    }

    /// The words of the descriptor `resource` names, whose offset all lanes share.
    fn descriptor(&mut self, resource: &Resource, count: u8) -> Register {
        let Resource::Table { table, offset, .. } = *resource else {
            self.unsupported("a resource outside the tables");
            return self.scalar_register(count);
        };
        let key = (table, offset, count);
        if let Some(&(_, register)) = self.loaded.iter().find(|(known, _)| *known == key) {
            return register;
        }
        let base = self.pointer(Pointed::Table(table));
        let place = self.shared_offset(offset, 0);
        let register = self.load_shared(base, place, count);
        self.loaded.push((key, register));
        register
    }

    /// Runs `body` with the descriptors of `resources`, each of so many words, once for each
    /// different set of them where lanes name different ones.
    pub(super) fn with_descriptors(
        &mut self,
        resources: &[(&Resource, u8)],
        body: impl FnOnce(&mut Self, &[Register]),
    ) {
        let apart: Vec<Value> = resources
            .iter()
            .filter_map(|(resource, _)| match **resource {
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
                .map(|&(resource, count)| self.descriptor(resource, count))
                .collect();
            body(self, &descriptors);
            return;
        }
        let known = self.loaded.len();
        self.for_each_alike(&apart, |this, offsets| {
            let descriptors: Vec<Register> = resources
                .iter()
                .map(|&(resource, count)| {
                    let shared = match *resource {
                        Resource::Table { table, offset, .. } => apart
                            .iter()
                            .position(|&one| one == offset)
                            .map(|place| (table, offsets[place])),
                        _ => None,
                    };
                    match shared {
                        Some((table, offset)) => {
                            let base = this.pointer(Pointed::Table(table));
                            this.load_shared(base, Offset::In(offset), count)
                        }
                        None => this.descriptor(resource, count),
                    }
                })
                .collect();
            body(this, &descriptors);
        });
        self.loaded.truncate(known);
    }

    /// Adds up a 64-bit address, its known part apart.
    fn global(&mut self, address: Value) -> Target {
        let (least, most) = match self.generation() {
            Generation::Gfx9 | Generation::Gfx11 | Generation::Gfx11_5 => (-4096, 4095),
            Generation::Gfx10 | Generation::Gfx10_3 => (-2048, 2047),
            Generation::Gfx12 => (-(1 << 23), (1 << 23) - 1),
        };
        let mut known = 0u64;
        let mut shared: Option<Register> = None;
        let mut words: Vec<Value> = Vec::new();
        let mut wide: Vec<Value> = Vec::new();
        let mut left = alloc::vec![address];
        while let Some(value) = left.pop() {
            if let Some(bits) = self.known[value.index()] {
                known = known.wrapping_add(bits);
                continue;
            }
            let maker = self.makers[value.index()];
            if let Some(maker) = maker
                && maker.alu == Alu::IAdd
                && (!self.is_scalar[value.index()]
                    || maker
                        .arguments
                        .as_slice()
                        .iter()
                        .any(|&part| self.known[part.index()].is_some()))
            {
                left.extend_from_slice(maker.arguments.as_slice());
                continue;
            }
            if self.is_scalar[value.index()] {
                shared = Some(self.add_shared(shared, value));
                continue;
            }
            match maker {
                Some(maker)
                    if maker.alu == Alu::UToU
                        && self.width(maker.arguments.as_slice()[0]) == Width::W32 =>
                {
                    words.push(maker.arguments.as_slice()[0]);
                }
                _ => wide.push(value),
            }
        }
        let signed = known as i64;
        let fits = signed >= i64::from(least) && signed + MOST_AFTER <= i64::from(most);
        let number = if fits { signed as i32 } else { 0 };
        if !fits {
            let halves = [known as u32, (known >> 32) as u32].map(word);
            shared = Some(match shared {
                None => self.join(SCALAR, &halves),
                Some(base) => {
                    let base = [base.part(0, 1).into(), base.part(1, 1).into()];
                    self.wide_scalar_sum(false, base, halves)
                }
            });
        }
        let lane = match (shared, &words[..], &wide[..]) {
            (Some(_), [], []) => self.to_vector(ZERO),
            (Some(_), &[only], []) => self.read_vector(only),
            _ => {
                let mut sum: Option<[Operand; 2]> = shared
                    .take()
                    .map(|base| [0, 1].map(|half| base.part(half, 1).into()));
                let mut parts: Vec<[Operand; 2]> = Vec::new();
                for word in words {
                    parts.push([self.read(word), ZERO]);
                }
                for value in wide {
                    let halves = self.words(value);
                    parts.push([halves[0], halves[1]]);
                }
                for part in parts {
                    sum = Some(match sum {
                        None => part,
                        Some(sum) => {
                            let sum = self.wide_vector_sum(false, sum, part);
                            [0, 1].map(|half| sum.part(half, 1).into())
                        }
                    });
                }
                let sum = sum.unwrap_or([ZERO; 2]);
                match sum {
                    [Operand::Register(low), Operand::Register(high)]
                        if low.file == VECTOR && high == next_of(low) =>
                    {
                        Register { size: 2, ..low }
                    }
                    _ => self.join(VECTOR, &sum),
                }
            }
        };
        Target::Global {
            base: shared,
            lane,
            number,
        }
    }

    fn add_shared(&mut self, sum: Option<Register>, value: Value) -> Register {
        let words = self.words(value);
        match sum {
            None => match self.read_shared(value) {
                Operand::Register(register) => register,
                _ => self.join(SCALAR, &words),
            },
            Some(sum) => {
                let sum = [sum.part(0, 1).into(), sum.part(1, 1).into()];
                self.wide_scalar_sum(false, sum, [words[0], words[1]])
            }
        }
    }

    /// The scalar address a space with 32-bit addresses starts at.
    fn start_of(&mut self, space: &Space) -> Option<Register> {
        match space {
            Space::Table(table) => Some(self.pointer(Pointed::Table(*table))),
            Space::PushConstant => Some(self.pointer(Pointed::PushConstants)),
            Space::Constants => Some(self.pointer(Pointed::Constants)),
            _ => None,
        }
    }

    /// Runs `body` with where an access to `space` goes.
    fn with_target(&mut self, space: &Space, address: Value, body: impl FnOnce(&mut Self, Target)) {
        const LAST_BUFFER_NUMBER: u64 = (1 << 12) - 1 - MOST_AFTER as u64;
        const LAST_SHARED_NUMBER: u64 = (1 << 16) - 1 - MOST_AFTER as u64;
        let known = self.known[address.index()];
        let target = match space {
            Space::Global => self.global(address),
            Space::Buffer(resource) => {
                let (lane, number) = match known {
                    Some(number) if number <= LAST_BUFFER_NUMBER => (None, number as i32),
                    _ => (Some(self.read_vector(address)), 0),
                };
                self.with_descriptors(&[(resource, BUFFER_WORDS)], |this, descriptors| {
                    let descriptor = descriptors[0];
                    body(
                        this,
                        Target::Buffer {
                            descriptor,
                            lane,
                            number,
                        },
                    );
                });
                return;
            }
            Space::Shared => match known {
                Some(number) if number <= LAST_SHARED_NUMBER => Target::Shared {
                    lane: self.to_vector(ZERO),
                    number: number as i32,
                },
                _ => Target::Shared {
                    lane: self.read_vector(address),
                    number: 0,
                },
            },
            Space::Scratch => match known {
                Some(number) => {
                    let number = number as i32;
                    let is_near = reaches_scratch(
                        self.generation(),
                        number.saturating_add(MOST_AFTER as i32),
                    );
                    let base = match is_near {
                        true => None,
                        false => Some(self.scalar(
                            Opcode::SMovB32,
                            1,
                            &[Operand::Literal(number as u32)],
                        )),
                    };
                    Target::Scratch {
                        lane: None,
                        base,
                        number: if is_near { number } else { 0 },
                    }
                }
                None => Target::Scratch {
                    lane: Some(self.read_vector(address)),
                    base: None,
                    number: 0,
                },
            },
            _ => match self.start_of(space) {
                Some(base) => Target::Global {
                    base: Some(base),
                    lane: self.read_vector(address),
                    number: 0,
                },
                None => {
                    self.unsupported("memory of a stage written out before");
                    return;
                }
            },
        };
        body(self, target);
    }

    /// The instruction for an access `after` bytes past `target`, but for its result.
    fn access(
        &self,
        target: &Target,
        opcode: Opcode,
        after: i32,
        data: &[Operand],
        reach: Reach,
    ) -> AmdInstruction {
        let first = data.first().copied().unwrap_or(Operand::None);
        let or_none = |register: Option<Register>| register.map_or(Operand::None, Operand::from);
        let (operands, details) = match *target {
            Target::Global { base, lane, number } => (
                alloc::vec![lane.into(), or_none(base), first],
                Details::number(number + after),
            ),
            Target::Scratch { lane, base, number } => (
                alloc::vec![or_none(lane), or_none(base), first],
                Details::number(number + after),
            ),
            Target::Buffer {
                descriptor,
                lane,
                number,
            } => (
                alloc::vec![descriptor.into(), or_none(lane), Operand::None, first],
                Details {
                    has_offset: lane.is_some(),
                    ..Details::number(number + after)
                },
            ),
            Target::Shared { lane, number } => {
                let mut operands = alloc::vec![Operand::from(lane)];
                operands.extend_from_slice(data);
                (operands, Details::number(number + after))
            }
        };
        AmdInstruction {
            details: Details { reach, ..details },
            ..AmdInstruction::new(opcode, None, &operands)
        }
    }

    /// The words from `target` on, in as few instructions as their alignment allows.
    fn load_words(
        &mut self,
        target: &Target,
        count: u8,
        alignment: u32,
        reach: Reach,
    ) -> Vec<Operand> {
        let mut words = Vec::with_capacity(usize::from(count));
        let mut at = 0u8;
        while at < count {
            let after = i32::from(at) * 4;
            let run = run_of(target, count - at, alignment, after);
            let to = self.vector_register(run.count);
            let opcode = match run.is_paired {
                true => Opcode::DsRead2B32,
                false => load_opcode(target, run.count * 4),
            };
            let mut load = self.access(target, opcode, after, &[], reach);
            if run.is_paired {
                load.details.number = paired(load.details.number);
            }
            load.result = Some(to);
            self.push(load);
            words.extend((0..run.count).map(|unit| Operand::from(to.part(unit, 1))));
            at += run.count;
        }
        words
    }

    fn store_words(&mut self, target: &Target, words: &[Operand], alignment: u32, reach: Reach) {
        let count = words.len() as u8;
        let mut at = 0u8;
        while at < count {
            let after = i32::from(at) * 4;
            let run = run_of(target, count - at, alignment, after);
            let part = &words[usize::from(at)..usize::from(at + run.count)];
            let mut store = if run.is_paired {
                let data: Vec<Operand> = part
                    .iter()
                    .map(|&word| self.to_vector(word).into())
                    .collect();
                let mut store = self.access(target, Opcode::DsWrite2B32, after, &data, reach);
                store.details.number = paired(store.details.number);
                store
            } else {
                let data = match part {
                    &[only] => self.to_vector(only),
                    _ => self.join(VECTOR, part),
                };
                let opcode = store_opcode(target, run.count * 4);
                self.access(target, opcode, after, &[data.into()], reach)
            };
            store.result = None;
            self.push(store);
            at += run.count;
        }
    }

    /// Hands out the words read to the values they are.
    pub(super) fn keep_words(&mut self, results: Results, words: &[Operand]) {
        let mut at = 0;
        for value in results.iter() {
            let size = units(self.width(value));
            let mine = &words[at..at + usize::from(size)];
            at += usize::from(size);
            let register = match *mine {
                [Operand::Register(low), Operand::Register(high)]
                    if high == next_of(low) && (low.file == VECTOR || is_even(low)) =>
                {
                    Register { size: 2, ..low }
                }
                [Operand::Register(only)] => only,
                _ => {
                    let is_scalar = mine.iter().all(|word| word.is_in(SCALAR));
                    self.join(if is_scalar { SCALAR } else { VECTOR }, mine)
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
        let Some(first) = results.iter().next() else {
            return;
        };
        let width = self.width(first);
        let count: u8 = results.iter().map(|value| units(self.width(value))).sum();
        if self.is_scalar[first.index()] && is_fixed(space, access.constant && !access.volatile) {
            self.read_fixed(results, space, address, count);
            return;
        }
        let reach = reach_of(access);
        self.with_target(space, address, |this, target| {
            if matches!(width, Width::W32 | Width::W64) {
                let words = this.load_words(&target, count, alignment, reach);
                this.keep_words(results, &words);
                return;
            }
            let bytes = width.bytes() as u8;
            for (place, value) in (0..).zip(results.iter()) {
                let opcode = load_opcode(&target, bytes);
                let after = place * i32::from(bytes);
                let to = this.vector_register(1);
                let mut load = this.access(&target, opcode, after, &[], reach);
                load.result = Some(to);
                this.push(load);
                this.keep(value, to);
            }
        });
    }

    /// Reads memory that doesn't change once for all lanes.
    fn read_fixed(&mut self, results: Results, space: &Space, address: Value, count: u8) {
        let runs = |mut left: u8| {
            let mut runs = Vec::new();
            while left > 0 {
                let run = match left {
                    8.. => 8,
                    4..=7 => 4,
                    2..=3 => 2,
                    _ => 1,
                };
                runs.push(run);
                left -= run;
            }
            runs
        };
        let mut words = Vec::with_capacity(usize::from(count));
        let mut at = 0u32;
        let buffer = match space {
            Space::Buffer(resource) => Some(self.descriptor(resource, BUFFER_WORDS)),
            _ => None,
        };
        let (base, start) = match (space, buffer) {
            (Space::Global, _) => self.fixed_place(address),
            (_, Some(descriptor)) => (descriptor, None),
            _ => match self.start_of(space) {
                Some(base) => (base, None),
                None => return,
            },
        };
        for run in runs(count) {
            let offset = match start {
                Some(number) => Offset::Known(number + at),
                None => self.shared_offset(address, at),
            };
            let register = match buffer {
                None => self.load_shared(base, offset, run),
                Some(descriptor) => {
                    let opcode = match run {
                        1 => Opcode::SBufferLoadDword,
                        2 => Opcode::SBufferLoadDwordx2,
                        4 => Opcode::SBufferLoadDwordx4,
                        _ => Opcode::SBufferLoadDwordx8,
                    };
                    self.load_by_scalar(opcode, descriptor, offset, run)
                }
            };
            words.extend((0..run).map(|unit| Operand::from(register.part(unit, 1))));
            at += u32::from(run) * 4;
        }
        self.keep_words(results, &words);
    }

    /// A 64-bit address all lanes share, its known part apart where it is small.
    fn fixed_place(&mut self, address: Value) -> (Register, Option<u32>) {
        const LAST_NUMBER: u64 = (1 << 20) - 1 - MOST_AFTER as u64;
        let whole = match self.makers[address.index()] {
            Some(maker) if maker.alu == Alu::IAdd => {
                let &[first, second] = maker.arguments.as_slice() else {
                    return (self.add_shared(None, address), Some(0));
                };
                let split =
                    [(first, second), (second, first)]
                        .into_iter()
                        .find_map(|(base, number)| {
                            let number = self.known[number.index()]?;
                            (number <= LAST_NUMBER).then_some((base, number as u32))
                        });
                split.unwrap_or((address, 0))
            }
            _ => (address, 0),
        };
        (self.add_shared(None, whole.0), Some(whole.1))
    }

    pub(super) fn write_memory(
        &mut self,
        space: &Space,
        address: Value,
        values: &[Value],
        alignment: u32,
        access: Access,
    ) {
        let Some(&first) = values.first() else {
            return;
        };
        let width = self.width(first);
        let words: Vec<Operand> = values.iter().flat_map(|&value| self.words(value)).collect();
        let reach = reach_of(access);
        self.with_target(space, address, |this, target| {
            if matches!(width, Width::W32 | Width::W64) {
                this.store_words(&target, &words, alignment, reach);
                return;
            }
            let bytes = width.bytes() as u8;
            for (place, &word) in (0..).zip(&words) {
                let data = this.to_vector(word);
                let opcode = store_opcode(&target, bytes);
                let after = place * i32::from(bytes);
                let store = this.access(&target, opcode, after, &[data.into()], reach);
                this.push(store);
            }
        });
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
        let width = self.width(value);
        let is_wide = width == Width::W64;
        let size = units(width);
        let given = self.words(value);
        let compared = compare.map(|compare| self.words(compare));
        let is_wanted = result.is_some_and(|result| self.uses[result.index()] > 0);
        self.with_target(space, address, |this, target| {
            let alignment = u32::from(size) * 4;
            match operation {
                AtomicOperation::Load => {
                    let words = this.load_words(&target, size, alignment, Reach::Device);
                    if let Some(result) = result {
                        this.keep_atomic(result, &words);
                    }
                    return;
                }
                AtomicOperation::Store => {
                    this.store_words(&target, &given, alignment, Reach::Device);
                    return;
                }
                _ => {}
            }
            let Some(opcodes) = atomic_opcodes(operation) else {
                return;
            };
            let place = match target {
                Target::Shared { .. } => 0,
                Target::Buffer { .. } => 1,
                Target::Global { .. } => 2,
                Target::Scratch { .. } => {
                    this.unsupported("atomic operations on scratch memory");
                    return;
                }
            };
            let opcode = opcodes[place][usize::from(is_wide)];
            let is_shared = place == 0;
            let data: Vec<Operand> = match (&compared, is_shared) {
                (Some(compared), true) => {
                    let old = this.join(VECTOR, compared);
                    let new = this.join(VECTOR, &given);
                    match this.is_before(Generation::Gfx11) {
                        true => alloc::vec![old.into(), new.into()],
                        false => alloc::vec![new.into(), old.into()],
                    }
                }
                (Some(compared), false) => {
                    let both: Vec<Operand> = given.iter().chain(compared).copied().collect();
                    alloc::vec![this.join(VECTOR, &both).into()]
                }
                (None, _) => alloc::vec![this.join(VECTOR, &given).into()],
            };
            let mut atomic = this.access(&target, opcode, 0, &data, Reach::Near);
            if is_wanted || is_shared {
                let to = match (place, data[0]) {
                    (1, Operand::Register(both)) => both.part(0, size),
                    _ => this.vector_register(size),
                };
                atomic.result = Some(to);
                atomic.details.gives_old = !is_shared;
                this.push(atomic);
                if let Some(result) = result {
                    let words: Vec<Operand> =
                        (0..size).map(|unit| to.part(unit, 1).into()).collect();
                    this.keep_atomic(result, &words);
                }
            } else {
                this.push(atomic);
            }
        });
    }

    fn keep_atomic(&mut self, result: Value, words: &[Operand]) {
        let results = Results {
            first: result,
            count: 1,
        };
        self.keep_words(results, words);
    }

    pub(super) fn buffer_size(&mut self, result: Value, resource: &Resource) {
        self.with_descriptors(&[(resource, BUFFER_WORDS)], |this, descriptors| {
            this.keep(result, descriptors[0].part(BUFFER_SIZE_WORD, 1));
        });
    }

    /// The components of a vertex's attribute at `index`.
    pub(super) fn fetch(&mut self, results: Results, attribute: u32, index: Value) {
        const DESCRIPTOR_BYTES: u32 = 16;
        let table = self.pointer(Pointed::Attributes);
        let place = Offset::Known(attribute * DESCRIPTOR_BYTES);
        let descriptor = self.load_shared(table, place, BUFFER_WORDS);
        let lane = self.read_vector(index);
        let count = results.count as u8;
        let to = self.vector_register(count);
        let opcode = super::images::typed_load(count);
        self.push(AmdInstruction {
            details: Details {
                has_index: true,
                ..Details::NONE
            },
            ..AmdInstruction::new(
                opcode,
                Some(to),
                &[descriptor.into(), lane.into(), Operand::None],
            )
        });
        let words: Vec<Operand> = (0..count).map(|unit| to.part(unit, 1).into()).collect();
        self.keep_words(results, &words);
    }

    /// Fills a pointer's registers: the driver's low half with the one high half all share.
    pub(super) fn point(&mut self, data: Pointed, low: Operand) {
        let high = word(self.options.address_high);
        let pointer = self.join(SCALAR, &[low, high]);
        self.pointers.push((data, pointer));
    }

    /// Finds the shader's own constants, which come after its code.
    pub(super) fn point_to_constants(&mut self) {
        let here = self.scalar_register(2);
        self.push(AmdInstruction::new(Opcode::SGetpcB64, Some(here), &[]));
        let low = self.scalar_register(1);
        let mut add = AmdInstruction::new(
            Opcode::SAddU32,
            Some(low),
            &[here.part(0, 1).into(), Operand::Literal(0)],
        );
        add.details.to_constants = true;
        self.push(add);
        let high = [here.part(1, 1).into(), ZERO];
        let high = self.scalar(Opcode::SAddcU32, 1, &high);
        let pointer = self.join(SCALAR, &[low.into(), high.into()]);
        self.pointers.push((Pointed::Constants, pointer));
    }

    /// The ticks since the GPU started.
    pub(super) fn clock(&mut self, results: Results) {
        const REAL_TIME: u16 = 0x83;
        let ticks = self.scalar_register(2);
        let read = match self.is_before(Generation::Gfx11) {
            true => AmdInstruction::new(Opcode::SMemtime, Some(ticks), &[]),
            false => AmdInstruction::new(
                Opcode::SSendmsgRtnB64,
                Some(ticks),
                &[Operand::Code(REAL_TIME)],
            ),
        };
        self.push(read);
        let words = [ticks.part(0, 1).into(), ticks.part(1, 1).into()];
        self.keep_words(results, &words);
    }

    /// Has what the caches hold of the device's memory read anew.
    pub(super) fn forget_caches(&mut self) {
        let generation = self.generation();
        let opcodes = [
            Opcode::BufferGl0Inv,
            Opcode::BufferGl1Inv,
            Opcode::GlobalInv,
        ];
        for opcode in opcodes {
            if opcode.number(generation).is_none() {
                continue;
            }
            let operands: &[Operand] = match opcode {
                Opcode::GlobalInv => &[Operand::None, Operand::Register(NULL)],
                _ => &[],
            };
            self.push(AmdInstruction {
                details: Details {
                    reach: Reach::Device,
                    ..Details::NONE
                },
                ..AmdInstruction::new(opcode, None, operands)
            });
        }
    }
}

/// An offset all lanes share.
#[derive(Debug, Clone, Copy)]
enum Offset {
    Known(u32),
    In(Register),
}

/// Words one instruction moves.
struct Run {
    count: u8,
    /// Whether they are two of shared memory's words that needn't be aligned as one.
    is_paired: bool,
}

fn run_of(target: &Target, left: u8, alignment: u32, after: i32) -> Run {
    const LAST_PAIR: i32 = 254 * 4;
    let Target::Shared { number, .. } = *target else {
        return Run {
            count: left.min(4),
            is_paired: false,
        };
    };
    let place = number + after;
    let is_aligned = |bytes: i32| alignment >= bytes as u32 && place % bytes == 0;
    if left >= 4 && is_aligned(16) {
        return Run {
            count: 4,
            is_paired: false,
        };
    }
    if left >= 2 && is_aligned(8) {
        return Run {
            count: 2,
            is_paired: false,
        };
    }
    let is_paired = left >= 2 && place % 4 == 0 && place <= LAST_PAIR;
    Run {
        count: if is_paired { 2 } else { 1 },
        is_paired,
    }
}

/// The offsets of two words next to each other, from the first one's in bytes.
const fn paired(number: i32) -> i32 {
    let first = number / 4;
    first | (first + 1) << 8
}

/// The unit after `register`.
fn next_of(register: Register) -> Register {
    use crate::machine::Place;
    let place = match register.place {
        Place::Virtual { number, part } => Place::Virtual {
            number,
            part: part + 1,
        },
        Place::Fixed(at) => Place::Fixed(at + 1),
    };
    Register { place, ..register }
}

/// Whether a register of two units can start here in the scalar file.
fn is_even(register: Register) -> bool {
    match register.place {
        crate::machine::Place::Virtual { part, .. } => part % 2 == 0,
        crate::machine::Place::Fixed(at) => at % 2 == 0,
    }
}
