//! Where AMD's registers are. A block of the GPU has a few base addresses, which the discovery
//! table says, and each register is a number of words after one of them; the numbers change from
//! one generation to the next, and the tables here have them.

use crate::gpu::amd_discovery::IpBlock;
use crate::io::RegisterIo;

/// The generations of the graphics engine that differ for the driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Generation {
    /// Vega and the processors with it.
    Nine,
    /// RDNA.
    Ten,
    /// RDNA 2.
    TenThree,
    /// RDNA 3.
    Eleven,
    /// RDNA 3.5.
    ElevenFive,
    /// RDNA 4.
    Twelve,
}

impl Generation {
    /// The generation of a version of the graphics engine that this driver knows.
    pub fn of(version: (u8, u8, u8)) -> Option<Self> {
        Some(match version {
            (9, 0..=3, _) | (9, 4, 0) => Self::Nine,
            (10, 1, _) => Self::Ten,
            (10, 3, _) => Self::TenThree,
            (11, 0, _) => Self::Eleven,
            (11, 5, _) => Self::ElevenFive,
            (12, 0, _) => Self::Twelve,
            _ => return None,
        })
    }

    /// Whether the command processors run 64-bit firmware with a start address of its own.
    pub fn has_wide_processors(self) -> bool {
        self >= Self::Eleven
    }
}

/// The blocks whose registers the driver uses, with their hardware numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    Graphics,
    /// The memory hub of all that isn't the graphics engine.
    MemoryHub,
    Interrupts,
    /// The way of the processor into video memory, with a cache of its own on older GPUs.
    HostPath,
    /// The processor that checks and loads firmware.
    Security,
    /// The processor that sets clocks and voltages.
    Power,
    Bus,
    Copy,
}

const BLOCKS: usize = 8;
const SEGMENTS: usize = 6;

impl Block {
    const ALL: [Self; BLOCKS] = [
        Self::Graphics,
        Self::MemoryHub,
        Self::Interrupts,
        Self::HostPath,
        Self::Security,
        Self::Power,
        Self::Bus,
        Self::Copy,
    ];

    fn hardware_id(self) -> u16 {
        match self {
            Self::Graphics => 11,
            Self::MemoryHub => 34,
            Self::Interrupts => 40,
            Self::HostPath => 41,
            Self::Security => 255,
            Self::Power => 1,
            Self::Bus => 108,
            Self::Copy => 42,
        }
    }
}

/// Which blocks the GPU has: their versions and bases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Blocks {
    versions: [(u8, u8, u8); BLOCKS],
    bases: [[u32; SEGMENTS]; BLOCKS],
}

impl Blocks {
    /// The blocks a discovery table lists, or none where one that the driver needs is missing.
    pub fn found(list: &[IpBlock]) -> Option<Self> {
        let mut blocks = Self::default();
        for (place, block) in Block::ALL.into_iter().enumerate() {
            let own = list
                .iter()
                .find(|one| one.hardware_id == block.hardware_id() && one.instance == 0)?;
            blocks.versions[place] = own.version;
            let count = own.base_count.min(SEGMENTS);
            for (to, from) in blocks.bases[place].iter_mut().zip(&own.bases[..count]) {
                *to = u32::try_from(*from).ok()?;
            }
        }
        Some(blocks)
    }

    /// The blocks of a GPU from before the discovery table, by its PCI device number.
    pub fn known(device: u16) -> Option<Self> {
        let [graphics, hub, security, power, bus, copy] = match device {
            0x6860..=0x687F => [
                (9, 0, 1),
                (9, 0, 0),
                (9, 0, 0),
                (9, 0, 0),
                (6, 1, 0),
                (4, 0, 0),
            ],
            0x69A0..=0x69AF => [
                (9, 2, 1),
                (9, 3, 0),
                (9, 0, 0),
                (9, 0, 0),
                (6, 2, 0),
                (4, 0, 1),
            ],
            0x66A0..=0x66AF => [
                (9, 4, 0),
                (9, 4, 0),
                (11, 0, 2),
                (11, 0, 2),
                (7, 4, 0),
                (4, 2, 0),
            ],
            0x15DD => [
                (9, 1, 0),
                (9, 1, 0),
                (10, 0, 0),
                (10, 0, 0),
                (7, 0, 0),
                (4, 1, 0),
            ],
            0x15D8 => [
                (9, 2, 2),
                (9, 1, 0),
                (10, 0, 1),
                (10, 0, 1),
                (7, 0, 0),
                (4, 1, 1),
            ],
            _ => return None,
        };
        let interrupts = match device {
            0x66A0..=0x66AF => (4, 2, 0),
            _ => (4, 0, 0),
        };
        Some(Self {
            versions: [
                graphics,
                hub,
                interrupts,
                (4, 0, 0),
                security,
                power,
                bus,
                copy,
            ],
            bases: [
                [0x2000, 0xA000, 0, 0, 0, 0],
                [0x1_A000, 0, 0, 0, 0, 0],
                [0x10A0, 0, 0, 0, 0, 0],
                [0xF20, 0, 0, 0, 0, 0],
                [0x1_6000, 0, 0, 0, 0, 0],
                [0x1_6000, 0, 0, 0, 0, 0],
                [0, 0x14, 0xD20, 0x1_0400, 0, 0],
                [0x1260, 0, 0, 0, 0, 0],
            ],
        })
    }

    pub fn version(&self, block: Block) -> (u8, u8, u8) {
        self.versions[block as usize]
    }

    fn word(&self, block: Block, register: Register) -> usize {
        let Register(offset, segment) = register;
        self.bases[block as usize][usize::from(segment)] as usize + offset as usize
    }
}

/// A register: words after the base with a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Register(pub u32, pub u8);

impl Register {
    /// The register `words` after it.
    pub const fn after(self, words: u32) -> Self {
        Self(self.0 + words, self.1)
    }
}

const MEMORY_INDEX: usize = 0;
const MEMORY_DATA: usize = 4;
const MEMORY_INDEX_HIGH: usize = 0x18;
const MEMORY_IS_VIDEO: u32 = 1 << 31;
const FAR_INDEX: usize = 0x38;
const FAR_DATA: usize = 0x3C;
/// `RCC_CONFIG_MEMSIZE`, at the same place on every one of these GPUs.
const VIDEO_MEGABYTES: usize = 0xDE3 * 4;

/// The bytes of video memory, before anything else is known of the GPU.
pub fn video_bytes(io: &impl RegisterIo) -> u64 {
    match io.read32(VIDEO_MEGABYTES) {
        u32::MAX => 0,
        megabytes => u64::from(megabytes) << 20,
    }
}

/// A word of video memory through the registers, for what the aperture doesn't reach.
pub fn read_video(io: &impl RegisterIo, place: u64) -> u32 {
    io.write32(MEMORY_INDEX, place as u32 & 0x7FFF_FFFC | MEMORY_IS_VIDEO);
    io.write32(MEMORY_INDEX_HIGH, (place >> 31) as u32);
    io.read32(MEMORY_DATA)
}

/// Lets time pass, for polls.
pub trait Pause: Send {
    fn microseconds(&mut self, count: u32);
}

/// The registers of a GPU, by block.
#[derive(Debug)]
pub struct Registers<R> {
    pub io: R,
    pub blocks: Blocks,
    /// The bytes of the register window; what is beyond is reached through an index.
    window: usize,
}

impl<R: RegisterIo> Registers<R> {
    pub fn new(io: R, window: usize, blocks: Blocks) -> Self {
        Self { io, blocks, window }
    }

    pub fn read(&self, block: Block, register: Register) -> u32 {
        let place = self.blocks.word(block, register) * 4;
        match place < self.window {
            true => self.io.read32(place),
            false => self.read_far(place as u32),
        }
    }

    pub fn write(&self, block: Block, register: Register, value: u32) {
        let place = self.blocks.word(block, register) * 4;
        if place < self.window {
            self.io.write32(place, value);
        } else {
            self.io.write32(FAR_INDEX, place as u32);
            self.io.read32(FAR_INDEX);
            self.io.write32(FAR_DATA, value);
            self.io.read32(FAR_DATA);
        }
    }

    /// Changes the bits of `mask` to those of `value`.
    pub fn change(&self, block: Block, register: Register, mask: u32, value: u32) {
        let old = self.read(block, register);
        self.write(block, register, old & !mask | value & mask);
    }

    /// A register by its address on the GPU's own network.
    pub fn read_far(&self, address: u32) -> u32 {
        self.io.write32(FAR_INDEX, address);
        self.io.read32(FAR_INDEX);
        self.io.read32(FAR_DATA)
    }

    /// Writes the two halves of an address to a register and the one after it.
    pub fn write_wide(&self, block: Block, register: Register, value: u64) {
        self.write(block, register, value as u32);
        self.write(block, register.after(1), (value >> 32) as u32);
    }

    /// Reads a register until `is_done` likes it; whether it did before `microseconds` were over.
    pub fn wait(
        &self,
        block: Block,
        register: Register,
        microseconds: u32,
        pause: &mut dyn Pause,
        is_done: impl Fn(u32) -> bool,
    ) -> bool {
        const STEP: u32 = 10;
        for _ in 0..=microseconds / STEP {
            if is_done(self.read(block, register)) {
                return true;
            }
            pause.microseconds(STEP);
        }
        false
    }
}

/// The graphics engine's registers whose places change.
#[derive(Debug, Clone, Copy)]
pub struct GraphicsRegisters {
    /// Which pipe, queue and address space the registers that each has are of.
    pub select: Register,
    pub soft_reset: Register,
    pub processors_busy: Register,
    pub drawing_processors: Register,
    pub compute_processors: Register,
    pub drawing_interrupts: Register,
    pub compute_interrupts: Register,
    /// The drawing ring's first register: its base; the others have their places after it.
    pub ring: Register,
    pub ring_base_high: Register,
    pub ring_write_delay: Register,
    pub ring_write_poll: Register,
    pub ring_is_active: Register,
    pub ring_doorbell: Register,
    pub most_contexts: Register,
    pub compute_doorbells: Register,
    /// A compute queue's first register: the address of its descriptor.
    pub queue: Register,
    pub apertures: Register,
    pub shader_memory: Register,
    pub address_config: Register,
    pub backends_off: [Register; 2],
    pub units_off: [Register; 2],
    pub waves: Register,
    pub shared_data: Option<Register>,
    pub shared_locks: Option<Register>,
    pub shared_counters: Option<Register>,
    pub firmware_loaded: Option<Register>,
    pub hub: HubRegisters,
}

/// Which shader engine and array the registers that each has are of.
pub const ARRAY_SELECT: Register = Register(0x2200, 1);
/// The controller of the graphics engine's power and lists.
pub const LIST_CONTROL: Register = Register(0x4C00, 1);
pub const CLOCK_GATING: Register = Register(0x4C49, 1);
pub const POWER_GATING: Register = Register(0x4C43, 1);
pub const SAVE_CONTROL: Register = Register(0x4C80, 1);
pub const CLOCK_LOW: Register = Register(0x4C24, 1);
pub const CLOCK_HIGH: Register = Register(0x4C25, 1);
pub const CLOCK_CAPTURE: Register = Register(0x4C26, 1);
/// Where 64-bit command processors start: those that fetch, draw and compute.
pub const FETCH_START: [Register; 2] = [Register(0x1E44, 0), Register(0x1E59, 0)];
pub const DRAW_START: [Register; 2] = [Register(0x1E45, 0), Register(0x1E79, 0)];
pub const COMPUTE_START: [Register; 2] = [Register(0x2900, 1), Register(0x2938, 1)];
pub const WIDE_COMPUTE_PROCESSORS: Register = Register(0x2904, 1);

const TEN: GraphicsRegisters = GraphicsRegisters {
    select: Register(0xDC2, 0),
    soft_reset: Register(0xDA8, 0),
    processors_busy: Register(0xF40, 0),
    drawing_processors: Register(0xF56, 0),
    compute_processors: Register(0xE2D, 0),
    drawing_interrupts: Register(0x1E0A, 0),
    compute_interrupts: Register(0x1E25, 0),
    ring: Register(0x1DE0, 0),
    ring_base_high: Register(0x1E51, 0),
    ring_write_delay: Register(0xF61, 0),
    ring_write_poll: Register(0x1E8B, 0),
    ring_is_active: Register(0x1F40, 0),
    ring_doorbell: Register(0x1E8D, 0),
    most_contexts: Register(0x1E4E, 0),
    compute_doorbells: Register(0x1DFC, 0),
    queue: Register(0x1FA9, 0),
    apertures: Register(0x10AA, 0),
    shader_memory: Register(0x10AD, 0),
    address_config: Register(0x13DE, 0),
    backends_off: [Register(0x13DD, 0), Register(0x147F, 0)],
    units_off: [Register(0x100F, 0), Register(0x1010, 0)],
    waves: Register(0x111B, 0),
    shared_data: Some(Register(0x20A0, 0)),
    shared_locks: Some(Register(0x20C0, 0)),
    shared_counters: Some(Register(0x20D0, 0)),
    firmware_loaded: Some(Register(0x4E8D, 1)),
    hub: HubRegisters {
        start: Register(0x1720, 0),
        top: Register(0x1721, 0),
        offset: Register(0x170B, 0),
        agp: Register(0x1722, 0),
        aperture: Register(0x1725, 0),
        fallback: Register(0x170C, 0),
        first_level: Register(0x1727, 0),
        second_level: Register(0x15E0, 0),
        second_level_fourth: Register(0x15F8, 0),
        second_level_fifth: Some(Register(0x1601, 0)),
        contexts: Register(0x1620, 0),
        roots: Register(0x168B, 0),
        starts: Register(0x16AB, 0),
        ends: Register(0x16CB, 0),
        semaphores: Register(0x1631, 0),
        requests: Register(0x1643, 0),
        answers: Register(0x1655, 0),
        ranges: Register(0x1667, 0),
        faults: Register(0x15E8, 0),
        fault_status: Register(0x15EC, 0),
        identity: Register(0x15F2, 0),
        engine_words: 1,
        address_words: 2,
    },
};

const NINE: GraphicsRegisters = GraphicsRegisters {
    select: Register(0x22, 0),
    soft_reset: Register(0x8, 0),
    processors_busy: Register(0x1A0, 0),
    drawing_processors: Register(0x1B6, 0),
    compute_processors: Register(0x8D, 0),
    drawing_interrupts: Register(0x106A, 0),
    compute_interrupts: Register(0x1085, 0),
    ring: Register(0x1040, 0),
    ring_base_high: Register(0x10B1, 0),
    ring_write_delay: Register(0x1C1, 0),
    ring_write_poll: Register(0x1046, 0),
    ring_is_active: Register(0x1069, 0),
    ring_doorbell: Register(0x1059, 0),
    most_contexts: Register(0x10AE, 0),
    compute_doorbells: Register(0x105C, 0),
    queue: Register(0x1245, 0),
    apertures: Register(0x30A, 0),
    shader_memory: Register(0x30D, 0),
    address_config: Register(0x63E, 0),
    backends_off: [Register(0x63D, 0), Register(0x6DF, 0)],
    units_off: [Register(0x26F, 0), Register(0x270, 0)],
    waves: Register(0x37B, 0),
    shared_data: Some(Register(0x1300, 0)),
    shared_locks: Some(Register(0x1320, 0)),
    shared_counters: Some(Register(0x1330, 0)),
    firmware_loaded: None,
    hub: HubRegisters {
        start: Register(0x980, 0),
        top: Register(0x981, 0),
        offset: Register(0x96B, 0),
        agp: Register(0x982, 0),
        aperture: Register(0x985, 0),
        fallback: Register(0x96C, 0),
        first_level: Register(0x987, 0),
        second_level: Register(0x840, 0),
        second_level_fourth: Register(0x857, 0),
        second_level_fifth: None,
        contexts: Register(0x880, 0),
        roots: Register(0x8EB, 0),
        starts: Register(0x90B, 0),
        ends: Register(0x92B, 0),
        semaphores: Register(0x891, 0),
        requests: Register(0x8A3, 0),
        answers: Register(0x8B5, 0),
        ranges: Register(0x8C7, 0),
        faults: Register(0x847, 0),
        fault_status: Register(0x84B, 0),
        identity: Register(0x851, 0),
        engine_words: 1,
        address_words: 2,
    },
    ..TEN
};

const TEN_THREE: GraphicsRegisters = GraphicsRegisters {
    compute_processors: Register(0xF55, 0),
    hub: HubRegisters {
        start: Register(0x16FC, 0),
        top: Register(0x16FD, 0),
        offset: Register(0x16E7, 0),
        agp: Register(0x16FE, 0),
        aperture: Register(0x1701, 0),
        fallback: Register(0x16E8, 0),
        first_level: Register(0x1703, 0),
        second_level: Register(0x15BC, 0),
        second_level_fourth: Register(0x15D4, 0),
        second_level_fifth: Some(Register(0x15DC, 0)),
        contexts: Register(0x15FC, 0),
        roots: Register(0x1667, 0),
        starts: Register(0x1687, 0),
        ends: Register(0x16A7, 0),
        semaphores: Register(0x160D, 0),
        requests: Register(0x161F, 0),
        answers: Register(0x1631, 0),
        ranges: Register(0x1643, 0),
        faults: Register(0x15C4, 0),
        fault_status: Register(0x15C8, 0),
        identity: Register(0x15CE, 0),
        engine_words: 1,
        address_words: 2,
    },
    ..TEN
};

const ELEVEN: GraphicsRegisters = GraphicsRegisters {
    select: Register(0x900, 1),
    drawing_processors: Register(0x803, 1),
    compute_processors: Register(0x802, 1),
    apertures: Register(0x9E3, 1),
    shader_memory: Register(0x9E4, 1),
    backends_off: [Register(0x13DD, 0), Register(0x5B94, 1)],
    units_off: [Register(0x100F, 0), Register(0x5B90, 1)],
    firmware_loaded: Some(Register(0x4E82, 1)),
    hub: HubRegisters {
        start: Register(0x1678, 0),
        top: Register(0x1679, 0),
        offset: Register(0x15A7, 0),
        agp: Register(0x167A, 0),
        aperture: Register(0x167D, 0),
        fallback: Register(0x15A8, 0),
        first_level: Register(0x167F, 0),
        second_level: Register(0x15BC, 0),
        second_level_fourth: Register(0x15D4, 0),
        second_level_fifth: Some(Register(0x15DA, 0)),
        contexts: Register(0x1688, 0),
        roots: Register(0x16F3, 0),
        starts: Register(0x1713, 0),
        ends: Register(0x1733, 0),
        semaphores: Register(0x1699, 0),
        requests: Register(0x16AB, 0),
        answers: Register(0x16BD, 0),
        ranges: Register(0x16CF, 0),
        faults: Register(0x15C4, 0),
        fault_status: Register(0x15C8, 0),
        identity: Register(0x15CE, 0),
        engine_words: 1,
        address_words: 2,
    },
    ..TEN_THREE
};

/// The processors with RDNA 3 keep this one register elsewhere.
const FIRMWARE_LOADED_IN_PROCESSORS: Register = Register(0x4E7E, 1);

const ELEVEN_FIVE: GraphicsRegisters = GraphicsRegisters {
    firmware_loaded: Some(FIRMWARE_LOADED_IN_PROCESSORS),
    hub: HubRegisters {
        start: Register(0x167C, 0),
        top: Register(0x167D, 0),
        offset: Register(0x15A7, 0),
        agp: Register(0x167E, 0),
        aperture: Register(0x1681, 0),
        fallback: Register(0x15A8, 0),
        first_level: Register(0x1683, 0),
        second_level: Register(0x15C0, 0),
        second_level_fourth: Register(0x15D8, 0),
        second_level_fifth: Some(Register(0x15DE, 0)),
        contexts: Register(0x168C, 0),
        roots: Register(0x16F7, 0),
        starts: Register(0x1717, 0),
        ends: Register(0x1737, 0),
        semaphores: Register(0x169D, 0),
        requests: Register(0x16AF, 0),
        answers: Register(0x16C1, 0),
        ranges: Register(0x16D3, 0),
        faults: Register(0x15C8, 0),
        fault_status: Register(0x15CC, 0),
        identity: Register(0x15D2, 0),
        engine_words: 1,
        address_words: 2,
    },
    ..ELEVEN
};

const TWELVE: GraphicsRegisters = GraphicsRegisters {
    shared_data: None,
    shared_locks: None,
    shared_counters: None,
    firmware_loaded: Some(Register(0x4E7C, 1)),
    hub: HubRegisters {
        start: Register(0x1614, 0),
        top: Register(0x1615, 0),
        offset: Register(0x15A7, 0),
        agp: Register(0x1616, 0),
        aperture: Register(0x1619, 0),
        fallback: Register(0x15A8, 0),
        first_level: Register(0x161B, 0),
        second_level: Register(0x15C4, 0),
        second_level_fourth: Register(0x15DD, 0),
        second_level_fifth: Some(Register(0x15E3, 0)),
        contexts: Register(0x1624, 0),
        roots: Register(0x168F, 0),
        starts: Register(0x16AF, 0),
        ends: Register(0x16CF, 0),
        semaphores: Register(0x1635, 0),
        requests: Register(0x1647, 0),
        answers: Register(0x1659, 0),
        ranges: Register(0x166B, 0),
        faults: Register(0x15CC, 0),
        fault_status: Register(0x15D0, 0),
        identity: Register(0x15D7, 0),
        engine_words: 1,
        address_words: 2,
    },
    ..ELEVEN
};

impl GraphicsRegisters {
    pub fn of(generation: Generation, version: (u8, u8, u8)) -> Self {
        match generation {
            Generation::Nine => NINE,
            Generation::Ten => TEN,
            Generation::TenThree => TEN_THREE,
            Generation::Eleven if matches!(version.2, 1 | 4) => Self {
                firmware_loaded: Some(FIRMWARE_LOADED_IN_PROCESSORS),
                ..ELEVEN
            },
            Generation::Eleven => ELEVEN,
            Generation::ElevenFive => ELEVEN_FIVE,
            Generation::Twelve => TWELVE,
        }
    }
}

/// A memory hub's registers: the graphics engine has a hub, and all the others share one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HubRegisters {
    /// Where video memory starts and ends in the addresses without an address space, in units
    /// of 16 MB, and where it is for the page tables.
    pub start: Register,
    pub top: Register,
    pub offset: Register,
    /// The top, bottom and base of the window onto the machine's memory.
    pub agp: Register,
    /// The range that goes without page tables.
    pub aperture: Register,
    /// The page that takes accesses outside of everything.
    pub fallback: Register,
    pub first_level: Register,
    /// The second level's first three registers.
    pub second_level: Register,
    pub second_level_fourth: Register,
    pub second_level_fifth: Option<Register>,
    pub contexts: Register,
    pub roots: Register,
    pub starts: Register,
    pub ends: Register,
    pub semaphores: Register,
    pub requests: Register,
    pub answers: Register,
    pub ranges: Register,
    /// How faults are treated: two registers.
    pub faults: Register,
    pub fault_status: Register,
    pub identity: Register,
    /// How many words are from one invalidation engine's request to the next one's.
    pub engine_words: u32,
    /// And between addresses that each address space, or engine, has.
    pub address_words: u32,
}

impl HubRegisters {
    /// All registers moved by `words` and to another base.
    const fn moved(self, words: i32, segment: u8) -> Self {
        const fn one(register: Register, words: i32, segment: u8) -> Register {
            Register(register.0.wrapping_add_signed(words), segment)
        }
        Self {
            start: one(self.start, words, segment),
            top: one(self.top, words, segment),
            offset: one(self.offset, words, segment),
            agp: one(self.agp, words, segment),
            aperture: one(self.aperture, words, segment),
            fallback: one(self.fallback, words, segment),
            first_level: one(self.first_level, words, segment),
            second_level: one(self.second_level, words, segment),
            second_level_fourth: one(self.second_level_fourth, words, segment),
            second_level_fifth: match self.second_level_fifth {
                Some(register) => Some(one(register, words, segment)),
                None => None,
            },
            contexts: one(self.contexts, words, segment),
            roots: one(self.roots, words, segment),
            starts: one(self.starts, words, segment),
            ends: one(self.ends, words, segment),
            semaphores: one(self.semaphores, words, segment),
            requests: one(self.requests, words, segment),
            answers: one(self.answers, words, segment),
            ranges: one(self.ranges, words, segment),
            faults: one(self.faults, words, segment),
            fault_status: one(self.fault_status, words, segment),
            identity: one(self.identity, words, segment),
            engine_words: self.engine_words,
            address_words: self.address_words,
        }
    }

    /// The hub of all that isn't the graphics engine, by its version.
    pub fn shared(version: (u8, u8, u8)) -> Self {
        match version {
            (9, _, _) | (1, _, _) => HUB_NINE,
            (2, 3, _) | (2, 4, _) => HUB_TWO_THREE,
            (3, 0, 2) => Self {
                second_level_fifth: Some(Register(0x69E, 0)),
                ..HUB_TWO
            },
            (3, 0, 1) => HUB_THREE.moved(0, 1),
            (3, 3, _) => HUB_THREE.moved(0x100, 1),
            (3, _, _) => HUB_THREE,
            (4, 1, _) => HUB_FOUR,
            _ => HUB_TWO,
        }
    }
}

const HUB_NINE: HubRegisters = HubRegisters {
    start: Register(0x82C, 0),
    top: Register(0x82D, 0),
    offset: Register(0x817, 0),
    agp: Register(0x82E, 0),
    aperture: Register(0x831, 0),
    fallback: Register(0x818, 0),
    first_level: Register(0x833, 0),
    second_level: Register(0x680, 0),
    second_level_fourth: Register(0x697, 0),
    second_level_fifth: None,
    contexts: Register(0x6C0, 0),
    roots: Register(0x72B, 0),
    starts: Register(0x74B, 0),
    ends: Register(0x76B, 0),
    semaphores: Register(0x6D1, 0),
    requests: Register(0x6E3, 0),
    answers: Register(0x6F5, 0),
    ranges: Register(0x707, 0),
    faults: Register(0x687, 0),
    fault_status: Register(0x68B, 0),
    identity: Register(0x691, 0),
    engine_words: 1,
    address_words: 2,
};

const HUB_TWO: HubRegisters = HubRegisters {
    start: Register(0x86C, 0),
    top: Register(0x86D, 0),
    offset: Register(0x857, 0),
    agp: Register(0x86E, 0),
    aperture: Register(0x871, 0),
    fallback: Register(0x858, 0),
    first_level: Register(0x873, 0),
    second_level_fourth: Register(0x698, 0),
    second_level_fifth: Some(Register(0x6A1, 0)),
    faults: Register(0x688, 0),
    fault_status: Register(0x68C, 0),
    identity: Register(0x692, 0),
    ..HUB_NINE
};

const HUB_THREE: HubRegisters = HubRegisters {
    second_level_fifth: Some(Register(0x71E, 0)),
    ..HUB_TWO.moved(0x80, 0)
};

const HUB_TWO_THREE: HubRegisters = HubRegisters {
    second_level_fifth: Some(Register(0x720, 1)),
    roots: Register(0x940, 1),
    starts: Register(0x942, 1),
    ends: Register(0x944, 1),
    semaphores: Register(0xA00, 1),
    requests: Register(0xA01, 1),
    answers: Register(0xA02, 1),
    ranges: Register(0xA03, 1),
    engine_words: 8,
    address_words: 8,
    ..HUB_THREE.moved(0, 1)
};

const HUB_FOUR: HubRegisters = HubRegisters {
    start: Register(0x554, 0),
    top: Register(0x555, 0),
    offset: Register(0x4C7, 0),
    agp: Register(0x556, 0),
    aperture: Register(0x559, 0),
    fallback: Register(0x4C8, 0),
    first_level: Register(0x55B, 0),
    second_level: Register(0x4E4, 0),
    second_level_fourth: Register(0x4FD, 0),
    second_level_fifth: Some(Register(0x503, 0)),
    contexts: Register(0x564, 0),
    roots: Register(0x5CF, 0),
    starts: Register(0x5EF, 0),
    ends: Register(0x60F, 0),
    semaphores: Register(0x575, 0),
    requests: Register(0x587, 0),
    answers: Register(0x599, 0),
    ranges: Register(0x5AB, 0),
    faults: Register(0x4EC, 0),
    fault_status: Register(0x4F0, 0),
    identity: Register(0x4F7, 0),
    engine_words: 1,
    address_words: 2,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    fn listed(hardware_id: u16, version: (u8, u8, u8), bases: &[u64]) -> IpBlock {
        let mut block = IpBlock {
            hardware_id,
            version,
            base_count: bases.len(),
            ..IpBlock::default()
        };
        block.bases[..bases.len()].copy_from_slice(bases);
        block
    }

    #[test]
    fn every_block_must_be_listed() {
        let mut list: Vec<IpBlock> = [11, 34, 40, 41, 255, 1, 108]
            .into_iter()
            .map(|id| listed(id, (11, 0, 0), &[0x1000, 0x2000]))
            .collect();
        assert_eq!(Blocks::found(&list), None);
        list.push(listed(42, (6, 0, 0), &[0x1260, 0xA000]));
        let blocks = Blocks::found(&list).unwrap();
        assert_eq!(blocks.version(Block::Copy), (6, 0, 0));
        assert_eq!(blocks.word(Block::Graphics, Register(0x10, 1)), 0x2010);
    }

    #[test]
    fn registers_beyond_the_window_go_through_the_index() {
        let registers = Registers::new(
            FakeRegs::default(),
            0x1_0000,
            Blocks::known(0x687F).unwrap(),
        );
        registers.write(Block::Graphics, Register(0x10, 0), 7);
        registers.write(Block::Security, Register(0x63, 0), 9);
        assert_eq!(
            registers.io.writes(),
            [(0x8040, 7), (FAR_INDEX, 0x5_818C), (FAR_DATA, 9)]
        );
    }

    #[test]
    fn hubs_that_only_moved_say_the_places_of_the_register_lists() {
        assert_eq!(HUB_THREE.contexts, Register(0x740, 0));
        assert_eq!(HUB_THREE.first_level, Register(0x8F3, 0));
        assert_eq!(HUB_THREE.requests, Register(0x763, 0));
        let three = HubRegisters::shared((3, 3, 0));
        assert_eq!(three.start, Register(0x9EC, 1));
        assert_eq!(three.answers, Register(0x875, 1));
        assert_eq!(three.second_level_fifth, Some(Register(0x81E, 1)));
        assert_eq!(HubRegisters::shared((2, 3, 0)).faults, Register(0x708, 1));
        assert_eq!(HubRegisters::shared((2, 3, 0)).engine_words, 8);
    }

    #[test]
    fn versions_have_their_generation() {
        assert_eq!(Generation::of((9, 0, 1)), Some(Generation::Nine));
        assert_eq!(Generation::of((9, 4, 3)), None);
        assert_eq!(Generation::of((10, 3, 6)), Some(Generation::TenThree));
        assert_eq!(Generation::of((11, 5, 2)), Some(Generation::ElevenFive));
        assert_eq!(Generation::of((12, 0, 1)), Some(Generation::Twelve));
        assert_eq!(Generation::of((13, 0, 0)), None);
    }
}
