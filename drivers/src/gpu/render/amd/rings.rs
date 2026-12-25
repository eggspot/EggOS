//! The rings through which AMD's engines get work: one for drawing, four for compute and one for
//! the copy engine. Programs' queues share them; what a queue hands in goes behind what the ring
//! already has.

use super::registers::{
    ARRAY_SELECT, Block, COMPUTE_START, DRAW_START, FETCH_START, Generation, GraphicsRegisters,
    Pause, Register, Registers, WIDE_COMPUTE_PROCESSORS,
};
use super::window::{
    COMPUTE_RINGS, COPY_RING, DRAWING_RING, POINTERS, Place, QUEUE_DESCRIPTORS, QUEUE_EVENTS,
    Window,
};
use crate::io::RegisterIo;

pub const COMPUTE_COUNT: usize = 4;
/// The compute ring for queues that go before the others.
pub const URGENT: usize = COMPUTE_COUNT - 1;
pub const RINGS: usize = COMPUTE_COUNT + 2;
/// The drawing ring, the first of the compute rings and the copy engine's.
pub const DRAWING: usize = 0;
pub const FIRST_COMPUTE: usize = 1;
pub const COPYING: usize = RINGS - 1;

const COMPUTE_RING_BYTES: u64 = COMPUTE_RINGS.bytes / COMPUTE_COUNT as u64;
/// The first doorbell that isn't the driver's own scheduling queue's.
const FIRST_DOORBELL: u32 = 3;
const LAST_DOORBELL: u32 = 0x40;
const DOORBELL_BYTES: u32 = 8;
/// Words that stay free, so that a full ring doesn't look empty.
const KEPT_FREE: u64 = 64;
const HALT_US: u32 = 50_000;

/// A ring: its memory, and how many words have ever been written to it.
#[derive(Debug, Clone, Copy)]
pub struct Ring {
    pub number: usize,
    place: Place,
    written: u64,
}

/// Where the engine says how far it has read a ring, in words of 32 bits.
fn read_place(number: usize) -> u64 {
    number as u64 * 16
}

/// Where the driver says how far it has written, for engines that look.
fn write_place(number: usize) -> u64 {
    read_place(number) + 8
}

impl Ring {
    pub fn new(number: usize) -> Self {
        let place = match number {
            DRAWING => DRAWING_RING,
            COPYING => COPY_RING,
            _ => Place {
                start: COMPUTE_RINGS.start + (number - FIRST_COMPUTE) as u64 * COMPUTE_RING_BYTES,
                bytes: COMPUTE_RING_BYTES,
            },
        };
        Self {
            number,
            place,
            written: 0,
        }
    }

    pub fn written(&self) -> u64 {
        self.written
    }

    pub fn memory(&self) -> Place {
        self.place
    }

    fn words(&self) -> u64 {
        self.place.bytes / 4
    }

    /// Whether so many words fit behind what the engine hasn't read.
    pub fn has_room(&self, window: &Window, words: u64) -> bool {
        let read = u64::from(window.read(POINTERS, read_place(self.number)));
        let read = match self.number {
            COPYING => read / 4,
            _ => read,
        };
        let unread = self.written.wrapping_sub(read) % self.words();
        unread + words + KEPT_FREE <= self.words()
    }

    /// Puts words behind the others; the engine doesn't know of them yet.
    pub fn put(&mut self, window: &Window, words: &[u32]) {
        for &word in words {
            window.write(self.place, self.written % self.words(), word);
            self.written += 1;
        }
    }

    /// Tells the engine of all that was put.
    pub fn ring<R: RegisterIo, D: RegisterIo>(
        &self,
        engines: &Engines,
        registers: &Registers<R>,
        doorbells: &D,
        window: &Window,
    ) {
        window.write_wide(POINTERS, write_place(self.number) / 2, self.written);
        match self.number {
            DRAWING => {
                let place = engines.graphics.ring.after(RING_WRITTEN);
                registers.write_wide(Block::Graphics, place, self.written);
            }
            COPYING => {
                let (block, copy) = engines.copy(registers);
                registers.write_wide(block, copy.written, self.written * 4);
            }
            number => {
                let doorbell = doorbell(number - FIRST_COMPUTE);
                doorbells.write64((doorbell * 4) as usize, self.written);
            }
        }
    }
}

/// The doorbell of a compute ring, counted in words.
fn doorbell(compute: usize) -> u32 {
    (FIRST_DOORBELL + compute as u32) * (DOORBELL_BYTES / 4)
}

const RING_CONTROL: u32 = 1;
const RING_READ_BACK: u32 = 3;
const RING_DEVICE: u32 = 11;
const RING_SPACE: u32 = 17;
const RING_WRITTEN: u32 = 20;

mod queue {
    pub const DESCRIPTOR: u32 = 0;
    pub const IS_ACTIVE: u32 = 2;
    pub const SPACE: u32 = 3;
    pub const STATE: u32 = 4;
    pub const PIPE_PRIORITY: u32 = 5;
    pub const PRIORITY: u32 = 6;
    pub const BASE: u32 = 8;
    pub const READ: u32 = 10;
    pub const READ_BACK: u32 = 11;
    pub const WRITE_POLL: u32 = 13;
    pub const DOORBELL: u32 = 15;
    pub const CONTROL: u32 = 17;
    pub const CALLS: u32 = 21;
    pub const STOP: u32 = 24;
    pub const DESCRIPTOR_CONTROL: u32 = 34;
    pub const EVENTS: u32 = 37;
    pub const EVENTS_CONTROL: u32 = 39;
    pub const WRITTEN: u32 = 54;
}

/// The copy engine's registers that change places.
struct CopyRegisters {
    control: Register,
    halt: Register,
    halt_mask: u32,
    written: Register,
    read_back_low: Register,
    read_back_high: Register,
    calls: Register,
    doorbell: Register,
    small_update: Register,
    translation: Register,
}

const COPY_RING_CONTROL: Register = Register(0x80, 0);
const COPY_RING_BASE: Register = Register(0x81, 0);
const COPY_RING_READ: Register = Register(0x83, 0);

/// Where 64-bit processors start, from their firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Starts {
    pub fetch: u64,
    pub draw: u64,
    pub compute: u64,
}

/// How to start and stop the engines of a generation.
#[derive(Debug, Clone, Copy)]
pub struct Engines {
    pub generation: Generation,
    pub graphics: GraphicsRegisters,
}

const EVERY_ARRAY: u32 = 0b111 << 29;
const INTERRUPTS: u32 = 1 << 26 | 1 << 24 | 1 << 23 | 1 << 22;

fn set_start<R: RegisterIo>(registers: &Registers<R>, places: [Register; 2], start: u64) {
    let word = start >> 2;
    registers.write(Block::Graphics, places[0], word as u32);
    registers.write(Block::Graphics, places[1], (word >> 32) as u32);
}

impl Engines {
    /// Has the registers that each pipe, queue or address space has mean these.
    pub fn select<R: RegisterIo>(
        &self,
        registers: &Registers<R>,
        processor: u32,
        pipe: u32,
        space: u32,
    ) {
        let value = pipe | processor << 2 | space << 4;
        registers.write(Block::Graphics, self.graphics.select, value);
    }

    /// Has the registers that each shader array has mean all of them, or one.
    pub fn select_array<R: RegisterIo>(&self, registers: &Registers<R>, one: Option<(u32, u32)>) {
        const EVERY_INSTANCE: u32 = 1 << 30;
        let value = one.map_or(EVERY_ARRAY, |(engine, array)| {
            EVERY_INSTANCE | engine << 16 | array << 8
        });
        registers.write(Block::Graphics, ARRAY_SELECT, value);
    }

    fn copy<R: RegisterIo>(&self, registers: &Registers<R>) -> (Block, CopyRegisters) {
        let block = match self.generation {
            Generation::Nine => Block::Copy,
            _ => Block::Graphics,
        };
        debug_assert!(registers.blocks.version(block).0 > 0);
        let common = CopyRegisters {
            control: Register(0x1C, 0),
            halt: Register(0x2A, 0),
            halt_mask: 1,
            written: Register(0x85, 0),
            read_back_low: Register(0x89, 0),
            read_back_high: Register(0x88, 0),
            calls: Register(0x8A, 0),
            doorbell: Register(0x92, 0),
            small_update: Register(0xB5, 0),
            translation: Register(0x3C, 0),
        };
        let own = match self.generation {
            Generation::Nine | Generation::Ten | Generation::TenThree => common,
            Generation::Eleven | Generation::ElevenFive => CopyRegisters {
                halt: Register(0x589A, 1),
                halt_mask: 1 | 1 << 9 | 1 << 13,
                ..common
            },
            Generation::Twelve => CopyRegisters {
                control: Register(0xD, 0),
                halt: Register(0x588E, 1),
                halt_mask: 0b11,
                read_back_low: Register(0x87, 0),
                calls: Register(0x89, 0),
                doorbell: Register(0x8F, 0),
                small_update: Register(0x9B, 0),
                translation: Register(0x35, 0),
                ..common
            },
        };
        (block, own)
    }

    /// Stops the processors that read the rings.
    pub fn halt<R: RegisterIo>(&self, registers: &Registers<R>, pause: &mut dyn Pause) {
        const DRAWING_HALT: u32 = 1 << 24 | 1 << 26 | 1 << 28;
        let block = Block::Graphics;
        let drawing = self.graphics.drawing_processors;
        registers.change(block, drawing, DRAWING_HALT, DRAWING_HALT);
        if self.generation.has_wide_processors() {
            const RESET: u32 = 0xF << 16;
            const ACTIVE: u32 = 0xF << 26;
            const HALT: u32 = 1 << 30;
            let mask = RESET | ACTIVE | HALT;
            registers.change(block, WIDE_COMPUTE_PROCESSORS, mask, RESET | HALT);
        } else {
            const HALT: u32 = 1 << 30 | 1 << 28;
            registers.write(block, self.graphics.compute_processors, HALT);
        }
        pause.microseconds(50);
    }

    /// Tells 64-bit processors where their firmware starts.
    pub fn set_starts<R: RegisterIo>(&self, registers: &Registers<R>, starts: &Starts) {
        const DRAWING_PIPES: u32 = 2;
        let block = Block::Graphics;
        for (places, start, resets) in [
            (FETCH_START, starts.fetch, 0b11 << 18),
            (DRAW_START, starts.draw, 0b11 << 20),
        ] {
            for pipe in 0..DRAWING_PIPES {
                self.select(registers, 0, pipe, 0);
                set_start(registers, places, start);
            }
            self.select(registers, 0, 0, 0);
            let drawing = self.graphics.drawing_processors;
            registers.change(block, drawing, resets, resets);
            registers.change(block, drawing, resets, 0);
        }
        for pipe in 0..COMPUTE_COUNT as u32 {
            self.select(registers, 1, pipe, 0);
            set_start(registers, COMPUTE_START, starts.compute);
        }
        self.select(registers, 0, 0, 0);
        const RESETS: u32 = 0xF << 16;
        registers.change(block, WIDE_COMPUTE_PROCESSORS, RESETS, RESETS);
        registers.change(block, WIDE_COMPUTE_PROCESSORS, RESETS, 0);
    }

    /// Starts all rings, empty. Whether the engines took them.
    pub fn start<R: RegisterIo>(
        &self,
        registers: &Registers<R>,
        window: &Window,
        pause: &mut dyn Pause,
    ) -> bool {
        window.clear(POINTERS);
        window.clear(QUEUE_DESCRIPTORS);
        window.clear(QUEUE_EVENTS);
        self.start_compute(registers, window, pause);
        let is_drawing = self.start_drawing(registers, window, pause);
        self.start_copying(registers, window);
        is_drawing
    }

    fn start_drawing<R: RegisterIo>(
        &self,
        registers: &Registers<R>,
        window: &Window,
        pause: &mut dyn Pause,
    ) -> bool {
        let graphics = &self.graphics;
        let block = Block::Graphics;
        let write = |register, value| registers.write(block, register, value);
        write(graphics.ring_write_delay, 0);
        write(graphics.ring.after(RING_SPACE), 0);
        self.select(registers, 0, 0, 0);
        let size = (DRAWING_RING.bytes / 8).ilog2();
        let control = size | (size - 2) << 8;
        write(graphics.ring.after(RING_CONTROL), control);
        registers.write_wide(block, graphics.ring.after(RING_WRITTEN), 0);
        let read_back = window.address(POINTERS, read_place(DRAWING) * 4);
        registers.write_wide(block, graphics.ring.after(RING_READ_BACK), read_back);
        let poll = window.address(POINTERS, write_place(DRAWING) * 4);
        registers.write_wide(block, graphics.ring_write_poll, poll);
        pause.microseconds(1000);
        write(graphics.ring.after(RING_CONTROL), control);
        let base = window.address(DRAWING_RING, 0) >> 8;
        write(graphics.ring, base as u32);
        write(graphics.ring_base_high, (base >> 32) as u32);
        if self.generation > Generation::Nine {
            write(graphics.ring_is_active, 1);
        }
        const HAS_DOORBELL: u32 = 1 << 30;
        registers.change(block, graphics.ring_doorbell, HAS_DOORBELL, 0);
        const LAST_CONTEXT: u32 = 7;
        write(graphics.most_contexts, LAST_CONTEXT);
        write(graphics.ring.after(RING_DEVICE), 1);
        registers.change(block, graphics.drawing_interrupts, INTERRUPTS, INTERRUPTS);
        const HALTS: u32 = 1 << 24 | 1 << 26 | 1 << 28;
        registers.change(block, graphics.drawing_processors, HALTS, 0);
        let busy = graphics.processors_busy;
        registers.wait(block, busy, HALT_US, pause, |word| word == 0)
    }

    fn start_compute<R: RegisterIo>(
        &self,
        registers: &Registers<R>,
        window: &Window,
        pause: &mut dyn Pause,
    ) {
        let block = Block::Graphics;
        let doorbells = self.graphics.compute_doorbells;
        registers.write(block, doorbells, 0);
        registers.write(block, doorbells.after(1), LAST_DOORBELL * DOORBELL_BYTES);
        if self.generation.has_wide_processors() {
            const KEEPS_OLD_CODE: u32 = 1 << 4;
            const RESET: u32 = 0xF << 16;
            const ACTIVE: u32 = 0xF << 26;
            const HALT: u32 = 1 << 30;
            let mask = KEEPS_OLD_CODE | RESET | ACTIVE | HALT;
            registers.change(block, WIDE_COMPUTE_PROCESSORS, mask, ACTIVE);
        } else {
            registers.write(block, self.graphics.compute_processors, 0);
        }
        pause.microseconds(50);
        for compute in 0..COMPUTE_COUNT {
            self.start_queue(registers, window, compute, pause);
            let interrupts = self.graphics.compute_interrupts.after(compute as u32);
            registers.change(block, interrupts, INTERRUPTS, INTERRUPTS);
        }
    }

    fn start_queue<R: RegisterIo>(
        &self,
        registers: &Registers<R>,
        window: &Window,
        compute: usize,
        pause: &mut dyn Pause,
    ) {
        const PAGE: u64 = 4096;
        const DESCRIPTOR_HEADER: u32 = 0xC031_0800;
        let block = Block::Graphics;
        let number = FIRST_COMPUTE + compute;
        let at = |register| self.graphics.queue.after(register);
        let write = |register, value| registers.write(block, at(register), value);
        let write_wide = |register, value| registers.write_wide(block, at(register), value);
        let change = |register, mask, value| registers.change(block, at(register), mask, value);
        self.select(registers, 1, compute as u32, 0);
        if registers.read(block, at(queue::IS_ACTIVE)) & 1 != 0 {
            write(queue::STOP, 1);
            let is_stopped = |word: u32| word & 1 == 0;
            registers.wait(block, at(queue::IS_ACTIVE), HALT_US, pause, is_stopped);
            write(queue::STOP, 0);
        }
        let own = compute as u64 * PAGE;
        window.write(QUEUE_DESCRIPTORS, own / 4, DESCRIPTOR_HEADER);
        write_wide(queue::EVENTS, window.address(QUEUE_EVENTS, own) >> 8);
        change(queue::EVENTS_CONTROL, 0x3F, (PAGE / 4).ilog2() - 1);
        const HAS_DOORBELL: u32 = 1 << 30;
        change(queue::DOORBELL, HAS_DOORBELL, 0);
        write_wide(queue::DESCRIPTOR, window.address(QUEUE_DESCRIPTORS, own));
        change(queue::DESCRIPTOR_CONTROL, 0xF, 0);
        let ring = Ring::new(number);
        write_wide(queue::BASE, window.address(ring.place, 0) >> 8);
        const UNORDERED: u32 = 1 << 28;
        const FROM_DRIVER: u32 = 1 << 30 | 1 << 31;
        const TUNNELS: u32 = 1 << 29;
        let size = (COMPUTE_RING_BYTES / 4).ilog2() - 1;
        let blocks = (PAGE / 4).ilog2() - 1;
        let unordered = match self.generation {
            Generation::Nine => 0,
            _ => UNORDERED,
        };
        change(
            queue::CONTROL,
            0x3F | 0x3F << 8 | UNORDERED | TUNNELS | FROM_DRIVER,
            size | blocks << 8 | unordered | FROM_DRIVER,
        );
        let read_back = window.address(POINTERS, read_place(number) * 4);
        write_wide(queue::READ_BACK, read_back);
        let poll = window.address(POINTERS, write_place(number) * 4);
        write_wide(queue::WRITE_POLL, poll);
        const DOORBELL_MASK: u32 = 0x3FF_FFFF << 2 | 1 << 28 | HAS_DOORBELL | 1 << 31;
        let doorbell = doorbell(compute) << 2 | HAS_DOORBELL;
        change(queue::DOORBELL, DOORBELL_MASK, doorbell);
        write(queue::READ, 0);
        write_wide(queue::WRITTEN, 0);
        write(queue::SPACE, 0);
        let state_words = match self.generation.has_wide_processors() {
            true => 0x55,
            false => 0x53,
        };
        change(queue::STATE, 0x3FF << 8, state_words << 8);
        const LEAST_CALL: u32 = 3 << 20;
        change(queue::CALLS, LEAST_CALL, LEAST_CALL);
        let (pipe_priority, priority) = match compute {
            URGENT => (2, 0xF),
            _ => (0, 0),
        };
        write(queue::PIPE_PRIORITY, pipe_priority);
        write(queue::PRIORITY, priority);
        write(queue::IS_ACTIVE, 1);
        self.select(registers, 0, 0, 0);
    }

    fn start_copying<R: RegisterIo>(&self, registers: &Registers<R>, window: &Window) {
        let (block, copy) = self.copy(registers);
        let write = |register, value| registers.write(block, register, value);
        registers.change(block, copy.halt, 1, 1);
        const ENABLED: u32 = 1;
        const READS_BACK: u32 = 1 << 12;
        const FROM_DRIVER: u32 = 1 << 23;
        const SIZE_MASK: u32 = 0x3F << 1;
        let from_driver = match self.generation.has_wide_processors() {
            true => FROM_DRIVER,
            false => 0,
        };
        let size = (COPY_RING.bytes / 4).ilog2() << 1;
        let control = size | READS_BACK | from_driver;
        let mask = SIZE_MASK | READS_BACK | FROM_DRIVER | ENABLED;
        registers.change(block, COPY_RING_CONTROL, mask, control);
        registers.write_wide(block, COPY_RING_READ, 0);
        registers.write_wide(block, copy.written, 0);
        let read_back = window.address(POINTERS, read_place(COPYING) * 4);
        write(copy.read_back_low, read_back as u32);
        write(copy.read_back_high, (read_back >> 32) as u32);
        registers.write_wide(block, COPY_RING_BASE, window.address(COPY_RING, 0) >> 8);
        write(copy.small_update, 1);
        registers.write_wide(block, copy.written, 0);
        const HAS_DOORBELL: u32 = 1 << 28;
        registers.change(block, copy.doorbell, HAS_DOORBELL, 0);
        write(copy.small_update, 0);
        const INTERRUPTS: u32 = 1;
        const TRANSLATES: u32 = 1 << 1;
        let runs = match self.generation.has_wide_processors() {
            true => INTERRUPTS,
            false => INTERRUPTS | TRANSLATES,
        };
        registers.change(block, copy.control, runs, runs);
        let (delay_mask, delay) = match self.generation {
            Generation::Nine => (0, 0),
            Generation::Ten | Generation::TenThree => (0x1F << 1 | 7 << 9, 9 << 1 | 3 << 9),
            _ => (0x1F | 3 << 9, 9 | 3 << 9),
        };
        registers.change(block, copy.translation, delay_mask, delay);
        registers.change(block, copy.halt, copy.halt_mask, 0);
        registers.change(block, COPY_RING_CONTROL, ENABLED, ENABLED);
        registers.change(block, copy.calls, 1, 1);
    }

    /// Stops every wave of an address space.
    pub fn stop_waves<R: RegisterIo>(&self, registers: &Registers<R>, space: u32) {
        const STOP: u32 = 3;
        const EVERY_WAVE: u32 = 1 << 4;
        const ONLY_OF_SPACE: u32 = 1 << 7;
        self.select_array(registers, None);
        let command = STOP | EVERY_WAVE | ONLY_OF_SPACE | space << 28;
        registers.write(Block::Graphics, self.graphics.waves, command);
    }

    /// Resets the drawing and compute engines; their rings have to be started again.
    pub fn reset<R: RegisterIo>(&self, registers: &Registers<R>, pause: &mut dyn Pause) {
        const PROCESSORS: u32 = 1 | 1 << 17 | 1 << 18 | 1 << 19;
        const SHADERS: u32 = 1 << 16;
        self.halt(registers, pause);
        let reset = self.graphics.soft_reset;
        let every = PROCESSORS | SHADERS;
        registers.change(Block::Graphics, reset, every, every);
        pause.microseconds(50);
        registers.change(Block::Graphics, reset, every, 0);
        pause.microseconds(50);
    }
}

#[cfg(test)]
mod tests {
    use super::super::registers::Blocks;
    use super::super::window::OWN_BYTES;
    use super::*;
    use crate::io::fake::FakeRegs;
    use alloc::vec::Vec;

    struct NoPause;
    impl Pause for NoPause {
        fn microseconds(&mut self, _: u32) {}
    }

    fn window(memory: &mut Vec<u64>) -> Window {
        memory.resize(OWN_BYTES as usize / 8, 0);
        Window {
            pointer: memory.as_mut_ptr().cast(),
            start: 0x100_0000,
            video_start: 0xF4_0000_0000,
        }
    }

    #[test]
    fn a_ring_has_room_as_the_engine_reads() {
        let mut memory = Vec::new();
        let window = window(&mut memory);
        let mut ring = Ring::new(FIRST_COMPUTE);
        let words = ring.words();
        assert!(ring.has_room(&window, words - KEPT_FREE));
        let block = alloc::vec![7; words as usize - 100];
        ring.put(&window, &block);
        assert!(!ring.has_room(&window, 40));
        window.write(POINTERS, read_place(FIRST_COMPUTE), 50);
        assert!(ring.has_room(&window, 80));
        ring.put(&window, &[1; 80]);
        ring.put(&window, &[2; 30]);
        assert_eq!(window.read(ring.place, 9), 2);
        assert_eq!(window.read(ring.place, 10), 7);
        assert_eq!(ring.written(), words + 10);
    }

    #[test]
    fn compute_rings_have_their_memory_and_doorbell() {
        let mut memory = Vec::new();
        let window = window(&mut memory);
        let blocks = Blocks::known(0x687F).unwrap();
        let registers = Registers::new(FakeRegs::default(), 1 << 20, blocks);
        let graphics = GraphicsRegisters::of(Generation::Nine, (9, 0, 1));
        let engines = Engines {
            generation: Generation::Nine,
            graphics,
        };
        engines.start_queue(&registers, &window, 2, &mut NoPause);
        let writes = registers.io.writes();
        let place = |register: u32| (0x2000 + 0x1245 + register as usize) * 4;
        assert_eq!(writes[0], ((0x2000 + 0x22) * 4, 1 << 2 | 2));
        let base = (window.address(COMPUTE_RINGS, 2 * COMPUTE_RING_BYTES) >> 8) as u32;
        assert!(writes.contains(&(place(queue::BASE), base)));
        assert!(writes.contains(&(place(queue::DOORBELL), 10 << 2 | 1 << 30)));
        let active = writes.len() - 2;
        assert_eq!(writes[active], (place(queue::IS_ACTIVE), 1));
        let doorbells = FakeRegs::default();
        let mut ring = Ring::new(FIRST_COMPUTE + 2);
        ring.put(&window, &[1, 2, 3]);
        ring.ring(&engines, &registers, &doorbells, &window);
        assert_eq!(doorbells.writes(), [(40, 3), (44, 0)]);
    }
}
