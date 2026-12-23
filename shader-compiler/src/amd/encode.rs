//! Writes instructions as the words the GPU reads.

use super::Generation;
use super::instruction::{
    AmdInstruction, Details, EXEC, FLAGS, FLAT_SCRATCH, M0, NULL, Operand, Reach, SCALAR, SCC, VCC,
};
use super::opcodes::{Format, Opcode};
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

/// The code that says a word follows.
const LITERAL: u32 = 255;
/// The code that says how lanes read each other follows.
const ACROSS: u32 = 250;
const FIRST_VECTOR: u32 = 256;
/// What an address field holds when there is no scalar address, on generation 9.
const NO_SCALAR: u32 = 0x7F;
/// The instructions put after a shader's end so that what is fetched ahead is one.
const PADDING: usize = 48;
const CONSTANTS_ALIGNMENT: usize = 4;

/// A jump goes further than its encoding reaches, or an instruction isn't this generation's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EncodeError {
    TooLong,
    Missing(Opcode),
}

struct Encoder {
    generation: Generation,
    words: Vec<u32>,
}

/// The register's number where only scalar registers can be, or 256 and more for a vector one.
fn code_of(register: Register, generation: Generation) -> u32 {
    let at = u32::from(register.at());
    match register.file {
        SCALAR => at,
        FLAGS => {
            if let Some(code) = super::arguments::trap_code(register.at()) {
                return u32::from(code);
            }
            let is_new = generation >= Generation::Gfx11;
            let first = |of: Register| u32::from(of.at());
            if at >= first(FLAT_SCRATCH) {
                102 + at - first(FLAT_SCRATCH)
            } else if at == first(SCC) {
                253
            } else if at == first(NULL) {
                if is_new { 124 } else { 125 }
            } else if at == first(M0) {
                if is_new { 125 } else { 124 }
            } else if at >= first(EXEC) {
                126 + at - first(EXEC)
            } else {
                106 + at - first(VCC)
            }
        }
        _ => FIRST_VECTOR + at,
    }
}

/// The low eight bits of a vector register's code, or the number of a scalar one.
fn plain(register: Option<Register>, generation: Generation) -> u32 {
    register.map_or(0, |register| code_of(register, generation) & 0xFF)
}

const fn bit(is_set: bool, at: u32) -> u32 {
    (is_set as u32) << at
}

impl Encoder {
    fn null(&self) -> u32 {
        code_of(NULL, self.generation)
    }

    fn vector(&self, operand: Option<&Operand>) -> u32 {
        plain(
            operand.and_then(|operand| operand.register()),
            self.generation,
        )
    }

    /// The operand's code, with its literal kept for the end of the instruction.
    fn source(&self, operand: Option<&Operand>, literal: &mut Option<u32>) -> u32 {
        match operand {
            None | Some(Operand::None) => 0,
            Some(&Operand::Register(register)) => code_of(register, self.generation),
            Some(&Operand::Code(code)) => u32::from(code),
            Some(&Operand::Literal(word)) => {
                *literal = Some(word);
                LITERAL
            }
        }
    }

    fn put(&mut self, words: &[u32], literal: Option<u32>) {
        self.words.extend_from_slice(words);
        self.words.extend(literal);
    }

    fn scalar(&mut self, own: &AmdInstruction, number: u32) {
        let mut literal = None;
        let first = self.source(own.operands.first(), &mut literal);
        let second = self.source(own.operands.get(1), &mut literal);
        let result = plain(own.result, self.generation);
        let immediate = own.details.number as u32 & 0xFFFF;
        let word = match own.opcode.format() {
            Format::Sop2 => 0b10 << 30 | number << 23 | result << 16 | second << 8 | first,
            Format::Sop1 => 0b1_0111_1101 << 23 | result << 16 | number << 8 | first,
            Format::Sopc => 0b1_0111_1110 << 23 | number << 16 | second << 8 | first,
            Format::Sopk => {
                let register = match (own.result, own.operands.first()) {
                    (Some(_), _) => result,
                    (None, Some(Operand::Register(_))) => first,
                    _ => self.null(),
                };
                0b1011 << 28 | number << 23 | register << 16 | immediate
            }
            _ => 0b1_0111_1111 << 23 | number << 16 | immediate,
        };
        self.put(&[word], literal);
    }

    fn scalar_memory(&mut self, own: &AmdInstruction, number: u32) {
        let base = self.vector(own.operands.first()) >> 1;
        let given = own.operands.get(1).and_then(|operand| operand.register());
        let result = plain(own.result, self.generation);
        let offset = own.details.number as u32;
        let words = match self.generation {
            Generation::Gfx9 => {
                let register = plain(given, self.generation);
                [
                    0b11_0000 << 26
                        | number << 18
                        | bit(!own.operands.is_empty(), 17)
                        | bit(given.is_some(), 14)
                        | result << 6
                        | base,
                    register << 25 | offset & 0x1F_FFFF,
                ]
            }
            Generation::Gfx12 => {
                let register = given.map_or(self.null(), |given| code_of(given, self.generation));
                [
                    0b11_1101 << 26 | number << 13 | result << 6 | base,
                    register << 25 | offset & 0xFF_FFFF,
                ]
            }
            _ => {
                let register = given.map_or(self.null(), |given| code_of(given, self.generation));
                [
                    0b11_1101 << 26 | number << 18 | result << 6 | base,
                    register << 25 | offset & 0x1F_FFFF,
                ]
            }
        };
        self.put(&words, None);
    }

    /// The instruction in 32 bits, when it can be.
    fn short(&self, own: &AmdInstruction, number: u32) -> Option<(u32, Option<u32>)> {
        let Details { across, .. } = own.details;
        let row = own.opcode.row();
        if row.is_half && self.generation >= Generation::Gfx11 {
            return None;
        }
        if own.details.has_modifiers() && across.is_none() || own.mask.is_some() {
            return None;
        }
        let mut literal = None;
        match row.format {
            Format::Vop1 => {
                let first = match across {
                    Some(_) => ACROSS,
                    None => self.source(own.operands.first(), &mut literal),
                };
                let result = plain(own.result, self.generation);
                Some((
                    0b011_1111 << 25 | result << 17 | number << 9 | first,
                    literal,
                ))
            }
            Format::Vop2 if own.operands.len() == 2 => {
                let &[mut first, mut second] = &own.operands[..] else {
                    return None;
                };
                if !second.is_vector() && first.is_vector() && is_commutative(own.opcode) {
                    core::mem::swap(&mut first, &mut second);
                }
                if !second.is_vector() || across.is_some() && !first.is_vector() {
                    return None;
                }
                let first = match across {
                    Some(_) => ACROSS,
                    None => self.source(Some(&first), &mut literal),
                };
                let result = plain(own.result, self.generation);
                let second = self.vector(Some(&second));
                Some((number << 25 | result << 17 | second << 9 | first, literal))
            }
            _ => None,
        }
    }

    fn across_word(&self, own: &AmdInstruction, across: super::instruction::Across) -> u32 {
        const ALL_ROWS_AND_BANKS: u32 = 0xFF << 24;
        let Details {
            negated, absolute, ..
        } = own.details;
        let has = |bits: u8, place: u8| bits >> place & 1 != 0;
        ALL_ROWS_AND_BANKS
            | bit(has(absolute, 1), 23)
            | bit(has(negated, 1), 22)
            | bit(has(absolute, 0), 21)
            | bit(has(negated, 0), 20)
            | bit(across.gives_zero, 19)
            | u32::from(across.control) << 8
            | self.vector(own.operands.first())
    }

    fn vector_arithmetic(&mut self, own: &AmdInstruction, number: u32) {
        if let Some((word, literal)) = self.short(own, number) {
            let across = own
                .details
                .across
                .map(|across| self.across_word(own, across));
            self.put(&[word], across.or(literal));
            return;
        }
        let is_first = self.generation == Generation::Gfx9;
        let number = match own.opcode.format() {
            Format::Vop1 if is_first => number + 0x140,
            Format::Vop1 => number + 0x180,
            Format::Vop2 => number + 0x100,
            _ => number,
        };
        let mut literal = None;
        let mut sources = [0; 3];
        for (source, operand) in sources.iter_mut().zip(&own.operands) {
            *source = self.source(Some(operand), &mut literal);
        }
        let Details {
            negated,
            absolute,
            is_clamped,
            upper,
            ..
        } = own.details;
        let kind = if is_first { 0b11_0100 } else { 0b11_0101 };
        let mut first = kind << 26 | number << 16 | bit(is_clamped, 15);
        let is_comparison = own.opcode.format() == Format::Vopc;
        let result = match is_comparison {
            true => own.mask,
            false => own.result,
        };
        first |= plain(result, self.generation);
        match own.mask {
            Some(mask) if !is_comparison => first |= code_of(mask, self.generation) << 8,
            _ => first |= u32::from(upper) << 11 | u32::from(absolute) << 8,
        }
        let mut second = u32::from(negated) << 29;
        if matches!(own.opcode, Opcode::VInterpP1llF16 | Opcode::VInterpP2F16) {
            let vector = |place: usize| match own.operands.get(place) {
                None | Some(Operand::None) => 0,
                operand => FIRST_VECTOR + self.vector(operand),
            };
            second |= u32::from(own.details.attribute)
                | u32::from(own.details.channel) << 6
                | vector(0) << 9
                | vector(1) << 18;
        } else {
            second |= sources[0] | sources[1] << 9 | sources[2] << 18;
        }
        self.put(&[first, second], literal);
    }

    fn interpolation(&mut self, own: &AmdInstruction, number: u32) {
        let Details {
            attribute,
            channel,
            distance,
            upper,
            negated,
            is_clamped,
            ..
        } = own.details;
        let result = plain(own.result, self.generation);
        let from = u32::from(attribute) << 10 | u32::from(channel) << 8;
        match own.opcode.format() {
            Format::Vintrp => {
                let kind = match self.generation {
                    Generation::Gfx9 => 0b11_0101,
                    _ => 0b11_0010,
                };
                let first = match own.operands.first() {
                    Some(&Operand::Code(code)) => u32::from(code),
                    operand => self.vector(operand),
                };
                self.put(
                    &[kind << 26 | result << 18 | number << 16 | from | first],
                    None,
                );
            }
            Format::LdsDir => {
                let word = 0b1100_1110 << 24
                    | number << 20
                    | u32::from(distance) << 16
                    | from
                    | result;
                self.put(&[word], None);
            }
            _ => {
                let mut sources = [0; 3];
                for (source, operand) in sources.iter_mut().zip(&own.operands) {
                    *source = self.source(Some(operand), &mut None);
                }
                let first = 0b1100_1101 << 24
                    | number << 16
                    | bit(is_clamped, 15)
                    | u32::from(upper) << 11
                    | result;
                let second =
                    u32::from(negated) << 29 | sources[2] << 18 | sources[1] << 9 | sources[0];
                self.put(&[first, second], None);
            }
        }
    }

    fn shared_memory(&mut self, own: &AmdInstruction, number: u32) {
        let place = if self.generation == Generation::Gfx9 {
            17
        } else {
            18
        };
        let first = 0b11_0110 << 26 | number << place | own.details.number as u32 & 0xFFFF;
        let second = plain(own.result, self.generation) << 24
            | self.vector(own.operands.get(2)) << 16
            | self.vector(own.operands.get(1)) << 8
            | self.vector(own.operands.first());
        self.put(&[first, second], None);
    }

    /// The bits for how far an access is seen, on generation 12.
    fn caching(&self, own: &AmdInstruction) -> u32 {
        const RETURN: u32 = 1;
        const DEVICE: u32 = 2;
        let Details {
            reach, gives_old, ..
        } = own.details;
        let scope = match reach {
            Reach::Near => 0,
            Reach::Device => DEVICE,
        };
        let hint = if gives_old { RETURN } else { 0 };
        hint << 20 | scope << 18
    }

    /// Whether an access goes past the nearest cache, and the next one.
    fn passes_caches(&self, own: &AmdInstruction) -> (bool, bool) {
        let is_load = !own.is_store() && !own.is_atomic();
        let is_far = own.details.reach == Reach::Device && is_load;
        (
            is_far || own.details.gives_old,
            is_far && self.generation >= Generation::Gfx10,
        )
    }

    fn buffer(&mut self, own: &AmdInstruction, number: u32) {
        let Details {
            has_index,
            has_offset,
            says_resident,
            number: offset,
            ..
        } = own.details;
        let (near, next) = self.passes_caches(own);
        let base = self.vector(own.operands.first());
        let address = self.vector(own.operands.get(1));
        let scalar = match own.operands.get(2) {
            None | Some(Operand::None) if self.generation >= Generation::Gfx12 => self.null(),
            None | Some(Operand::None) => u32::from(128u16),
            operand => self.source(operand, &mut None),
        };
        let data = match own.result {
            Some(_) => plain(own.result, self.generation),
            None => self.vector(own.operands.get(3)),
        };
        if self.generation == Generation::Gfx12 {
            const RAW: u32 = 1;
            let words = [
                0b11_0001 << 26 | bit(says_resident, 22) | number << 14 | scalar,
                bit(has_index, 31)
                    | bit(has_offset, 30)
                    | RAW << 23
                    | self.caching(own)
                    | base << 9
                    | data,
                (offset as u32 & 0xFF_FFFF) << 8 | address,
            ];
            self.put(&words, None);
            return;
        }
        let mut first = 0b11_1000 << 26 | bit(near, 14) | offset as u32 & 0xFFF;
        let mut second = scalar << 24 | base >> 2 << 16 | data << 8 | address;
        match self.generation {
            Generation::Gfx11 | Generation::Gfx11_5 => {
                first |= number << 18 | bit(next, 13);
                second |= bit(says_resident, 21) | bit(has_offset, 22) | bit(has_index, 23);
            }
            _ => {
                first |= (number & 0x7F) << 18
                    | number >> 7 << 25
                    | bit(next, 15)
                    | bit(has_offset, 12)
                    | bit(has_index, 13);
                second |= bit(says_resident, 23);
            }
        }
        self.put(&[first, second], None);
    }

    fn image(&mut self, own: &AmdInstruction, number: u32) {
        let Details {
            components,
            dimension,
            is_layered,
            says_resident,
            is_unnormalised,
            ..
        } = own.details;
        let (near, next) = self.passes_caches(own);
        let base = self.vector(own.operands.first());
        let sampler = self.vector(own.operands.get(1));
        let data = match own.result {
            Some(_) => plain(own.result, self.generation),
            None => self.vector(own.operands.get(2)),
        };
        let addresses: Vec<u32> = own
            .operands
            .iter()
            .skip(3)
            .map(|operand| self.vector(Some(operand)))
            .collect();
        let address = |place: usize| addresses.get(place).copied().unwrap_or(0);
        let components = u32::from(components);
        let dimension = u32::from(dimension);
        if self.generation == Generation::Gfx12 {
            let is_sample = is_filtered(own.opcode);
            let kind = if is_sample { 0b11_1001 } else { 0b11_0100 };
            let mut first = kind << 26 | components << 22 | number << 14 | dimension;
            let mut second = self.caching(own) | base << 9 | data;
            if is_sample {
                first |= bit(says_resident, 3) | bit(is_unnormalised, 13);
                second |= sampler << 23;
            } else {
                second |= bit(says_resident, 23) | address(4) << 24;
            }
            let third = address(3) << 24 | address(2) << 16 | address(1) << 8 | address(0);
            self.put(&[first, second, third], None);
            return;
        }
        let further = addresses.len().saturating_sub(1);
        let mut first = 0b11_1100 << 26 | components << 8;
        let mut second = base >> 2 << 16 | data << 8 | address(0);
        match self.generation {
            Generation::Gfx11 | Generation::Gfx11_5 => {
                first |= number << 18
                    | dimension << 2
                    | bit(further > 0, 0)
                    | bit(is_unnormalised, 7)
                    | bit(next, 13)
                    | bit(near, 14);
                second |= bit(says_resident, 21) | sampler >> 2 << 26;
            }
            generation => {
                first |= (number & 0x7F) << 18
                    | number >> 7
                    | bit(is_unnormalised, 12)
                    | bit(near, 13)
                    | bit(says_resident, 16);
                second |= sampler >> 2 << 21;
                if generation == Generation::Gfx9 {
                    first |= bit(is_layered, 14);
                } else {
                    first |=
                        dimension << 3 | crate::ir::number(further.div_ceil(4)) << 1 | bit(next, 7);
                }
            }
        }
        self.put(&[first, second], None);
        for four in addresses.get(1..).unwrap_or(&[]).chunks(4) {
            let word = four
                .iter()
                .enumerate()
                .fold(0, |word, (place, address)| word | address << (place * 8));
            self.words.push(word);
        }
    }

    fn flat(&mut self, own: &AmdInstruction, number: u32) {
        const SCRATCH: u32 = 1;
        const GLOBAL: u32 = 2;
        let segment = match own.opcode.format() {
            Format::Scratch => SCRATCH,
            _ => GLOBAL,
        };
        let (near, next) = self.passes_caches(own);
        let address = self.vector(own.operands.first());
        let has_address = own
            .operands
            .first()
            .is_some_and(|operand| operand.is_vector());
        let data = self.vector(own.operands.get(2));
        let result = plain(own.result, self.generation);
        let scalar = match own.operands.get(1) {
            Some(&Operand::Register(register)) => code_of(register, self.generation),
            _ if self.generation == Generation::Gfx9 => NO_SCALAR,
            _ => self.null(),
        };
        let offset = own.details.number as u32;
        if self.generation == Generation::Gfx12 {
            let words = [
                0b11_1011 << 26 | segment << 24 | number << 14 | scalar,
                data << 23
                    | self.caching(own)
                    | bit(segment == SCRATCH && has_address, 17)
                    | result,
                (offset & 0xFF_FFFF) << 8 | address,
            ];
            self.put(&words, None);
            return;
        }
        let mut first = 0b11_0111 << 26 | number << 18;
        let mut second = result << 24 | scalar << 16 | data << 8 | address;
        match self.generation {
            Generation::Gfx11 | Generation::Gfx11_5 => {
                first |= segment << 16 | bit(near, 14) | bit(next, 13) | offset & 0x1FFF;
                second |= bit(segment == SCRATCH && has_address, 23);
            }
            Generation::Gfx9 => first |= segment << 14 | bit(near, 16) | offset & 0x1FFF,
            _ => first |= segment << 14 | bit(near, 16) | bit(next, 12) | offset & 0xFFF,
        }
        self.put(&[first, second], None);
    }

    fn export(&mut self, own: &AmdInstruction) {
        let Details {
            components,
            attribute: target,
            is_last,
            is_packed,
            ..
        } = own.details;
        let kind = match self.generation {
            Generation::Gfx9 => 0b11_0001,
            _ => 0b11_1110,
        };
        const LAST_COLOUR: u8 = 9;
        let is_old = self.generation < Generation::Gfx11;
        let is_valid = is_last && target <= LAST_COLOUR && is_old;
        let mut first = kind << 26
            | u32::from(target) << 4
            | u32::from(components)
            | bit(is_last, 11)
            | bit(is_valid || own.details.is_updated && is_old, 12);
        if is_old {
            first |= bit(is_packed, 10);
        }
        let second = (0..4).fold(0, |word, place| {
            word | self.vector(own.operands.get(place)) << (place * 8)
        });
        self.put(&[first, second], None);
    }

    fn one(&mut self, own: &AmdInstruction) -> Result<(), EncodeError> {
        let number = own
            .opcode
            .number(self.generation)
            .ok_or(EncodeError::Missing(own.opcode))?;
        let number = u32::from(number);
        match own.opcode.format() {
            Format::Sop1 | Format::Sop2 | Format::Sopc | Format::Sopk | Format::Sopp => {
                self.scalar(own, number);
            }
            Format::Smem => self.scalar_memory(own, number),
            Format::Vop1 | Format::Vop2 | Format::Vop3 | Format::Vopc => {
                self.vector_arithmetic(own, number);
            }
            Format::Vintrp | Format::Vinterp | Format::LdsDir => self.interpolation(own, number),
            Format::Ds => self.shared_memory(own, number),
            Format::Mubuf => self.buffer(own, number),
            Format::Mimg => self.image(own, number),
            Format::Global | Format::Scratch => self.flat(own, number),
            Format::Exp => self.export(own),
            Format::Pseudo => return Err(EncodeError::Missing(own.opcode)),
        }
        Ok(())
    }
}

/// Whether the texture unit's filter does it, which has an encoding of its own on generation 12.
pub(super) const fn is_filtered(opcode: Opcode) -> bool {
    let number = opcode as u16;
    number >= Opcode::ImageSample as u16 && number <= Opcode::ImageGather4CLzO as u16
        || matches!(opcode, Opcode::ImageGetLod | Opcode::ImageMsaaLoad)
}

/// Whether the first two operands may change places.
pub(super) const fn is_commutative(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::VAddF32
            | Opcode::VMulLegacyF32
            | Opcode::VMulF32
            | Opcode::VMinF32
            | Opcode::VMaxF32
            | Opcode::VMinI32
            | Opcode::VMaxI32
            | Opcode::VMinU32
            | Opcode::VMaxU32
            | Opcode::VAndB32
            | Opcode::VOrB32
            | Opcode::VXorB32
            | Opcode::VAddNcU32
            | Opcode::VAddF16
            | Opcode::VMulF16
            | Opcode::VMaxF16
            | Opcode::VMinF16
    )
}

/// The words of one instruction, its jump left at nothing.
#[cfg(test)]
pub(super) fn words_of(
    own: &AmdInstruction,
    generation: Generation,
) -> Result<Vec<u32>, EncodeError> {
    let mut encoder = Encoder {
        generation,
        words: Vec::new(),
    };
    encoder.one(own)?;
    Ok(encoder.words)
}

/// The code of `program`, whose jumps name blocks, with `constants` after it, and how many words
/// of it are run.
pub(super) fn encode(
    program: &Program<AmdInstruction>,
    generation: Generation,
    constants: &[u8],
) -> Result<(Vec<u32>, u32), EncodeError> {
    const SHORT_JUMP_FAULT: i64 = 0x3F;
    let mut gaps: Vec<usize> = Vec::new();
    loop {
        let mut encoder = Encoder {
            generation,
            words: Vec::new(),
        };
        let mut starts = Vec::with_capacity(program.blocks.len());
        let mut jumps: Vec<(usize, usize, u32)> = Vec::new();
        let mut to_constants = None;
        let mut after_place = 0;
        let mut order = 0;
        for block in &program.blocks {
            starts.push(encoder.words.len());
            for step in &block.steps {
                let Step::Own(own) = step else {
                    continue;
                };
                let first = encoder.words.len();
                encoder.one(own)?;
                if own.opcode == Opcode::SGetpcB64 {
                    after_place = encoder.words.len();
                }
                if own.details.to_constants {
                    to_constants = Some(encoder.words.len() - 1);
                }
                if let Some(target) = own.details.target {
                    jumps.push((order, first, target));
                    order += 1;
                    if gaps.contains(&(order - 1)) {
                        encoder.one(&AmdInstruction::new(Opcode::SNop, None, &[]))?;
                    }
                }
            }
        }
        let mut is_moved = false;
        for (order, at, target) in jumps {
            let way = starts[target as usize] as i64 - (at as i64 + 1);
            let is_faulty = generation == Generation::Gfx10 && way == SHORT_JUMP_FAULT;
            if is_faulty && !gaps.contains(&order) {
                gaps.push(order);
                is_moved = true;
            }
            let way = i16::try_from(way).map_err(|_| EncodeError::TooLong)?;
            encoder.words[at] |= u32::from(way as u16);
        }
        if is_moved {
            continue;
        }
        let run = crate::ir::number(encoder.words.len());
        if generation >= Generation::Gfx10 {
            for _ in 0..PADDING {
                encoder.one(&AmdInstruction::new(Opcode::SCodeEnd, None, &[]))?;
            }
        }
        while encoder.words.len() % CONSTANTS_ALIGNMENT != 0 {
            encoder.words.push(0);
        }
        if let Some(at) = to_constants {
            encoder.words[at] = crate::ir::number((encoder.words.len() - after_place) * 4);
        }
        encoder.words.extend(constants.chunks(4).map(|word| {
            let mut bytes = [0; 4];
            bytes[..word.len()].copy_from_slice(word);
            u32::from_le_bytes(bytes)
        }));
        return Ok((encoder.words, run));
    }
}
