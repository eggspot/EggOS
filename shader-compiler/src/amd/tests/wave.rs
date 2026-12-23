//! Runs the instructions chosen for a compute shader as one wave of the GPU would, and fails
//! where the hardware would have been read too early.

use super::super::Generation;
use super::super::instruction::{Across, AmdInstruction, Operand, Reach, SCC, VCC};
use super::super::opcodes::{Format, Opcode};
use crate::machine::{Program, Register, Step};
use std::collections::BTreeSet;

/// Where the named registers are kept among the scalar ones.
const FLAGS_AT: usize = 240;
const MOST_STEPS: u32 = 4_000_000;
const LANES: usize = 64;

/// What a wait counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owed {
    Loads,
    Scalars,
    Shared,
}

pub(super) struct Wave<'a> {
    generation: Generation,
    lanes: usize,
    scalars: Vec<u32>,
    vectors: Vec<[u32; LANES]>,
    condition: bool,
    /// The memory of the 4 GiB whose addresses have the high half `memory_high`.
    pub memory: &'a mut Vec<u8>,
    pub memory_high: u32,
    pub constants_at: u32,
    shared: Vec<u8>,
    scratch: Vec<Vec<u8>>,
    owed: Vec<(Owed, Vec<(u8, u16)>)>,
}

fn unsigned(from: &[u8]) -> u64 {
    from.iter()
        .rev()
        .fold(0, |bits, &byte| bits << 8 | u64::from(byte))
}

fn float(bits: u32) -> f32 {
    f32::from_bits(bits)
}

fn fused(a: f32, b: f32, c: f32) -> f32 {
    a.mul_add(b, c)
}

fn leading_zeros(bits: u32) -> u32 {
    match bits {
        0 => u32::MAX,
        _ => bits.leading_zeros(),
    }
}

fn trailing_zeros(bits: u64) -> u32 {
    match bits {
        0 => u32::MAX,
        _ => bits.trailing_zeros(),
    }
}

fn sign_run(bits: u32) -> u32 {
    let signed = bits as i32;
    leading_zeros(if signed < 0 { !bits } else { bits })
}

fn field(bits: u32, at: u32, count: u32) -> u32 {
    let mask = (1u64 << count.min(32)) - 1;
    (bits >> (at & 31)) & mask as u32
}

fn signed_field(bits: u32, at: u32, count: u32) -> u32 {
    let unused = 32 - count.min(32);
    match count {
        0 => 0,
        _ => ((field(bits, at, count) << unused) as i32 >> unused) as u32,
    }
}

impl<'a> Wave<'a> {
    pub(super) fn new(
        generation: Generation,
        memory: &'a mut Vec<u8>,
        scratch_bytes: u32,
        shared_bytes: u32,
    ) -> Self {
        let lanes = generation.lanes() as usize;
        let mut wave = Self {
            generation,
            lanes,
            scalars: vec![0xDEAD_0000; 256],
            vectors: vec![[0xDEAD_BEEF; LANES]; 256],
            condition: false,
            memory,
            memory_high: 0,
            constants_at: 0,
            shared: vec![0; shared_bytes as usize],
            scratch: vec![vec![0xCD; scratch_bytes as usize]; lanes],
            owed: Vec::new(),
        };
        wave.set_lanes_running(u64::MAX >> (64 - lanes));
        wave
    }

    pub(super) fn set_scalar(&mut self, at: u16, bits: u32) {
        self.scalars[usize::from(at)] = bits;
    }

    pub(super) fn set_vector(&mut self, at: u16, lane: usize, bits: u32) {
        self.vectors[usize::from(at)][lane] = bits;
    }

    const fn flag_place(at: u16) -> usize {
        FLAGS_AT + at as usize
    }

    fn running(&self) -> u64 {
        let low = u64::from(self.scalars[Self::flag_place(2)]);
        match self.lanes {
            64 => low | u64::from(self.scalars[Self::flag_place(3)]) << 32,
            _ => low,
        }
    }

    fn set_lanes_running(&mut self, mask: u64) {
        self.scalars[Self::flag_place(2)] = mask as u32;
        self.scalars[Self::flag_place(3)] = (mask >> 32) as u32;
    }

    fn unit(&self, register: Register, part: u8, lane: usize) -> u32 {
        let at = register.at() + u16::from(part);
        assert!(part < register.size, "past the end of {register:?}");
        self.assert_settled(register.file, at);
        match register.file {
            0 => self.scalars[usize::from(at)],
            1 => self.vectors[usize::from(at)][lane],
            _ if register == SCC => u32::from(self.condition),
            _ if at == 6 => 0,
            _ => self.scalars[Self::flag_place(at)],
        }
    }

    fn assert_settled(&self, file: u8, at: u16) {
        let early = self
            .owed
            .iter()
            .find(|(_, units)| units.contains(&(file, at)));
        assert_eq!(early, None, "register {at} of file {file} used too early");
    }

    fn set_unit(&mut self, register: Register, part: u8, lane: usize, bits: u32) {
        let at = register.at() + u16::from(part);
        assert!(part < register.size, "past the end of {register:?}");
        self.assert_settled(register.file, at);
        match register.file {
            0 => self.scalars[usize::from(at)] = bits,
            1 => self.vectors[usize::from(at)][lane] = bits,
            _ if register == SCC => self.condition = bits != 0,
            _ if at == 6 => {}
            _ => self.scalars[Self::flag_place(at)] = bits,
        }
    }

    fn word(&self, operand: Operand, part: u8, lane: usize) -> u32 {
        const FLOATS: [f32; 8] = [0.5, -0.5, 1.0, -1.0, 2.0, -2.0, 4.0, -4.0];
        match operand {
            Operand::None => 0,
            Operand::Register(register) => self.unit(register, part, lane),
            Operand::Code(code @ 128..=192) if part == 0 => u32::from(code) - 128,
            Operand::Code(128..=192) => 0,
            Operand::Code(code @ 193..=208) if part == 0 => (192 - i32::from(code)) as u32,
            Operand::Code(193..=208) => u32::MAX,
            Operand::Code(code @ 240..=247) => FLOATS[usize::from(code) - 240].to_bits(),
            Operand::Code(248) => 0x3E22_F983,
            Operand::Code(code) => panic!("no number has the code {code}"),
            Operand::Literal(bits) if part == 0 => bits,
            Operand::Literal(_) => 0,
        }
    }

    fn wide(&self, operand: Operand, lane: usize) -> u64 {
        u64::from(self.word(operand, 0, lane)) | u64::from(self.word(operand, 1, lane)) << 32
    }

    /// An operand of 64-bit float arithmetic.
    fn double(&self, own: &AmdInstruction, place: usize, lane: usize) -> f64 {
        let operand = own.operands[place];
        let value = match operand {
            Operand::Code(240..=248) => f64::from(float(self.word(operand, 0, lane))),
            Operand::Code(_) => f64::from(self.word(operand, 0, lane) as i32),
            Operand::Literal(high) => f64::from_bits(u64::from(high) << 32),
            _ => f64::from_bits(self.wide(operand, lane)),
        };
        let value = match own.details.absolute >> place & 1 {
            0 => value,
            _ => value.abs(),
        };
        match own.details.negated >> place & 1 {
            0 => value,
            _ => -value,
        }
    }

    fn single(&self, own: &AmdInstruction, place: usize, lane: usize) -> f32 {
        let mut bits = self.word(own.operands[place], 0, lane);
        if own.details.absolute >> place & 1 != 0 {
            bits &= 0x7FFF_FFFF;
        }
        if own.details.negated >> place & 1 != 0 {
            bits ^= 0x8000_0000;
        }
        float(bits)
    }

    fn mask_of(&self, operand: Operand) -> u64 {
        match self.lanes {
            64 => self.wide(operand, 0),
            _ => u64::from(self.word(operand, 0, 0)),
        }
    }

    fn set_wide(&mut self, register: Register, bits: u64) {
        for part in 0..register.size {
            self.set_unit(register, part, 0, (bits >> (32 * u32::from(part))) as u32);
        }
    }

    /// Runs `program` to its end.
    pub(super) fn run(&mut self, program: &Program<AmdInstruction>) {
        let mut block = 0;
        let mut steps = 0;
        'blocks: loop {
            for step in &program.blocks[block].steps {
                let Step::Own(own) = step else {
                    panic!("a move was left in the program");
                };
                steps += 1;
                assert!(steps < MOST_STEPS, "the wave never ends");
                if own.opcode == Opcode::SEndpgm {
                    return;
                }
                if let Some(target) = own.details.target {
                    if self.jumps(own.opcode) {
                        block = target as usize;
                        continue 'blocks;
                    }
                    continue;
                }
                self.one(own);
            }
            block += 1;
        }
    }

    fn jumps(&self, opcode: Opcode) -> bool {
        match opcode {
            Opcode::SBranch => true,
            Opcode::SCbranchScc0 => !self.condition,
            Opcode::SCbranchScc1 => self.condition,
            Opcode::SCbranchExecz => self.running() == 0,
            Opcode::SCbranchExecnz => self.running() != 0,
            Opcode::SCbranchVccz => self.mask_of(VCC.into()) == 0,
            Opcode::SCbranchVccnz => self.mask_of(VCC.into()) != 0,
            _ => panic!("{opcode:?} is no jump"),
        }
    }

    fn one(&mut self, own: &AmdInstruction) {
        match own.opcode.format() {
            Format::Sop1 | Format::Sop2 | Format::Sopk | Format::Sopc => self.scalar(own),
            Format::Sopp | Format::Pseudo => self.wait(own),
            Format::Smem => self.load_scalars(own),
            Format::Global | Format::Scratch | Format::Ds => self.reach(own),
            Format::Mubuf if own.result.is_none() && own.operands.is_empty() => {}
            _ => self.vector(own),
        }
    }

    fn settle(&mut self, kind: Owed, left: usize) {
        let owed = self.owed.iter().filter(|(one, _)| *one == kind).count();
        let mut done = owed.saturating_sub(left);
        if kind == Owed::Scalars && left > 0 {
            return;
        }
        self.owed.retain(|(one, _)| {
            let is_done = *one == kind && done > 0;
            done -= usize::from(is_done);
            !is_done
        });
    }

    fn wait(&mut self, own: &AmdInstruction) {
        let number = own.details.number as usize;
        match own.opcode {
            Opcode::SWaitcnt => {
                let (loads, shared) = match self.generation {
                    Generation::Gfx11 | Generation::Gfx11_5 => {
                        (number >> 10 & 63, number >> 4 & 63)
                    }
                    Generation::Gfx9 => (number & 15 | (number >> 14 & 3) << 4, number >> 8 & 15),
                    _ => (number & 15 | (number >> 14 & 3) << 4, number >> 8 & 63),
                };
                self.settle_by_count(loads);
                self.settle(Owed::Shared, shared);
            }
            Opcode::SWaitLoadcnt => self.settle(Owed::Loads, number),
            Opcode::SWaitKmcnt => self.settle(Owed::Scalars, number),
            Opcode::SWaitDscnt => self.settle(Owed::Shared, number),
            Opcode::PWaitMemory => panic!("a wait was left to be written out"),
            _ => {}
        }
    }

    /// Before generation 12 one counter has the loads of both kinds, and only reaching zero
    /// says anything once scalar loads, which come back in any order, are among them.
    fn settle_by_count(&mut self, left: usize) {
        let has_scalars = self.owed.iter().any(|(one, _)| *one == Owed::Scalars);
        if left == 0 {
            self.settle(Owed::Loads, 0);
            self.settle(Owed::Scalars, 0);
        } else if !has_scalars {
            self.settle(Owed::Loads, left);
        }
    }

    fn owe(&mut self, kind: Owed, register: Register) {
        let units = (0..u16::from(register.size))
            .map(|part| (register.file, register.at() + part))
            .collect();
        self.owed.push((kind, units));
    }

    fn place(&self, address: u64, bytes: usize) -> usize {
        assert_eq!(
            (address >> 32) as u32,
            self.memory_high,
            "{address:#x} is no memory"
        );
        let at = address as u32 as usize;
        assert!(
            at + bytes <= self.memory.len(),
            "{address:#x} is past the end"
        );
        at
    }

    fn load_scalars(&mut self, own: &AmdInstruction) {
        let count = match own.opcode {
            Opcode::SLoadDword => 1,
            Opcode::SLoadDwordx2 => 2,
            Opcode::SLoadDwordx4 => 4,
            Opcode::SLoadDwordx8 => 8,
            Opcode::SLoadDwordx16 => 16,
            other => panic!("{other:?} is not run here"),
        };
        let to = own.result.expect("a load has a result");
        assert_eq!(to.size, count);
        let further = own
            .operands
            .get(1)
            .map_or(0, |&operand| self.word(operand, 0, 0));
        let address = self
            .wide(own.operands[0], 0)
            .wrapping_add(u64::from(further))
            .wrapping_add(own.details.number as i64 as u64)
            & !3;
        for part in 0..count {
            let at = self.place(address + 4 * u64::from(part), 4);
            let bits = unsigned(&self.memory[at..at + 4]) as u32;
            self.set_unit(to, part, 0, bits);
        }
        self.owe(Owed::Scalars, to);
    }

    /// How many bytes an access has, and how many places they are in.
    fn extent(opcode: Opcode) -> (usize, usize) {
        use Opcode as O;
        match opcode {
            O::GlobalLoadUbyte | O::ScratchLoadUbyte | O::DsReadU8 => (1, 1),
            O::GlobalStoreByte | O::ScratchStoreByte | O::DsWriteB8 => (1, 1),
            O::GlobalLoadUshort | O::ScratchLoadUshort | O::DsReadU16 => (2, 1),
            O::GlobalStoreShort | O::ScratchStoreShort | O::DsWriteB16 => (2, 1),
            O::GlobalLoadDword | O::ScratchLoadDword | O::DsReadB32 => (4, 1),
            O::GlobalStoreDword | O::ScratchStoreDword | O::DsWriteB32 => (4, 1),
            O::GlobalLoadDwordx2 | O::ScratchLoadDwordx2 | O::DsReadB64 => (8, 1),
            O::GlobalStoreDwordx2 | O::ScratchStoreDwordx2 | O::DsWriteB64 => (8, 1),
            O::GlobalLoadDwordx3 | O::ScratchLoadDwordx3 => (12, 1),
            O::GlobalStoreDwordx3 | O::ScratchStoreDwordx3 => (12, 1),
            O::GlobalLoadDwordx4 | O::ScratchLoadDwordx4 | O::DsReadB128 => (16, 1),
            O::GlobalStoreDwordx4 | O::ScratchStoreDwordx4 | O::DsWriteB128 => (16, 1),
            O::DsRead2B32 | O::DsWrite2B32 => (4, 2),
            O::GlobalAtomicAdd | O::DsAddRtnU32 => (4, 1),
            O::GlobalAtomicUmax | O::DsMaxRtnU32 => (4, 1),
            other => panic!("{other:?} is not run here"),
        }
    }

    fn reach(&mut self, own: &AmdInstruction) {
        let is_wait = matches!(own.opcode, Opcode::GlobalInv | Opcode::GlobalWb);
        if is_wait {
            return;
        }
        let (bytes, places) = Self::extent(own.opcode);
        let format = own.opcode.format();
        let running = self.running();
        let first_data = match format {
            Format::Ds => 1,
            _ => 2,
        };
        for lane in (0..self.lanes).filter(|lane| running >> lane & 1 != 0) {
            for number in 0..places {
                let offset = match places {
                    1 => i64::from(own.details.number),
                    _ => i64::from(own.details.number >> (8 * number) & 0xFF) * 4,
                };
                let at = match format {
                    Format::Global => {
                        let base = own.operands[1];
                        let address = match base {
                            Operand::None => self.wide(own.operands[0], lane),
                            _ => self.wide(base, 0).wrapping_add(u64::from(self.word(
                                own.operands[0],
                                0,
                                lane,
                            ))),
                        };
                        self.place(address.wrapping_add_signed(offset), bytes)
                    }
                    Format::Scratch => {
                        let lane_part = self.word(own.operands[0], 0, lane);
                        let shared_part = self.word(own.operands[1], 0, 0);
                        (i64::from(lane_part) + i64::from(shared_part) + offset) as usize
                    }
                    _ => (i64::from(self.word(own.operands[0], 0, lane)) + offset) as usize,
                };
                let data = own.operands.get(first_data + number).copied();
                self.reach_at(own, lane, at, bytes, data, number as u8);
            }
        }
        if let Some(result) = own.result {
            let kind = match format {
                Format::Ds => Owed::Shared,
                _ => Owed::Loads,
            };
            self.owe(kind, result);
        }
    }

    fn reach_at(
        &mut self,
        own: &AmdInstruction,
        lane: usize,
        at: usize,
        bytes: usize,
        data: Option<Operand>,
        first: u8,
    ) {
        let words: Vec<u32> = match data {
            Some(operand) if operand != Operand::None => (0..bytes.div_ceil(4) as u8)
                .map(|part| self.word(operand, part, lane))
                .collect(),
            _ => Vec::new(),
        };
        let is_atomic = own.is_atomic();
        let memory = match own.opcode.format() {
            Format::Ds => &mut self.shared,
            Format::Scratch => &mut self.scratch[lane],
            _ => &mut *self.memory,
        };
        let place = &mut memory[at..at + bytes];
        let before: Vec<u32> = place.chunks(4).map(|word| unsigned(word) as u32).collect();
        let written = match own.opcode {
            Opcode::GlobalAtomicAdd | Opcode::DsAddRtnU32 => {
                vec![before[0].wrapping_add(words[0])]
            }
            Opcode::GlobalAtomicUmax | Opcode::DsMaxRtnU32 => vec![before[0].max(words[0])],
            _ => words,
        };
        if own.is_store() || is_atomic {
            for (to, word) in place.chunks_mut(4).zip(&written) {
                let from = word.to_le_bytes();
                to.copy_from_slice(&from[..to.len()]);
            }
        }
        if let Some(result) = own.result {
            for (part, bits) in (first..).zip(before) {
                self.set_unit(result, part, lane, bits);
            }
        }
        assert!(own.details.reach <= Reach::Device);
    }

    fn scalar(&mut self, own: &AmdInstruction) {
        use Opcode as O;
        let given = |place: usize| own.operands.get(place).copied().unwrap_or(Operand::None);
        let (a, b) = (self.word(given(0), 0, 0), self.word(given(1), 0, 0));
        let is_long = |place: usize| match given(place) {
            Operand::Register(register) => register.size > 1,
            _ => true,
        };
        let wide_a = match is_long(0) {
            true => self.wide(given(0), 0),
            false => u64::from(a),
        };
        let wide_b = match is_long(1) {
            true => self.wide(given(1), 0),
            false => u64::from(b),
        };
        let carry = u32::from(self.condition);
        let set = |wave: &mut Self, bits: u64, condition: Option<bool>| {
            if let Some(result) = own.result {
                wave.set_wide(result, bits);
            }
            if let Some(condition) = condition {
                wave.condition = condition;
            }
        };
        let nonzero = |bits: u64| (bits, Some(bits != 0));
        let plain = |bits: u32| (u64::from(bits), None);
        let test = |holds: bool| (0, Some(holds));
        let (bits, condition) = match own.opcode {
            O::SMovB32 => plain(a),
            O::SMovB64 => (wide_a, None),
            O::SMovkI32 => plain(own.details.number as u32),
            O::SNotB32 => nonzero(u64::from(!a)),
            O::SNotB64 => nonzero(!wide_a),
            O::SBrevB32 => plain(a.reverse_bits()),
            O::SBcnt1I32B32 => nonzero(u64::from(a.count_ones())),
            O::SBcnt1I32B64 => nonzero(u64::from(wide_a.count_ones())),
            O::SFf1I32B32 => plain(trailing_zeros(u64::from(a))),
            O::SFf1I32B64 => plain(trailing_zeros(wide_a)),
            O::SFlbitI32B32 => plain(leading_zeros(a)),
            O::SFlbitI32 => plain(sign_run(a)),
            O::SSextI32I8 => plain(a as i8 as u32),
            O::SSextI32I16 => plain(a as i16 as u32),
            O::SGetpcB64 => (
                u64::from(self.memory_high) << 32 | u64::from(self.constants_at),
                None,
            ),
            O::SAndSaveexecB32 | O::SAndSaveexecB64 => {
                let old = self.running();
                let new = old & self.mask_of(given(0));
                self.set_lanes_running(new);
                (old, Some(new != 0))
            }
            O::SAbsI32 => nonzero(u64::from((a as i32).unsigned_abs())),
            O::SAddU32 => {
                let sum = u64::from(a) + u64::from(b);
                (sum & 0xFFFF_FFFF, Some(sum >> 32 != 0))
            }
            O::SAddcU32 => {
                let sum = u64::from(a) + u64::from(b) + u64::from(carry);
                (sum & 0xFFFF_FFFF, Some(sum >> 32 != 0))
            }
            O::SSubU32 => (u64::from(a.wrapping_sub(b)), Some(a < b)),
            O::SSubbU32 => (
                u64::from(a.wrapping_sub(b).wrapping_sub(carry)),
                Some(u64::from(a) < u64::from(b) + u64::from(carry)),
            ),
            O::SMinI32 => {
                let is_first = (a as i32) < b as i32;
                (u64::from(if is_first { a } else { b }), Some(is_first))
            }
            O::SMinU32 => (u64::from(a.min(b)), Some(a < b)),
            O::SMaxI32 => {
                let is_first = a as i32 > b as i32;
                (u64::from(if is_first { a } else { b }), Some(is_first))
            }
            O::SMaxU32 => (u64::from(a.max(b)), Some(a > b)),
            O::SCselectB32 => plain(if self.condition { a } else { b }),
            O::SCselectB64 => (if self.condition { wide_a } else { wide_b }, None),
            O::SAndB32 => nonzero(u64::from(a & b)),
            O::SAndB64 => nonzero(wide_a & wide_b),
            O::SOrB32 => nonzero(u64::from(a | b)),
            O::SOrB64 => nonzero(wide_a | wide_b),
            O::SXorB32 => nonzero(u64::from(a ^ b)),
            O::SXorB64 => nonzero(wide_a ^ wide_b),
            O::SAndn2B32 => nonzero(u64::from(a & !b)),
            O::SAndn2B64 => nonzero(wide_a & !wide_b),
            O::SOrn2B32 => nonzero(u64::from(a | !b)),
            O::SOrn2B64 => nonzero(wide_a | !wide_b),
            O::SLshlB32 => nonzero(u64::from(a << (b & 31))),
            O::SLshlB64 => nonzero(wide_a << (b & 63)),
            O::SLshrB32 => nonzero(u64::from(a >> (b & 31))),
            O::SLshrB64 => nonzero(wide_a >> (b & 63)),
            O::SAshrI32 => nonzero(u64::from((a as i32 >> (b & 31)) as u32)),
            O::SAshrI64 => nonzero((wide_a as i64 >> (b & 63)) as u64),
            O::SMulI32 => plain(a.wrapping_mul(b)),
            O::SMulHiU32 => plain((u64::from(a) * u64::from(b) >> 32) as u32),
            O::SMulHiI32 => {
                let product = i64::from(a as i32) * i64::from(b as i32);
                plain((product >> 32) as u32)
            }
            O::SBfeU32 => nonzero(u64::from(field(a, b & 31, b >> 16 & 127))),
            O::SBfeI32 => nonzero(u64::from(signed_field(a, b & 31, b >> 16 & 127))),
            O::SCmpEqI32 | O::SCmpEqU32 => test(a == b),
            O::SCmpLgI32 | O::SCmpLgU32 => test(a != b),
            O::SCmpGtI32 => test(a as i32 > b as i32),
            O::SCmpGeI32 => test(a as i32 >= b as i32),
            O::SCmpLtI32 => test((a as i32) < b as i32),
            O::SCmpLeI32 => test(a as i32 <= b as i32),
            O::SCmpGtU32 => test(a > b),
            O::SCmpGeU32 => test(a >= b),
            O::SCmpLtU32 => test(a < b),
            O::SCmpLeU32 => test(a <= b),
            O::SBitcmp1B32 => test(a >> (b & 31) & 1 != 0),
            O::SCmpEqU64 => test(wide_a == wide_b),
            O::SCmpLgU64 => test(wide_a != wide_b),
            O::SWaitcntVscnt | O::SSetregB32 | O::SBarrierSignal => return,
            other => panic!("{other:?} is not run here"),
        };
        set(self, bits, condition);
    }

    /// The lane `lane` reads from by `across`, or none past the end of its row.
    fn lane_across(across: Across, lane: usize) -> Option<usize> {
        let (row, place) = (lane & !15, lane & 15);
        let from = match across.control {
            quad @ 0..=0xFF => (place & !3) + usize::from(quad >> (2 * (place & 3)) & 3),
            up @ 0x111..=0x11F => place.checked_sub(usize::from(up - 0x110))?,
            0x128 => 15 - place,
            0x129 => place ^ 7,
            other => panic!("no lanes are read by {other:#x}"),
        };
        Some(row + from)
    }

    fn vector(&mut self, own: &AmdInstruction) {
        use Opcode as O;
        let first = own.operands.first().copied().unwrap_or(Operand::None);
        match own.opcode {
            O::VReadfirstlaneB32 | O::VReadlaneB32 => {
                let lane = match own.opcode {
                    O::VReadlaneB32 => self.word(own.operands[1], 0, 0) as usize % self.lanes,
                    _ => self.running().trailing_zeros() as usize % LANES,
                };
                let bits = self.word(first, 0, lane);
                let result = own.result.expect("a lane is read into a register");
                self.set_unit(result, 0, 0, bits);
                return;
            }
            O::VWritelaneB32 => {
                let bits = self.word(first, 0, 0);
                let lane = self.word(own.operands[1], 0, 0) as usize % self.lanes;
                let result = own.result.expect("a lane is written in a register");
                self.set_unit(result, 0, lane, bits);
                return;
            }
            _ => {}
        }
        let before = self.vectors.clone();
        let running = self.running();
        let mut mask = 0u64;
        let mut results: Vec<(usize, u64)> = Vec::new();
        for lane in (0..self.lanes).filter(|lane| running >> lane & 1 != 0) {
            let shifted = match (own.details.across, first) {
                (Some(across), Operand::Register(register)) => {
                    let from =
                        Self::lane_across(across, lane).filter(|from| running >> from & 1 != 0);
                    match from {
                        Some(from) => Some(before[usize::from(register.at())][from]),
                        None if across.gives_zero => Some(0),
                        None => continue,
                    }
                }
                _ => None,
            };
            let (bits, holds) = self.lane_result(own, lane, shifted);
            mask |= u64::from(holds) << lane;
            results.push((lane, bits));
            if own.opcode == O::VSwapB32
                && let (Operand::Register(other), Some(result)) = (first, own.result)
            {
                let mine = self.unit(result, 0, lane);
                self.set_unit(other, 0, lane, mine);
            }
        }
        if let Some(result) = own.result {
            for (lane, bits) in results {
                for part in 0..result.size {
                    let bits = (bits >> (32 * u32::from(part))) as u32;
                    self.set_unit(result, part, lane, bits);
                }
            }
        }
        if let Some(to) = own.mask {
            self.set_wide(to, mask);
        }
    }

    /// What one lane computes: its result, and its bit of a mask.
    fn lane_result(&self, own: &AmdInstruction, lane: usize, shifted: Option<u32>) -> (u64, bool) {
        use Opcode as O;
        let given = |place: usize| own.operands.get(place).copied().unwrap_or(Operand::None);
        let word = |place: usize| match shifted {
            Some(bits) if place == 0 => bits,
            _ => self.word(given(place), 0, lane),
        };
        let single = |place: usize| match shifted {
            Some(bits) if place == 0 => float(bits),
            _ => self.single(own, place, lane),
        };
        let double = |place: usize| self.double(own, place, lane);
        let wide = |place: usize| self.wide(given(place), lane);
        let bit = |place: usize| self.mask_of(given(place)) >> lane & 1 != 0;
        let of_word = |bits: u32| (u64::from(bits), false);
        let of_single = |value: f32| {
            let value = match own.details.is_clamped {
                true => value.max(0.0).min(1.0),
                false => value,
            };
            (u64::from(value.to_bits()), false)
        };
        let of_double = |value: f64| (value.to_bits(), false);
        let of_test = |holds: bool| (0, holds);
        match own.opcode {
            O::VMovB32 | O::VSwapB32 => of_word(word(0)),
            O::VNotB32 => of_word(!word(0)),
            O::VBfrevB32 => of_word(word(0).reverse_bits()),
            O::VFfbhU32 => of_word(leading_zeros(word(0))),
            O::VFfblB32 => of_word(trailing_zeros(u64::from(word(0)))),
            O::VFfbhI32 => of_word(sign_run(word(0))),
            O::VCvtF32I32 => of_single(word(0) as i32 as f32),
            O::VCvtF32U32 => of_single(word(0) as f32),
            O::VCvtU32F32 => of_word(single(0) as u32),
            O::VCvtI32F32 => of_word(single(0) as i32 as u32),
            O::VCvtF64I32 => of_double(f64::from(word(0) as i32)),
            O::VCvtF64U32 => of_double(f64::from(word(0))),
            O::VCvtF64F32 => of_double(f64::from(single(0))),
            O::VCvtF32F64 => of_single(double(0) as f32),
            O::VCvtI32F64 => of_word(double(0) as i32 as u32),
            O::VCvtU32F64 => of_word(double(0) as u32),
            O::VFractF32 => of_single(single(0) - single(0).floor()),
            O::VTruncF32 => of_single(single(0).trunc()),
            O::VCeilF32 => of_single(single(0).ceil()),
            O::VRndneF32 => of_single(single(0).round_ties_even()),
            O::VFloorF32 => of_single(single(0).floor()),
            O::VRcpF32 => of_single(1.0 / single(0)),
            O::VRsqF32 => of_single(1.0 / single(0).sqrt()),
            O::VSqrtF32 => of_single(single(0).sqrt()),
            O::VExpF32 => of_single(single(0).exp2()),
            O::VLogF32 => of_single(single(0).log2()),
            O::VCndmaskB32 => {
                let place = usize::from(bit(2));
                let is_float = own.details.has_modifiers();
                match is_float {
                    true => of_word(single(place).to_bits()),
                    false => of_word(word(place)),
                }
            }
            O::VAddF32 => of_single(single(0) + single(1)),
            O::VSubF32 => of_single(single(0) - single(1)),
            O::VSubrevF32 => of_single(single(1) - single(0)),
            O::VMulF32 => of_single(single(0) * single(1)),
            O::VMulLegacyF32 => match single(0) == 0.0 || single(1) == 0.0 {
                true => of_single(0.0),
                false => of_single(single(0) * single(1)),
            },
            O::VMinF32 => of_single(single(0).min(single(1))),
            O::VMaxF32 => of_single(single(0).max(single(1))),
            O::VMadF32 => of_single(single(0) * single(1) + single(2)),
            O::VFmaF32 => of_single(fused(single(0), single(1), single(2))),
            O::VLdexpF32 => {
                let power = f64::from(word(1) as i32).exp2();
                of_single((f64::from(single(0)) * power) as f32)
            }
            O::VMinI32 => of_word((word(0) as i32).min(word(1) as i32) as u32),
            O::VMaxI32 => of_word((word(0) as i32).max(word(1) as i32) as u32),
            O::VMinU32 => of_word(word(0).min(word(1))),
            O::VMaxU32 => of_word(word(0).max(word(1))),
            O::VLshrrevB32 => of_word(word(1) >> (word(0) & 31)),
            O::VAshrrevI32 => of_word((word(1) as i32 >> (word(0) & 31)) as u32),
            O::VLshlrevB32 => of_word(word(1) << (word(0) & 31)),
            O::VLshrrevB64 => (wide(1) >> (word(0) & 63), false),
            O::VAshrrevI64 => ((wide(1) as i64 >> (word(0) & 63)) as u64, false),
            O::VLshlrevB64 => (wide(1) << (word(0) & 63), false),
            O::VAndB32 => of_word(word(0) & word(1)),
            O::VOrB32 => of_word(word(0) | word(1)),
            O::VXorB32 => of_word(word(0) ^ word(1)),
            O::VAddNcU32 => of_word(word(0).wrapping_add(word(1))),
            O::VSubNcU32 => of_word(word(0).wrapping_sub(word(1))),
            O::VAddCoU32 | O::VAddcCoU32 => {
                let carry = own.opcode == O::VAddcCoU32 && bit(2);
                let sum = u64::from(word(0)) + u64::from(word(1)) + u64::from(carry);
                (sum & 0xFFFF_FFFF, sum >> 32 != 0)
            }
            O::VSubCoU32 | O::VSubbCoU32 => {
                let borrow = u32::from(own.opcode == O::VSubbCoU32 && bit(2));
                let difference = word(0).wrapping_sub(word(1)).wrapping_sub(borrow);
                let is_below = u64::from(word(0)) < u64::from(word(1)) + u64::from(borrow);
                (u64::from(difference), is_below)
            }
            O::VBfeU32 => of_word(field(word(0), word(1) & 31, word(2) & 31)),
            O::VBfeI32 => of_word(signed_field(word(0), word(1) & 31, word(2) & 31)),
            O::VBfiB32 => of_word(word(0) & word(1) | !word(0) & word(2)),
            O::VAlignbitB32 => {
                let both = u64::from(word(0)) << 32 | u64::from(word(1));
                of_word((both >> (word(2) & 31)) as u32)
            }
            O::VMulLoU32 => of_word(word(0).wrapping_mul(word(1))),
            O::VMulHiU32 => of_word((u64::from(word(0)) * u64::from(word(1)) >> 32) as u32),
            O::VMulHiI32 => {
                let product = i64::from(word(0) as i32) * i64::from(word(1) as i32);
                of_word((product >> 32) as u32)
            }
            O::VAddF64 => of_double(double(0) + double(1)),
            O::VMulF64 => of_double(double(0) * double(1)),
            O::VMinF64 => of_double(double(0).min(double(1))),
            O::VMaxF64 => of_double(double(0).max(double(1))),
            O::VFmaF64 => of_double(double(0).mul_add(double(1), double(2))),
            O::VFloorF64 => of_double(double(0).floor()),
            O::VTruncF64 => of_double(double(0).trunc()),
            O::VCeilF64 => of_double(double(0).ceil()),
            O::VBcntU32B32 => of_word(word(0).count_ones() + word(1)),
            O::VMbcntLoU32B32 => {
                let below = (1u64 << lane.min(32)) - 1;
                of_word((word(0) & below as u32).count_ones() + word(1))
            }
            O::VMbcntHiU32B32 => {
                let below = (1u64 << lane.saturating_sub(32)) - 1;
                of_word((word(0) & below as u32).count_ones() + word(1))
            }
            O::VAdd3U32 => of_word(word(0).wrapping_add(word(1)).wrapping_add(word(2))),
            O::VLshlAddU32 => of_word((word(0) << (word(1) & 31)).wrapping_add(word(2))),
            O::VAddLshlU32 => of_word(word(0).wrapping_add(word(1)) << (word(2) & 31)),
            O::VLshlOrB32 => of_word(word(0) << (word(1) & 31) | word(2)),
            O::VAndOrB32 => of_word(word(0) & word(1) | word(2)),
            O::VOr3B32 => of_word(word(0) | word(1) | word(2)),
            O::VCmpLtF32 => of_test(single(0) < single(1)),
            O::VCmpEqF32 => of_test(single(0) == single(1)),
            O::VCmpLeF32 => of_test(single(0) <= single(1)),
            O::VCmpNeqF32 => of_test(single(0) != single(1)),
            O::VCmpLtF64 => of_test(double(0) < double(1)),
            O::VCmpEqF64 => of_test(double(0) == double(1)),
            O::VCmpLeF64 => of_test(double(0) <= double(1)),
            O::VCmpNeqF64 => of_test(double(0) != double(1)),
            O::VCmpLtI32 => of_test((word(0) as i32) < word(1) as i32),
            O::VCmpLtU32 => of_test(word(0) < word(1)),
            O::VCmpEqU32 => of_test(word(0) == word(1)),
            O::VCmpNeU32 => of_test(word(0) != word(1)),
            O::VCmpLtI64 => of_test((wide(0) as i64) < wide(1) as i64),
            O::VCmpLtU64 => of_test(wide(0) < wide(1)),
            O::VCmpEqU64 => of_test(wide(0) == wide(1)),
            O::VCmpNeU64 => of_test(wide(0) != wide(1)),
            other => panic!("{other:?} is not run here"),
        }
    }

    /// The registers a program names, by file and number.
    pub(super) fn registers_of(program: &Program<AmdInstruction>) -> BTreeSet<(u8, u16)> {
        let mut found = BTreeSet::new();
        for step in program.blocks.iter().flat_map(|block| &block.steps) {
            step.registers(&mut |register, _| {
                for part in 0..u16::from(register.size) {
                    found.insert((register.file, register.at() + part));
                }
            });
        }
        found
    }
}
