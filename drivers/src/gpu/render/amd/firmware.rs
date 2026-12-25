//! AMD's firmware files: which a GPU needs, by its blocks' versions, and what is in them. A file
//! starts with a header of 32 bytes that all share and goes on with one for its kind; the driver
//! takes the parts out and hands each to the security processor, with a number for what it is.

use super::registers::{Block, Blocks, Generation};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

/// What a part is, in the security processor's numbers.
pub mod kind {
    pub const DRAW: u32 = 1;
    pub const FETCH: u32 = 2;
    pub const CONSTANTS: u32 = 3;
    pub const COMPUTE: u32 = 4;
    pub const COMPUTE_JUMPS: [u32; 2] = [5, 6];
    pub const LISTS_VIDEO: u32 = 7;
    pub const LISTS: u32 = 8;
    pub const COPY: [u32; 2] = [9, 10];
    pub const POWER: u32 = 18;
    pub const RESTORE_GENERAL: u32 = 20;
    pub const RESTORE_REGISTERS: u32 = 21;
    pub const RESTORE_CONTROL: u32 = 22;
    pub const LISTS_POWER: u32 = 25;
    pub const LISTS_CODE: u32 = 26;
    pub const DELAYS: [u32; 5] = [27, 28, 29, 65, 66];
    pub const SCHEDULER: u32 = 33;
    pub const SCHEDULER_DATA: u32 = 34;
    pub const LISTS_BOOT: u32 = 48;
    pub const START_CODE: u32 = 68;
    pub const START_DATA: u32 = 69;
    pub const COPY_THREADS: [u32; 2] = [71, 72];
    pub const SCHEDULER_SECOND: u32 = 81;
    pub const SCHEDULER_SECOND_DATA: u32 = 82;
    pub const WIDE_FETCH: u32 = 87;
    pub const WIDE_DRAW: u32 = 88;
    pub const WIDE_COMPUTE: u32 = 89;
    pub const WIDE_FETCH_DATA: [u32; 2] = [90, 91];
    pub const WIDE_DRAW_DATA: [u32; 2] = [92, 93];
    pub const WIDE_COMPUTE_DATA: [u32; 4] = [94, 95, 96, 97];
}

/// The files that a driver reads, by what is in them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// The security processor's own system, or on a processor's GPU only the list of parts.
    Security,
    Power,
    Copy,
    CopySecond,
    Constants,
    Fetch,
    Draw,
    Compute,
    ComputeSecond,
    Scheduler,
    SchedulerSecond,
    Start,
    /// The controller of lists comes last: with it, the engine starts by itself.
    Lists,
}

/// A file a GPU needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub role: Role,
    pub name: String,
    /// Whether the GPU doesn't start without it.
    pub is_needed: bool,
}

/// The name that files of GPUs up to RDNA 2 start with, by the graphics engine's version.
fn chip(version: (u8, u8, u8), device: u16, revision: u8) -> Option<&'static str> {
    Some(match version {
        (9, 0, 1) => "vega10",
        (9, 2, 1) => "vega12",
        (9, 4, 0) => "vega20",
        (9, 1, 0) | (9, 2, 2) if revision >= 8 => "raven2",
        (9, 1, 0) | (9, 2, 2) if device == 0x15D8 => "picasso",
        (9, 1, 0) | (9, 2, 2) => "raven",
        (9, 3, 0) if matches!(device, 0x1636) => "renoir",
        (9, 3, 0) => "green_sardine",
        (10, 1, 10) => "navi10",
        (10, 1, 1) => "navi14",
        (10, 1, 2) => "navi12",
        (10, 3, 0) => "sienna_cichlid",
        (10, 3, 1) => "vangogh",
        (10, 3, 2) => "navy_flounder",
        (10, 3, 3) => "yellow_carp",
        (10, 3, 4) => "dimgrey_cavefish",
        (10, 3, 5) => "beige_goby",
        _ => return None,
    })
}

fn numbered(kind: &str, version: (u8, u8, u8)) -> String {
    format!("{kind}_{}_{}_{}", version.0, version.1, version.2)
}

/// Whether the GPU is part of a processor, whose own firmware runs the power and security
/// processors already.
pub fn is_in_processor(blocks: &Blocks) -> bool {
    match blocks.version(Block::Security) {
        (10, _, _) | (11, 0, 3) | (11, 0, 8) | (11, 5, _) | (12, _, _) => true,
        (13, 0, 1 | 3 | 4 | 5 | 8 | 11) | (14, 0, 0 | 1 | 4 | 5) => true,
        _ => false,
    }
}

/// The files a GPU needs, in the order in which they are loaded, without their folder.
pub fn wanted(generation: Generation, blocks: &Blocks, device: u16, revision: u8) -> Vec<Wanted> {
    let graphics = blocks.version(Block::Graphics);
    let security = blocks.version(Block::Security);
    let power = blocks.version(Block::Power);
    let copy = blocks.version(Block::Copy);
    let is_in_processor = is_in_processor(blocks);
    let known = chip(graphics, device, revision);
    let mut files = Vec::new();
    let mut add = |role: Role, name: String, is_needed: bool| {
        files.push(Wanted {
            role,
            name: name + ".bin",
            is_needed,
        });
    };
    let named = |suffix: &str, kind: &str, version| match known {
        Some(chip) => format!("{chip}_{suffix}"),
        None => numbered(kind, version),
    };
    let has_list = !matches!(security, (10 | 12, _, _) | (11, 0, 3));
    if !is_in_processor {
        let name = named("sos", "psp", security);
        let ending = if known.is_some() { "" } else { "_sos" };
        add(Role::Security, name + ending, true);
        if power.0 >= 11 && graphics.0 >= 10 {
            add(Role::Power, named("smc", "smu", power), true);
        }
    } else if has_list {
        let name = match graphics {
            (10, 3, 1 | 3) => named("toc", "psp", security),
            _ => numbered("psp", security) + "_toc",
        };
        add(Role::Security, name, true);
    }
    add(Role::Copy, named("sdma", "sdma", copy), true);
    if matches!(copy, (4, 0, _) | (4, 2, 0) | (5, 0, _)) {
        add(Role::CopySecond, named("sdma1", "sdma", copy), true);
    }
    let engine = known.map_or_else(|| numbered("gc", graphics), String::from);
    let part = |suffix: &str| format!("{engine}_{suffix}");
    if generation < Generation::Eleven {
        add(Role::Constants, part("ce"), true);
    }
    add(Role::Fetch, part("pfp"), true);
    add(Role::Draw, part("me"), true);
    add(Role::Compute, part("mec"), true);
    if generation < Generation::Eleven {
        add(Role::ComputeSecond, part("mec2"), false);
    }
    match generation {
        Generation::Eleven | Generation::ElevenFive => {
            add(Role::Scheduler, part("mes_2"), false);
            add(Role::SchedulerSecond, part("mes1"), false);
        }
        Generation::Twelve => {
            add(Role::Scheduler, part("uni_mes"), false);
            add(Role::SchedulerSecond, part("uni_mes"), false);
        }
        _ => {}
    }
    if generation >= Generation::Eleven {
        add(Role::Start, part("imu"), true);
    }
    add(Role::Lists, part("rlc"), true);
    files
}

/// A firmware file and what its header says.
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    bytes: &'a [u8],
}

/// A part of a file: what it is, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub kind: u32,
    pub range: Range<usize>,
}

const HEADER_BYTES: usize = 32;

impl<'a> Image<'a> {
    /// A file, if it has a header and is whole.
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        let image = Self { bytes };
        let whole = image.word(0)? as usize;
        (whole <= bytes.len() && bytes.len() >= HEADER_BYTES).then_some(image)
    }

    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    fn half(&self, at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(
            self.bytes.get(at..at + 2)?.try_into().ok()?,
        ))
    }

    pub fn word(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(
            self.bytes.get(at..at + 4)?.try_into().ok()?,
        ))
    }

    /// The version of the header's own layout.
    pub fn layout(&self) -> Option<(u16, u16)> {
        Some((self.half(8)?, self.half(10)?))
    }

    pub fn version(&self) -> Option<u32> {
        self.word(16)
    }

    /// Where all that isn't a header starts, and its bytes.
    fn body(&self) -> Option<(usize, usize)> {
        Some((self.word(24)? as usize, self.word(20)? as usize))
    }

    /// A range that lies in the file.
    fn range(&self, start: usize, bytes: usize) -> Option<Range<usize>> {
        let end = start.checked_add(bytes)?;
        (end <= self.bytes.len()).then_some(start..end)
    }

    fn part(&self, kind: u32, start: usize, bytes: usize) -> Option<Part> {
        let range = self.range(start, bytes)?;
        Some(Part { kind, range })
    }

    /// A part whose bytes and start two words of the header say.
    fn part_at(&self, kind: u32, at: usize) -> Option<Part> {
        self.part(kind, self.word(at + 4)? as usize, self.word(at)? as usize)
    }

    /// The parts that the security processor loads.
    pub fn parts(&self, role: Role) -> Option<Vec<Part>> {
        let (start, bytes) = self.body()?;
        let whole = |kind| self.part(kind, start, bytes);
        let mut parts = match role {
            Role::Security => Vec::new(),
            Role::Power => [whole(kind::POWER)?].into(),
            Role::Copy | Role::CopySecond => {
                let second = usize::from(role == Role::CopySecond);
                match self.layout()?.0 {
                    1 => [whole(kind::COPY[second])?].into(),
                    2 => [
                        self.part(kind::COPY_THREADS[0], start, self.word(36)? as usize)?,
                        self.part_at_reversed(kind::COPY_THREADS[1], 48)?,
                    ]
                    .into(),
                    _ => [self.part(kind::COPY_THREADS[0], start, self.word(40)? as usize)?].into(),
                }
            }
            Role::Constants => [whole(kind::CONSTANTS)?].into(),
            Role::Fetch => self.processor(kind::FETCH, kind::WIDE_FETCH, &kind::WIDE_FETCH_DATA)?,
            Role::Draw => self.processor(kind::DRAW, kind::WIDE_DRAW, &kind::WIDE_DRAW_DATA)?,
            Role::Compute | Role::ComputeSecond if self.layout()?.0 == 1 => {
                let jumps = self.word(40)? as usize * 4;
                let table = start + self.word(36)? as usize * 4;
                let second = usize::from(role == Role::ComputeSecond);
                [
                    self.part(kind::COMPUTE, start, bytes.checked_sub(jumps)?)?,
                    self.part(kind::COMPUTE_JUMPS[second], table, jumps)?,
                ]
                .into()
            }
            Role::Compute | Role::ComputeSecond => {
                self.processor(kind::COMPUTE, kind::WIDE_COMPUTE, &kind::WIDE_COMPUTE_DATA)?
            }
            Role::Scheduler => [
                self.part_at(kind::SCHEDULER, 36)?,
                self.part_at(kind::SCHEDULER_DATA, 48)?,
            ]
            .into(),
            Role::SchedulerSecond => [
                self.part_at(kind::SCHEDULER_SECOND, 36)?,
                self.part_at(kind::SCHEDULER_SECOND_DATA, 48)?,
            ]
            .into(),
            Role::Start => {
                let code = self.word(32)? as usize;
                [
                    self.part(kind::START_CODE, start, code)?,
                    self.part(kind::START_DATA, start + code, self.word(40)? as usize)?,
                ]
                .into()
            }
            Role::Lists => self.lists(start, bytes)?,
        };
        parts.retain(|part| !part.range.is_empty());
        Some(parts)
    }

    /// A part whose start and bytes two words of the header say, in this order.
    fn part_at_reversed(&self, kind: u32, at: usize) -> Option<Part> {
        self.part(kind, self.word(at)? as usize, self.word(at + 4)? as usize)
    }

    /// The firmware of a command processor: one part, or for the 64-bit ones the code and the
    /// same data for each pipe.
    fn processor(&self, narrow: u32, wide: u32, data: &[u32]) -> Option<Vec<Part>> {
        let (start, bytes) = self.body()?;
        if self.layout()?.0 == 1 {
            return Some([self.part(narrow, start, bytes)?].into());
        }
        let mut parts = Vec::from([self.part(wide, start, self.word(36)? as usize)?]);
        for &kind in data {
            parts.push(self.part_at(kind, 44)?);
        }
        Some(parts)
    }

    fn lists(&self, start: usize, bytes: usize) -> Option<Vec<Part>> {
        let (major, minor) = self.layout()?;
        let mut parts = Vec::new();
        if major == 2 {
            if minor >= 4 {
                for (place, kind) in kind::DELAYS.into_iter().enumerate() {
                    parts.push(self.part_at(kind, 204 + 8 * place)?);
                }
            }
            if minor >= 1 {
                parts.push(self.part_at(kind::RESTORE_CONTROL, 116)?);
                parts.push(self.part_at(kind::RESTORE_GENERAL, 132)?);
                parts.push(self.part_at(kind::RESTORE_REGISTERS, 148)?);
            }
            if minor >= 2 {
                parts.push(self.part_at(kind::LISTS_CODE, 156)?);
                parts.push(self.part_at(kind::LISTS_BOOT, 164)?);
            }
            if minor >= 3 {
                parts.push(self.part_at(kind::LISTS_POWER, 180)?);
                parts.push(self.part_at(kind::LISTS_VIDEO, 196)?);
            }
        }
        parts.push(self.part(kind::LISTS, start, bytes)?);
        Some(parts)
    }

    /// Where a 64-bit command processor starts.
    pub fn start_address(&self) -> Option<u64> {
        match self.layout()?.0 {
            2 => Some(u64::from(self.word(52)?) | u64::from(self.word(56)?) << 32),
            _ => None,
        }
    }

    /// The parts of the security processor's own system, in the order in which its first program
    /// takes them, and the list of parts the engine loads by itself.
    pub fn security(&self) -> Option<Security> {
        let (start, bytes) = self.body()?;
        let mut found = Security::default();
        match self.layout()? {
            (1, minor) => {
                let own = |at: usize| {
                    let bytes = self.word(at + 8)? as usize;
                    let start = start.checked_add(self.word(at + 4)? as usize)?;
                    self.range(start, bytes)
                };
                let system = own(32)?;
                found.steps.push((load::DRIVER, start..system.start));
                found.steps.push((load::SYSTEM, system));
                if minor >= 1 && minor != 2 {
                    found.list = Some(own(44)?);
                }
                if minor >= 1 {
                    found.steps.push((load::KEYS, own(56)?));
                }
                if minor >= 3 {
                    found.steps.push((load::ROLLBACK, own(68)?));
                }
            }
            (2, minor) => {
                let count = self.word(32)? as usize;
                let (entries, count) = match minor {
                    0 => (36, count),
                    _ => (40, (self.word(36)? as usize).min(count)),
                };
                for entry in (0..count.min(64)).map(|entry| entries + 16 * entry) {
                    let own = start.checked_add(self.word(entry + 8)? as usize)?;
                    let range = self.range(own, self.word(entry + 12)? as usize)?;
                    match self.word(entry)? {
                        1 => found.steps.push((load::SYSTEM, range)),
                        2 => found.steps.push((load::DRIVER, range)),
                        3 => found.steps.push((load::KEYS, range)),
                        4 => found.list = Some(range),
                        5 => found.steps.push((load::ROLLBACK, range)),
                        7 => found.steps.push((load::CHIP, range)),
                        8 => found.steps.push((load::INTERFACES, range)),
                        9 => found.steps.push((load::DEBUGGING, range)),
                        10 => found.steps.push((load::MEMORY_ERRORS, range)),
                        11 => found.steps.push((load::BLOCK_KEYS, range)),
                        _ => {}
                    }
                }
            }
            _ => return None,
        }
        if bytes == 0 {
            return None;
        }
        found.steps.retain(|(_, range)| !range.is_empty());
        found.list = found.list.filter(|range| !range.is_empty());
        found
            .steps
            .sort_by_key(|(command, _)| load::ORDER.iter().position(|one| one == command));
        Some(found)
    }

    /// The whole body: the list of parts in a file that has nothing else.
    pub fn list(&self) -> Option<Range<usize>> {
        let (start, bytes) = self.body()?;
        self.range(start, bytes)
    }

    /// The power tables in the power processor's file, one of them by its number.
    pub fn power_table(&self, number: u32) -> Option<Range<usize>> {
        match self.layout()? {
            (2, 0) => self.range(self.word(36)? as usize, self.word(40)? as usize),
            (2, 1) => {
                let entries = self.word(40)? as usize;
                (0..self.word(36)?.min(64) as usize)
                    .map(|entry| entries + 12 * entry)
                    .find(|&entry| self.word(entry) == Some(number))
                    .and_then(|entry| {
                        self.range(
                            self.word(entry + 4)? as usize,
                            self.word(entry + 8)? as usize,
                        )
                    })
            }
            _ => None,
        }
    }
}

/// What the security processor's first program is told to load.
pub mod load {
    pub const DRIVER: u32 = 0x1_0000;
    pub const SYSTEM: u32 = 0x2_0000;
    pub const KEYS: u32 = 0x8_0000;
    pub const CHIP: u32 = 0xB_0000;
    pub const DEBUGGING: u32 = 0xC_0000;
    pub const INTERFACES: u32 = 0xD_0000;
    pub const MEMORY_ERRORS: u32 = 0xE_0000;
    pub const BLOCK_KEYS: u32 = 0xF_0000;
    /// The table that keeps older firmware out.
    pub const ROLLBACK: u32 = 0x1000_0000;
    pub const ORDER: [u32; 9] = [
        KEYS,
        ROLLBACK,
        DRIVER,
        CHIP,
        INTERFACES,
        DEBUGGING,
        MEMORY_ERRORS,
        BLOCK_KEYS,
        SYSTEM,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Security {
    pub steps: Vec<(u32, Range<usize>)>,
    pub list: Option<Range<usize>>,
}
