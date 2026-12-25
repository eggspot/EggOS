//! Intel's GPUs from Skylake to Panther Lake at work for programs, those in processors and the
//! Arc cards. The driver starts them without any firmware: it gives the engines lists of
//! contexts itself, as all of them can still take them.
//!
//! Each queue of a program is a context with a ring and page tables. An engine works through
//! the list of two contexts that it has; when a queue that goes before them has something to
//! do, or others have waited long enough, it gets a new list and goes on with the old contexts
//! later.

pub mod chips;
pub mod contexts;
pub mod engines;
pub mod interrupts;
pub mod memory;
pub mod packets;
pub mod power;
pub mod quirks;
pub mod registers;

use super::radix::Tables;
use super::{Fault, Findings, LocalMemory, Page, Pages, Pause, Piece, RenderDriver, RenderError};
use crate::io::RegisterIo;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use chips::{Chip, Shape};
use contexts::{Beginning, Context, IMAGE_BYTES, MOST_WORDS, PLACE_BYTES, RING_BYTES};
use core::cmp::Reverse;
use eggos_gpu_abi::{Commands, Info, access, driver, intel as facts, queue_kind};
use engines::{Engine, EngineKind};
use memory::{LOCAL_PAGE, OWN_BYTES, OwnPages, PageEntries, Shelf};
use power::Power;
use registers::Registers;

/// The addresses of the engines' own table that the driver needs for itself.
pub const GLOBAL_BYTES: u64 = 64 << 20;
const PLACES: u32 = (GLOBAL_BYTES / PLACE_BYTES) as u32;
/// Where that table is among the registers.
const GLOBAL_TABLE: usize = 8 << 20;

/// The first place has what all queues share: a number for each queue, which says how many of
/// its submissions are done, a page for each engine and one that nobody reads.
const SHARED_BYTES: u64 = 32 << 10;
const STATUS_PAGES: u32 = 0x1000;
const SCRATCH: u32 = 0x7000;

/// The driver has a queue on each engine too, by the engine's place.
const FIRST_OWN: u32 = 1;
const FIRST_FREE: u32 = 4;
const OWN_PRIORITY: u32 = 1 << 8;
/// Where the GPU's own memory is in the driver's address space.
const IDENTITY: u64 = 1 << 40;

const ADDRESS_START: u64 = 1 << 21;
const TEST_US: u32 = 1_000_000;
const CLEAR_US: u32 = 5_000_000;
const LEAVE_US: u32 = 500_000;
const SLICES_IN_SECOND: u64 = 200;

/// Why a GPU doesn't work for programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    /// This driver doesn't know it.
    Unknown,
    /// Its parts don't wake up.
    Asleep,
    /// The machine's firmware hasn't made its memory ready.
    MemoryNotReady,
    /// There is too little memory.
    NoRoom,
    /// It can't be reset.
    Stuck,
    /// An engine doesn't run what it is given.
    Silent(EngineKind),
}

/// What the machine says of the GPU, before anything has been started.
#[derive(Debug, Clone, Copy)]
pub struct Card {
    pub device: u16,
    pub revision: u8,
    pub bus_place: u64,
    /// The first of [`GLOBAL_BYTES`] addresses of the engines' table that nothing else uses.
    pub global_start: u64,
    /// Where the processor reaches the GPU's own memory, how much of it, and the first byte
    /// that nothing else uses.
    pub mapped_at: u64,
    pub mapped_bytes: u64,
    pub free_from: u64,
    pub machine_bytes: u64,
}

/// Finds [`GLOBAL_BYTES`] addresses of the engines' table, of which there are `span`, that are
/// clear of what the machine's firmware shows on the screens: high up, as the firmware starts
/// at the lowest ones.
pub fn free_global_range<R: RegisterIo>(registers: &R, span: u64) -> Option<u64> {
    const CONTROL: usize = 0x7_0180;
    const SURFACE: usize = 0x7_019C;
    const PIPE: usize = 0x1000;
    const IS_ON: u32 = 1 << 31;
    let shown: Vec<u64> = (0..4)
        .filter(|pipe| registers.read32(CONTROL + pipe * PIPE) & IS_ON != 0)
        .map(|pipe| u64::from(registers.read32(SURFACE + pipe * PIPE) & !0xFFF))
        .collect();
    let is_free = |start: u64| {
        let near = start.saturating_sub(GLOBAL_BYTES)..start + GLOBAL_BYTES;
        !shown.iter().any(|surface| near.contains(surface))
    };
    (1..=span.min(1 << 32) / GLOBAL_BYTES)
        .map(|from_end| span.min(1 << 32) - from_end * GLOBAL_BYTES)
        .find(|&start| is_free(start))
}

impl Card {
    pub fn is_known(&self) -> bool {
        Chip::of(self.device).is_some()
    }

    /// Whether the GPU has memory of its own, a part of which the driver needs.
    pub fn has_local_memory(&self) -> bool {
        Chip::of(self.device).is_some_and(|chip| chip.has_local_memory())
    }

    /// Where that part starts, if there is room.
    pub fn own_part(&self) -> Option<u64> {
        const BOUNDARY: u64 = 2 << 20;
        let start = self.free_from.next_multiple_of(BOUNDARY);
        (start.checked_add(OWN_BYTES)? <= self.mapped_bytes).then_some(start)
    }
}

/// An address space.
#[derive(Debug)]
struct Space {
    tables: Tables<PageEntries>,
    /// The table before the first, on chips with one more level.
    top: Option<Page>,
    empty: Vec<Page>,
}

#[derive(Debug)]
struct Queue {
    space: u32,
    engine: usize,
    priority: u32,
    context: Context,
    submitted: u64,
    /// What counts as done whatever the GPU has written.
    given_up: u64,
    /// The submission that the engine has begun with.
    started: u64,
    /// When it had its last turn.
    turn: u64,
}

/// An Intel GPU at work: its registers, with the engines' table behind them, are `R`.
pub struct Intel<R> {
    registers: Registers<R>,
    chip: Chip,
    shape: Shape,
    pause: Box<dyn Pause>,
    power: Power,
    engines: Vec<Engine>,
    /// When each engine's first context had its turn.
    turns: Vec<u64>,
    shared: Page,
    global_start: u64,
    shelf: Option<Shelf>,
    spaces: BTreeMap<u32, Space>,
    queues: BTreeMap<u32, Queue>,
    next_space: u32,
    own_space: u32,
    turn: u64,
    /// The registers that belong to each context that draws, with their values.
    context_words: Vec<(u32, u32)>,
    local: Option<LocalMemory>,
    info: Info,
}

impl<R: RegisterIo + Send> Intel<R> {
    /// Starts the GPU. `pointer` is where the processor reaches the driver's part of the GPU's
    /// own memory, [`Card::own_part`], where it has some.
    ///
    /// # Errors
    /// Where the GPU isn't known, doesn't wake up or doesn't run what it is given.
    pub fn start(
        card: &Card,
        io: R,
        pointer: Option<*mut u8>,
        mut pause: Box<dyn Pause>,
        pages: &mut dyn Pages,
    ) -> Result<Self, StartError> {
        const MEMORY_STATE: usize = 0x10_1010;
        const MEMORY_IS_READY: u32 = 1 << 7;
        let mut chip = Chip::of(card.device).ok_or(StartError::Unknown)?;
        let mut power = Power::new(chip);
        power.forget(&io);
        if !power.wake(&io, &mut *pause) {
            return Err(StartError::Asleep);
        }
        chip.read_version(&io);
        let shape = Shape::read(&chip, &io);
        let registers = Registers::new(io, &chip, &shape);
        registers.start_steering();
        let (shelf, local) = match (chip.has_local_memory(), pointer) {
            (false, _) => (None, None),
            (true, None) => return Err(StartError::NoRoom),
            (true, Some(pointer)) => {
                if registers.read(MEMORY_STATE) & MEMORY_IS_READY == 0 {
                    return Err(StartError::MemoryNotReady);
                }
                let start = card.own_part().ok_or(StartError::NoRoom)?;
                let local = LocalMemory {
                    start: start + OWN_BYTES,
                    end: memory::local_end(&registers, &chip),
                    mapped_at: card.mapped_at,
                    mapped_bytes: card.mapped_bytes,
                };
                if local.start >= local.end {
                    return Err(StartError::NoRoom);
                }
                (Some(Shelf::new(pointer, start)), Some(local))
            }
        };
        let kinds = [EngineKind::Drawing, EngineKind::Copy, EngineKind::Compute];
        let engines: Vec<Engine> = kinds
            .into_iter()
            .filter(|kind| *kind != EngineKind::Compute || chip.has_compute_engine())
            .map(|kind| Engine::new(chip, kind))
            .collect();
        let shared = pages.take(SHARED_BYTES).ok_or(StartError::NoRoom)?;
        let mut own = Self {
            info: describe(card, &chip, &shape, &registers),
            turns: alloc::vec![0; engines.len()],
            registers,
            chip,
            shape,
            pause,
            power,
            engines,
            shared,
            global_start: card.global_start,
            shelf,
            spaces: BTreeMap::new(),
            queues: BTreeMap::new(),
            next_space: 1,
            own_space: 0,
            turn: 0,
            context_words: Vec::new(),
            local,
        };
        let started = own.start_engines(pages);
        if let Err(error) = started {
            own.take_down(pages);
            return Err(error);
        }
        Ok(own)
    }

    /// Stops what was started, when the rest can't be.
    fn take_down(&mut self, pages: &mut dyn Pages) {
        engines::reset_whole(&self.registers, &self.chip, &self.engines, &mut *self.pause);
        for (_, queue) in core::mem::take(&mut self.queues) {
            self.give_back(queue.context, pages);
        }
        self.close_space(self.own_space, pages);
        pages.give_back(self.shared);
        self.power.rest(&self.registers.io);
    }

    /// Makes the driver's own queues and sees that each engine runs.
    fn start_engines(&mut self, pages: &mut dyn Pages) -> Result<(), StartError> {
        let no_room = |_| StartError::NoRoom;
        self.bring_up()?;
        self.own_space = self.create_space(pages).map_err(no_room)?;
        if let Some(local) = self.local {
            let piece = Piece {
                start: local.start,
                bytes: local.end - local.start,
                is_local: true,
            };
            let all = access::READ | access::WRITE;
            let address = IDENTITY + local.start;
            self.bind(self.own_space, address, &[piece], all, pages)
                .map_err(no_room)?;
        }
        for at in 0..self.engines.len() {
            let number = FIRST_OWN + at as u32;
            self.add_queue(number, self.own_space, at, OWN_PRIORITY, pages)
                .map_err(no_room)?;
        }
        for at in 0..self.engines.len() {
            if !self.signal_own(at, TEST_US, &[]) {
                return Err(StartError::Silent(self.engines[at].kind));
            }
        }
        Ok(())
    }

    /// Resets the GPU and sets up all that a reset takes away.
    fn bring_up(&mut self) -> Result<(), StartError> {
        let pause = &mut *self.pause;
        if !self.power.wake(&self.registers.io, pause) {
            return Err(StartError::Asleep);
        }
        let registers = &self.registers;
        if !engines::reset_whole(registers, &self.chip, &self.engines, pause) {
            return Err(StartError::Stuck);
        }
        registers.start_steering();
        memory::start_kinds(registers, &self.chip);
        quirks::apply(registers, &quirks::whole(&self.chip));
        self.map_shared();
        interrupts::start(&self.registers, &self.chip);
        self.power.start(&self.registers);
        for at in 0..self.engines.len() {
            self.start_engine(at);
        }
        let settings = quirks::context(&self.chip, &self.shape);
        self.context_words = quirks::words(&self.registers, &settings);
        Ok(())
    }

    fn start_engine(&mut self, at: usize) {
        let registers = &self.registers;
        let chip = &self.chip;
        if chip.version < 1200 {
            memory::start_message_kinds(registers, chip);
        }
        let engine = &mut self.engines[at];
        if engine.kind == EngineKind::Drawing {
            quirks::apply(registers, &quirks::shaders(chip));
        }
        for &(register, change) in quirks::every_engine(chip) {
            let register = register + engines::base(engine.kind) as u32;
            quirks::apply(registers, &[(register, change)]);
        }
        let working = self.shape.groups(8);
        let shares = (0..4)
            .filter(|group| !working.contains(group))
            .fold(0, |all, group| all | 7 << (3 * group));
        let status = self.global_start as u32 + STATUS_PAGES * (1 + at as u32);
        let open = quirks::open_registers(chip);
        engine.start(registers, status, open, shares);
    }

    fn map_global(&self, at: u64, page: &Page) {
        const PAGE: u64 = 4096;
        let mut entry = GLOBAL_TABLE + (at / PAGE) as usize * 8;
        for place in 0..page.bytes / PAGE {
            let word = memory::global_entry(&self.chip, page.physical + place * PAGE);
            self.registers.write(entry, word as u32);
            self.registers.write(entry + 4, (word >> 32) as u32);
            entry += 8;
        }
        memory::flush_global(&self.registers, entry - 8);
    }

    fn place(&self, number: u32) -> u64 {
        self.global_start + u64::from(number) * PLACE_BYTES
    }

    fn map_shared(&self) {
        self.map_global(self.global_start, &self.shared);
        for (&number, queue) in &self.queues {
            self.map_context(number, &queue.context);
        }
    }

    fn map_context(&self, number: u32, context: &Context) {
        let place = self.place(number);
        self.map_global(place, &context.image);
        self.map_global(place + IMAGE_BYTES, &context.ring);
    }

    fn add_queue(
        &mut self,
        number: u32,
        space: u32,
        engine: usize,
        priority: u32,
        pages: &mut dyn Pages,
    ) -> Result<(), RenderError> {
        let own = self.spaces.get(&space).ok_or(RenderError::Invalid)?;
        let entries = own.tables.entries();
        let first = own.top.map_or(own.tables.root(), |top| top.physical);
        let beginning = Beginning {
            tables: match self.chip.version {
                2000.. => entries.table_entry(first),
                _ => first & !LOCAL_PAGE,
            },
            space,
            power: chips::power_request(&self.chip, &self.shape),
        };
        let ring = pages
            .take(RING_BYTES.into())
            .ok_or(RenderError::OutOfMemory)?;
        let Some(image) = self.own_pages(pages).take(IMAGE_BYTES) else {
            pages.give_back(ring);
            return Err(RenderError::OutOfMemory);
        };
        let kind = self.engines[engine].kind;
        let place = self.place(number);
        let context = Context::new(self.chip, kind, number, place, beginning, (image, ring));
        self.map_context(number, &context);
        self.shared.write(number as usize, 0);
        let queue = Queue {
            space,
            engine,
            priority,
            context,
            submitted: 0,
            given_up: 0,
            started: 0,
            turn: 0,
        };
        self.queues.insert(number, queue);
        Ok(())
    }

    fn own_pages<'a>(&'a mut self, machine: &'a mut dyn Pages) -> OwnPages<'a> {
        OwnPages {
            shelf: self.shelf.as_mut(),
            machine,
        }
    }

    fn give_back(&mut self, context: Context, pages: &mut dyn Pages) {
        pages.give_back(context.ring);
        self.own_pages(pages).give_back(context.image);
    }

    fn done(&self, number: u32, queue: &Queue) -> u64 {
        let written = self.shared.read(number as usize);
        written.min(queue.submitted).max(queue.given_up)
    }

    fn is_done(&self, number: u32) -> bool {
        self.queues
            .get(&number)
            .is_none_or(|queue| self.done(number, queue) >= queue.submitted)
    }

    /// Puts words into a queue's ring, whose last write its next number, and has its engine
    /// know.
    fn send(&mut self, number: u32, words: Vec<u32>) -> Result<(), RenderError> {
        let queue = self.queues.get(&number).ok_or(RenderError::Invalid)?;
        let done = self.done(number, queue);
        let queue = self.queues.get_mut(&number).ok_or(RenderError::Invalid)?;
        if !queue.context.has_room(words.len(), done) {
            return Err(RenderError::Busy);
        }
        queue.submitted += 1;
        queue.context.put(queue.submitted, words);
        let at = queue.engine;
        self.pump(at);
        self.schedule(at, false);
        Ok(())
    }

    /// Runs the driver's own words on an engine and waits for them; whether they were done in
    /// time.
    fn signal_own(&mut self, at: usize, microseconds: u32, words: &[u32]) -> bool {
        const STEP_US: u32 = 10;
        let number = FIRST_OWN + at as u32;
        let kind = self.engines[at].kind;
        let Some(queue) = self.queues.get(&number) else {
            return false;
        };
        let value = queue.submitted + 1;
        let mut all = Vec::with_capacity(words.len() + 40);
        packets::forget(&mut all, &self.chip, kind, self.scratch());
        all.extend_from_slice(words);
        packets::signal(&mut all, &self.chip, kind, self.fence(number), value);
        if self.send(number, all).is_err() {
            return false;
        }
        for _ in 0..=microseconds / STEP_US {
            if self.is_done(number) {
                return true;
            }
            self.pause.microseconds(STEP_US);
            self.pump(at);
            self.schedule(at, false);
        }
        false
    }

    fn scratch(&self) -> u32 {
        self.global_start as u32 + SCRATCH
    }

    fn fence(&self, number: u32) -> u32 {
        self.global_start as u32 + number * 8
    }

    /// Reads what an engine has said, and notes whose turn it is.
    fn pump(&mut self, at: usize) {
        let engine = &mut self.engines[at];
        let before = engine.loaded.first().copied();
        engine.take_events(&self.registers);
        let first = engine.loaded.first().copied();
        let next = || {
            engine
                .asked
                .as_ref()
                .and_then(|asked| asked.first().copied())
        };
        let Some(number) = first.or_else(next) else {
            return;
        };
        if first != before {
            self.turn += 1;
            self.turns[at] = self.read_clock();
        }
        let turn = self.turn;
        let Some(queue) = self.queues.get(&number) else {
            return;
        };
        let begun = self.done(number, queue) + 1;
        if let Some(queue) = self.queues.get_mut(&number) {
            queue.started = begun;
            queue.turn = turn;
        }
    }

    /// Gives an engine the contexts that it should have, unless it has them. `is_over` says
    /// that the first has had its share.
    fn schedule(&mut self, at: usize, is_over: bool) {
        if self.engines[at].asked.is_some() {
            return;
        }
        let mut waiting: Vec<(Reverse<u32>, u64, u32)> = self
            .queues
            .iter()
            .filter(|(_, queue)| queue.engine == at)
            .filter(|(number, queue)| self.done(**number, queue) < queue.submitted)
            .map(|(&number, queue)| (Reverse(queue.priority), queue.turn, number))
            .collect();
        waiting.sort_unstable();
        let Some(&(best, _, _)) = waiting.first() else {
            return;
        };
        let running = self.engines[at].loaded.first().copied();
        let kept = waiting
            .iter()
            .position(|&(priority, _, number)| Some(number) == running && priority == best)
            .filter(|_| !is_over);
        if let Some(kept) = kept {
            let own = waiting.remove(kept);
            waiting.insert(0, own);
        }
        waiting.truncate(2);
        let list: Vec<u32> = waiting.iter().map(|&(_, _, number)| number).collect();
        let has_news = list.iter().any(|number| {
            self.queues
                .get(number)
                .is_some_and(|queue| queue.context.has_news())
        });
        if !has_news && list == self.engines[at].loaded {
            return;
        }
        let mut words: Vec<(u32, u64)> = Vec::with_capacity(list.len());
        for number in list {
            if let Some(queue) = self.queues.get_mut(&number) {
                words.push((number, queue.context.descriptor()));
            }
        }
        self.engines[at].load(&self.registers, &words);
    }

    /// Has an engine leave a queue's context, so that nothing of it is used any more; whether
    /// it did.
    fn leave(&mut self, number: u32, at: usize) -> bool {
        const STEP_US: u32 = 10;
        self.pump(at);
        if !self.engines[at].has(number) {
            return true;
        }
        if !self.signal_own(at, LEAVE_US, &[]) {
            return false;
        }
        for _ in 0..LEAVE_US / STEP_US {
            self.pump(at);
            if !self.engines[at].has(number) {
                return true;
            }
            self.pause.microseconds(STEP_US);
        }
        false
    }

    /// Starts everything again. What isn't done of the queues' work runs once more.
    fn start_again(&mut self) -> Result<(), RenderError> {
        self.bring_up().map_err(|_| RenderError::Lost)?;
        self.start_over(|_, _| true);
        for at in 0..self.engines.len() {
            self.schedule(at, false);
        }
        Ok(())
    }

    /// Writes the contexts anew that were in the engines when they were reset.
    fn start_over(&mut self, was_in: impl Fn(u32, usize) -> bool) {
        let numbers: Vec<(u32, u64)> = self
            .queues
            .iter()
            .filter(|(number, queue)| was_in(**number, queue.engine))
            .map(|(&number, queue)| (number, self.done(number, queue)))
            .collect();
        for (number, done) in numbers {
            if let Some(queue) = self.queues.get_mut(&number) {
                queue.context.start_over(done);
            }
        }
    }

    fn read_clock(&self) -> u64 {
        const CLOCK: usize = 0x2358;
        const HIGH_BITS: u32 = 0xF;
        let mut high = self.registers.read(CLOCK + 4) & HIGH_BITS;
        loop {
            let low = self.registers.read(CLOCK);
            let again = self.registers.read(CLOCK + 4) & HIGH_BITS;
            if again == high {
                return u64::from(high) << 32 | u64::from(low);
            }
            high = again;
        }
    }

    fn wake(&mut self) -> Result<(), RenderError> {
        if self.power.is_awake() {
            return Ok(());
        }
        match self.power.wake(&self.registers.io, &mut *self.pause) {
            true => {
                self.power.check_sleep(&self.registers);
                self.power.run(&self.registers, true);
                Ok(())
            }
            false => Err(RenderError::Lost),
        }
    }

    /// Has the engines forget how they translated addresses, where registers can say so.
    fn forget_translations(&mut self) {
        const OLD: [usize; 2] = [0x4260, 0x426C];
        const NEW: [usize; 3] = [0xCED8, 0xCEE4, 0xCF04];
        const COUNTERS: usize = 0xCEEC;
        const FORGET_US: u32 = 4000;
        let registers = &self.registers;
        let places: &[usize] = match self.chip.version {
            ..1200 => &OLD,
            _ => &NEW[..self.engines.len()],
        };
        for (place, &register) in places.iter().enumerate() {
            let is_compute = place == 2;
            registers.write(register, if is_compute { 1 << 16 | 1 } else { 1 });
        }
        if self.chip.version == 1200 || self.chip.version == 1210 {
            registers.write(COUNTERS, 1);
        }
        for &register in places {
            registers.wait(register, FORGET_US, &mut *self.pause, |word| word & 1 == 0);
        }
    }

    /// Waits until a space's queues have nothing left to do; those that take too long lose
    /// their work.
    fn finish_space(&mut self, space: u32) {
        const STEP_US: u32 = 20;
        let numbers: Vec<(u32, usize)> = self
            .queues
            .iter()
            .filter(|(_, queue)| queue.space == space)
            .map(|(&number, queue)| (number, queue.engine))
            .collect();
        for (number, at) in numbers {
            for _ in 0..LEAVE_US / STEP_US {
                if self.is_done(number) {
                    break;
                }
                self.pause.microseconds(STEP_US);
                self.pump(at);
                self.schedule(at, false);
            }
            if !self.is_done(number) {
                let _ = self.recover(number);
            }
        }
    }

    /// What the GPU says of an access that it couldn't do.
    fn read_fault(&self) -> Option<Fault> {
        const OLD: [usize; 3] = [0x4094, 0x4B10, 0x4B14];
        const NEW: [usize; 3] = [0xCEC4, 0xCEB8, 0xCEBC];
        const FROM_COPIES: u32 = 4;
        let [state, low, high] = if self.chip.version < 1200 { OLD } else { NEW };
        let registers = &self.registers;
        let word = registers.read_one(state);
        if word & 1 == 0 {
            return None;
        }
        let page = registers.read_one(low);
        let above = registers.read_one(high) & 0xF;
        registers.write(state, word & !1);
        let is_copy = word >> 12 & 0x7 == FROM_COPIES;
        let space = self
            .engines
            .iter()
            .filter(|engine| (engine.kind == EngineKind::Copy) == is_copy)
            .filter_map(|engine| self.queues.get(engine.loaded.first()?))
            .map(|queue| queue.space)
            .find(|&space| space != self.own_space);
        Some(Fault {
            space,
            address: u64::from(page) << 12 | u64::from(above) << 44,
        })
    }
}

fn describe<R: RegisterIo>(
    card: &Card,
    chip: &Chip,
    shape: &Shape,
    registers: &Registers<R>,
) -> Info {
    const VENDOR: u32 = 0x8086;
    const CLOCK_BITS: u32 = 36;
    let mut info = Info::EMPTY;
    info.driver = driver::INTEL;
    info.vendor = VENDOR;
    info.device = card.device.into();
    info.revision = card.revision.into();
    info.queues[queue_kind::DRAWING as usize] = 1;
    info.queues[queue_kind::COMPUTE as usize] = chip.has_compute_engine().into();
    info.queues[queue_kind::COPYING as usize] = 1;
    info.shared_bytes = card.machine_bytes;
    info.address_start = ADDRESS_START;
    info.address_end = 1 << chip.address_bits();
    info.page_bytes = memory::least_page(chip);
    info.large_page_bytes = 2 << 20;
    info.clock_frequency = chips::clock_frequency(chip, registers);
    info.clock_bits = CLOCK_BITS;
    info.bus_place = card.bus_place;
    info.set_name(chip.family.name());
    let own = &mut info.facts;
    own[facts::GRAPHICS_VERSION] = chip.version;
    own[facts::STEPPING] = card.revision.into();
    own[facts::FAMILY] = chip.family.number();
    own[facts::SLICES] = shape.slices;
    own[facts::SUBSLICES] = shape.subslices();
    own[facts::EXECUTION_UNITS] = shape.processors;
    own[facts::THREADS] = shape.threads;
    own[facts::CACHE_BANKS] = shape.banks;
    let has_flat_compression =
        chip.version >= 1255 && chip.has_local_memory() || chip.version >= 2000;
    for (is_so, bit) in [
        (chip.shares_cache(), facts::flag::SHARES_CACHE),
        (chip.has_local_memory(), facts::flag::HAS_LOCAL_MEMORY),
        (has_flat_compression, facts::flag::HAS_FLAT_COMPRESSION),
    ] {
        own[facts::FLAGS] |= if is_so { bit } else { 0 };
    }
    let is_smallest = chip.family.is_small_nine() && shape.subslices() < 3;
    own[facts::VERTEX_THREADS] = match chip.version {
        _ if is_smallest => 56,
        _ if chip.family.is_small_nine() => 112,
        ..1100 => 336,
        ..1200 => 364,
        _ => 546,
    };
    own[facts::FRAGMENT_THREADS] = 64;
    own[facts::COMPUTE_THREADS] = shape.processors * shape.threads;
    let masks = facts::SUBSLICE_MASK..facts::SUBSLICE_MASK + shape.masks.len();
    own[masks].copy_from_slice(&shape.masks);
    memory::describe(chip, own);
    info
}

impl<R: RegisterIo + Send> RenderDriver for Intel<R> {
    fn info(&self) -> &Info {
        &self.info
    }

    fn local_memory(&self) -> Option<LocalMemory> {
        self.local
    }

    fn snoops(&self) -> bool {
        true
    }

    fn create_space(&mut self, pages: &mut dyn Pages) -> Result<u32, RenderError> {
        let chip = self.chip;
        let mut own = self.own_pages(pages);
        let (entries, mut empty) = PageEntries::new(&chip, &mut own)?;
        let made = Tables::new(entries, &mut own).and_then(|tables| {
            if chip.table_levels() < 5 {
                return Ok((tables, None));
            }
            match own.take(4096) {
                Some(top) => {
                    top.write(0, entries.table_entry(tables.root()));
                    own.write_back(&top);
                    Ok((tables, Some(top)))
                }
                None => {
                    tables.close(&mut own);
                    Err(RenderError::OutOfMemory)
                }
            }
        });
        let (tables, top) = match made {
            Ok(made) => made,
            Err(error) => {
                for page in empty.drain(..) {
                    own.give_back(page);
                }
                return Err(error);
            }
        };
        let number = self.next_space;
        self.next_space += 1;
        self.spaces.insert(number, Space { tables, top, empty });
        Ok(number)
    }

    fn close_space(&mut self, space: u32, pages: &mut dyn Pages) {
        let Some(own) = self.spaces.remove(&space) else {
            return;
        };
        let mut pages = self.own_pages(pages);
        own.tables.close(&mut pages);
        for page in own.empty.into_iter().chain(own.top) {
            pages.give_back(page);
        }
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
        let mut pages = OwnPages {
            shelf: self.shelf.as_mut(),
            machine: pages,
        };
        own.tables.bind(address, pieces, access, &mut pages)
    }

    fn unbind(&mut self, space: u32, address: u64, bytes: u64, pages: &mut dyn Pages) {
        if let Some(own) = self.spaces.get_mut(&space) {
            let mut pages = OwnPages {
                shelf: self.shelf.as_mut(),
                machine: pages,
            };
            own.tables.unbind(address, bytes, &mut pages);
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        if !self.power.is_awake() {
            return;
        }
        if self.chip.version < 2000 {
            self.forget_translations();
        } else {
            self.finish_space(space);
        }
    }

    fn create_queue(
        &mut self,
        space: u32,
        kind: u32,
        priority: u32,
        pages: &mut dyn Pages,
    ) -> Result<u32, RenderError> {
        let has_compute = self.chip.has_compute_engine();
        let wanted = match kind {
            queue_kind::DRAWING => EngineKind::Drawing,
            queue_kind::COMPUTE if has_compute => EngineKind::Compute,
            queue_kind::COMPUTE => EngineKind::Drawing,
            queue_kind::COPYING => EngineKind::Copy,
            _ => return Err(RenderError::Invalid),
        };
        let at = self
            .engines
            .iter()
            .position(|engine| engine.kind == wanted)
            .ok_or(RenderError::Invalid)?;
        let number = (FIRST_FREE..PLACES)
            .find(|number| !self.queues.contains_key(number))
            .ok_or(RenderError::OutOfMemory)?;
        self.wake()?;
        self.add_queue(number, space, at, priority.min(OWN_PRIORITY - 1), pages)?;
        Ok(number)
    }

    fn close_queue(&mut self, queue: u32, pages: &mut dyn Pages) {
        let Some(at) = self.queues.get(&queue).map(|own| own.engine) else {
            return;
        };
        if self.wake().is_ok() {
            if !self.is_done(queue) {
                let _ = self.recover(queue);
            }
            if !self.leave(queue, at) {
                let _ = self.start_again();
            }
        }
        if let Some(own) = self.queues.remove(&queue) {
            self.give_back(own.context, pages);
        }
    }

    fn submit(&mut self, queue: u32, commands: &[Commands]) -> Result<(), RenderError> {
        const BOUNDARY: u64 = 8;
        let own = self.queues.get(&queue).ok_or(RenderError::Invalid)?;
        let end = self.info.address_end;
        let is_whole = |one: &Commands| {
            one.bytes > 0
                && one.bytes.is_multiple_of(4)
                && one.address.is_multiple_of(BOUNDARY)
                && one.address >= ADDRESS_START
                && one.address.saturating_add(one.bytes.into()) <= end
        };
        if queue < FIRST_FREE || !commands.iter().all(is_whole) {
            return Err(RenderError::Invalid);
        }
        let kind = self.engines[own.engine].kind;
        let value = own.submitted + 1;
        let chip = &self.chip;
        let switches_inside = chip.version >= 1200;
        let mut words = Vec::with_capacity(commands.len() * 3 + 128);
        packets::forget(&mut words, chip, kind, self.scratch());
        if kind == EngineKind::Drawing {
            packets::load_registers(&mut words, &self.context_words);
        }
        packets::allow_switches(&mut words, switches_inside);
        for one in commands {
            packets::call(&mut words, one.address);
        }
        packets::allow_switches(&mut words, false);
        packets::signal(&mut words, chip, kind, self.fence(queue), value);
        if words.len() > MOST_WORDS {
            return Err(RenderError::Invalid);
        }
        self.wake()?;
        self.send(queue, words)
    }

    fn completed(&mut self, queue: u32) -> u64 {
        self.queues
            .get(&queue)
            .map_or(0, |own| self.done(queue, own))
    }

    fn has_started(&mut self, queue: u32) -> bool {
        let at = self.queues.get(&queue).map(|own| own.engine);
        if let Some(at) = at.filter(|_| self.power.is_awake()) {
            self.pump(at);
        }
        self.queues
            .get(&queue)
            .is_none_or(|own| own.started > self.done(queue, own))
    }

    fn look(&mut self) -> Findings {
        let mut findings = Findings::default();
        interrupts::answer(&self.registers, &self.chip);
        if !self.power.is_awake() {
            return findings;
        }
        let slice = self.info.clock_frequency / SLICES_IN_SECOND;
        let now = self.read_clock();
        for at in 0..self.engines.len() {
            self.pump(at);
            let is_over = now.wrapping_sub(self.turns[at]) > slice;
            self.schedule(at, is_over);
        }
        findings.faults.extend(self.read_fault());
        findings
    }

    fn recover(&mut self, queue: u32) -> Result<(), RenderError> {
        self.wake()?;
        let own = self.queues.get(&queue).ok_or(RenderError::Invalid)?;
        let at = own.engine;
        self.pump(at);
        if self.is_done(queue) {
            return Ok(());
        }
        if let Some(own) = self.queues.get_mut(&queue) {
            own.given_up = own.submitted;
            self.shared.write(queue as usize, own.submitted);
        }
        let together: Vec<usize> = (0..self.engines.len())
            .filter(|&other| self.engines[other].is_reset_with(&self.engines[at]))
            .collect();
        let own: Vec<&Engine> = together.iter().map(|&at| &self.engines[at]).collect();
        let is_reset = engines::reset(&self.registers, &self.chip, &own, &mut *self.pause);
        if !is_reset {
            return self.start_again();
        }
        let were_in: Vec<u32> = self
            .queues
            .iter()
            .filter(|(number, own)| self.engines[own.engine].has(**number))
            .map(|(&number, _)| number)
            .collect();
        self.start_over(|number, engine| {
            number == queue || together.contains(&engine) && were_in.contains(&number)
        });
        for &at in &together {
            self.start_engine(at);
        }
        for &at in &together {
            self.schedule(at, false);
        }
        Ok(())
    }

    fn clear_local(&mut self, start: u64, bytes: u64) -> bool {
        const PAGE: u64 = 4096;
        const AT_ONCE: usize = 128;
        let Some(local) = self.local else {
            return false;
        };
        let end = start.saturating_add(bytes);
        let is_inside = start >= local.start && end <= local.end;
        if !is_inside || !(start | bytes).is_multiple_of(PAGE) || self.wake().is_err() {
            return false;
        }
        let copies = |engine: &Engine| engine.kind == EngineKind::Copy;
        let Some(at) = self.engines.iter().position(copies) else {
            return false;
        };
        let parts: Vec<u64> = (start..end)
            .step_by(packets::MOST_CLEARED as usize)
            .collect();
        parts.chunks(AT_ONCE).all(|some| {
            let mut words = Vec::new();
            for &part in some {
                let own = (end - part).min(packets::MOST_CLEARED);
                packets::clear(&mut words, &self.chip, IDENTITY + part, own);
            }
            self.signal_own(at, CLEAR_US, &words)
        })
    }

    fn clock(&mut self) -> u64 {
        let was_awake = self.power.is_awake();
        if self.wake().is_err() {
            return 0;
        }
        let clock = self.read_clock();
        if !was_awake {
            self.power.rest(&self.registers.io);
        }
        clock
    }

    fn set_busy(&mut self, is_busy: bool) {
        if is_busy {
            let _ = self.wake();
        } else if self.power.is_awake() {
            for at in 0..self.engines.len() {
                self.pump(at);
            }
            self.power.run(&self.registers, false);
            self.power.rest(&self.registers.io);
        }
    }

    fn suspend(&mut self) {
        const STEP_US: u32 = 1000;
        const WAIT_US: u32 = 1_000_000;
        if self.wake().is_err() {
            return;
        }
        for _ in 0..WAIT_US / STEP_US {
            let numbers: Vec<u32> = self.queues.keys().copied().collect();
            if numbers.into_iter().all(|number| self.is_done(number)) {
                break;
            }
            for at in 0..self.engines.len() {
                self.pump(at);
                self.schedule(at, false);
            }
            self.pause.microseconds(STEP_US);
        }
        for at in 0..self.engines.len() {
            self.signal_own(at, TEST_US, &[]);
        }
        self.power.rest(&self.registers.io);
    }

    fn resume(&mut self) -> Result<(), RenderError> {
        self.power.forget(&self.registers.io);
        for (&number, queue) in &mut self.queues {
            queue.given_up = queue.submitted;
            self.shared.write(number as usize, queue.submitted);
        }
        self.start_again()
    }
}

#[cfg(test)]
mod tests;
