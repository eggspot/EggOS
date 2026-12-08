//! Reading a flattened device tree (FDT, "DTB"): the description of the machine that Arm and
//! RISC-V firmware hands the kernel. The kernel reads what it needs to find its memory (the RAM
//! in `/memory` nodes, and what the firmware reserved in the memory reservation block and
//! `/reserved-memory`), its CPUs, the seeds in `/chosen`, a hart's PLIC context, and every
//! node for device discovery ([`Fdt::nodes`], the driver model's platform bus, M5).
//!
//! The format is from the public Devicetree Specification (v0.4, chapter 5): a 40-byte
//! big-endian header, the memory reservation block (pairs of 64-bit address and size ending in
//! a zero pair), and the structure block (a stream of 32-bit tokens, each node's properties
//! before its children), whose property names live in the strings block. This module is
//! architecture-independent and works on a byte slice. It reads version 17 trees, the first
//! with the structure block's size in the header, and requires the specification's alignment
//! (the reservation block on 8 bytes, the structure block on 4), so every read is aligned, as
//! the AArch64 kernel's `strict-align` build needs (D10).

mod nodes;
pub mod writer;

pub use nodes::{
    InterruptSpecifier, InterruptSpecifiers, MAX_INTERRUPT_CELLS, MAX_NODE_DEPTH, MAX_TRANSLATIONS,
    Node, Ranges,
};

use crate::memory::PhysicalRange;
use crate::random::SeedSource;

/// The FDT header's magic number.
pub const MAGIC: u32 = 0xd00d_feed;
/// Length of the FDT header (version 17).
pub const HEADER_LENGTH: usize = 40;

const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;
const FDT_END: u32 = 9;

const SUPPORTED_VERSION: u32 = 17;

const MAX_DEPTH: usize = 3;

/// Why a device tree was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    BadMagic,
    UnsupportedVersion,
    /// A header offset or size points outside the blob, or the structure is cut short.
    Truncated,
    /// The structure block is not a well-formed token stream.
    Malformed,
}

/// The size the header at the start of `header` declares for the whole blob, if `header` holds
/// a valid FDT header. Lets architecture code find out how many bytes to map.
pub fn total_size(header: &[u8]) -> Result<usize, Error> {
    if be32(header, 0).ok_or(Error::Truncated)? != MAGIC {
        return Err(Error::BadMagic);
    }
    let size = be32(header, 4).ok_or(Error::Truncated)?;
    let size = usize::try_from(size).map_err(|_| Error::Truncated)?;
    if size < HEADER_LENGTH {
        return Err(Error::Truncated);
    }
    Ok(size)
}

/// A validated device tree.
#[derive(Debug, Clone, Copy)]
pub struct Fdt<'a> {
    structure: &'a [u8],
    strings: &'a [u8],
    reservations: &'a [u8],
}

impl<'a> Fdt<'a> {
    /// Checks the header of the blob at the start of `blob`, which must hold at least
    /// [`total_size`] bytes.
    pub fn new(blob: &'a [u8]) -> Result<Self, Error> {
        let blob = blob.get(..total_size(blob)?).ok_or(Error::Truncated)?;
        let field = |offset| be32(blob, offset).ok_or(Error::Truncated);
        if field(24)? > SUPPORTED_VERSION || field(20)? < SUPPORTED_VERSION {
            return Err(Error::UnsupportedVersion);
        }
        if !field(16)?.is_multiple_of(8) || !field(8)?.is_multiple_of(4) {
            return Err(Error::Malformed);
        }
        let section = |offset: usize, size: Option<usize>| -> Result<&'a [u8], Error> {
            let start = usize::try_from(field(offset)?).map_err(|_| Error::Truncated)?;
            let section = blob.get(start..).ok_or(Error::Truncated)?;
            match size {
                Some(size) => {
                    let size = usize::try_from(field(size)?).map_err(|_| Error::Truncated)?;
                    section.get(..size).ok_or(Error::Truncated)
                }
                None => Ok(section),
            }
        };
        Ok(Self {
            structure: section(8, Some(36))?,
            strings: section(12, Some(32))?,
            reservations: section(16, None)?,
        })
    }

    /// The memory reservation block's entries: memory the firmware uses and the kernel must not.
    pub fn reservations(&self) -> impl Iterator<Item = PhysicalRange> + 'a {
        self.reservations
            .as_chunks::<16>()
            .0
            .iter()
            .map(|entry| (be64(entry, 0).unwrap_or(0), be64(entry, 8).unwrap_or(0)))
            .take_while(|&(address, size)| address != 0 || size != 0)
            .map(|(address, size)| PhysicalRange::from_start_length(address, size))
    }

    /// Calls `ram` for each range in the `reg` of every `/memory` node (`device_type =
    /// "memory"`, or named `memory` / `memory@...`) and `reserved` for each range in the `reg`
    /// of every `/reserved-memory` child, decoded with the parent's `#address-cells` and
    /// `#size-cells`. Ranges that do not fit in 64 bits are skipped. Disabled nodes (`status`
    /// other than `"okay"`) are still reported as reserved: a reservation is never ignored.
    pub fn memory(
        &self,
        ram: &mut dyn FnMut(PhysicalRange),
        reserved: &mut dyn FnMut(PhysicalRange),
    ) -> Result<(), Error> {
        #[derive(Clone, Copy, Default)]
        struct Node<'a> {
            child_cells: (u32, u32),
            kind: Kind,
            reg: Option<&'a [u8]>,
            is_memory_type: bool,
            disabled: bool,
        }
        #[derive(Clone, Copy, Default, PartialEq, Eq)]
        enum Kind {
            #[default]
            Other,
            Root,
            NamedMemory,
            RootChild,
            ReservedMemory,
            Reserved,
        }

        let mut stack = [Node::default(); MAX_DEPTH];
        let mut depth = 0usize;
        let mut at = 0usize;
        loop {
            let token = be32(self.structure, at).ok_or(Error::Truncated)?;
            at += 4;
            match token {
                FDT_BEGIN_NODE => {
                    let name = cstr(self.structure, at).ok_or(Error::Truncated)?;
                    at = align4(at + name.len() + 1);
                    let parent = match depth.checked_sub(1) {
                        None => None,
                        Some(d) if d < MAX_DEPTH => Some(stack[d].kind),
                        Some(_) => Some(Kind::Other),
                    };
                    let kind = match parent {
                        None => Kind::Root,
                        Some(Kind::Root) => {
                            let base = name.split(|&b| b == b'@').next().unwrap_or(name);
                            match base {
                                b"memory" => Kind::NamedMemory,
                                b"reserved-memory" => Kind::ReservedMemory,
                                _ => Kind::RootChild,
                            }
                        }
                        Some(Kind::ReservedMemory) => Kind::Reserved,
                        Some(_) => Kind::Other,
                    };
                    if depth < MAX_DEPTH {
                        stack[depth] = Node {
                            child_cells: (2, 1),
                            kind,
                            ..Node::default()
                        };
                    }
                    depth += 1;
                }
                FDT_END_NODE => {
                    depth = depth.checked_sub(1).ok_or(Error::Malformed)?;
                    if depth >= MAX_DEPTH {
                        continue;
                    }
                    let node = stack[depth];
                    let cells = match depth.checked_sub(1) {
                        Some(parent) => stack[parent].child_cells,
                        None => continue,
                    };
                    let is_ram = match node.kind {
                        Kind::NamedMemory => true,
                        Kind::RootChild => node.is_memory_type,
                        _ => false,
                    } && !node.disabled;
                    let report: Option<&mut dyn FnMut(PhysicalRange)> = match node.kind {
                        Kind::Reserved => Some(&mut *reserved),
                        _ if is_ram => Some(&mut *ram),
                        _ => None,
                    };
                    if let (Some(report), Some(reg)) = (report, node.reg) {
                        decode_reg(reg, cells, report);
                    }
                }
                FDT_PROP => {
                    let length = be32(self.structure, at).ok_or(Error::Truncated)?;
                    let name_offset = be32(self.structure, at + 4).ok_or(Error::Truncated)?;
                    let length = usize::try_from(length).map_err(|_| Error::Truncated)?;
                    let start = at + 8;
                    let value = start
                        .checked_add(length)
                        .and_then(|end| self.structure.get(start..end))
                        .ok_or(Error::Truncated)?;
                    at = align4(start + length);
                    let name = usize::try_from(name_offset)
                        .ok()
                        .and_then(|offset| cstr(self.strings, offset))
                        .ok_or(Error::Malformed)?;
                    let node = depth
                        .checked_sub(1)
                        .filter(|&d| d < MAX_DEPTH)
                        .map(|d| &mut stack[d]);
                    let Some(node) = node else {
                        continue;
                    };
                    match name {
                        b"#address-cells" => node.child_cells.0 = be32(value, 0).unwrap_or(2),
                        b"#size-cells" => node.child_cells.1 = be32(value, 0).unwrap_or(1),
                        b"reg" => node.reg = Some(value),
                        b"device_type" => node.is_memory_type = value == b"memory\0",
                        b"status" => {
                            node.disabled = value != b"okay\0" && value != b"ok\0";
                        }
                        _ => {}
                    }
                }
                FDT_NOP => {}
                FDT_END => {
                    return if depth == 0 {
                        Ok(())
                    } else {
                        Err(Error::Malformed)
                    };
                }
                _ => return Err(Error::Malformed),
            }
        }
    }
}

impl Fdt<'_> {
    /// Calls `cpu` with the hardware id of every enabled CPU: the first address in the `reg` of
    /// each child of `/cpus` whose `device_type` is `"cpu"` and whose `status` is absent or
    /// `"okay"` (Devicetree Specification v0.4, section 3.8), decoded with `/cpus`'
    /// `#address-cells` (the MPIDR affinity on Arm, the hart id on RISC-V). Other children,
    /// such as `cpu-map`, and ids wider than 64 bits are skipped.
    pub fn cpus(&self, cpu: &mut dyn FnMut(u64)) -> Result<(), Error> {
        #[derive(Clone, Copy, Default)]
        struct Cpu<'a> {
            reg: Option<&'a [u8]>,
            is_cpu_type: bool,
            disabled: bool,
        }
        let mut address_cells = 2u32;
        let mut in_cpus = false;
        let mut child = Cpu::default();
        let mut depth = 0usize;
        let mut at = 0usize;
        loop {
            let token = be32(self.structure, at).ok_or(Error::Truncated)?;
            at += 4;
            match token {
                FDT_BEGIN_NODE => {
                    let name = cstr(self.structure, at).ok_or(Error::Truncated)?;
                    at = align4(at + name.len() + 1);
                    if depth == 1 && name == b"cpus" {
                        in_cpus = true;
                        address_cells = 2;
                    } else if in_cpus && depth == 2 {
                        child = Cpu::default();
                    }
                    depth += 1;
                }
                FDT_END_NODE => {
                    depth = depth.checked_sub(1).ok_or(Error::Malformed)?;
                    if in_cpus && depth == 2 && child.is_cpu_type && !child.disabled {
                        let id = usize::try_from(address_cells)
                            .ok()
                            .and_then(|cells| child.reg?.get(..cells.checked_mul(4)?))
                            .and_then(cells_value);
                        if let Some(id) = id {
                            cpu(id);
                        }
                    } else if in_cpus && depth == 1 {
                        in_cpus = false;
                    }
                }
                FDT_PROP => {
                    let length = be32(self.structure, at).ok_or(Error::Truncated)?;
                    let name_offset = be32(self.structure, at + 4).ok_or(Error::Truncated)?;
                    let length = usize::try_from(length).map_err(|_| Error::Truncated)?;
                    let start = at + 8;
                    let value = start
                        .checked_add(length)
                        .and_then(|end| self.structure.get(start..end))
                        .ok_or(Error::Truncated)?;
                    at = align4(start + length);
                    if !in_cpus {
                        continue;
                    }
                    let name = usize::try_from(name_offset)
                        .ok()
                        .and_then(|offset| cstr(self.strings, offset))
                        .ok_or(Error::Malformed)?;
                    match (depth, name) {
                        (2, b"#address-cells") => address_cells = be32(value, 0).unwrap_or(2),
                        (3, b"reg") => child.reg = Some(value),
                        (3, b"device_type") => child.is_cpu_type = value == b"cpu\0",
                        (3, b"status") => {
                            child.disabled = value != b"okay\0" && value != b"ok\0";
                        }
                        _ => {}
                    }
                }
                FDT_NOP => {}
                FDT_END => {
                    return if depth == 0 {
                        Ok(())
                    } else {
                        Err(Error::Malformed)
                    };
                }
                _ => return Err(Error::Malformed),
            }
        }
    }
}

impl<'a> Fdt<'a> {
    /// Calls `property` with the name and value of each property of `/chosen`, the node where
    /// firmware passes the kernel its parameters (Devicetree Specification v0.4, section 3.6).
    pub fn chosen(&self, property: &mut dyn FnMut(&'a [u8], &'a [u8])) -> Result<(), Error> {
        let mut in_chosen = false;
        let mut depth = 0usize;
        let mut at = 0usize;
        loop {
            let token = be32(self.structure, at).ok_or(Error::Truncated)?;
            at += 4;
            match token {
                FDT_BEGIN_NODE => {
                    let name = cstr(self.structure, at).ok_or(Error::Truncated)?;
                    at = align4(at + name.len() + 1);
                    if depth == 1 && name == b"chosen" {
                        in_chosen = true;
                    }
                    depth += 1;
                }
                FDT_END_NODE => {
                    depth = depth.checked_sub(1).ok_or(Error::Malformed)?;
                    if depth == 1 {
                        in_chosen = false;
                    }
                }
                FDT_PROP => {
                    let length = be32(self.structure, at).ok_or(Error::Truncated)?;
                    let name_offset = be32(self.structure, at + 4).ok_or(Error::Truncated)?;
                    let length = usize::try_from(length).map_err(|_| Error::Truncated)?;
                    let start = at + 8;
                    let value = start
                        .checked_add(length)
                        .and_then(|end| self.structure.get(start..end))
                        .ok_or(Error::Truncated)?;
                    at = align4(start + length);
                    if !(in_chosen && depth == 2) {
                        continue;
                    }
                    let name = usize::try_from(name_offset)
                        .ok()
                        .and_then(|offset| cstr(self.strings, offset))
                        .ok_or(Error::Malformed)?;
                    property(name, value);
                }
                FDT_NOP => {}
                FDT_END => {
                    return if depth == 0 {
                        Ok(())
                    } else {
                        Err(Error::Malformed)
                    };
                }
                _ => return Err(Error::Malformed),
            }
        }
    }
}

const PLIC_COMPATIBLES: [&[u8]; 2] = [b"riscv,plic0", b"sifive,plic-1.0.0"];

const SUPERVISOR_EXTERNAL_INTERRUPT: u32 = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    BeginNode(&'a [u8]),
    EndNode,
    Property(&'a [u8], &'a [u8]),
}

impl<'a> Fdt<'a> {
    fn tokens(&self) -> impl Iterator<Item = Result<Token<'a>, Error>> + 'a {
        let (structure, strings) = (self.structure, self.strings);
        let mut at = 0usize;
        let mut done = false;
        core::iter::from_fn(move || {
            while !done {
                let next = (|| {
                    let token = be32(structure, at).ok_or(Error::Truncated)?;
                    at += 4;
                    match token {
                        FDT_BEGIN_NODE => {
                            let name = cstr(structure, at).ok_or(Error::Truncated)?;
                            at = align4(at + name.len() + 1);
                            Ok(Some(Token::BeginNode(name)))
                        }
                        FDT_END_NODE => Ok(Some(Token::EndNode)),
                        FDT_PROP => {
                            let length = be32(structure, at).ok_or(Error::Truncated)?;
                            let name_offset = be32(structure, at + 4).ok_or(Error::Truncated)?;
                            let length = usize::try_from(length).map_err(|_| Error::Truncated)?;
                            let start = at + 8;
                            let value = start
                                .checked_add(length)
                                .and_then(|end| structure.get(start..end))
                                .ok_or(Error::Truncated)?;
                            at = align4(start + length);
                            let name = usize::try_from(name_offset)
                                .ok()
                                .and_then(|offset| cstr(strings, offset))
                                .ok_or(Error::Malformed)?;
                            Ok(Some(Token::Property(name, value)))
                        }
                        FDT_NOP => Ok(None),
                        FDT_END => {
                            done = true;
                            Ok(None)
                        }
                        _ => Err(Error::Malformed),
                    }
                })();
                match next {
                    Ok(Some(token)) => return Some(Ok(token)),
                    Ok(None) => {}
                    Err(error) => {
                        done = true;
                        return Some(Err(error));
                    }
                }
            }
            None
        })
    }

    /// The index of hart `hart`'s supervisor-mode context in the first RISC-V PLIC the tree
    /// describes (`compatible` `"riscv,plic0"` or `"sifive,plic-1.0.0"`), or `None` when there is
    /// no PLIC or it does not interrupt that hart in supervisor mode. The PLIC's
    /// `interrupts-extended` lists one (interrupt-controller phandle, cause) pair per context, in
    /// context order; the hart's is the pair naming the `interrupt-controller` child of the
    /// `/cpus` node whose `reg` is `hart`, with cause 9, the supervisor external interrupt (RISC-V
    /// PLIC binding; a hart's local interrupt controller has `#interrupt-cells` = 1).
    pub fn plic_supervisor_context(&self, hart: u64) -> Result<Option<usize>, Error> {
        let mut depth = 0usize;
        let mut in_cpus = false;
        let mut cpus_address_cells = 2u32;
        let mut cpu_is_hart = false;
        let mut in_hart_controller = false;
        let mut hart_controller = None;
        let mut node_is_plic = false;
        let mut node_contexts = None;
        let mut plic_contexts: Option<&[u8]> = None;
        for token in self.tokens() {
            let finish_node =
                |is_plic: bool, contexts: Option<&'a [u8]>, found: &mut Option<&'a [u8]>| {
                    if is_plic && found.is_none() {
                        *found = contexts;
                    }
                };
            match token? {
                Token::BeginNode(name) => {
                    finish_node(node_is_plic, node_contexts, &mut plic_contexts);
                    (node_is_plic, node_contexts) = (false, None);
                    match depth {
                        1 => in_cpus = name == b"cpus",
                        2 if in_cpus => cpu_is_hart = false,
                        3 if in_cpus => {
                            in_hart_controller =
                                cpu_is_hart && name.starts_with(b"interrupt-controller");
                        }
                        _ => {}
                    }
                    depth += 1;
                }
                Token::EndNode => {
                    finish_node(node_is_plic, node_contexts, &mut plic_contexts);
                    (node_is_plic, node_contexts) = (false, None);
                    depth = depth.checked_sub(1).ok_or(Error::Malformed)?;
                    if depth == 3 {
                        in_hart_controller = false;
                    }
                }
                Token::Property(name, value) => {
                    match (in_cpus, depth, name) {
                        (true, 2, b"#address-cells") => {
                            cpus_address_cells = be32(value, 0).unwrap_or(2);
                        }
                        (true, 3, b"reg") => {
                            cpu_is_hart = usize::try_from(cpus_address_cells)
                                .ok()
                                .and_then(|cells| value.get(..cells.checked_mul(4)?))
                                .and_then(cells_value)
                                == Some(hart);
                        }
                        (true, 4, b"phandle") if in_hart_controller => {
                            hart_controller = be32(value, 0);
                        }
                        _ => {}
                    }
                    match name {
                        b"compatible" => {
                            node_is_plic = value
                                .split(|&byte| byte == 0)
                                .any(|string| PLIC_COMPATIBLES.contains(&string));
                        }
                        b"interrupts-extended" => node_contexts = Some(value),
                        _ => {}
                    }
                }
            }
        }
        if depth != 0 {
            return Err(Error::Malformed);
        }
        let (Some(contexts), Some(controller)) = (plic_contexts, hart_controller) else {
            return Ok(None);
        };
        Ok(contexts.as_chunks::<8>().0.iter().position(|pair| {
            be32(pair, 0) == Some(controller)
                && be32(pair, 4) == Some(SUPERVISOR_EXTERNAL_INTERRUPT)
        }))
    }
}

/// The kernel command line in `/chosen/bootargs` of the tree at the start of `blob`, up to its
/// first NUL; `None` without one, or for a tree that is invalid or malformed anywhere.
pub fn boot_arguments(blob: &[u8]) -> Option<&[u8]> {
    let tree = Fdt::new(blob).ok()?;
    let mut found = None;
    tree.chosen(&mut |name, value| {
        if name == b"bootargs" && found.is_none() {
            found = Some(value);
        }
    })
    .ok()?;
    let value = found?;
    let end = value
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(value.len());
    value.get(..end)
}

const SEED_PROPERTIES: [(&[u8], SeedSource); 2] = [
    (b"rng-seed", SeedSource::DeviceTreeRngSeed),
    (b"kaslr-seed", SeedSource::DeviceTreeKaslrSeed),
];

const MAX_SEEDS: usize = 4;

/// Hands each seed in `/chosen` of the tree at the start of `blob` (`rng-seed`, `kaslr-seed`)
/// to `seed` with its source, then removes it from the tree: the whole property (its token,
/// length, name and padded value) is overwritten with `FDT_NOP` tokens,
/// which every reader skips (Devicetree Specification v0.4, section 5.4.1). So nothing that
/// reads the tree later, a kernel started after this one included, sees the seed, or sees an
/// empty one it might trust. Returns how many it took. A tree that is invalid or malformed
/// anywhere is left as it is.
pub fn take_seeds(
    blob: &mut [u8],
    seed: &mut dyn FnMut(SeedSource, &[u8]),
) -> Result<usize, Error> {
    let mut found = [None; MAX_SEEDS];
    {
        let base = blob.as_ptr().addr();
        let tree = Fdt::new(blob)?;
        let mut count = 0;
        tree.chosen(&mut |name, value| {
            let source = SEED_PROPERTIES
                .iter()
                .find_map(|&(seed_name, source)| (seed_name == name).then_some(source));
            if let Some(source) = source
                && count < MAX_SEEDS
            {
                found[count] = Some((source, value.as_ptr().addr() - base, value.len()));
                count += 1;
            }
        })?;
    }
    let mut taken = 0;
    for (source, start, length) in found.into_iter().flatten() {
        let value = start..start + length;
        seed(source, &blob[value]);
        let property = start - 12..align4(start + length);
        for word in blob[property].as_chunks_mut::<4>().0 {
            *word = FDT_NOP.to_be_bytes();
        }
        taken += 1;
    }
    Ok(taken)
}

fn decode_reg(
    reg: &[u8],
    (address_cells, size_cells): (u32, u32),
    report: &mut dyn FnMut(PhysicalRange),
) {
    let (Ok(address_cells), Ok(size_cells)) =
        (usize::try_from(address_cells), usize::try_from(size_cells))
    else {
        return;
    };
    let entry = (address_cells + size_cells) * 4;
    if entry == 0 {
        return;
    }
    for pair in reg.chunks_exact(entry) {
        let (address, size) = pair.split_at(address_cells * 4);
        if let (Some(address), Some(size)) = (cells_value(address), cells_value(size)) {
            report(PhysicalRange::from_start_length(address, size));
        }
    }
}

fn cells_value(cells: &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for cell in cells.as_chunks::<4>().0 {
        if value >> 32 != 0 {
            return None;
        }
        value = value << 32 | u64::from(u32::from_be_bytes(*cell));
    }
    Some(value)
}

fn cstr(bytes: &[u8], offset: usize) -> Option<&[u8]> {
    let rest = bytes.get(offset..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    Some(&rest[..end])
}

const fn align4(offset: usize) -> usize {
    (offset + 3) & !3
}

fn be32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn be64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        bytes.get(offset..offset.checked_add(8)?)?.try_into().ok()?,
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[derive(Default)]
    pub(crate) struct Builder {
        structure: Vec<u8>,
        strings: Vec<u8>,
        reservations: Vec<(u64, u64)>,
    }

    impl Builder {
        pub(crate) fn begin(&mut self, name: &str) -> &mut Self {
            self.token(FDT_BEGIN_NODE);
            self.structure.extend_from_slice(name.as_bytes());
            self.structure.push(0);
            self.pad();
            self
        }
        pub(crate) fn end(&mut self) -> &mut Self {
            self.token(FDT_END_NODE);
            self
        }
        pub(crate) fn prop(&mut self, name: &str, value: &[u8]) -> &mut Self {
            let offset = self.strings.len() as u32;
            self.strings.extend_from_slice(name.as_bytes());
            self.strings.push(0);
            self.token(FDT_PROP);
            self.token(value.len() as u32);
            self.token(offset);
            self.structure.extend_from_slice(value);
            self.pad();
            self
        }
        pub(crate) fn cells(&mut self, name: &str, cells: &[u32]) -> &mut Self {
            let value: Vec<u8> = cells.iter().flat_map(|c| c.to_be_bytes()).collect();
            self.prop(name, &value)
        }
        fn token(&mut self, token: u32) {
            self.structure.extend_from_slice(&token.to_be_bytes());
        }
        fn pad(&mut self) {
            while !self.structure.len().is_multiple_of(4) {
                self.structure.push(0);
            }
        }
        pub(crate) fn build(&mut self) -> Vec<u8> {
            self.token(FDT_END);
            let reservations_offset = HEADER_LENGTH;
            let mut reservations = Vec::new();
            for &(a, s) in self.reservations.iter().chain(&[(0, 0)]) {
                reservations.extend_from_slice(&a.to_be_bytes());
                reservations.extend_from_slice(&s.to_be_bytes());
            }
            let structure_offset = reservations_offset + reservations.len();
            let strings_offset = structure_offset + self.structure.len();
            let total = strings_offset + self.strings.len();
            let header = [
                MAGIC,
                total as u32,
                structure_offset as u32,
                strings_offset as u32,
                reservations_offset as u32,
                17,
                16,
                0,
                self.strings.len() as u32,
                self.structure.len() as u32,
            ];
            let mut blob: Vec<u8> = header.iter().flat_map(|w| w.to_be_bytes()).collect();
            blob.extend_from_slice(&reservations);
            blob.extend_from_slice(&self.structure);
            blob.extend_from_slice(&self.strings);
            blob
        }
    }

    fn memory_of(blob: &[u8]) -> Result<(Vec<PhysicalRange>, Vec<PhysicalRange>), Error> {
        let fdt = Fdt::new(blob)?;
        let (mut ram, mut reserved) = (Vec::new(), Vec::new());
        fdt.memory(&mut |r| ram.push(r), &mut |r| reserved.push(r))?;
        reserved.extend(fdt.reservations());
        Ok((ram, reserved))
    }

    fn range(start: u64, length: u64) -> PhysicalRange {
        PhysicalRange::from_start_length(start, length)
    }

    fn qemu_like() -> Vec<u8> {
        let mut b = Builder::default();
        b.reservations.push((0x8700_0000, 0x1000));
        b.begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("reserved-memory")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .prop("ranges", &[])
            .begin("mmode_resv0@80000000")
            .cells("reg", &[0, 0x8000_0000, 0, 0x4_0000])
            .prop("no-map", &[])
            .end()
            .end()
            .begin("memory@80000000")
            .prop("device_type", b"memory\0")
            .cells("reg", &[0, 0x8000_0000, 0, 0x800_0000])
            .end()
            .begin("cpus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[0])
            .begin("cpu@0")
            .prop("device_type", b"cpu\0")
            .cells("reg", &[0])
            .end()
            .end()
            .end();
        b.build()
    }

    fn with_plic(plic_first: bool, compatible: &[u8]) -> Vec<u8> {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2]);
        let plic = |b: &mut Builder| {
            b.begin("soc")
                .begin("plic@c000000")
                .cells("interrupts-extended", &[3, 11, 3, 9, 5, 11, 5, 9])
                .prop("compatible", compatible)
                .end()
                .end();
        };
        if plic_first {
            plic(&mut b);
        }
        b.begin("cpus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[0]);
        for (hart, phandle) in [(0u32, 3u32), (1, 5)] {
            b.begin(&format!("cpu@{hart}"))
                .prop("device_type", b"cpu\0")
                .cells("reg", &[hart])
                .begin("interrupt-controller")
                .cells("#interrupt-cells", &[1])
                .cells("phandle", &[phandle])
                .end()
                .end();
        }
        b.end();
        if !plic_first {
            plic(&mut b);
        }
        b.end();
        b.build()
    }

    fn plic_context(blob: &[u8], hart: u64) -> Result<Option<usize>, Error> {
        Fdt::new(blob)?.plic_supervisor_context(hart)
    }

    #[test]
    fn finds_each_harts_supervisor_context_in_the_plic() {
        let blob = with_plic(false, b"sifive,plic-1.0.0\0riscv,plic0\0");
        assert_eq!(plic_context(&blob, 0), Ok(Some(1)));
        assert_eq!(plic_context(&blob, 1), Ok(Some(3)));
        assert_eq!(plic_context(&blob, 2), Ok(None));
    }

    #[test]
    fn the_plic_may_come_before_the_cpus() {
        let blob = with_plic(true, b"riscv,plic0\0");
        assert_eq!(plic_context(&blob, 1), Ok(Some(3)));
    }

    #[test]
    fn a_tree_without_a_plic_has_no_context() {
        assert_eq!(
            plic_context(&with_plic(false, b"riscv,aplic\0"), 0),
            Ok(None)
        );
        assert_eq!(plic_context(&qemu_like(), 0), Ok(None));
    }

    #[test]
    fn plic_lookup_rejects_malformed_structure_without_panicking() {
        let mut blob = with_plic(false, b"riscv,plic0\0");
        let end = blob.len() - b"#address-cells\0".len();
        blob.truncate(end);
        assert!(plic_context(&blob, 0).is_err());
    }

    #[test]
    fn finds_ram_and_every_kind_of_reservation() {
        let blob = qemu_like();
        assert_eq!(total_size(&blob), Ok(blob.len()));
        let (ram, reserved) = memory_of(&blob).unwrap();
        assert_eq!(ram, [range(0x8000_0000, 0x800_0000)]);
        assert_eq!(
            reserved,
            [range(0x8000_0000, 0x4_0000), range(0x8700_0000, 0x1000)]
        );
    }

    #[test]
    fn decodes_one_cell_addresses_and_several_ranges() {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .begin("memory")
            .prop("device_type", b"memory\0")
            .cells("reg", &[0x4000_0000, 0x1000_0000, 0x6000_0000, 0x2000])
            .end()
            .end();
        let (ram, _) = memory_of(&b.build()).unwrap();
        assert_eq!(
            ram,
            [range(0x4000_0000, 0x1000_0000), range(0x6000_0000, 0x2000)]
        );
    }

    #[test]
    fn default_cells_are_two_and_one() {
        let mut b = Builder::default();
        b.begin("")
            .begin("ram@1")
            .prop("device_type", b"memory\0")
            .cells("reg", &[1, 0, 0x1000])
            .end()
            .end();
        let (ram, _) = memory_of(&b.build()).unwrap();
        assert_eq!(ram, [range(1 << 32, 0x1000)]);
    }

    #[test]
    fn ignores_nested_and_disabled_memory_and_other_device_types() {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .begin("soc")
            .begin("memory@0")
            .prop("device_type", b"memory\0")
            .cells("reg", &[0, 0x1000])
            .end()
            .end()
            .begin("memory@2000")
            .prop("status", b"disabled\0")
            .cells("reg", &[0x2000, 0x1000])
            .end()
            .begin("cpu@0")
            .prop("device_type", b"cpu\0")
            .cells("reg", &[0, 0x1000])
            .end()
            .end();
        let (ram, reserved) = memory_of(&b.build()).unwrap();
        assert!(ram.is_empty() && reserved.is_empty());
    }

    #[test]
    fn disabled_reservations_still_count() {
        let mut b = Builder::default();
        b.begin("")
            .begin("reserved-memory")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .begin("fw@0")
            .prop("status", b"disabled\0")
            .cells("reg", &[0x1000, 0x1000])
            .end()
            .end()
            .end();
        let (_, reserved) = memory_of(&b.build()).unwrap();
        assert_eq!(reserved, [range(0x1000, 0x1000)]);
    }

    #[test]
    fn skips_values_wider_than_64_bits() {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[3])
            .cells("#size-cells", &[1])
            .begin("memory@0")
            .cells("reg", &[1, 0, 0, 0x1000, 0, 0, 0x2000, 0x1000])
            .end()
            .end();
        let (ram, _) = memory_of(&b.build()).unwrap();
        assert_eq!(ram, [range(0x2000, 0x1000)]);
    }

    #[test]
    fn rejects_bad_headers() {
        let blob = qemu_like();
        let mut bad = blob.clone();
        bad[0] = 0;
        assert_eq!(Fdt::new(&bad).err(), Some(Error::BadMagic));
        assert_eq!(
            Fdt::new(&blob[..blob.len() - 1]).err(),
            Some(Error::Truncated)
        );
        assert_eq!(Fdt::new(&blob[..20]).err(), Some(Error::Truncated));
        let mut old = blob.clone();
        old[20..24].copy_from_slice(&16u32.to_be_bytes());
        assert_eq!(Fdt::new(&old).err(), Some(Error::UnsupportedVersion));
        let mut misaligned = blob.clone();
        misaligned[16..20].copy_from_slice(&44u32.to_be_bytes());
        assert_eq!(Fdt::new(&misaligned).err(), Some(Error::Malformed));
        let mut misaligned = blob.clone();
        let structure = be32(&blob, 8).unwrap() + 2;
        misaligned[8..12].copy_from_slice(&structure.to_be_bytes());
        assert_eq!(Fdt::new(&misaligned).err(), Some(Error::Malformed));
        let mut future = blob.clone();
        future[24..28].copy_from_slice(&18u32.to_be_bytes());
        assert_eq!(Fdt::new(&future).err(), Some(Error::UnsupportedVersion));
        let mut past_end = blob;
        past_end[8..12].copy_from_slice(&0xffff_fff0u32.to_be_bytes());
        assert_eq!(Fdt::new(&past_end).err(), Some(Error::Truncated));
    }

    #[test]
    fn rejects_malformed_structure_without_panicking() {
        let blob = qemu_like();
        let fdt = Fdt::new(&blob).unwrap();
        let structure_offset = be32(&blob, 8).unwrap() as usize;
        let structure_size = be32(&blob, 36).unwrap() as usize;
        for cut in 0..structure_size {
            let short = Fdt {
                structure: &fdt.structure[..cut],
                ..fdt
            };
            assert!(short.memory(&mut |_| {}, &mut |_| {}).is_err());
        }
        for at in structure_offset..structure_offset + structure_size {
            for value in [0u8, 1, 2, 3, 9, 0x7f, 0xff] {
                let mut corrupt = blob.clone();
                corrupt[at] = value;
                if let Ok(fdt) = Fdt::new(&corrupt) {
                    let _ = fdt.memory(&mut |_| {}, &mut |_| {});
                }
            }
        }
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1]);
        for _ in 0..MAX_DEPTH + 10 {
            b.begin("n").cells("reg", &[0, 0x1000]);
        }
        for _ in 0..MAX_DEPTH + 10 {
            b.end();
        }
        b.begin("memory@0")
            .cells("reg", &[0x4000, 0x1000])
            .end()
            .end();
        let (ram, _) = memory_of(&b.build()).unwrap();
        assert_eq!(ram, [range(0x4000, 0x1000)]);
        let mut b = Builder::default();
        b.end();
        assert_eq!(memory_of(&b.build()).err(), Some(Error::Malformed));
    }

    fn cpus_of(blob: &[u8]) -> Result<Vec<u64>, Error> {
        let mut ids = Vec::new();
        Fdt::new(blob)?.cpus(&mut |id| ids.push(id))?;
        Ok(ids)
    }

    #[test]
    fn finds_enabled_cpus_in_order() {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[2])
            .begin("cpus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[0]);
        for hart in [0u32, 1, 2, 3] {
            b.begin(&format!("cpu@{hart}"))
                .prop("device_type", b"cpu\0")
                .cells("reg", &[hart])
                .prop(
                    "status",
                    if hart == 2 {
                        b"disabled\0" as &[u8]
                    } else {
                        b"okay\0"
                    },
                )
                .begin("interrupt-controller")
                .cells("reg", &[99])
                .end()
                .end();
        }
        b.begin("cpu-map")
            .begin("cluster0")
            .begin("core0")
            .cells("cpu", &[1])
            .end()
            .end()
            .end()
            .end()
            .begin("memory@80000000")
            .prop("device_type", b"memory\0")
            .end()
            .end();
        assert_eq!(cpus_of(&b.build()), Ok(vec![0, 1, 3]));
    }

    #[test]
    fn decodes_two_cell_cpu_ids_and_ignores_cpus_outside_cpus() {
        let mut b = Builder::default();
        b.begin("")
            .begin("soc")
            .begin("cpus")
            .begin("cpu@7")
            .prop("device_type", b"cpu\0")
            .cells("reg", &[0, 7])
            .end()
            .end()
            .end()
            .begin("cpus")
            .cells("#address-cells", &[2])
            .begin("cpu@0")
            .prop("device_type", b"cpu\0")
            .cells("reg", &[0, 0])
            .end()
            .begin("cpu@100000001")
            .prop("device_type", b"cpu\0")
            .cells("reg", &[1, 1])
            .end()
            .begin("cpu@bad")
            .prop("device_type", b"cpu\0")
            .cells("reg", &[5])
            .end()
            .begin("not-a-cpu@2")
            .cells("reg", &[0, 2])
            .end()
            .end()
            .end();
        assert_eq!(cpus_of(&b.build()), Ok(vec![0, 0x1_0000_0001]));
    }

    #[test]
    fn cpus_walker_rejects_malformed_structure_without_panicking() {
        let mut b = Builder::default();
        b.end();
        assert_eq!(cpus_of(&b.build()), Err(Error::Malformed));
        let mut b = Builder::default();
        b.begin("").begin("cpus");
        assert_eq!(cpus_of(&b.build()), Err(Error::Malformed));
    }

    fn with_seeds() -> Vec<u8> {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("chosen")
            .prop("rng-seed", &[0xa5; 31])
            .prop("bootargs", b"console=ttyS0\0")
            .prop("kaslr-seed", &[0x5a; 8])
            .begin("nested")
            .prop("rng-seed", &[0x77; 4])
            .end()
            .end()
            .begin("memory@80000000")
            .prop("device_type", b"memory\0")
            .cells("reg", &[0, 0x8000_0000, 0, 0x800_0000])
            .end()
            .end();
        b.build()
    }

    fn chosen_of(blob: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut properties = Vec::new();
        Fdt::new(blob)
            .unwrap()
            .chosen(&mut |name, value| properties.push((name.to_vec(), value.to_vec())))
            .unwrap();
        properties
    }

    #[test]
    fn chosen_lists_only_its_own_properties() {
        let names: Vec<_> = chosen_of(&with_seeds())
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, [&b"rng-seed"[..], b"bootargs", b"kaslr-seed"]);
    }

    fn two_uarts(stdout: &[u8]) -> Vec<u8> {
        let reg = |address: u64| {
            let mut bytes = address.to_be_bytes().to_vec();
            bytes.extend_from_slice(&0x1000u64.to_be_bytes());
            bytes
        };
        let mut b = Builder::default();
        b.begin("")
            .prop("#address-cells", &2u32.to_be_bytes())
            .prop("#size-cells", &2u32.to_be_bytes())
            .begin("aliases")
            .prop("serial1", b"/pl011@9040000\0")
            .end()
            .begin("chosen")
            .prop("stdout-path", stdout)
            .end()
            .begin("pl011@9000000")
            .prop("compatible", b"arm,pl011\0arm,primecell\0")
            .prop("reg", &reg(0x900_0000))
            .end()
            .begin("pl011@9040000")
            .prop("compatible", b"arm,pl011\0arm,primecell\0")
            .prop("reg", &reg(0x904_0000))
            .end()
            .end();
        b.build()
    }

    #[test]
    fn the_console_is_the_uart_stdout_path_names_through_an_alias_or_a_path() {
        assert_eq!(pl011(&two_uarts(b"serial1:115200n8\0")), Some(0x904_0000));
        assert_eq!(pl011(&two_uarts(b"/pl011@9040000\0")), Some(0x904_0000));
        assert_eq!(
            pl011(&two_uarts(b"/pl011@9000000:115200\0")),
            Some(0x900_0000)
        );
        assert_eq!(pl011(&two_uarts(b"serial7\0")), Some(0x900_0000));
        let tree = two_uarts(b"serial1\0");
        let fdt = Fdt::new(&tree).unwrap();
        assert_eq!(fdt.stdout_path(), Some(&b"/pl011@9040000"[..]));
        assert_eq!(
            fdt.property_at(b"/aliases", b"serial1"),
            Some(&b"/pl011@9040000\0"[..])
        );
        assert_eq!(fdt.property_at(b"/chosen", b"bootargs"), None);
    }

    #[test]
    fn the_command_line_is_chosen_s_bootargs_up_to_its_nul() {
        assert_eq!(boot_arguments(&with_seeds()), Some(&b"console=ttyS0"[..]));
        let mut b = Builder::default();
        b.begin("")
            .begin("chosen")
            .prop("bootargs", b"eggos.mcp_allow=write")
            .end()
            .begin("other")
            .prop("bootargs", b"not this")
            .end()
            .end();
        assert_eq!(
            boot_arguments(&b.build()),
            Some(&b"eggos.mcp_allow=write"[..])
        );
        let mut b = Builder::default();
        b.begin("")
            .begin("chosen")
            .prop("stdout-path", b"x\0")
            .end()
            .end();
        assert_eq!(boot_arguments(&b.build()), None);
        let mut b = Builder::default();
        b.begin("").begin("chosen").prop("bootargs", b"cut");
        assert_eq!(boot_arguments(&b.build()), None);
        assert_eq!(boot_arguments(b"not a tree"), None);
    }

    #[test]
    fn seeds_are_handed_over_then_removed_from_the_tree() {
        let mut blob = with_seeds();
        let mut seeds = Vec::new();
        let taken = take_seeds(&mut blob, &mut |source, bytes| {
            seeds.push((source, bytes.to_vec()));
        });
        assert_eq!(taken, Ok(2));
        assert_eq!(
            seeds,
            [
                (SeedSource::DeviceTreeRngSeed, vec![0xa5; 31]),
                (SeedSource::DeviceTreeKaslrSeed, vec![0x5a; 8]),
            ]
        );
        assert_eq!(
            chosen_of(&blob),
            [(b"bootargs".to_vec(), b"console=ttyS0\0".to_vec())]
        );
        assert_eq!(
            memory_of(&blob).unwrap().0,
            [range(0x8000_0000, 0x800_0000)]
        );
        assert!(
            !blob
                .windows(8)
                .any(|bytes| bytes == [0xa5; 8] || bytes == [0x5a; 8])
        );
        assert!(blob.windows(4).any(|bytes| bytes == [0x77; 4]));
        assert_eq!(
            take_seeds(&mut blob, &mut |_, _| panic!("no seed left")),
            Ok(0)
        );
    }

    #[test]
    fn a_simple_framebuffer_gives_its_memory_size_stride_and_pixel_order() {
        let tree = |format: &[u8], status: &[u8]| {
            let mut b = Builder::default();
            b.begin("")
                .cells("#address-cells", &[2])
                .cells("#size-cells", &[2])
                .begin("chosen")
                .cells("#address-cells", &[2])
                .cells("#size-cells", &[2])
                .prop("ranges", &[])
                .begin("framebuffer@9e000000")
                .prop("compatible", b"simple-framebuffer\0")
                .cells("reg", &[0, 0x9e00_0000, 0, 0x7f_8000])
                .cells("width", &[1920])
                .cells("height", &[1080])
                .cells("stride", &[7680])
                .prop("format", format)
                .prop("status", status)
                .end()
                .end()
                .end();
            b.build()
        };
        let framebuffer = simple_framebuffer(&tree(b"x8r8g8b8\0", b"okay\0")).unwrap();
        assert_eq!(framebuffer.address, 0x9e00_0000);
        assert_eq!(framebuffer.size, 0x7f_8000);
        assert_eq!((framebuffer.width, framebuffer.height), (1920, 1080));
        assert_eq!(framebuffer.stride_pixels, 1920);
        assert_eq!(framebuffer.format, crate::handoff::pixel_format::BGRX);
        assert!(framebuffer.is_usable());
        assert_eq!(
            simple_framebuffer(&tree(b"r5g6b5\0", b"okay\0")).map(|framebuffer| framebuffer.format),
            Some(crate::handoff::pixel_format::RGB565)
        );
        assert_eq!(simple_framebuffer(&tree(b"r8g8b8\0", b"okay\0")), None);
        assert_eq!(
            simple_framebuffer(&tree(b"x8r8g8b8\0", b"disabled\0")),
            None
        );
    }

    #[test]
    fn a_malformed_tree_keeps_its_seeds() {
        let mut b = Builder::default();
        b.begin("").begin("chosen").prop("rng-seed", &[0xa5; 32]);
        let mut blob = b.build();
        let before = blob.clone();
        assert_eq!(
            take_seeds(&mut blob, &mut |_, _| panic!("not handed over")),
            Err(Error::Malformed)
        );
        assert_eq!(blob, before);
    }
}

/// The GIC a device tree describes (D253): its version (2 or 3), the distributor, and the GICv2
/// CPU interface or the GICv3 redistributors, as physical ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeGic {
    pub version: u8,
    pub distributor: (u64, u64),
    pub second: (u64, u64),
}

/// The first enabled GIC node of `blob`.
pub fn gic(blob: &[u8]) -> Option<TreeGic> {
    const GIC_V3: &[u8] = b"arm,gic-v3";
    const GIC_V2: [&[u8]; 4] = [
        b"arm,cortex-a15-gic",
        b"arm,gic-400",
        b"arm,cortex-a9-gic",
        b"arm,cortex-a7-gic",
    ];
    let tree = Fdt::new(blob).ok()?;
    tree.nodes().map_while(Result::ok).find_map(|node| {
        let version = if node.is_compatible(GIC_V3) {
            3
        } else if GIC_V2.iter().any(|name| node.is_compatible(name)) {
            2
        } else {
            return None;
        };
        let mut reg = node.reg_entries();
        Some(TreeGic {
            version,
            distributor: reg.next()?,
            second: reg.next()?,
        })
    })
}

/// The supervisor-level RISC-V APLIC of `blob` in MSI delivery mode (D532): the enabled
/// `riscv,aplic` node with an `msi-parent` and no child domains; its registers' physical
/// address and size.
pub fn supervisor_aplic(blob: &[u8]) -> Option<(u64, u64)> {
    const APLIC: &[u8] = b"riscv,aplic";
    let tree = Fdt::new(blob).ok()?;
    tree.nodes()
        .map_while(Result::ok)
        .find(|node| {
            node.enabled
                && node.is_compatible(APLIC)
                && node.msi_parent.is_some()
                && node.aia_children.is_empty()
        })
        .and_then(|node| node.reg_entries().next())
}

/// The supervisor-level APLIC in direct mode that `blob` describes (D555): an enabled
/// `riscv,aplic` with no `msi-parent` and no child domains, which signals the harts itself; its
/// registers' address and length.
pub fn supervisor_direct_aplic(blob: &[u8]) -> Option<(u64, u64)> {
    const APLIC: &[u8] = b"riscv,aplic";
    let tree = Fdt::new(blob).ok()?;
    tree.nodes()
        .map_while(Result::ok)
        .find(|node| {
            node.enabled
                && node.is_compatible(APLIC)
                && node.msi_parent.is_none()
                && node.aia_children.is_empty()
                && !node.interrupts_extended.is_empty()
        })
        .and_then(|node| node.reg_entries().next())
}

/// The supervisor-level IMSICs' first interrupt file that `blob` describes (D555): the
/// registers of the enabled `riscv,imsics` node a supervisor APLIC names as its `msi-parent`.
/// Hart `n`'s file is 4 KiB after the previous one's.
pub fn supervisor_imsic_base(blob: &[u8]) -> Option<u64> {
    const APLIC: &[u8] = b"riscv,aplic";
    const IMSICS: &[u8] = b"riscv,imsics";
    let tree = Fdt::new(blob).ok()?;
    let parent = tree
        .nodes()
        .map_while(Result::ok)
        .find(|node| node.enabled && node.is_compatible(APLIC) && node.aia_children.is_empty())
        .and_then(|node| node.msi_parent)?;
    tree.nodes()
        .map_while(Result::ok)
        .find(|node| node.enabled && node.is_compatible(IMSICS) && node.phandle == Some(parent))
        .and_then(|node| node.reg_entries().next())
        .map(|(address, _)| address)
}

/// The framebuffer the firmware lit that `blob` describes as an enabled `simple-framebuffer`
/// (D542), as m1n1 on Apple silicon and U-Boot on other Arm and RISC-V boards leave it: its
/// memory, size in pixels, stride and pixel order; `None` when there is none or its pixels are
/// not 32-bit `a8r8g8b8`, `x8r8g8b8`, `a8b8g8r8` or `x8b8g8r8`, or 16-bit `r5g6b5` (D620).
pub fn simple_framebuffer(blob: &[u8]) -> Option<crate::handoff::Framebuffer> {
    use crate::handoff::pixel_format;
    const SIMPLE_FRAMEBUFFER: &[u8] = b"simple-framebuffer";
    let tree = Fdt::new(blob).ok()?;
    let node = tree
        .nodes()
        .map_while(Result::ok)
        .find(|node| node.enabled && node.is_compatible(SIMPLE_FRAMEBUFFER))?;
    let (address, size) = node.reg_entries().next()?;
    let format = match node.format.strip_suffix(b"\0").unwrap_or(node.format) {
        b"a8r8g8b8" | b"x8r8g8b8" => pixel_format::BGRX,
        b"a8b8g8r8" | b"x8b8g8r8" => pixel_format::RGBX,
        b"r5g6b5" => pixel_format::RGB565,
        _ => return None,
    };
    Some(crate::handoff::Framebuffer {
        address,
        size,
        width: node.width?,
        height: node.height?,
        stride_pixels: node.stride? / pixel_format::bytes_per_pixel(format),
        format,
    })
}

/// The node of `blob` whose `phandle` is `phandle` (D547).
pub fn node_with_phandle(blob: &[u8], phandle: u32) -> Option<Node<'_>> {
    Fdt::new(blob)
        .ok()?
        .nodes()
        .map_while(Result::ok)
        .find(|node| node.phandle == Some(phandle))
}

/// The first enabled node of `blob` compatible with `compatible` (D547).
pub fn enabled_compatible<'a>(blob: &'a [u8], compatible: &[u8]) -> Option<Node<'a>> {
    Fdt::new(blob)
        .ok()?
        .nodes()
        .map_while(Result::ok)
        .find(|node| node.enabled && node.is_compatible(compatible))
}

/// The first PL011 UART of `blob`: its registers' physical address; the one `/chosen`'s
/// `stdout-path` names when it is a PL011 (D266).
pub fn pl011(blob: &[u8]) -> Option<u64> {
    const PL011: &[u8] = b"arm,pl011";
    if let Some(node) = stdout_node(blob).filter(|node| node.is_compatible(PL011)) {
        return node.reg_entries().next().map(|(address, _)| address);
    }
    let tree = Fdt::new(blob).ok()?;
    tree.nodes()
        .map_while(Result::ok)
        .find(|node| node.is_compatible(PL011))
        .and_then(|node| node.reg_entries().next())
        .map(|(address, _)| address)
}

fn path_part(path: &[u8], index: usize) -> Option<&[u8]> {
    path.split(|&byte| byte == b'/')
        .filter(|part| !part.is_empty())
        .nth(index)
}

fn part_names(part: &[u8], name: &[u8]) -> bool {
    part == name || (!part.contains(&b'@') && name.split(|&byte| byte == b'@').next() == Some(part))
}

impl<'a> Fdt<'a> {
    /// The value of property `property` of the node at `path` (`/aliases`); a part without a unit
    /// address names the first node of that name.
    pub fn property_at(&self, path: &[u8], property: &[u8]) -> Option<&'a [u8]> {
        let parts = path
            .split(|&byte| byte == b'/')
            .filter(|part| !part.is_empty())
            .count();
        let mut depth = 0usize;
        let mut matched = 0usize;
        for token in self.tokens() {
            match token.ok()? {
                Token::BeginNode(name) => {
                    depth += 1;
                    let level = depth - 1;
                    if level >= 1
                        && matched == level - 1
                        && path_part(path, level - 1).is_some_and(|part| part_names(part, name))
                    {
                        matched = level;
                    }
                }
                Token::EndNode => {
                    let level = depth.checked_sub(1)?;
                    if matched == level && level >= 1 {
                        matched = level - 1;
                    }
                    depth = level;
                }
                Token::Property(name, value) => {
                    if depth == parts + 1 && matched == parts && name == property {
                        return Some(value);
                    }
                }
            }
        }
        None
    }

    /// The path `/chosen`'s `stdout-path` (or the older `linux,stdout-path`) names, its options
    /// after `:` left off and an alias resolved through `/aliases`.
    pub fn stdout_path(&self) -> Option<&'a [u8]> {
        let named = self
            .property_at(b"/chosen", b"stdout-path")
            .or_else(|| self.property_at(b"/chosen", b"linux,stdout-path"))?;
        let named = named.split(|&byte| byte == 0).next()?;
        let named = named.split(|&byte| byte == b':').next()?;
        if named.starts_with(b"/") {
            return Some(named);
        }
        let aliased = self.property_at(b"/aliases", named)?;
        aliased
            .split(|&byte| byte == 0)
            .next()
            .filter(|path| path.starts_with(b"/"))
    }
}

/// The node `/chosen`'s `stdout-path` names: the console the firmware chose (D266).
pub fn stdout_node(blob: &[u8]) -> Option<Node<'_>> {
    let tree = Fdt::new(blob).ok()?;
    let path = tree.stdout_path()?;
    let parts = path
        .split(|&byte| byte == b'/')
        .filter(|part| !part.is_empty())
        .count();
    let mut matched = 0usize;
    tree.nodes().map_while(Result::ok).find(|node| {
        if node.depth == 0 {
            return parts == 0;
        }
        matched = matched.min(node.depth - 1);
        if matched == node.depth - 1
            && path_part(path, node.depth - 1).is_some_and(|part| part_names(part, node.name))
        {
            matched = node.depth;
        }
        matched == parts && node.depth == parts
    })
}

/// Whether the device tree's first hart names the RISC-V extension `extension` (lower case,
/// `sstc`), in `riscv,isa-extensions` or after an underscore in `riscv,isa` (D261).
pub fn riscv_has_extension(blob: &[u8], extension: &[u8]) -> bool {
    let Ok(tree) = Fdt::new(blob) else {
        return false;
    };
    let hart = tree
        .nodes()
        .map_while(Result::ok)
        .find(|node| !node.isa.is_empty() || !node.isa_extensions.is_empty());
    hart.is_some_and(|node| {
        node.isa_extensions
            .split(|&byte| byte == 0)
            .any(|name| name == extension)
            || node
                .isa
                .split(|&byte| byte == b'_' || byte == 0)
                .skip(1)
                .any(|name| name.eq_ignore_ascii_case(extension))
    })
}

/// Whether the device tree's first hart names the single-letter RISC-V extension `letter`
/// (lower case) in the base part of its `riscv,isa` (`rv64imafdcv`, D568).
pub fn riscv_has_letter(blob: &[u8], letter: u8) -> bool {
    let Ok(tree) = Fdt::new(blob) else {
        return false;
    };
    let hart = tree
        .nodes()
        .map_while(Result::ok)
        .find(|node| !node.isa.is_empty());
    hart.is_some_and(|node| {
        let base = node.isa.split(|&byte| byte == b'_' || byte == 0).next().unwrap_or(&[]);
        base.len() > 4
            && base[..2].eq_ignore_ascii_case(b"rv")
            && base[4..].iter().any(|byte| byte.eq_ignore_ascii_case(&letter))
    })
}

/// `/cpus`' `timebase-frequency`, in Hz.
pub fn timebase_frequency(blob: &[u8]) -> Option<u64> {
    let tree = Fdt::new(blob).ok()?;
    tree.nodes()
        .map_while(Result::ok)
        .find(|node| node.depth == 1 && node.name == b"cpus")
        .and_then(|node| node.timebase_frequency)
        .map(u64::from)
}

const MAX_WALK_DEPTH: usize = 64;

fn names_node(node_name: &[u8], wanted: &[u8]) -> bool {
    node_name == wanted || node_name.split(|&byte| byte == b'@').next() == Some(wanted)
}

impl<'a> Fdt<'a> {
    fn walk<T>(
        &self,
        mut visit: impl FnMut(&[usize], Token<'a>) -> core::ops::ControlFlow<Option<T>>,
    ) -> Option<T> {
        let mut stack = [0usize; MAX_WALK_DEPTH];
        let mut depth = 0usize;
        let mut next_ordinal = 0usize;
        for token in self.tokens() {
            let token = token.ok()?;
            match token {
                Token::BeginNode(_) => {
                    *stack.get_mut(depth)? = next_ordinal;
                    next_ordinal += 1;
                    depth += 1;
                }
                Token::EndNode => {}
                Token::Property(..) => {}
            }
            if let core::ops::ControlFlow::Break(found) = visit(&stack[..depth], token) {
                return found;
            }
            if matches!(token, Token::EndNode) {
                depth = depth.checked_sub(1)?;
            }
        }
        None
    }

    /// The value of property `property` of the node at place `ordinal` in the tree's order.
    pub fn property_of(&self, ordinal: usize, property: &[u8]) -> Option<&'a [u8]> {
        self.walk(|open, token| match token {
            Token::Property(name, value) if open.last() == Some(&ordinal) && name == property => {
                core::ops::ControlFlow::Break(Some(value))
            }
            Token::EndNode if open.last() == Some(&ordinal) => core::ops::ControlFlow::Break(None),
            _ => core::ops::ControlFlow::Continue(()),
        })
    }

    /// The place of the node whose `phandle` is `phandle`.
    pub fn ordinal_with_phandle(&self, phandle: u32) -> Option<usize> {
        let wanted = phandle.to_be_bytes();
        self.walk(|open, token| match token {
            Token::Property(name, value)
                if (name == b"phandle" || name == b"linux,phandle") && value == wanted =>
            {
                core::ops::ControlFlow::Break(open.last().copied())
            }
            _ => core::ops::ControlFlow::Continue(()),
        })
    }

    /// The place of the first child of node `parent` named `wanted`.
    pub fn child_ordinal(&self, parent: usize, wanted: &[u8]) -> Option<usize> {
        self.walk(|open, token| match token {
            Token::BeginNode(name)
                if open.len() >= 2 && open[open.len() - 2] == parent && names_node(name, wanted) =>
            {
                core::ops::ControlFlow::Break(open.last().copied())
            }
            _ => core::ops::ControlFlow::Continue(()),
        })
    }

    /// The name of node `ordinal`, its unit address included.
    pub fn name_of(&self, ordinal: usize) -> Option<&'a [u8]> {
        self.walk(|open, token| match token {
            Token::BeginNode(name) if open.last() == Some(&ordinal) => {
                core::ops::ControlFlow::Break(Some(name))
            }
            _ => core::ops::ControlFlow::Continue(()),
        })
    }

    /// The place of the parent of node `ordinal`.
    pub fn parent_ordinal(&self, ordinal: usize) -> Option<usize> {
        self.walk(|open, token| match token {
            Token::BeginNode(_) if open.last() == Some(&ordinal) => {
                let parent = open.len().checked_sub(2).map(|index| open[index]);
                core::ops::ControlFlow::Break(parent)
            }
            _ => core::ops::ControlFlow::Continue(()),
        })
    }
}

impl eggos_drivers::device_tree::Tree for Fdt<'_> {
    fn property(&self, node: usize, name: &[u8]) -> Option<&[u8]> {
        self.property_of(node, name)
    }

    fn with_phandle(&self, phandle: u32) -> Option<usize> {
        self.ordinal_with_phandle(phandle)
    }

    fn child(&self, node: usize, name: &[u8]) -> Option<usize> {
        self.child_ordinal(node, name)
    }

    fn parent(&self, node: usize) -> Option<usize> {
        self.parent_ordinal(node)
    }

    fn name(&self, node: usize) -> Option<&[u8]> {
        self.name_of(node)
    }

    fn compatible(&self, compatible: &[u8]) -> Option<usize> {
        self.nodes()
            .map_while(Result::ok)
            .position(|node| node.enabled && node.is_compatible(compatible))
    }

    fn registers(&self, node: usize) -> Option<(u64, u64)> {
        self.nodes()
            .map_while(Result::ok)
            .nth(node)?
            .reg_entries()
            .next()
    }
}

#[cfg(test)]
mod walk_tests {
    use super::*;
    use crate::fdt::tests::Builder;
    use eggos_drivers::device_tree::{self, Tree};

    #[test]
    fn a_panel_s_supply_and_its_gpio_are_followed_by_phandle() {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("gpio@ff730000")
            .cells("reg", &[0, 0xff73_0000, 0, 0x100])
            .cells("phandle", &[7])
            .end()
            .begin("vcc3v3-panel")
            .prop("compatible", b"regulator-fixed\0")
            .cells("gpio", &[7, 22, 0])
            .cells("phandle", &[9])
            .end()
            .begin("edp-panel")
            .prop("compatible", b"boe,nv140fhmn49\0simple-panel\0")
            .cells("power-supply", &[9])
            .begin("panel-timing")
            .cells("clock-frequency", &[138_500_000])
            .end()
            .end()
            .end();
        let blob = b.build();
        let tree = Fdt::new(&blob).unwrap();
        let panel = tree.compatible(b"simple-panel").unwrap();
        assert_eq!(panel, 3);
        let supply = device_tree::follow(&tree, panel, b"power-supply").unwrap();
        assert!(device_tree::is_compatible(&tree, supply, b"regulator-fixed"));
        let line = device_tree::gpio(&tree, supply, b"gpio").unwrap();
        assert_eq!((line.bank, line.pin, line.active_low), (1, 22, false));
        assert_eq!(tree.registers(line.bank), Some((0xff73_0000, 0x100)));
        let timing = tree.child(panel, b"panel-timing").unwrap();
        assert_eq!(tree.parent(timing), Some(panel));
        let clock = tree.property(timing, b"clock-frequency").unwrap();
        assert_eq!(device_tree::cell(clock, 0), Some(138_500_000));
    }
}
