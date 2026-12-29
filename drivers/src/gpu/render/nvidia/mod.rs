//! NVIDIA's GPUs from Turing to Ada at work for programs. The firmware on the GPU, GSP-RM,
//! which the screens' driver starts, makes the channels and shares the engines among them; this
//! driver keeps page tables, lists of commands and the memory in which drawing state is kept,
//! and tells a channel directly when it has something to do.
//!
//! Each address space is a client of GSP-RM's with an address space whose tables are ours. A
//! queue is a channel in it: one that draws and computes, or one that copies.

pub mod channels;
pub mod interrupts;
pub mod rm;
pub mod tables;
pub mod video;

use super::radix::Tables;
use super::{Findings, LocalMemory, Page, Pages, Pause, Piece, RenderDriver, RenderError};
use crate::gpu::nvidia_gsp::Chip;
use crate::io::RegisterIo;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use channels::{BLOCK_BYTES, COMPUTE_PLACE, COPY_PLACE, DRAWING_PLACE, ENTRIES, MOST_WORDS, Ring};
use eggos_gpu_abi::{Commands, Info, access, driver, nvidia as facts, queue_kind};
use interrupts::Interrupts;
use rm::{
    COPY_ENGINES, ChannelPlaces, Client, ContextBuffer, DRAWING_ENGINE, Engine, GivenBuffer,
    Refused, Rm, Static,
};
use tables::{ADDRESS_END, ADDRESS_START, FOR_THE_GPU, Flushed, PageEntries, flush};
use video::{CHANNELS, Free, OWN_BYTES, Window};

const LARGE_PAGE: u64 = 2 << 20;

/// The driver's part of an address space: first the buffers that all channels share, then a
/// part for each queue.
const SHARED_BYTES: u64 = 4 << 30;
const PART_BYTES: u64 = 1 << 30;
const PARTS: u32 = (((1 << 40) - ADDRESS_END - SHARED_BYTES) / PART_BYTES) as u32;
const PART_START: u64 = ADDRESS_END + SHARED_BYTES;

/// Where the GPU's own memory is in the driver's address space.
const IDENTITY: u64 = 1 << 38;
const OWN_SPACE: u32 = 1;
const OWN_CHANNEL: u32 = 1;
const FIRST_CHANNEL: u32 = 2;
const LAST_PRIORITY: u32 = 2;

/// The memory that keeps the state of queues that draw: enough for so many of them, unless that
/// is more than its share of all.
const DRAWING_QUEUES: u64 = 64;
const LEAST_DRAWING_QUEUES: u64 = 4;
const STATE_SHARE: u64 = 32;

const OWN_US: u32 = 5_000_000;

/// Why a GPU doesn't work for programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    /// This driver doesn't know it.
    Unknown,
    /// GSP-RM refused something.
    Refused(Refused),
    /// There is too little memory.
    NoRoom,
    /// It has no engine that draws, or none that copies.
    NoEngine,
    /// A channel doesn't run what it is given.
    Silent,
}

impl From<Refused> for StartError {
    fn from(refused: Refused) -> Self {
        Self::Refused(refused)
    }
}

impl From<RenderError> for StartError {
    fn from(error: RenderError) -> Self {
        match error {
            RenderError::Lost | RenderError::Busy => Self::Silent,
            RenderError::OutOfMemory | RenderError::Invalid => Self::NoRoom,
        }
    }
}

impl From<Refused> for RenderError {
    fn from(refused: Refused) -> Self {
        const NO_MEMORY: u32 = 0x51;
        match refused.status {
            None => Self::Lost,
            Some(NO_MEMORY) => Self::OutOfMemory,
            Some(_) => Self::Invalid,
        }
    }
}

/// What the machine says of the GPU.
#[derive(Debug, Clone, Copy)]
pub struct Card {
    pub chip: Chip,
    pub device: u16,
    pub revision: u8,
    pub bus_place: u64,
    /// Where the processor reaches the GPU's own memory, how much of it, and the first byte
    /// that the screens don't use.
    pub mapped_at: u64,
    pub mapped_bytes: u64,
    pub free_from: u64,
    pub machine_bytes: u64,
}

impl Card {
    pub fn is_known(&self) -> bool {
        Classes::of(self.chip).is_some()
    }

    /// Where the driver's own part of the GPU's memory starts, if there is room.
    pub fn own_part(&self) -> Option<u64> {
        let start = self.free_from.checked_next_multiple_of(LARGE_PAGE)?;
        (start.checked_add(OWN_BYTES)? <= self.mapped_bytes).then_some(start)
    }
}

/// The classes of objects that a chip knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Classes {
    channel: u32,
    drawing: u32,
    compute: u32,
    copy: u32,
}

impl Classes {
    fn of(chip: Chip) -> Option<Self> {
        let [channel, drawing, compute, copy] = match chip.architecture() {
            0x16 => [0xC46F, 0xC597, 0xC5C0, 0xC5B5],
            0x17 => [0xC56F, 0xC797, 0xC7C0, 0xC7B5],
            0x19 => [0xC56F, 0xC997, 0xC9C0, 0xC7B5],
            _ => return None,
        };
        Some(Self {
            channel,
            drawing,
            compute,
            copy,
        })
    }
}

#[derive(Debug)]
struct Space {
    client: Client,
    tables: Tables<PageEntries>,
    /// The parts that queues have, a bit for each.
    parts: u64,
    has_shared: bool,
}

/// A buffer of drawing state where it is in the GPU's memory and in an address space.
#[derive(Debug, Clone, Copy)]
struct PlacedBuffer {
    buffer: ContextBuffer,
    start: u64,
    address: u64,
}

impl PlacedBuffer {
    fn piece(&self) -> Piece {
        Piece {
            start: self.start,
            bytes: self.buffer.bytes,
            is_local: true,
        }
    }

    fn access(&self) -> u32 {
        let write = match self.buffer.is_read_only {
            true => 0,
            false => access::WRITE,
        };
        access::READ | write | FOR_THE_GPU
    }

    fn given(&self, is_filled: bool, is_seen: bool) -> GivenBuffer {
        GivenBuffer {
            number: self.buffer.number,
            address: is_seen.then_some(self.address),
            filled: is_filled.then_some((self.start, self.buffer.bytes)),
        }
    }
}

#[derive(Debug)]
struct Queue {
    space: u32,
    engine: Engine,
    is_copying: bool,
    priority: u32,
    part: u32,
    ring: Ring,
    methods: Page,
    state: Vec<PlacedBuffer>,
}

/// An NVIDIA GPU at work, with its registers `R`.
pub struct Nvidia<R> {
    registers: R,
    rm: Box<dyn Rm>,
    pause: Box<dyn Pause>,
    classes: Classes,
    own: Static,
    drawing: Engine,
    copying: Engine,
    /// The engine that copies for channels that draw.
    drawing_copies: Option<Engine>,
    method_bytes: u64,
    buffers: Vec<ContextBuffer>,
    /// The buffers of drawing state that all channels share.
    shared: Vec<PlacedBuffer>,
    interrupts: Interrupts,
    window: Window,
    state_memory: Free,
    /// By these the processor reaches the GPU's memory.
    _aperture: Option<Tables<PageEntries>>,
    spaces: BTreeMap<u32, Space>,
    queues: BTreeMap<u32, Queue>,
    /// Channels that GSP-RM has stopped since the last look.
    stopped: Vec<u32>,
    local: LocalMemory,
    info: Info,
}

fn taken_bytes(buffer: &ContextBuffer) -> u64 {
    buffer
        .bytes
        .next_multiple_of(buffer.alignment.min(LARGE_PAGE))
}

impl<R: RegisterIo + Send> Nvidia<R> {
    /// Starts the GPU's work for programs, once GSP-RM runs. `pointer` is where the processor
    /// reaches the driver's part of the GPU's memory, [`Card::own_part`].
    ///
    /// # Errors
    /// Where the GPU isn't known, GSP-RM refuses or a channel doesn't run what it is given.
    pub fn start(
        card: &Card,
        registers: R,
        pointer: *mut u8,
        mut rm: Box<dyn Rm>,
        mut pause: Box<dyn Pause>,
        pages: &mut dyn Pages,
    ) -> Result<Self, StartError> {
        let classes = Classes::of(card.chip).ok_or(StartError::Unknown)?;
        let own = rm::static_info(&mut *rm)?;
        let engines = own.engines(&mut *rm)?;
        let method_bytes = u64::from(own.method_bytes(&mut *rm)?)
            .max(4096)
            .next_power_of_two();
        let buffers = own.context_buffers(&mut *rm)?;
        let interrupts = Interrupts::new(&own.interrupts(&mut *rm)?);
        let find = |is_wanted: &dyn Fn(&Engine) -> bool| engines.iter().copied().find(is_wanted);
        let copies = |engine: &Engine| COPY_ENGINES.contains(&engine.number);
        let drawing =
            find(&|engine| engine.number == DRAWING_ENGINE).ok_or(StartError::NoEngine)?;
        let drawing_copies = find(&|engine| copies(engine) && engine.list == drawing.list);
        let copying = find(&|engine| copies(engine) && engine.list != drawing.list)
            .or(drawing_copies)
            .ok_or(StartError::NoEngine)?;

        let start = card.own_part().ok_or(StartError::NoRoom)?;
        let region = own
            .regions
            .iter()
            .find(|region| region.start <= start && start + OWN_BYTES < region.end)
            .ok_or(StartError::NoRoom)?;
        let sum = |is_wanted: &dyn Fn(&ContextBuffer) -> bool| -> u64 {
            let wanted = buffers.iter().filter(|buffer| is_wanted(buffer));
            wanted.map(taken_bytes).sum()
        };
        let each = sum(&|buffer| !buffer.is_shared);
        let state_bytes = (each * DRAWING_QUEUES)
            .min((region.end - region.start) / STATE_SHARE)
            .max(each * LEAST_DRAWING_QUEUES)
            + sum(&|buffer| buffer.is_shared);
        let state_start = region
            .end
            .checked_sub(state_bytes)
            .map(|start| start & !(LARGE_PAGE - 1))
            .filter(|&state| state > start + OWN_BYTES)
            .ok_or(StartError::NoRoom)?;
        let local = LocalMemory {
            start: start + OWN_BYTES,
            end: state_start,
            mapped_at: card.mapped_at,
            mapped_bytes: card.mapped_bytes,
        };
        let aperture = map_aperture(card, &own, &registers, &mut *pause, pages)?;
        let mut gpu = Self {
            info: describe(card, &classes, &own),
            registers,
            rm,
            pause,
            classes,
            drawing,
            copying,
            drawing_copies,
            method_bytes,
            buffers,
            shared: Vec::new(),
            interrupts,
            window: Window::new(pointer, start),
            state_memory: Free::of(state_start, region.end),
            own,
            _aperture: aperture,
            spaces: BTreeMap::new(),
            queues: BTreeMap::new(),
            stopped: Vec::new(),
            local,
        };
        if let Err(error) = gpu.start_channels(pages) {
            gpu.take_down(pages);
            return Err(error);
        }
        gpu.interrupts.start(&gpu.registers);
        Ok(gpu)
    }

    fn take_down(&mut self, pages: &mut dyn Pages) {
        let queues: Vec<u32> = self.queues.keys().copied().collect();
        for queue in queues {
            self.close_queue(queue, pages);
        }
        let spaces: Vec<u32> = self.spaces.keys().copied().collect();
        for space in spaces {
            self.close_space(space, pages);
        }
    }

    /// Makes the driver's own channel and the state that all others start with.
    fn start_channels(&mut self, pages: &mut dyn Pages) -> Result<(), StartError> {
        let space = self.create_space(pages)?;
        let whole = Piece {
            start: 0,
            bytes: self.own.bytes.next_multiple_of(LARGE_PAGE),
            is_local: true,
        };
        let all = access::READ | access::WRITE;
        self.bind(space, IDENTITY, &[whole], all, pages)?;
        self.add_queue(
            OWN_CHANNEL,
            space,
            queue_kind::COPYING,
            LAST_PRIORITY,
            pages,
        )?;
        if !self.run_own(&[]) {
            return Err(StartError::Silent);
        }
        let shared: Vec<ContextBuffer> = self
            .buffers
            .iter()
            .copied()
            .filter(|buffer| buffer.is_shared)
            .collect();
        self.shared = self.place(&shared, ADDRESS_END, SHARED_BYTES)?;
        self.make_first_state(pages)
    }

    /// Takes memory for buffers of drawing state, filled with zeros where GSP-RM expects that,
    /// and addresses from `address` on.
    fn place(
        &mut self,
        buffers: &[ContextBuffer],
        address: u64,
        bytes: u64,
    ) -> Result<Vec<PlacedBuffer>, RenderError> {
        let mut placed: Vec<PlacedBuffer> = Vec::with_capacity(buffers.len());
        let mut next = address;
        for &buffer in buffers {
            let own_address = next.next_multiple_of(buffer.alignment);
            next = own_address + buffer.bytes;
            let alignment = buffer.alignment.min(LARGE_PAGE);
            let start = match next <= address + bytes {
                true => self.state_memory.take(taken_bytes(&buffer), alignment),
                false => None,
            };
            let Some(start) = start else {
                self.give_back_state(&placed);
                return Err(RenderError::OutOfMemory);
            };
            placed.push(PlacedBuffer {
                buffer,
                start,
                address: own_address,
            });
        }
        if !self.clear_state(&placed) {
            self.give_back_state(&placed);
            return Err(RenderError::Lost);
        }
        Ok(placed)
    }

    fn clear_state(&mut self, buffers: &[PlacedBuffer]) -> bool {
        let mut words = Vec::new();
        for own in buffers.iter().filter(|own| own.buffer.is_filled) {
            channels::clear(&mut words, IDENTITY + own.start, own.buffer.bytes);
        }
        words.is_empty() || self.run_own(&words)
    }

    fn give_back_state(&mut self, buffers: &[PlacedBuffer]) {
        for own in buffers {
            let bytes = taken_bytes(&own.buffer);
            self.state_memory.give_back(own.start, bytes);
        }
    }

    /// Has GSP-RM make the state that every channel that draws starts with, on a channel of
    /// the driver's that is only there for this.
    fn make_first_state(&mut self, pages: &mut dyn Pages) -> Result<(), StartError> {
        let own: Vec<ContextBuffer> = self
            .buffers
            .iter()
            .copied()
            .filter(|buffer| !buffer.is_shared)
            .collect();
        let placed = self.place(&own, PART_START, PART_BYTES / 2)?;
        let number = (OWN_SPACE + 1..)
            .find(|number| !self.spaces.contains_key(number))
            .ok_or(StartError::NoRoom)?;
        let client = Client::numbered(number);
        let made = Tables::new(PageEntries, pages);
        let result = match made {
            Ok(mut tables) => {
                let result = self.fill_first_state(client, &mut tables, &placed, pages);
                client.close(&mut *self.rm);
                tables.close(pages);
                result
            }
            Err(error) => Err(error.into()),
        };
        self.give_back_state(&placed);
        result
    }

    fn fill_first_state(
        &mut self,
        client: Client,
        tables: &mut Tables<PageEntries>,
        placed: &[PlacedBuffer],
        pages: &mut dyn Pages,
    ) -> Result<(), StartError> {
        const LEVELS_ABOVE: usize = 3;
        let all: Vec<PlacedBuffer> = placed.iter().chain(&self.shared).copied().collect();
        for own in all.iter().filter(|own| own.buffer.is_seen_at_first()) {
            tables.bind(own.address, &[own.piece()], own.access(), pages)?;
        }
        let path = tables.path(rm::SHARED_START, LEVELS_ABOVE, pages)?;
        let path = [path[0], path[1], path[2]];
        client.open(&mut *self.rm)?;
        client.make_shared_space(&mut *self.rm, path)?;
        let number = FIRST_CHANNEL;
        let block = pages.take(BLOCK_BYTES).ok_or(StartError::NoRoom)?;
        let Some(methods) = pages.take(self.method_bytes) else {
            pages.give_back(block);
            return Err(StartError::NoRoom);
        };
        let list = Piece {
            start: block.physical,
            bytes: block.bytes,
            is_local: false,
        };
        let address = PART_START + PART_BYTES / 2;
        let whole = access::READ | access::WRITE;
        let result = tables
            .bind(address, &[list], whole, pages)
            .and_then(|()| {
                let root = Flushed::Space(tables.root());
                flush(&self.registers, &mut *self.pause, root)
            })
            .map_err(StartError::from)
            .and_then(|()| {
                self.window.clear(number);
                let places = self.places(number, self.drawing, address, &methods, true);
                let rm = &mut *self.rm;
                client.make_channel(rm, &places)?;
                let given: Vec<GivenBuffer> = all
                    .iter()
                    .map(|own| own.given(own.buffer.is_filled, own.buffer.is_seen_at_first()))
                    .collect();
                client.give_context(rm, number, &given)?;
                let object = (DRAWING_PLACE, self.classes.drawing);
                client.make_engine(rm, number, object, None)?;
                Ok(())
            });
        client.close_channel(&mut *self.rm, number);
        pages.give_back(block);
        pages.give_back(methods);
        result
    }

    fn places(
        &self,
        number: u32,
        engine: Engine,
        list: u64,
        methods: &Page,
        is_own: bool,
    ) -> ChannelPlaces {
        ChannelPlaces {
            number,
            class: self.classes.channel,
            engine: engine.number,
            list,
            entries: ENTRIES,
            instance: self.window.instance(number),
            ends: self.window.ends(number),
            methods: (methods.physical, self.method_bytes),
            is_own,
        }
    }

    /// The engines' objects on a queue's channel: the place, the class and the engine that
    /// copies.
    fn objects(&self, is_copying: bool) -> Vec<(u32, u32, Option<u32>)> {
        let copies = |engine: Engine| (COPY_PLACE, self.classes.copy, Some(engine.number));
        if is_copying {
            return [copies(self.copying)].into();
        }
        let mut all: Vec<(u32, u32, Option<u32>)> = [
            (DRAWING_PLACE, self.classes.drawing, None),
            (COMPUTE_PLACE, self.classes.compute, None),
        ]
        .into();
        all.extend(self.drawing_copies.map(copies));
        all
    }

    fn add_queue(
        &mut self,
        number: u32,
        space: u32,
        kind: u32,
        priority: u32,
        pages: &mut dyn Pages,
    ) -> Result<(), RenderError> {
        let own = self.spaces.get(&space).ok_or(RenderError::Invalid)?;
        let part = own.parts.trailing_ones();
        if part >= PARTS {
            return Err(RenderError::OutOfMemory);
        }
        let is_copying = match kind {
            queue_kind::DRAWING | queue_kind::COMPUTE => false,
            queue_kind::COPYING => true,
            _ => return Err(RenderError::Invalid),
        };
        let address = PART_START + u64::from(part) * PART_BYTES;
        let state = match is_copying {
            true => Vec::new(),
            false => {
                let own: Vec<ContextBuffer> = self
                    .buffers
                    .iter()
                    .copied()
                    .filter(|buffer| !buffer.is_shared)
                    .collect();
                self.place(&own, address + LARGE_PAGE, PART_BYTES - LARGE_PAGE)?
            }
        };
        let taken = pages.take(BLOCK_BYTES).and_then(|block| {
            let methods = pages.take(self.method_bytes);
            if methods.is_none() {
                pages.give_back(block);
            }
            Some((block, methods?))
        });
        let Some((block, methods)) = taken else {
            self.give_back_state(&state);
            return Err(RenderError::OutOfMemory);
        };
        let objects: Vec<(u32, u32)> = self
            .objects(is_copying)
            .into_iter()
            .map(|(place, class, _)| (place, class))
            .collect();
        let queue = Queue {
            space,
            engine: if is_copying {
                self.copying
            } else {
                self.drawing
            },
            is_copying,
            priority,
            part,
            ring: Ring::new(block, address, &objects),
            methods,
            state,
        };
        self.queues.insert(number, queue);
        if let Some(own) = self.spaces.get_mut(&space) {
            own.parts |= 1 << part;
        }
        let made = self
            .map_queue(number, pages)
            .and_then(|()| self.open_channel(number));
        if made.is_err() {
            self.remove_queue(number, pages);
        }
        made
    }

    /// Maps all that a queue's channel uses.
    fn map_queue(&mut self, number: u32, pages: &mut dyn Pages) -> Result<(), RenderError> {
        let queue = self.queues.get(&number).ok_or(RenderError::Invalid)?;
        let space = self
            .spaces
            .get_mut(&queue.space)
            .ok_or(RenderError::Invalid)?;
        let block = Piece {
            start: queue.ring.block.physical,
            bytes: queue.ring.block.bytes,
            is_local: false,
        };
        let all = access::READ | access::WRITE;
        let tables = &mut space.tables;
        tables.bind(queue.ring.list(), &[block], all, pages)?;
        for own in &queue.state {
            tables.bind(own.address, &[own.piece()], own.access(), pages)?;
        }
        if !queue.is_copying && !space.has_shared {
            let shared = self.shared.iter();
            for own in shared.filter(|own| own.buffer.is_for_programs()) {
                tables.bind(own.address, &[own.piece()], own.access(), pages)?;
            }
            space.has_shared = true;
        }
        let root = Flushed::Space(tables.root());
        flush(&self.registers, &mut *self.pause, root)
    }

    /// Has GSP-RM make a queue's channel; nothing of it is left when that fails.
    fn open_channel(&mut self, number: u32) -> Result<(), RenderError> {
        let queue = self.queues.get(&number).ok_or(RenderError::Invalid)?;
        let space = self.spaces.get(&queue.space).ok_or(RenderError::Invalid)?;
        let client = space.client;
        let is_own = number == OWN_CHANNEL;
        let list = queue.ring.list();
        let places = self.places(number, queue.engine, list, &queue.methods, is_own);
        let objects = self.objects(queue.is_copying);
        let state = queue.state.iter();
        let state = state.map(|own| own.given(own.buffer.is_filled, true));
        let shared = self.shared.iter();
        let shared = shared.filter(|own| own.buffer.is_for_programs());
        let given: Vec<GivenBuffer> = state
            .chain(shared.map(|own| own.given(false, true)))
            .collect();
        self.window.clear(number);
        let rm = &mut *self.rm;
        client.make_channel(rm, &places)?;
        let finish = || -> Result<(), Refused> {
            if !queue.is_copying {
                client.give_context(rm, number, &given)?;
            }
            for (place, class, engine) in objects {
                client.make_engine(rm, number, (place, class), engine)?;
            }
            client.set_priority(rm, number, queue.priority);
            Ok(())
        };
        if let Err(refused) = finish() {
            client.close_channel(rm, number);
            return Err(refused.into());
        }
        Ok(())
    }

    /// Takes away what a queue without a channel has.
    fn remove_queue(&mut self, number: u32, pages: &mut dyn Pages) {
        let Some(queue) = self.queues.remove(&number) else {
            return;
        };
        if let Some(space) = self.spaces.get_mut(&queue.space) {
            let list = queue.ring.list();
            space.tables.unbind(list, queue.ring.block.bytes, pages);
            for own in &queue.state {
                space.tables.unbind(own.address, own.buffer.bytes, pages);
            }
            space.parts &= !(1 << queue.part);
            let root = Flushed::Space(space.tables.root());
            let _ = flush(&self.registers, &mut *self.pause, root);
        }
        pages.give_back(queue.ring.block);
        pages.give_back(queue.methods);
        self.give_back_state(&queue.state);
    }

    fn close_channel(&mut self, number: u32) {
        let queue = self.queues.get(&number);
        if let Some(space) = queue.and_then(|queue| self.spaces.get(&queue.space)) {
            space.client.close_channel(&mut *self.rm, number);
        }
        self.take_events();
        self.stopped.retain(|&stopped| stopped != number);
    }

    fn take_events(&mut self) {
        let events = self.rm.take_events();
        self.stopped
            .extend(events.iter().filter_map(rm::stopped_channel));
    }

    /// Tells a channel that its list goes on up to `end`.
    fn ring(&self, number: u32, list: u32, end: u32) {
        const DOORBELL: usize = 0xBB_0090;
        self.window.set_end(number, end);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.registers.write32(DOORBELL, list << 16 | number);
    }

    /// Runs commands on the driver's own channel and waits for them; whether they were done in
    /// time.
    fn run_own(&mut self, words: &[u32]) -> bool {
        const STEP_US: u32 = 5;
        let Some(queue) = self.queues.get_mut(&OWN_CHANNEL) else {
            return false;
        };
        let list = queue.engine.list;
        let Ok(end) = queue.ring.put_own(words) else {
            return false;
        };
        self.ring(OWN_CHANNEL, list, end);
        for _ in 0..OWN_US / STEP_US {
            if self.is_idle(OWN_CHANNEL) {
                return true;
            }
            self.pause.microseconds(STEP_US);
        }
        let _ = self.recover(OWN_CHANNEL);
        false
    }

    fn is_idle(&self, number: u32) -> bool {
        self.queues
            .get(&number)
            .is_none_or(|queue| queue.ring.is_idle())
    }
}

/// Has the processor go on to reach the GPU's memory from its first byte on, by tables of ours:
/// GSP-RM has replaced those that the machine's firmware had.
fn map_aperture(
    card: &Card,
    own: &Static,
    registers: &impl RegisterIo,
    pause: &mut dyn Pause,
    pages: &mut dyn Pages,
) -> Result<Option<Tables<PageEntries>>, StartError> {
    const WINDOW_BASE: usize = 0x1700;
    const WINDOW: usize = 0x70_0000;
    if own.aperture_root == 0 {
        return Ok(None);
    }
    let mut tables = Tables::new(PageEntries, pages)?;
    let whole = Piece {
        start: 0,
        bytes: own
            .bytes
            .next_multiple_of(LARGE_PAGE)
            .min(card.mapped_bytes),
        is_local: true,
    };
    let below = tables
        .bind(0, &[whole], access::READ | access::WRITE, pages)
        .and_then(|()| tables.path(0, 2, pages));
    let below = match below {
        Ok(path) => path[1],
        Err(error) => {
            tables.close(pages);
            return Err(error.into());
        }
    };
    let entry = super::radix::Entries::table(&PageEntries, 0, below);
    let before = registers.read32(WINDOW_BASE);
    registers.write32(WINDOW_BASE, (own.aperture_root >> 16) as u32);
    let place = WINDOW + (own.aperture_root & 0xFFFF) as usize;
    registers.write32(place, entry as u32);
    registers.write32(place + 4, (entry >> 32) as u32);
    registers.read32(place + 4);
    registers.write32(WINDOW_BASE, before);
    flush(registers, pause, Flushed::Everything)?;
    Ok(Some(tables))
}

/// The kind of a page of an image in tiles; those below it are for depths and stencils.
const IMAGE_KIND: u32 = 6;

fn describe(card: &Card, classes: &Classes, own: &Static) -> Info {
    const VENDOR: u32 = 0x10DE;
    const NANOSECONDS: u64 = 1_000_000_000;
    const CLOCK_BITS: u32 = 61;
    const MODULES: u32 = 2;
    let mut info = Info::EMPTY;
    info.driver = driver::NVIDIA;
    info.vendor = VENDOR;
    info.device = card.device.into();
    info.revision = card.revision.into();
    for kind in [
        queue_kind::DRAWING,
        queue_kind::COMPUTE,
        queue_kind::COPYING,
    ] {
        info.queues[kind as usize] = 1;
    }
    info.shared_bytes = card.machine_bytes;
    info.address_start = ADDRESS_START;
    info.address_end = ADDRESS_END;
    info.page_bytes = 4096;
    info.large_page_bytes = LARGE_PAGE as u32;
    info.clock_frequency = NANOSECONDS;
    info.clock_bits = CLOCK_BITS;
    info.bus_place = card.bus_place;
    info.set_name(&own.name);
    for (fact, value) in [
        (facts::CHIP, card.chip.id.into()),
        (facts::DRAWING_CLASS, classes.drawing),
        (facts::COMPUTE_CLASS, classes.compute),
        (facts::COPY_CLASS, classes.copy),
        (facts::CHANNEL_CLASS, classes.channel),
        (facts::CLUSTERS, own.clusters),
        (facts::TEXTURE_CLUSTERS, own.texture_clusters),
        (facts::MODULES_PER_CLUSTER, MODULES),
        (facts::WARPS, own.warps),
        (facts::SCRATCH_THREADS, own.warps * own.threads),
        (facts::ADDRESS_BITS, ADDRESS_END.ilog2() + 1),
        (facts::IMAGE_KIND, IMAGE_KIND),
    ] {
        info.facts[fact] = value;
    }
    info
}

impl<R: RegisterIo + Send> RenderDriver for Nvidia<R> {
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
        const MOST_SPACES: u32 = 1 << 16;
        let number = (OWN_SPACE..MOST_SPACES)
            .find(|number| !self.spaces.contains_key(number))
            .ok_or(RenderError::OutOfMemory)?;
        let client = Client::numbered(number);
        let tables = Tables::new(PageEntries, pages)?;
        let rm = &mut *self.rm;
        let made = client
            .open(rm)
            .and_then(|()| client.make_own_space(rm, tables.root()));
        if let Err(refused) = made {
            client.close(rm);
            tables.close(pages);
            return Err(refused.into());
        }
        let space = Space {
            client,
            tables,
            parts: 0,
            has_shared: false,
        };
        self.spaces.insert(number, space);
        Ok(number)
    }

    fn close_space(&mut self, space: u32, pages: &mut dyn Pages) {
        let Some(own) = self.spaces.remove(&space) else {
            return;
        };
        own.client.forget_tables(&mut *self.rm);
        own.client.close(&mut *self.rm);
        let root = Flushed::Space(own.tables.root());
        let _ = flush(&self.registers, &mut *self.pause, root);
        own.tables.close(pages);
    }

    fn bind(
        &mut self,
        space: u32,
        address: u64,
        pieces: &[Piece],
        access: u32,
        pages: &mut dyn Pages,
    ) -> Result<(), RenderError> {
        let kind = access >> access::KIND_SHIFT;
        if kind > IMAGE_KIND {
            return Err(RenderError::Invalid);
        }
        let own = self.spaces.get_mut(&space).ok_or(RenderError::Invalid)?;
        let bound = own
            .tables
            .bind(address, pieces, access & !FOR_THE_GPU, pages);
        let root = Flushed::Space(own.tables.root());
        flush(&self.registers, &mut *self.pause, root)?;
        bound
    }

    fn unbind(&mut self, space: u32, address: u64, bytes: u64, pages: &mut dyn Pages) {
        if let Some(own) = self.spaces.get_mut(&space) {
            own.tables.unbind(address, bytes, pages);
            let root = Flushed::Space(own.tables.root());
            let _ = flush(&self.registers, &mut *self.pause, root);
        }
    }

    fn create_queue(
        &mut self,
        space: u32,
        kind: u32,
        priority: u32,
        pages: &mut dyn Pages,
    ) -> Result<u32, RenderError> {
        let number = (FIRST_CHANNEL..CHANNELS)
            .find(|number| !self.queues.contains_key(number))
            .ok_or(RenderError::OutOfMemory)?;
        self.add_queue(number, space, kind, priority.min(LAST_PRIORITY), pages)?;
        Ok(number)
    }

    fn close_queue(&mut self, queue: u32, pages: &mut dyn Pages) {
        self.close_channel(queue);
        self.remove_queue(queue, pages);
    }

    fn submit(&mut self, queue: u32, commands: &[Commands]) -> Result<(), RenderError> {
        let is_whole = |one: &Commands| {
            let end = one.address.checked_add(one.bytes.into());
            one.bytes > 0
                && one.bytes.is_multiple_of(4)
                && one.bytes / 4 <= MOST_WORDS
                && one.address.is_multiple_of(4)
                && one.address >= ADDRESS_START
                && end.is_some_and(|end| end <= ADDRESS_END)
        };
        if queue < FIRST_CHANNEL || !commands.iter().all(is_whole) {
            return Err(RenderError::Invalid);
        }
        let own = self.queues.get_mut(&queue).ok_or(RenderError::Invalid)?;
        let pieces = commands.iter().map(|one| (one.address, one.bytes / 4));
        let end = own.ring.put(pieces)?;
        let list = own.engine.list;
        self.ring(queue, list, end);
        Ok(())
    }

    fn completed(&mut self, queue: u32) -> u64 {
        self.queues
            .get(&queue)
            .map_or(0, |own| own.ring.completed())
    }

    fn look(&mut self) -> Findings {
        self.interrupts.answer(&self.registers);
        self.take_events();
        let mut stopped = core::mem::take(&mut self.stopped);
        if stopped.contains(&OWN_CHANNEL) {
            let _ = self.recover(OWN_CHANNEL);
        }
        stopped.retain(|number| *number >= FIRST_CHANNEL && self.queues.contains_key(number));
        Findings {
            faults: Vec::new(),
            stopped,
        }
    }

    fn recover(&mut self, queue: u32) -> Result<(), RenderError> {
        self.close_channel(queue);
        let own = self.queues.get_mut(&queue).ok_or(RenderError::Invalid)?;
        own.ring.start_over();
        let state = own.state.clone();
        if !self.clear_state(&state) {
            return Err(RenderError::Lost);
        }
        self.open_channel(queue).map_err(|_| RenderError::Lost)
    }

    fn clear_local(&mut self, start: u64, bytes: u64) -> bool {
        const PAGE: u64 = 4096;
        let is_inside = start >= self.local.start
            && start
                .checked_add(bytes)
                .is_some_and(|end| end <= self.local.end);
        if !is_inside || !(start | bytes).is_multiple_of(PAGE) {
            return false;
        }
        let mut words = Vec::new();
        channels::clear(&mut words, IDENTITY + start, bytes);
        self.run_own(&words)
    }

    fn clock(&mut self) -> u64 {
        const LOW: usize = 0xBB_0080;
        const HIGH: usize = 0xBB_0084;
        let mut high = self.registers.read32(HIGH);
        loop {
            let low = self.registers.read32(LOW);
            let again = self.registers.read32(HIGH);
            if again == high {
                return u64::from(high) << 32 | u64::from(low);
            }
            high = again;
        }
    }

    fn set_busy(&mut self, _is_busy: bool) {}

    fn suspend(&mut self) {
        const STEP_US: u32 = 1000;
        const WAIT_US: u32 = 1_000_000;
        for _ in 0..WAIT_US / STEP_US {
            if self.queues.values().all(|queue| queue.ring.is_idle()) {
                break;
            }
            self.pause.microseconds(STEP_US);
        }
    }

    fn resume(&mut self) -> Result<(), RenderError> {
        if !self.run_own(&[]) {
            return Err(RenderError::Lost);
        }
        self.interrupts.start(&self.registers);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
