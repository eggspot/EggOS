//! A driver module's object (#192): a 64-bit little-endian relocatable ELF file (`ET_REL`), as
//! the module's build leaves it after a partial link, placed and linked into the kernel's
//! module area. [`plan`] lays its allocated sections out: code and constants in one run of
//! pages that will be executed, writable data and zeroed data in another; a global offset
//! table follows the code for the relocations that ask for one. [`link`] copies the sections,
//! fills the table and applies every relocation for the object's machine: x86_64, AArch64 or
//! RISC-V 64. Symbols the object leaves undefined are asked of the caller. The relocation
//! formulas are the processors' psABI documents' (System V x86-64 psABI, Arm's ELF for the
//! Arm 64-bit Architecture, the RISC-V ELF psABI).

use alloc::vec;
use alloc::vec::Vec;

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const CLASS_64: u8 = 2;
const LITTLE_ENDIAN: u8 = 1;
const RELOCATABLE: u16 = 1;
const SECTION_HEADER_BYTES: usize = 64;
const SYMBOL_BYTES: usize = 24;
const RELA_BYTES: usize = 24;
const SECTION_PROGBITS: u32 = 1;
const SECTION_SYMTAB: u32 = 2;
const SECTION_RELA: u32 = 4;
const SECTION_NOBITS: u32 = 8;
const SECTION_INIT_ARRAY: u32 = 14;
const FLAG_WRITE: u64 = 1;
const FLAG_ALLOC: u64 = 2;
const FLAG_EXECUTE: u64 = 4;
const UNDEFINED: u16 = 0;
const ABSOLUTE: u16 = 0xfff1;
const COMMON: u16 = 0xfff2;
const PAGE: u64 = 4096;
const GOT_ENTRY: u64 = 8;
const BRANCH_FIELD_SHIFT: u32 = 5;

/// The machines a module may be built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Machine {
    X86_64,
    Aarch64,
    Riscv64,
}

impl Machine {
    fn of(code: u16) -> Option<Self> {
        match code {
            62 => Some(Self::X86_64),
            183 => Some(Self::Aarch64),
            243 => Some(Self::Riscv64),
            _ => None,
        }
    }
}

/// Why an object could not be placed or linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    /// Not a 64-bit little-endian relocatable ELF file for a known machine.
    NotAnObject,
    /// A header, section or symbol points outside the file.
    Damaged,
    /// The object uses common symbols, which a partial link resolves.
    CommonSymbol,
    /// A symbol the object needs is neither in it nor given.
    Undefined,
    /// A relocation of a type this linker does not apply; its type.
    UnknownRelocation(u32),
    /// A relocated value does not fit its field.
    OutOfRange,
    /// The memory given is smaller than the plan.
    TooSmall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Section {
    kind: u32,
    flags: u64,
    offset: usize,
    bytes: usize,
    link: u32,
    info: u32,
    align: u64,
}

/// Where each allocated section goes, from the start of the module's memory, and how large
/// the executed run (code and constants, then the offset table) and the whole layout are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub machine: Machine,
    placed: Vec<Option<u64>>,
    /// The bytes of the run executed (a whole number of pages from the start).
    pub executed_bytes: u64,
    /// The whole layout's bytes (a whole number of pages).
    pub total_bytes: u64,
    got: u64,
    got_slots: Vec<u64>,
}

fn half(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn double(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

struct Object<'a> {
    file: &'a [u8],
    machine: Machine,
    sections: Vec<Section>,
}

fn parse(file: &[u8]) -> Result<Object<'_>, LinkError> {
    if file.get(..4) != Some(&ELF_MAGIC[..])
        || file.get(4) != Some(&CLASS_64)
        || file.get(5) != Some(&LITTLE_ENDIAN)
        || half(file, 16) != Some(RELOCATABLE)
    {
        return Err(LinkError::NotAnObject);
    }
    let machine = half(file, 18)
        .and_then(Machine::of)
        .ok_or(LinkError::NotAnObject)?;
    let table = double(file, 40).ok_or(LinkError::Damaged)? as usize;
    let count = usize::from(half(file, 60).ok_or(LinkError::Damaged)?);
    let mut sections = Vec::with_capacity(count);
    for index in 0..count {
        let at = table + index * SECTION_HEADER_BYTES;
        let field32 = |offset: usize| word(file, at + offset).ok_or(LinkError::Damaged);
        let field64 = |offset: usize| double(file, at + offset).ok_or(LinkError::Damaged);
        let section = Section {
            kind: field32(4)?,
            flags: field64(8)?,
            offset: field64(24)? as usize,
            bytes: field64(32)? as usize,
            link: field32(40)?,
            info: field32(44)?,
            align: field64(48)?.max(1),
        };
        let stored = section.kind != SECTION_NOBITS;
        if stored && section.offset.checked_add(section.bytes).is_none_or(|end| end > file.len()) {
            return Err(LinkError::Damaged);
        }
        sections.push(section);
    }
    Ok(Object {
        file,
        machine,
        sections,
    })
}

fn allocated(section: &Section) -> bool {
    section.flags & FLAG_ALLOC != 0 && section.bytes > 0
}

fn executed(section: &Section) -> bool {
    section.flags & FLAG_WRITE == 0
        && (section.kind == SECTION_PROGBITS || section.flags & FLAG_EXECUTE != 0)
}

#[derive(Debug, Clone, Copy)]
struct Symbol {
    name: u32,
    section: u16,
    value: u64,
}

impl Object<'_> {
    fn symbol_table(&self) -> Option<(usize, &Section)> {
        self.sections
            .iter()
            .enumerate()
            .find(|(_, section)| section.kind == SECTION_SYMTAB)
    }

    fn symbol(&self, table: &Section, index: usize) -> Result<Symbol, LinkError> {
        let at = table.offset + index * SYMBOL_BYTES;
        if index * SYMBOL_BYTES + SYMBOL_BYTES > table.bytes {
            return Err(LinkError::Damaged);
        }
        Ok(Symbol {
            name: word(self.file, at).ok_or(LinkError::Damaged)?,
            section: half(self.file, at + 6).ok_or(LinkError::Damaged)?,
            value: double(self.file, at + 8).ok_or(LinkError::Damaged)?,
        })
    }

    fn name(&self, table: &Section, name: u32) -> Result<&[u8], LinkError> {
        let strings = self
            .sections
            .get(table.link as usize)
            .ok_or(LinkError::Damaged)?;
        let start = strings.offset + name as usize;
        let rest = self
            .file
            .get(start..strings.offset + strings.bytes)
            .ok_or(LinkError::Damaged)?;
        let end = rest.iter().position(|&byte| byte == 0).unwrap_or(rest.len());
        Ok(&rest[..end])
    }

    fn relocations(&self) -> impl Iterator<Item = &Section> {
        self.sections.iter().filter(move |section| {
            section.kind == SECTION_RELA
                && self
                    .sections
                    .get(section.info as usize)
                    .is_some_and(allocated)
        })
    }
}

fn needs_got(machine: Machine, kind: u32) -> bool {
    match machine {
        Machine::X86_64 => matches!(kind, 9 | 41 | 42),
        Machine::Aarch64 => matches!(kind, 311 | 312),
        Machine::Riscv64 => kind == 20,
    }
}

/// Lays `object` out, or says why it cannot be.
pub fn plan(object: &[u8]) -> Result<Plan, LinkError> {
    let parsed = parse(object)?;
    let mut placed = vec![None; parsed.sections.len()];
    let mut next = 0u64;
    for (index, section) in parsed.sections.iter().enumerate() {
        if allocated(section) && executed(section) {
            next = next.next_multiple_of(section.align);
            placed[index] = Some(next);
            next += section.bytes as u64;
        }
    }
    let got = next.next_multiple_of(GOT_ENTRY);
    let mut got_slots = Vec::new();
    if let Some((_, table)) = parsed.symbol_table() {
        for relocations in parsed.relocations() {
            for index in 0..relocations.bytes / RELA_BYTES {
                let at = relocations.offset + index * RELA_BYTES;
                let info = double(object, at + 8).ok_or(LinkError::Damaged)?;
                let symbol = info >> 32;
                if needs_got(parsed.machine, info as u32) && !got_slots.contains(&symbol) {
                    if symbol as usize * SYMBOL_BYTES >= table.bytes {
                        return Err(LinkError::Damaged);
                    }
                    got_slots.push(symbol);
                }
            }
        }
    }
    let executed_bytes = (got + GOT_ENTRY * got_slots.len() as u64).next_multiple_of(PAGE);
    next = executed_bytes;
    for (index, section) in parsed.sections.iter().enumerate() {
        if allocated(section) && !executed(section) {
            next = next.next_multiple_of(section.align);
            placed[index] = Some(next);
            next += section.bytes as u64;
        }
    }
    Ok(Plan {
        machine: parsed.machine,
        placed,
        executed_bytes,
        total_bytes: next.next_multiple_of(PAGE).max(PAGE),
        got,
        got_slots,
    })
}

/// Copies `object`'s sections into `memory` as `plan` lays them out, for code that runs with
/// the layout's start at `run_address`, and applies its relocations; `resolve` gives the
/// address of a symbol the object leaves undefined. The address of the defined symbol
/// `entry` then.
pub fn link(
    object: &[u8],
    plan: &Plan,
    memory: &mut [u8],
    run_address: u64,
    resolve: &mut dyn FnMut(&[u8]) -> Option<u64>,
    entry: &[u8],
) -> Result<u64, LinkError> {
    let parsed = parse(object)?;
    if (memory.len() as u64) < plan.total_bytes {
        return Err(LinkError::TooSmall);
    }
    memory[..plan.total_bytes as usize].fill(0);
    for (index, section) in parsed.sections.iter().enumerate() {
        let Some(at) = plan.placed[index] else {
            continue;
        };
        if section.kind != SECTION_NOBITS {
            let at = at as usize;
            memory[at..at + section.bytes]
                .copy_from_slice(&object[section.offset..section.offset + section.bytes]);
        }
    }
    let (_, table) = parsed.symbol_table().ok_or(LinkError::Damaged)?;
    let table = *table;
    let mut address_of = |index: u64| -> Result<u64, LinkError> {
        let symbol = parsed.symbol(&table, index as usize)?;
        match symbol.section {
            UNDEFINED => {
                let name = parsed.name(&table, symbol.name)?;
                resolve(name).ok_or(LinkError::Undefined)
            }
            ABSOLUTE => Ok(symbol.value),
            COMMON => Err(LinkError::CommonSymbol),
            section => plan
                .placed
                .get(usize::from(section))
                .copied()
                .flatten()
                .map(|at| run_address + at + symbol.value)
                .ok_or(LinkError::Damaged),
        }
    };
    for (slot, &symbol) in plan.got_slots.iter().enumerate() {
        let value = address_of(symbol)?;
        let at = (plan.got + slot as u64 * GOT_ENTRY) as usize;
        memory[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    for relocations in parsed.relocations() {
        let target = plan.placed[relocations.info as usize].ok_or(LinkError::Damaged)?;
        let mut pending_high: Vec<(u64, u64)> = Vec::new();
        for index in 0..relocations.bytes / RELA_BYTES {
            let at = relocations.offset + index * RELA_BYTES;
            let offset = double(object, at).ok_or(LinkError::Damaged)?;
            let info = double(object, at + 8).ok_or(LinkError::Damaged)?;
            let addend = double(object, at + 16).ok_or(LinkError::Damaged)? as i64;
            let kind = info as u32;
            let symbol = info >> 32;
            let place = run_address + target + offset;
            let value = address_of(symbol)?;
            let got_entry = plan
                .got_slots
                .iter()
                .position(|&slot| slot == symbol)
                .map(|slot| run_address + plan.got + slot as u64 * GOT_ENTRY);
            let fix = Fix {
                place,
                value,
                addend,
                got_entry,
            };
            let field = (target + offset) as usize;
            match plan.machine {
                Machine::X86_64 => apply_x86_64(memory, field, kind, &fix)?,
                Machine::Aarch64 => apply_aarch64(memory, field, kind, &fix)?,
                Machine::Riscv64 => apply_riscv64(memory, field, kind, &fix, &mut pending_high)?,
            }
        }
    }
    let defined = (0..table.bytes / SYMBOL_BYTES).find_map(|index| {
        let symbol = parsed.symbol(&table, index).ok()?;
        let name = parsed.name(&table, symbol.name).ok()?;
        (name == entry && symbol.section != UNDEFINED).then_some(index as u64)
    });
    address_of(defined.ok_or(LinkError::Undefined)?)
}

struct Fix {
    place: u64,
    value: u64,
    addend: i64,
    got_entry: Option<u64>,
}

impl Fix {
    fn target(&self) -> u64 {
        self.value.wrapping_add(self.addend as u64)
    }

    fn relative(&self) -> i64 {
        self.target().wrapping_sub(self.place) as i64
    }

    fn got_relative(&self) -> Result<i64, LinkError> {
        let entry = self.got_entry.ok_or(LinkError::Damaged)?;
        Ok(entry
            .wrapping_add(self.addend as u64)
            .wrapping_sub(self.place) as i64)
    }
}

fn put32(memory: &mut [u8], at: usize, value: u32) -> Result<(), LinkError> {
    memory
        .get_mut(at..at + 4)
        .ok_or(LinkError::Damaged)?
        .copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put64(memory: &mut [u8], at: usize, value: u64) -> Result<(), LinkError> {
    memory
        .get_mut(at..at + 8)
        .ok_or(LinkError::Damaged)?
        .copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn get32(memory: &[u8], at: usize) -> Result<u32, LinkError> {
    word(memory, at).ok_or(LinkError::Damaged)
}

fn signed32(value: i64) -> Result<u32, LinkError> {
    i32::try_from(value)
        .map(|value| value as u32)
        .map_err(|_| LinkError::OutOfRange)
}

fn apply_x86_64(memory: &mut [u8], at: usize, kind: u32, fix: &Fix) -> Result<(), LinkError> {
    match kind {
        0 => Ok(()),
        1 => put64(memory, at, fix.target()),
        2 | 4 => put32(memory, at, signed32(fix.relative())?),
        9 | 41 | 42 => put32(memory, at, signed32(fix.got_relative()?)?),
        10 => put32(
            memory,
            at,
            u32::try_from(fix.target()).map_err(|_| LinkError::OutOfRange)?,
        ),
        11 => put32(memory, at, signed32(fix.target() as i64)?),
        24 => put64(memory, at, fix.relative() as u64),
        other => Err(LinkError::UnknownRelocation(other)),
    }
}

fn page(address: u64) -> u64 {
    address & !0xfff
}

fn adr_immediate(instruction: u32, value: i64) -> u32 {
    let value = value as u32;
    let low = value & 0x3;
    let high = value >> 2 & 0x7_ffff;
    instruction & !(0x3 << 29 | 0x7_ffff << 5) | low << 29 | high << 5
}

fn apply_aarch64(memory: &mut [u8], at: usize, kind: u32, fix: &Fix) -> Result<(), LinkError> {
    let instruction = || get32(memory, at);
    match kind {
        0 => Ok(()),
        257 => put64(memory, at, fix.target()),
        258 => put32(
            memory,
            at,
            u32::try_from(fix.target()).map_err(|_| LinkError::OutOfRange)?,
        ),
        260 => put64(memory, at, fix.relative() as u64),
        261 => put32(memory, at, signed32(fix.relative())?),
        282 | 283 => {
            let offset = fix.relative();
            if !(-(1 << 27)..(1 << 27)).contains(&offset) || offset & 3 != 0 {
                return Err(LinkError::OutOfRange);
            }
            let field = (offset >> 2) as u32 & 0x3ff_ffff;
            put32(memory, at, instruction()? & !0x3ff_ffff | field)
        }
        275 | 311 => {
            let target = match kind {
                311 => fix.got_entry.ok_or(LinkError::Damaged)?,
                _ => fix.target(),
            };
            let pages = (page(target) as i64 - page(fix.place) as i64) >> 12;
            if !(-(1 << 20)..(1 << 20)).contains(&pages) {
                return Err(LinkError::OutOfRange);
            }
            put32(memory, at, adr_immediate(instruction()?, pages))
        }
        274 => {
            let offset = fix.relative();
            if !(-(1 << 20)..(1 << 20)).contains(&offset) {
                return Err(LinkError::OutOfRange);
            }
            put32(memory, at, adr_immediate(instruction()?, offset))
        }
        277 | 278 | 284 | 285 | 286 | 299 | 312 => {
            let target = match kind {
                312 => fix.got_entry.ok_or(LinkError::Damaged)?,
                _ => fix.target(),
            };
            let shift = match kind {
                284 => 1,
                285 => 2,
                286 | 312 => 3,
                299 => 4,
                _ => 0,
            };
            let field = ((target & 0xfff) >> shift) as u32 & 0xfff;
            put32(memory, at, instruction()? & !(0xfff << 10) | field << 10)
        }
        279 | 280 => {
            let offset = fix.relative();
            let bits = if kind == 280 { 19 } else { 14 };
            if !(-(1 << (bits + 1))..(1 << (bits + 1))).contains(&offset) {
                return Err(LinkError::OutOfRange);
            }
            let field = (offset >> 2) as u32 & ((1 << bits) - 1);
            let mask = ((1u32 << bits) - 1) << BRANCH_FIELD_SHIFT;
            put32(memory, at, instruction()? & !mask | field << BRANCH_FIELD_SHIFT)
        }
        other => Err(LinkError::UnknownRelocation(other)),
    }
}

fn high20(value: i64) -> u32 {
    ((value + 0x800) >> 12) as u32 & 0xf_ffff
}

fn low12(value: i64) -> u32 {
    value as u32 & 0xfff
}

fn with_i_immediate(instruction: u32, value: u32) -> u32 {
    instruction & 0x000f_ffff | value << 20
}

fn with_s_immediate(instruction: u32, value: u32) -> u32 {
    instruction & !(0xfe00_0f80) | (value >> 5) << 25 | (value & 0x1f) << 7
}

fn apply_riscv64(
    memory: &mut [u8],
    at: usize,
    kind: u32,
    fix: &Fix,
    pending_high: &mut Vec<(u64, u64)>,
) -> Result<(), LinkError> {
    let instruction = |memory: &[u8], at: usize| get32(memory, at);
    match kind {
        0 | 51 => Ok(()),
        1 => put32(
            memory,
            at,
            u32::try_from(fix.target()).map_err(|_| LinkError::OutOfRange)?,
        ),
        2 => put64(memory, at, fix.target()),
        16 => {
            let offset = fix.relative();
            if !(-(1 << 12)..(1 << 12)).contains(&offset) {
                return Err(LinkError::OutOfRange);
            }
            let value = offset as u32;
            let encoded = (value >> 12 & 1) << 31
                | (value >> 5 & 0x3f) << 25
                | (value >> 1 & 0xf) << 8
                | (value >> 11 & 1) << 7;
            put32(memory, at, instruction(memory, at)? & 0x01ff_f07f | encoded)
        }
        17 => {
            let offset = fix.relative();
            if !(-(1 << 20)..(1 << 20)).contains(&offset) {
                return Err(LinkError::OutOfRange);
            }
            let value = offset as u32;
            let encoded = (value >> 20 & 1) << 31
                | (value >> 1 & 0x3ff) << 21
                | (value >> 11 & 1) << 20
                | (value >> 12 & 0xff) << 12;
            put32(memory, at, instruction(memory, at)? & 0xfff | encoded)
        }
        18 | 19 => {
            let offset = fix.relative();
            if offset < i64::from(i32::MIN) || offset > i64::from(i32::MAX) {
                return Err(LinkError::OutOfRange);
            }
            let auipc = instruction(memory, at)? & 0xfff | high20(offset) << 12;
            put32(memory, at, auipc)?;
            let jalr = with_i_immediate(instruction(memory, at + 4)?, low12(offset));
            put32(memory, at + 4, jalr)
        }
        20 | 23 => {
            let offset = match kind {
                20 => fix.got_relative()?,
                _ => fix.relative(),
            };
            pending_high.push((fix.place, offset as u64));
            put32(memory, at, instruction(memory, at)? & 0xfff | high20(offset) << 12)
        }
        24 | 25 => {
            let label = fix.value.wrapping_add(fix.addend as u64);
            let offset = pending_high
                .iter()
                .rev()
                .find(|&&(place, _)| place == label)
                .map(|&(_, offset)| offset as i64)
                .ok_or(LinkError::Damaged)?;
            let current = instruction(memory, at)?;
            let updated = match kind {
                24 => with_i_immediate(current, low12(offset)),
                _ => with_s_immediate(current, low12(offset)),
            };
            put32(memory, at, updated)
        }
        26 => {
            let target = fix.target() as i64;
            put32(memory, at, instruction(memory, at)? & 0xfff | high20(target) << 12)
        }
        27 => {
            let current = instruction(memory, at)?;
            put32(memory, at, with_i_immediate(current, low12(fix.target() as i64)))
        }
        28 => {
            let current = instruction(memory, at)?;
            put32(memory, at, with_s_immediate(current, low12(fix.target() as i64)))
        }
        35 | 36 => {
            let current = double(memory, at).ok_or(LinkError::Damaged)?;
            let changed = match kind {
                35 => current.wrapping_add(fix.target()),
                _ => current.wrapping_sub(fix.target()),
            };
            put64(memory, at, changed)
        }
        39 | 40 => {
            let current = u64::from(get32(memory, at)?);
            let changed = match kind {
                39 => current.wrapping_add(fix.target()),
                _ => current.wrapping_sub(fix.target()),
            };
            put32(memory, at, changed as u32)
        }
        other => Err(LinkError::UnknownRelocation(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Builder {
        file: Vec<u8>,
        sections: Vec<[u64; 8]>,
    }

    impl Builder {
        fn new() -> Self {
            Self {
                file: vec![0; 64],
                sections: vec![[0; 8]],
            }
        }

        fn add(&mut self, kind: u32, flags: u64, bytes: &[u8], link: u32, info: u32) -> u32 {
            let offset = self.file.len() as u64;
            self.file.extend_from_slice(bytes);
            self.sections.push([
                0,
                u64::from(kind),
                flags,
                offset,
                bytes.len() as u64,
                u64::from(link),
                u64::from(info),
                8,
            ]);
            (self.sections.len() - 1) as u32
        }

        fn finish(mut self, machine: u16) -> Vec<u8> {
            let table = self.file.len() as u64;
            for section in &self.sections {
                let mut header = [0u8; SECTION_HEADER_BYTES];
                header[4..8].copy_from_slice(&(section[1] as u32).to_le_bytes());
                header[8..16].copy_from_slice(&section[2].to_le_bytes());
                header[24..32].copy_from_slice(&section[3].to_le_bytes());
                header[32..40].copy_from_slice(&section[4].to_le_bytes());
                header[40..44].copy_from_slice(&(section[5] as u32).to_le_bytes());
                header[44..48].copy_from_slice(&(section[6] as u32).to_le_bytes());
                header[48..56].copy_from_slice(&section[7].to_le_bytes());
                self.file.extend_from_slice(&header);
            }
            self.file[..4].copy_from_slice(&ELF_MAGIC);
            self.file[4] = CLASS_64;
            self.file[5] = LITTLE_ENDIAN;
            self.file[16..18].copy_from_slice(&RELOCATABLE.to_le_bytes());
            self.file[18..20].copy_from_slice(&machine.to_le_bytes());
            self.file[40..48].copy_from_slice(&table.to_le_bytes());
            self.file[60..62].copy_from_slice(&(self.sections.len() as u16).to_le_bytes());
            self.file
        }
    }

    fn symbol(name: u32, section: u16, value: u64) -> [u8; SYMBOL_BYTES] {
        let mut out = [0u8; SYMBOL_BYTES];
        out[..4].copy_from_slice(&name.to_le_bytes());
        out[4] = 0x12;
        out[6..8].copy_from_slice(&section.to_le_bytes());
        out[8..16].copy_from_slice(&value.to_le_bytes());
        out
    }

    fn rela(offset: u64, symbol: u64, kind: u32, addend: i64) -> [u8; RELA_BYTES] {
        let mut out = [0u8; RELA_BYTES];
        out[..8].copy_from_slice(&offset.to_le_bytes());
        out[8..16].copy_from_slice(&(symbol << 32 | u64::from(kind)).to_le_bytes());
        out[16..24].copy_from_slice(&addend.to_le_bytes());
        out
    }

    fn x86_object() -> Vec<u8> {
        let mut builder = Builder::new();
        let text = builder.add(
            SECTION_PROGBITS,
            FLAG_ALLOC | FLAG_EXECUTE,
            &[0x90; 16],
            0,
            0,
        );
        let data = builder.add(SECTION_PROGBITS, FLAG_ALLOC | FLAG_WRITE, &[0; 16], 0, 0);
        let strings = builder.add(3, 0, b"\0entry\0host_log\0", 0, 0);
        let mut symbols = Vec::new();
        symbols.extend_from_slice(&[0u8; SYMBOL_BYTES]);
        symbols.extend_from_slice(&symbol(1, text as u16, 0));
        symbols.extend_from_slice(&symbol(7, UNDEFINED, 0));
        symbols.extend_from_slice(&symbol(0, data as u16, 8));
        let table = builder.add(SECTION_SYMTAB, 0, &symbols, strings, 1);
        let mut relocations = Vec::new();
        relocations.extend_from_slice(&rela(4, 3, 2, -4));
        relocations.extend_from_slice(&rela(8, 2, 9, -4));
        builder.add(SECTION_RELA, 0, &relocations, table, text);
        let mut data_relocations = Vec::new();
        data_relocations.extend_from_slice(&rela(0, 1, 1, 2));
        builder.add(SECTION_RELA, 0, &data_relocations, table, data);
        builder.finish(62)
    }

    #[test]
    fn code_and_data_get_their_own_pages_and_a_got_follows_the_code() {
        let object = x86_object();
        let plan = plan(&object).unwrap();
        assert_eq!(plan.machine, Machine::X86_64);
        assert_eq!(plan.executed_bytes, PAGE);
        assert_eq!(plan.total_bytes, 2 * PAGE);
        assert_eq!(plan.got_slots, vec![2]);
    }

    #[test]
    fn x86_64_relocations_reach_data_the_got_and_absolute_addresses() {
        let object = x86_object();
        let plan = plan(&object).unwrap();
        let mut memory = vec![0u8; plan.total_bytes as usize];
        let base = 0xffff_9000_0000_0000;
        let entry = link(
            &object,
            &plan,
            &mut memory,
            base,
            &mut |name| (name == b"host_log").then_some(0x1234),
            b"entry",
        )
        .unwrap();
        assert_eq!(entry, base);
        let data_symbol = base + PAGE + 8;
        let place = base + 4;
        let pc32 = i32::from_le_bytes(memory[4..8].try_into().unwrap());
        assert_eq!(i64::from(pc32), (data_symbol - 4) as i64 - place as i64);
        let got = plan.got as usize;
        assert_eq!(u64::from_le_bytes(memory[got..got + 8].try_into().unwrap()), 0x1234);
        let data = PAGE as usize;
        assert_eq!(
            u64::from_le_bytes(memory[data..data + 8].try_into().unwrap()),
            base + 2
        );
    }

    #[test]
    fn a_missing_symbol_or_machine_is_refused() {
        let object = x86_object();
        let plan = plan(&object).unwrap();
        let mut memory = vec![0u8; plan.total_bytes as usize];
        assert_eq!(
            link(&object, &plan, &mut memory, 0, &mut |_| None, b"entry"),
            Err(LinkError::Undefined)
        );
        let mut other = object.clone();
        other[18] = 3;
        assert_eq!(super::plan(&other), Err(LinkError::NotAnObject));
    }

    #[test]
    fn aarch64_branches_and_page_pairs_are_encoded() {
        let mut memory = vec![0u8; 16];
        memory[..4].copy_from_slice(&0x9400_0000u32.to_le_bytes());
        let fix = Fix {
            place: 0x1000,
            value: 0x2000,
            addend: 0,
            got_entry: None,
        };
        apply_aarch64(&mut memory, 0, 283, &fix).unwrap();
        assert_eq!(get32(&memory, 0).unwrap(), 0x9400_0000 | 0x400);
        memory[4..8].copy_from_slice(&0x9000_0000u32.to_le_bytes());
        let far = Fix {
            place: 0x1000,
            value: 0x5_3456,
            addend: 0,
            got_entry: None,
        };
        apply_aarch64(&mut memory, 4, 275, &far).unwrap();
        let adrp = get32(&memory, 4).unwrap();
        let pages = (adrp >> 29 & 3) | (adrp >> 5 & 0x7_ffff) << 2;
        assert_eq!(pages, 0x52);
        memory[8..12].copy_from_slice(&0x9100_0000u32.to_le_bytes());
        apply_aarch64(&mut memory, 8, 277, &far).unwrap();
        assert_eq!(get32(&memory, 8).unwrap() >> 10 & 0xfff, 0x456);
    }

    #[test]
    fn risc_v_pc_relative_pairs_share_the_high_part_s_offset() {
        let mut memory = vec![0u8; 8];
        memory[..4].copy_from_slice(&0x0000_0517u32.to_le_bytes());
        memory[4..8].copy_from_slice(&0x0005_0513u32.to_le_bytes());
        let mut pending = Vec::new();
        let high = Fix {
            place: 0x1000,
            value: 0x2804,
            addend: 0,
            got_entry: None,
        };
        apply_riscv64(&mut memory, 0, 23, &high, &mut pending).unwrap();
        let low = Fix {
            place: 0x1004,
            value: 0x1000,
            addend: 0,
            got_entry: None,
        };
        apply_riscv64(&mut memory, 4, 24, &low, &mut pending).unwrap();
        let auipc = get32(&memory, 0).unwrap();
        let addi = get32(&memory, 4).unwrap();
        let reached = 0x1000i64 + i64::from((auipc & 0xffff_f000) as i32)
            + i64::from((addi as i32) >> 20);
        assert_eq!(reached, 0x2804);
    }
}
