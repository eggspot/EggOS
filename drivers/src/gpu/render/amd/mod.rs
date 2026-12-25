//! AMD's GPUs from Vega to RDNA 4 at work for programs. The security processor loads the
//! firmware of all others, the power processor learns of the board, and then the driver starts
//! the memory hubs and the rings itself: neither of AMD's schedulers runs, so every submission
//! goes straight from the driver to an engine.
//!
//! Programs' queues share six rings. A submission is a call of the program's commands in its
//! address space, with a flush before it and a number written after it, which says that it is
//! done. An address space has one of the 15 that the hubs know while it has work.

pub mod firmware;
pub mod interrupts;
pub mod memory;
pub mod packets;
pub mod power;
pub mod registers;
pub mod rings;
pub mod security;
pub mod window;

use super::radix::Tables;
use super::{Fault, Findings, LocalMemory, Page, Pages, Piece, RenderDriver, RenderError};
use crate::gpu::amd_discovery::EngineShape;
use crate::io::RegisterIo;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use eggos_gpu_abi::{Commands, Info, amd as facts, driver, queue_kind};
use firmware::{Image, Role, Wanted, kind};
use interrupts::{Event, Interrupts};
use memory::{ADDRESS_END, ADDRESS_START, Hub, PageEntries, SPACES, VideoPlace};
use power::Outcome;
use registers::{
    Block, Blocks, CLOCK_CAPTURE, CLOCK_GATING, CLOCK_HIGH, CLOCK_LOW, Generation,
    GraphicsRegisters, HubRegisters, LIST_CONTROL, POWER_GATING, Pause, Register, Registers,
    SAVE_CONTROL,
};
use rings::{COPYING, DRAWING, Engines, FIRST_COMPUTE, RINGS, Ring, Starts, URGENT};
use security::{Processor, SecurityError};
use window::{FALLBACK, FENCES, OWN_BYTES, TablePool, Window};

/// Video memory at its end that the firmware keeps: the discovery table, and what the
/// processors protected when the machine started.
const KEPT_AT_END: u64 = 128 << 20;
const KEPT_AT_SMALL_END: u64 = 32 << 20;
const SMALL_VIDEO: u64 = 1 << 30;
/// Protected memory for GPUs that have no list of parts.
const PROTECTED_BYTES: u64 = 4 << 20;
const PROTECTED_BOUNDARY: u64 = 1 << 20;

/// Where the driver reaches the registers that write back what waits on the way to video memory.
const FLUSH_PLACE: usize = 0x7_F000;
const FLUSH_MOVED_TO: Register = Register(0x12D, 2);
const DOORBELLS_ON: Register = Register(0xC0, 2);
const READ_CACHE_FORGETS: Register = Register(0xD1, 0);
/// Which doorbells go to the command processors, where the bus sorts them.
const DOORBELL_ROUTES: usize = 2;

const LOADED: u32 = 1 << 31;
const LOAD_US: u32 = 5_000_000;
const STOP_US: u32 = 100_000;
const CLEAR_US: u32 = 5_000_000;
const TEST_US: u32 = 1_000_000;
const MOST_QUEUES: usize = (FENCES.bytes / 8) as usize - 1;
/// The number of the fence that is the driver's own.
const OWN_FENCE: usize = MOST_QUEUES;

const SHARED_APERTURE: u32 = 0x2000;
const SCRATCH_APERTURE: u32 = 0x1000;

/// Why a GPU doesn't work for programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    /// This driver doesn't know it.
    Unknown,
    /// It has too little memory that the processor reaches.
    NoRoom,
    /// A file is damaged.
    Firmware(Role),
    Security(SecurityError),
    /// The graphics engine didn't come up with its firmware.
    Engine,
    /// A ring doesn't run what it is given.
    Silent(usize),
}

impl From<SecurityError> for StartError {
    fn from(error: SecurityError) -> Self {
        Self::Security(error)
    }
}

/// What the machine says of the GPU, before anything has been started.
#[derive(Debug, Clone, Copy)]
pub struct Card {
    pub blocks: Blocks,
    pub shape: EngineShape,
    pub device: u16,
    pub revision: u8,
    pub bus_place: u64,
    /// The bytes of video memory, where the processor reaches it, and how much of it.
    pub video_bytes: u64,
    pub mapped_at: u64,
    pub mapped_bytes: u64,
    /// The first byte that nothing else uses, such as the screens.
    pub free_from: u64,
    pub machine_bytes: u64,
}

impl Card {
    /// The graphics engine's generation, if this driver knows it.
    pub fn generation(&self) -> Option<Generation> {
        Generation::of(self.blocks.version(Block::Graphics))
    }

    /// Where the driver's own part of video memory goes, if there is room.
    pub fn own_part(&self) -> Option<u64> {
        const BOUNDARY: u64 = 2 << 20;
        let start = self.free_from.next_multiple_of(BOUNDARY);
        let end = start.checked_add(OWN_BYTES)?;
        let reached = self.mapped_bytes.min(self.end_of_free()?);
        (end <= reached).then_some(start)
    }

    fn end_of_free(&self) -> Option<u64> {
        let kept = match self.video_bytes < SMALL_VIDEO {
            true => KEPT_AT_SMALL_END,
            false => KEPT_AT_END,
        };
        self.video_bytes.checked_sub(kept)
    }

    /// The firmware files it needs.
    pub fn wanted(&self) -> Vec<Wanted> {
        self.generation().map_or_else(Vec::new, |generation| {
            firmware::wanted(generation, &self.blocks, self.device, self.revision)
        })
    }

    fn name(&self) -> &'static str {
        match self.blocks.version(Block::Graphics) {
            (9, 0, 1) => "AMD Radeon RX Vega",
            (9, 2, 1) => "AMD Radeon Pro Vega 20",
            (9, 4, 0) => "AMD Radeon VII",
            (9, _, _) => "AMD Radeon Vega Graphics",
            (10, 1, 10) => "AMD Radeon RX 5700 Series",
            (10, 1, 2) => "AMD Radeon Pro 5600M",
            (10, 1, _) => "AMD Radeon RX 5500 Series",
            (10, 3, 0) => "AMD Radeon RX 6800 Series",
            (10, 3, 2) => "AMD Radeon RX 6700 Series",
            (10, 3, 4) => "AMD Radeon RX 6600 Series",
            (10, 3, 5) => "AMD Radeon RX 6500 Series",
            (10, 3, _) => "AMD Radeon 600M Graphics",
            (11, 0, 0) => "AMD Radeon RX 7900 Series",
            (11, 0, 3) => "AMD Radeon RX 7800 Series",
            (11, 0, 2) => "AMD Radeon RX 7600 Series",
            (11, 0, _) => "AMD Radeon 700M Graphics",
            (11, _, _) => "AMD Radeon 800M Graphics",
            (12, 0, 0) => "AMD Radeon RX 9060 Series",
            (12, _, _) => "AMD Radeon RX 9070 Series",
            _ => "AMD Radeon",
        }
    }
}

/// The files that were found, by what is in them.
pub type Files = Vec<(Role, Vec<u8>)>;

#[derive(Debug)]
struct Space {
    tables: Tables<PageEntries>,
    /// Its number for the hubs, while it has one.
    number: Option<u32>,
    /// Whether the hubs may still know what was there before.
    is_stale: bool,
}

#[derive(Debug, Clone, Copy)]
struct Queue {
    space: u32,
    ring: usize,
    submitted: u64,
    /// What counts as done whatever the GPU has written.
    given_up: u64,
}

/// An AMD GPU at work: its registers are `R`, its doorbells `D`.
pub struct Amd<R, D> {
    registers: Registers<R>,
    doorbells: D,
    pause: alloc::boxed::Box<dyn Pause>,
    window: Window,
    pool: TablePool,
    engines: Engines,
    hubs: [Hub; 2],
    video: VideoPlace,
    starts: Starts,
    interrupts: Interrupts,
    rings: [Ring; RINGS],
    machine_fallback: Page,
    spaces: BTreeMap<u32, Space>,
    /// Which address space has each of the hubs' numbers, and when it last had work.
    numbers: [Option<(u32, u64)>; SPACES],
    queues: BTreeMap<u32, Queue>,
    next_space: u32,
    submissions: u64,
    own_fence: u64,
    local: LocalMemory,
    info: Info,
    is_in_processor: bool,
    power: Outcome,
}

fn packed((major, minor, stepping): (u8, u8, u8)) -> u32 {
    u32::from(major) << 16 | u32::from(minor) << 8 | u32::from(stepping)
}

impl<R: RegisterIo + Send, D: RegisterIo + Send> Amd<R, D> {
    /// Starts the GPU with its firmware. `pointer` is where the processor reaches the driver's
    /// part of video memory, [`Card::own_part`], and `bios` the video BIOS.
    ///
    /// # Errors
    /// Where the GPU isn't known, a file is damaged or a processor doesn't start.
    #[expect(clippy::too_many_arguments)]
    pub fn start(
        card: &Card,
        io: R,
        register_bytes: usize,
        doorbells: D,
        pointer: *mut u8,
        bios: &[u8],
        files: &Files,
        mut pause: alloc::boxed::Box<dyn Pause>,
        pages: &mut dyn Pages,
    ) -> Result<Self, StartError> {
        let generation = card.generation().ok_or(StartError::Unknown)?;
        let own_start = card.own_part().ok_or(StartError::NoRoom)?;
        let registers = Registers::new(io, register_bytes, card.blocks);
        let version = card.blocks.version(Block::Graphics);
        let engines = Engines {
            generation,
            graphics: GraphicsRegisters::of(generation, version),
        };
        let shared = HubRegisters::shared(card.blocks.version(Block::MemoryHub));
        let hubs = [
            Hub::new(Block::Graphics, engines.graphics.hub, generation),
            Hub::new(Block::MemoryHub, shared, generation),
        ];
        let video = hubs[1].video(&registers, card.video_bytes);
        let window = Window {
            pointer,
            start: own_start,
            video_start: video.start,
        };
        let is_in_processor = firmware::is_in_processor(&card.blocks);
        let machine_fallback = pages.take(4096).ok_or(StartError::NoRoom)?;
        let end = card.end_of_free().ok_or(StartError::NoRoom)?;

        registers.write(Block::Bus, FLUSH_MOVED_TO, FLUSH_PLACE as u32);
        registers.change(Block::Bus, DOORBELLS_ON, 1, 1);
        route_doorbells(&registers);
        hubs[1].start(
            &registers,
            video,
            window.address(FALLBACK, 0),
            machine_fallback.physical,
            is_in_processor,
        );
        let mut loader = Loader {
            registers: &registers,
            window,
            video,
            files,
            pause: &mut *pause,
        };
        let protected = loader.load(end)?;
        let power = loader.start_power(bios);
        loader.wait_for_engine(&engines)?;
        let starts = loader.starts()?;
        let local = LocalMemory {
            start: own_start + OWN_BYTES,
            end: protected,
            mapped_at: card.mapped_at,
            mapped_bytes: card.mapped_bytes,
        };
        if local.start >= local.end {
            return Err(StartError::NoRoom);
        }
        let interrupts = Interrupts::start(&registers, window);
        let mut own = Self {
            registers,
            doorbells,
            pause,
            window,
            pool: TablePool::new(window),
            engines,
            hubs,
            video,
            starts,
            interrupts,
            rings: core::array::from_fn(Ring::new),
            machine_fallback,
            spaces: BTreeMap::new(),
            numbers: [None; SPACES],
            queues: BTreeMap::new(),
            next_space: 1,
            submissions: 0,
            own_fence: 0,
            local,
            info: describe(card, generation, is_in_processor),
            is_in_processor,
            power,
        };
        own.start_engines()?;
        own.learn_shape(card);
        own.info.clock_frequency = own.measure_clock();
        Ok(own)
    }

    /// How far the power processor came.
    pub fn power(&self) -> Outcome {
        self.power
    }

    /// Has what the processor wrote to video memory arrive there.
    fn flush(&self) {
        flush_writes(&self.registers);
    }

    /// Forgets what the way from video memory still remembers.
    fn forget_reads(&self) {
        if self.engines.generation < Generation::Eleven {
            let place = READ_CACHE_FORGETS;
            self.registers.write(Block::HostPath, place, 1);
            self.registers.read(Block::HostPath, place);
        }
    }

    /// Starts hubs and rings, and sees that each ring runs.
    fn start_engines(&mut self) -> Result<(), StartError> {
        let registers = &self.registers;
        let fallback = self.window.address(FALLBACK, 0);
        for hub in self.hubs {
            hub.start(
                registers,
                self.video,
                fallback,
                self.machine_fallback.physical,
                self.is_in_processor,
            );
            hub.flush(registers, 0, &mut *self.pause);
        }
        self.start_lists();
        self.set_apertures();
        if self.engines.generation.has_wide_processors() && self.starts != Starts::default() {
            self.engines.set_starts(&self.registers, &self.starts);
        }
        self.window.clear(FENCES);
        self.own_fence = 0;
        self.start_rings()
    }

    fn start_rings(&mut self) -> Result<(), StartError> {
        self.rings = core::array::from_fn(Ring::new);
        self.engines
            .start(&self.registers, &self.window, &mut *self.pause);
        self.flush();
        for ring in 0..RINGS {
            if !self.signal_own(ring, TEST_US, &[]) {
                return Err(StartError::Silent(ring));
            }
        }
        Ok(())
    }

    /// Starts the controller of lists where it didn't start by itself, without the parts that
    /// would cut the engine's power or clocks.
    fn start_lists(&self) {
        let registers = &self.registers;
        let block = Block::Graphics;
        if self.engines.graphics.firmware_loaded.is_some() {
            const SAVES: u32 = 0b11;
            registers.change(block, SAVE_CONTROL, SAVES, SAVES);
        } else {
            registers.write(block, CLOCK_GATING, 0);
            registers.write(block, POWER_GATING, 0);
            registers.change(block, LIST_CONTROL, 1, 1);
        }
    }

    /// Says, for each address space, where shared and scratch memory are in its addresses, and
    /// that it has nothing of the memory that all share.
    fn set_apertures(&mut self) {
        let registers = &self.registers;
        let graphics = &self.engines.graphics;
        let block = Block::Graphics;
        const UNALIGNED: u32 = 3;
        let shader_memory = match self.engines.generation {
            Generation::Nine => UNALIGNED << 3 | 1 << 12,
            _ => UNALIGNED << 2 | 3 << 14,
        };
        for space in 0..SPACES as u32 {
            self.engines.select(registers, 0, 0, space);
            registers.write(block, graphics.shader_memory, shader_memory);
            let apertures = match space {
                0 => 0,
                _ => SHARED_APERTURE << 16 | SCRATCH_APERTURE,
            };
            registers.write(block, graphics.apertures, apertures);
        }
        self.engines.select(registers, 0, 0, 0);
        for space in 1..SPACES as u32 {
            if let Some(data) = graphics.shared_data {
                registers.write_wide(block, data.after(2 * space), 0);
            }
            for one in [graphics.shared_locks, graphics.shared_counters] {
                if let Some(register) = one {
                    registers.write(block, register.after(space), 0);
                }
            }
        }
    }

    /// Finds out which compute units and render backends work.
    fn learn_shape(&mut self, card: &Card) {
        let registers = &self.registers;
        let graphics = self.engines.graphics;
        let block = Block::Graphics;
        let generation = self.engines.generation;
        let shape = card.shape;
        let own = &mut self.info.facts;
        let arrays = (shape.engines * shape.arrays).max(1);
        let backends_in_array = (shape.backends / shape.arrays.max(1)).max(1);
        let read_both = |places: [Register; 2]| {
            registers.read(block, places[0]) | registers.read(block, places[1])
        };
        let backends_mask = (1u32 << backends_in_array.min(31)) - 1;
        let mut backends = 0;
        let is_whole = generation >= Generation::Eleven;
        if is_whole {
            let shift = 4;
            let off = read_both(graphics.backends_off) >> shift;
            let every = shape.backends * shape.engines;
            backends = !off & (((1u64 << every.min(32)) - 1) as u32);
        }
        for number in 0..arrays {
            let (engine, array) = (number / shape.arrays.max(1), number % shape.arrays.max(1));
            self.engines.select_array(registers, Some((engine, array)));
            let off = read_both(graphics.units_off) >> 16;
            let units = match generation {
                Generation::Nine => !off & ((1 << shape.units.min(16)) - 1),
                _ => pairs(!off & ((1 << (shape.units / 2).min(16)) - 1)),
            };
            if let Some(place) = own.get_mut(facts::UNIT_MASKS + number as usize) {
                *place = units;
            }
            if !is_whole {
                let off = read_both(graphics.backends_off) >> 16;
                backends |= (!off & backends_mask) << (number * backends_in_array);
            }
        }
        self.engines.select_array(registers, None);
        own[facts::RENDER_BACKEND_MASK] = backends;
        own[facts::RENDER_BACKENDS] = backends.count_ones();
        own[facts::ADDRESS_CONFIG] = registers.read(block, graphics.address_config);
        if generation == Generation::Ten {
            let converters = (shape.engines * shape.converters).max(1);
            let in_array = (shape.converters / shape.arrays.max(1)).max(1);
            let each = (backends & backends_mask).count_ones() / in_array;
            let log = |count: u32| count.max(1).next_power_of_two().ilog2();
            own[facts::TILE_STEERING] = log(converters) << 12 & 0x3000
                | log(each) << 16 & 0x3_0000
                | log(shape.packers) << 20 & 0x10_0000;
        }
    }

    /// The frequency of the GPU's clock: one of the few that boards have, whichever is nearest.
    fn measure_clock(&mut self) -> u64 {
        const MICROSECONDS: u32 = 10_000;
        const KNOWN: [u64; 4] = [25_000_000, 27_000_000, 48_000_000, 100_000_000];
        let before = self.clock();
        self.pause.microseconds(MICROSECONDS);
        let ticks = self.clock().wrapping_sub(before);
        let measured = ticks * 1_000_000 / u64::from(MICROSECONDS);
        KNOWN
            .into_iter()
            .min_by_key(|known| known.abs_diff(measured))
            .unwrap_or(KNOWN[3])
    }

    fn fence_address(&self, fence: usize) -> u64 {
        self.window.address(FENCES, fence as u64 * 8)
    }

    /// Runs the driver's own words on a ring and waits for them; whether they were done in time.
    fn signal_own(&mut self, ring: usize, microseconds: u32, words: &[u32]) -> bool {
        const STEP_US: u32 = 10;
        let generation = self.engines.generation;
        self.own_fence += 1;
        let value = self.own_fence;
        let address = self.fence_address(OWN_FENCE);
        let mut all = Vec::from(words);
        match ring {
            COPYING => packets::copy::signal(&mut all, generation, address, value),
            _ => packets::signal(&mut all, generation, address, value),
        }
        let mut waited = 0;
        while !self.rings[ring].has_room(&self.window, all.len() as u64) {
            if waited >= microseconds {
                return false;
            }
            self.pause.microseconds(STEP_US);
            self.forget_reads();
            waited += STEP_US;
        }
        self.hand_over(ring, &all);
        for _ in 0..=microseconds / STEP_US {
            self.forget_reads();
            if self.window.read_wide(FENCES, OWN_FENCE as u64) >= value {
                return true;
            }
            self.pause.microseconds(STEP_US);
        }
        false
    }

    fn hand_over(&mut self, ring: usize, words: &[u32]) {
        self.rings[ring].put(&self.window, words);
        self.flush();
        self.rings[ring].ring(
            &self.engines,
            &self.registers,
            &self.doorbells,
            &self.window,
        );
    }

    fn is_idle(&self, space: u32) -> bool {
        self.queues
            .iter()
            .filter(|(_, queue)| queue.space == space)
            .all(|(&number, queue)| self.done(number, queue) >= queue.submitted)
    }

    fn done(&self, number: u32, queue: &Queue) -> u64 {
        let written = self.window.read_wide(FENCES, u64::from(number));
        written.min(queue.submitted).max(queue.given_up)
    }

    /// The hubs' number for an address space, which gets one where another has no work.
    fn number_for(&mut self, space: u32) -> Result<u32, RenderError> {
        self.submissions += 1;
        let now = self.submissions;
        let own = self.spaces.get(&space).ok_or(RenderError::Invalid)?;
        if let Some(number) = own.number {
            self.numbers[number as usize] = Some((space, now));
            return Ok(number);
        }
        let free = (1..SPACES).find(|&number| self.numbers[number].is_none());
        let number = match free {
            Some(number) => number,
            None => (1..SPACES)
                .filter(|&number| {
                    self.numbers[number].is_some_and(|(space, _)| self.is_idle(space))
                })
                .min_by_key(|&number| self.numbers[number].map(|(_, used)| used))
                .ok_or(RenderError::Busy)?,
        };
        if let Some((before, _)) = self.numbers[number]
            && let Some(before) = self.spaces.get_mut(&before)
        {
            before.number = None;
        }
        self.numbers[number] = Some((space, now));
        let number = number as u32;
        let own = self.spaces.get_mut(&space).ok_or(RenderError::Invalid)?;
        own.number = Some(number);
        own.is_stale = true;
        let root = own.tables.entries().table_entry(own.tables.root());
        for hub in self.hubs {
            hub.set_root(&self.registers, number, root);
        }
        Ok(number)
    }

    /// Has the hubs forget what an address space had before.
    fn forget_space(&mut self, space: u32) -> Result<(), RenderError> {
        let Some(own) = self.spaces.get_mut(&space) else {
            return Err(RenderError::Invalid);
        };
        own.is_stale = false;
        let Some(number) = own.number else {
            return Ok(());
        };
        flush_writes(&self.registers);
        let mut is_flushed = true;
        for hub in self.hubs {
            is_flushed &= hub.flush(&self.registers, number, &mut *self.pause);
        }
        match is_flushed {
            true => Ok(()),
            false => Err(RenderError::Lost),
        }
    }

    /// The queue whose work a ring has in hand.
    fn running_on(&self, ring: usize) -> Option<u32> {
        self.queues
            .iter()
            .filter(|(_, queue)| queue.ring == ring)
            .find(|(number, queue)| self.done(**number, queue) < queue.submitted)
            .map(|(&number, _)| number)
    }

    fn is_done(&self, number: u32) -> bool {
        self.queues
            .get(&number)
            .is_none_or(|queue| self.done(number, queue) >= queue.submitted)
    }
}

/// Doubles each bit: compute units come and go in pairs since RDNA.
fn pairs(bits: u32) -> u32 {
    (0..16)
        .filter(|bit| bits & 1 << bit != 0)
        .fold(0, |all, bit| all | 0b11 << (2 * bit))
}

fn flush_writes<R: RegisterIo>(registers: &Registers<R>) {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    registers.io.write32(FLUSH_PLACE, 0);
    registers.io.read32(FLUSH_PLACE);
}

/// Has the bus take the command processors' doorbells, on GPUs where it asks.
fn route_doorbells<R: RegisterIo>(registers: &Registers<R>) {
    const ROUTES: [u32; DOORBELL_ROUTES] = [0x3000_0007, 0x3000_000D];
    let first = match registers.blocks.version(Block::Bus) {
        (4, 3, _) => Register(0x4F_7640, 3),
        (6, 3, 1) => Register(0x1CB, 2),
        _ => return,
    };
    registers.write(Block::Bus, first, ROUTES[0]);
    registers.write(Block::Bus, first.after(3), ROUTES[1]);
}

/// What brings the firmware to the processors.
struct Loader<'a, R> {
    registers: &'a Registers<R>,
    window: Window,
    video: VideoPlace,
    files: &'a Files,
    pause: &'a mut dyn Pause,
}

impl<R: RegisterIo> Loader<'_, R> {
    fn image(&self, role: Role) -> Result<Option<Image<'_>>, StartError> {
        let Some((_, bytes)) = self.files.iter().find(|(own, _)| *own == role) else {
            return Ok(None);
        };
        Image::new(bytes)
            .map(Some)
            .ok_or(StartError::Firmware(role))
    }

    /// Whether the controller of lists starts the engine by itself with what was loaded.
    fn starts_itself(&self) -> bool {
        let security = self.registers.blocks.version(Block::Security);
        !matches!(security, (9 | 10 | 12, _, _) | (11, 0, 2 | 3 | 4))
    }

    /// Loads everything; where the memory that only the security processor writes starts, which
    /// ends at `end`.
    fn load(&mut self, end: u64) -> Result<u64, StartError> {
        let registers = self.registers;
        let version = registers.blocks.version(Block::Security);
        let flush = || flush_writes(registers);
        let files = self.files;
        let starts_itself = self.starts_itself();
        let find = |role| {
            files
                .iter()
                .find(|(own, _)| *own == role)
                .map(|(_, bytes)| Image::new(bytes).ok_or(StartError::Firmware(role)))
                .transpose()
        };
        let own = find(Role::Security)?;
        let is_in_processor = firmware::is_in_processor(&registers.blocks);
        let damaged = StartError::Firmware(Role::Security);
        let system = match own {
            Some(image) if !is_in_processor => Some((image, image.security().ok_or(damaged)?)),
            _ => None,
        };
        let steps = system
            .as_ref()
            .map(|(image, parts)| (image, parts.steps.as_slice()));
        let pause = &mut *self.pause;
        let mut processor = Processor::start(registers, self.window, steps, &flush, pause)?;
        let list = match (&system, own) {
            (Some((image, parts)), _) => parts.list.clone().map(|range| (*image, range)),
            (None, Some(image)) => image.list().map(|range| (image, range)),
            _ => None,
        };
        let mut protected_bytes = PROTECTED_BYTES;
        if let Some((image, range)) = list {
            let bytes = &image.bytes()[range];
            let asked = processor.load_list(registers, bytes, &flush, pause)?;
            protected_bytes = asked.max(PROTECTED_BYTES);
        }
        let mut protected = end;
        let has_protected = matches!(version, (14, 0, 2 | 3));
        if !has_protected {
            protected = end.checked_sub(protected_bytes).ok_or(StartError::NoRoom)?;
            protected &= !(PROTECTED_BOUNDARY - 1);
            let address = self.video.start + protected;
            let physical = self.video.offset + protected;
            processor.set_protected(
                registers,
                address,
                physical,
                protected_bytes,
                &flush,
                pause,
            )?;
        }
        for (role, bytes) in files.iter().filter(|(role, _)| *role != Role::Security) {
            let damaged = StartError::Firmware(*role);
            let image = Image::new(bytes).ok_or(damaged)?;
            for part in image.parts(*role).ok_or(damaged)? {
                if starts_itself && kind::COMPUTE_JUMPS.contains(&part.kind) {
                    continue;
                }
                processor.load(registers, &image, &part, &flush, pause)?;
            }
        }
        if starts_itself {
            processor.start_lists(registers, &flush, pause)?;
        }
        Ok(protected)
    }

    fn start_power(&mut self, bios: &[u8]) -> Outcome {
        let registers = self.registers;
        let file = self
            .files
            .iter()
            .find(|(own, _)| *own == Role::Power)
            .and_then(|(_, bytes)| Image::new(bytes));
        power::start_engine(registers, self.pause);
        let flush = || flush_writes(registers);
        power::start(
            registers,
            self.window,
            bios,
            file.as_ref(),
            &flush,
            self.pause,
        )
    }

    fn wait_for_engine(&mut self, engines: &Engines) -> Result<(), StartError> {
        let registers = self.registers;
        let (true, Some(loaded)) = (self.starts_itself(), engines.graphics.firmware_loaded) else {
            return Ok(());
        };
        let block = Block::Graphics;
        let is_loaded = |word: u32| word & LOADED != 0;
        let busy = engines.graphics.processors_busy;
        let is_up = registers.wait(block, loaded, LOAD_US, self.pause, is_loaded)
            && registers.wait(block, busy, LOAD_US, self.pause, |word| word == 0);
        match is_up {
            true => Ok(()),
            false => Err(StartError::Engine),
        }
    }

    fn starts(&self) -> Result<Starts, StartError> {
        let start = |role| -> Result<u64, StartError> {
            Ok(self
                .image(role)?
                .and_then(|image| image.start_address())
                .unwrap_or(0))
        };
        Ok(Starts {
            fetch: start(Role::Fetch)?,
            draw: start(Role::Draw)?,
            compute: start(Role::Compute)?,
        })
    }
}

fn describe(card: &Card, generation: Generation, is_in_processor: bool) -> Info {
    const VENDOR: u32 = 0x1002;
    let mut info = Info::EMPTY;
    info.driver = driver::AMD;
    info.vendor = VENDOR;
    info.device = card.device.into();
    info.revision = card.revision.into();
    info.queues[queue_kind::DRAWING as usize] = 1;
    info.queues[queue_kind::COMPUTE as usize] = rings::COMPUTE_COUNT as u32;
    info.queues[queue_kind::COPYING as usize] = 1;
    info.shared_bytes = card.machine_bytes;
    info.address_start = ADDRESS_START;
    info.address_end = ADDRESS_END;
    info.page_bytes = 4096;
    info.large_page_bytes = 2 << 20;
    info.clock_bits = 64;
    info.bus_place = card.bus_place;
    info.set_name(card.name());
    let version = |block| packed(card.blocks.version(block));
    let shape = card.shape;
    let own = &mut info.facts;
    own[facts::GRAPHICS_VERSION] = version(Block::Graphics);
    own[facts::MEMORY_VERSION] = version(Block::MemoryHub);
    own[facts::COPY_VERSION] = version(Block::Copy);
    own[facts::SHADER_ENGINES] = shape.engines;
    own[facts::SHADER_ARRAYS] = shape.arrays;
    own[facts::COMPUTE_UNITS] = shape.units;
    own[facts::WAVES_PER_SIMD] = shape.waves;
    let is_old = generation == Generation::Nine;
    own[facts::SIMDS_PER_UNIT] = if is_old { 4 } else { 2 };
    own[facts::SCALAR_REGISTERS] = if is_old { 800 } else { 128 * shape.waves };
    own[facts::VECTOR_REGISTERS] = if is_old { 256 } else { shape.registers };
    own[facts::SHARED_APERTURE] = SHARED_APERTURE << 16;
    own[facts::SCRATCH_APERTURE] = SCRATCH_APERTURE << 16;
    own[facts::CACHE_BLOCKS] = shape.cache_blocks;
    const CACHE_BLOCK_BYTES: u32 = 256 << 10;
    own[facts::CACHE_BYTES] = shape.cache_blocks * CACHE_BLOCK_BYTES;
    own[facts::CACHE_LINE_BYTES] = if is_old { 64 } else { 128 };
    if generation >= Generation::Eleven {
        const ATTRIBUTE_RING_BYTES: u32 = 1400 << 10;
        own[facts::ATTRIBUTE_RING_BYTES] = ATTRIBUTE_RING_BYTES;
    }
    own[facts::IS_IN_PROCESSOR] = is_in_processor.into();
    info
}

impl<R: RegisterIo + Send, D: RegisterIo + Send> RenderDriver for Amd<R, D> {
    fn info(&self) -> &Info {
        &self.info
    }

    fn local_memory(&self) -> Option<LocalMemory> {
        Some(self.local)
    }

    fn snoops(&self) -> bool {
        true
    }

    fn create_space(&mut self, pages: &mut dyn Pages) -> Result<u32, RenderError> {
        let entries = PageEntries {
            generation: self.engines.generation,
            video_offset: self.video.offset,
        };
        let tables = Tables::new(entries, &mut self.pool.with(pages))?;
        let number = self.next_space;
        self.next_space += 1;
        self.spaces.insert(
            number,
            Space {
                tables,
                number: None,
                is_stale: false,
            },
        );
        Ok(number)
    }

    fn close_space(&mut self, space: u32, pages: &mut dyn Pages) {
        let Some(own) = self.spaces.remove(&space) else {
            return;
        };
        if let Some(number) = own.number {
            self.numbers[number as usize] = None;
            for hub in self.hubs {
                hub.set_root(&self.registers, number, 0);
                hub.flush(&self.registers, number, &mut *self.pause);
            }
        }
        own.tables.close(&mut self.pool.with(pages));
    }

    fn bind(
        &mut self,
        space: u32,
        address: u64,
        pieces: &[Piece],
        access: u32,
        pages: &mut dyn Pages,
    ) -> Result<(), RenderError> {
        let own = self.spaces.get_mut(&space).ok_or(RenderError::Invalid)?;
        own.is_stale = true;
        own.tables
            .bind(address, pieces, access, &mut self.pool.with(pages))
    }

    fn unbind(&mut self, space: u32, address: u64, bytes: u64, pages: &mut dyn Pages) {
        if let Some(own) = self.spaces.get_mut(&space) {
            own.tables
                .unbind(address, bytes, &mut self.pool.with(pages));
        }
        let _ = self.forget_space(space);
    }

    fn create_queue(
        &mut self,
        space: u32,
        kind: u32,
        priority: u32,
        _pages: &mut dyn Pages,
    ) -> Result<u32, RenderError> {
        const HIGH: u32 = 2;
        if !self.spaces.contains_key(&space) {
            return Err(RenderError::Invalid);
        }
        let ring = match kind {
            queue_kind::DRAWING => DRAWING,
            queue_kind::COPYING => COPYING,
            queue_kind::COMPUTE if priority >= HIGH => FIRST_COMPUTE + URGENT,
            queue_kind::COMPUTE => (FIRST_COMPUTE..FIRST_COMPUTE + URGENT)
                .min_by_key(|ring| {
                    self.queues
                        .values()
                        .filter(|queue| queue.ring == *ring)
                        .count()
                })
                .unwrap_or(FIRST_COMPUTE),
            _ => return Err(RenderError::Invalid),
        };
        let number = (0..MOST_QUEUES as u32)
            .find(|number| !self.queues.contains_key(number))
            .ok_or(RenderError::OutOfMemory)?;
        self.window.write_wide(FENCES, number.into(), 0);
        self.flush();
        let queue = Queue {
            space,
            ring,
            submitted: 0,
            given_up: 0,
        };
        self.queues.insert(number, queue);
        Ok(number)
    }

    fn close_queue(&mut self, queue: u32, _pages: &mut dyn Pages) {
        self.forget_reads();
        if !self.is_done(queue) {
            let _ = self.recover(queue);
        }
        self.queues.remove(&queue);
    }

    fn submit(&mut self, queue: u32, commands: &[Commands]) -> Result<(), RenderError> {
        let own = *self.queues.get(&queue).ok_or(RenderError::Invalid)?;
        let is_whole = |one: &Commands| {
            one.bytes > 0
                && one.bytes.is_multiple_of(4)
                && one.bytes / 4 <= packets::MOST_CALLED
                && one.address.is_multiple_of(match own.ring {
                    COPYING => 32,
                    _ => 4,
                })
                && one.address >= ADDRESS_START
                && one.address.saturating_add(one.bytes) <= ADDRESS_END
        };
        if !commands.iter().all(is_whole) {
            return Err(RenderError::Invalid);
        }
        self.forget_reads();
        let number = self.number_for(own.space)?;
        if self.spaces.get(&own.space).is_some_and(|own| own.is_stale) {
            self.forget_space(own.space)?;
        }
        let generation = self.engines.generation;
        let mut words = Vec::new();
        let written = self.rings[own.ring].written();
        match own.ring {
            COPYING => {}
            ring => {
                if ring == DRAWING {
                    packets::keep_context(&mut words);
                }
                packets::flush_caches(&mut words, generation);
            }
        }
        for one in commands {
            let count = (one.bytes / 4) as u32;
            match own.ring {
                COPYING => packets::copy::call(&mut words, written, one.address, count, number),
                ring => packets::call(&mut words, one.address, count, number, ring != DRAWING),
            }
        }
        if own.ring == DRAWING && generation < Generation::Eleven {
            packets::switch_buffer(&mut words);
        }
        let value = own.submitted + 1;
        let address = self.fence_address(queue as usize);
        match own.ring {
            COPYING => packets::copy::signal(&mut words, generation, address, value),
            _ => packets::signal(&mut words, generation, address, value),
        }
        if !self.rings[own.ring].has_room(&self.window, words.len() as u64) {
            return Err(RenderError::Busy);
        }
        self.hand_over(own.ring, &words);
        if let Some(queue) = self.queues.get_mut(&queue) {
            queue.submitted = value;
        }
        Ok(())
    }

    fn completed(&mut self, queue: u32) -> u64 {
        self.forget_reads();
        self.queues
            .get(&queue)
            .map_or(0, |own| self.done(queue, own))
    }

    fn look(&mut self) -> Findings {
        let mut findings = Findings::default();
        for event in self.interrupts.take(&self.registers) {
            match event {
                Event::Fault {
                    space,
                    address,
                    is_graphics,
                } => {
                    let owner = self.numbers[space as usize].map(|(space, _)| space);
                    let known = Fault {
                        space: owner,
                        address,
                    };
                    if !findings.faults.contains(&known) {
                        findings.faults.push(known);
                    }
                    self.hubs[usize::from(!is_graphics)].clear_fault(&self.registers);
                }
                Event::BadCommands { processor, pipe } => {
                    let ring = match processor {
                        0 => DRAWING,
                        _ => FIRST_COMPUTE + pipe as usize,
                    };
                    self.forget_reads();
                    findings.stopped.extend(self.running_on(ring));
                }
            }
        }
        findings.stopped.dedup();
        findings
    }

    fn recover(&mut self, queue: u32) -> Result<(), RenderError> {
        const STEP_US: u32 = 100;
        let own = *self.queues.get(&queue).ok_or(RenderError::Invalid)?;
        let number = self.spaces.get(&own.space).and_then(|space| space.number);
        if let Some(number) = number.filter(|_| own.ring != COPYING) {
            for _ in 0..STOP_US / STEP_US {
                self.engines.stop_waves(&self.registers, number);
                self.pause.microseconds(STEP_US);
                self.forget_reads();
                if self.is_done(queue) {
                    return Ok(());
                }
            }
        }
        for other in self.queues.values_mut() {
            other.given_up = other.submitted;
        }
        self.engines.reset(&self.registers, &mut *self.pause);
        if self.engines.generation.has_wide_processors() && self.starts != Starts::default() {
            self.engines.set_starts(&self.registers, &self.starts);
        }
        self.window.clear(FENCES);
        self.own_fence = 0;
        let submitted: Vec<(u32, u64)> = self
            .queues
            .iter()
            .map(|(&number, queue)| (number, queue.submitted))
            .collect();
        for (number, value) in submitted {
            self.window.write_wide(FENCES, number.into(), value);
        }
        self.start_rings().map_err(|_| RenderError::Lost)
    }

    fn clear_local(&mut self, start: u64, bytes: u64) -> bool {
        const MOST_AT_ONCE: u64 = 8 << 30;
        const LEAST_BYTES: u64 = 4;
        let end = start.saturating_add(bytes);
        let is_inside = start >= self.local.start && end <= self.local.end;
        if !is_inside || !(start | bytes).is_multiple_of(LEAST_BYTES) {
            return false;
        }
        let mut at = start;
        while at < end {
            let own = (end - at).min(MOST_AT_ONCE);
            let mut words = Vec::with_capacity(packets::copy::clear_words(own) as usize + 16);
            packets::copy::clear(&mut words, self.video.start + at, own);
            if !self.signal_own(COPYING, CLEAR_US, &words) {
                return false;
            }
            at += own;
        }
        true
    }

    fn clock(&mut self) -> u64 {
        let registers = &self.registers;
        registers.write(Block::Graphics, CLOCK_CAPTURE, 1);
        let low = registers.read(Block::Graphics, CLOCK_LOW);
        let high = registers.read(Block::Graphics, CLOCK_HIGH);
        u64::from(low) | u64::from(high) << 32
    }

    fn set_busy(&mut self, _is_busy: bool) {}

    fn suspend(&mut self) {
        const STEP_US: u32 = 1000;
        for _ in 0..STOP_US * 10 / STEP_US {
            self.forget_reads();
            if self.queues.keys().all(|&queue| self.is_done(queue)) {
                break;
            }
            self.pause.microseconds(STEP_US);
        }
        self.engines.halt(&self.registers, &mut *self.pause);
    }

    fn resume(&mut self) -> Result<(), RenderError> {
        for queue in self.queues.values_mut() {
            queue.given_up = queue.submitted;
        }
        self.interrupts = Interrupts::start(&self.registers, self.window);
        self.start_engines().map_err(|_| RenderError::Lost)?;
        let queues: Vec<(u32, u64)> = self
            .queues
            .iter()
            .map(|(&number, queue)| (number, queue.submitted))
            .collect();
        for (number, value) in queues {
            self.window.write_wide(FENCES, number.into(), value);
        }
        self.flush();
        self.numbers = [None; SPACES];
        for space in self.spaces.values_mut() {
            space.number = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
