//! The driver on a GPU made of a few rules: registers that answer as the processors behind them
//! would, and engines that run what the rings have.

use super::*;
use crate::gpu::amd_discovery::IpBlock;
use crate::gpu::render::radix::tests::TestPages;
use alloc::boxed::Box;
use alloc::sync::Arc;
use eggos_gpu_abi::access;
use std::collections::HashMap;
use std::sync::Mutex;

const GRAPHICS_BASE: usize = 0x1260;
const GRAPHICS_SECOND_BASE: usize = 0xA000;
const HUB_BASE: usize = 0x1_A000;
const SECURITY_BASE: usize = 0x1_6000;
const VIDEO_START: u64 = 0x80_0000_0000;
const VIDEO_BYTES: u64 = 8 << 30;
const FREE_FROM: u64 = 32 << 20;
const REGISTER_BYTES: usize = 1 << 20;
const CLOCK_IN_MICROSECOND: u64 = 100;

const SECURITY_COMMANDS: usize = SECURITY_BASE + 0x80;
const SECURITY_WRITTEN: usize = SECURITY_BASE + 0x83;
const SECURITY_RING_LOW: usize = SECURITY_BASE + 0x85;
const DRAWING_WRITTEN: usize = GRAPHICS_BASE + 0x1DF4;
const COPY_WRITTEN: usize = GRAPHICS_BASE + 0x85;
const WAVES: usize = GRAPHICS_BASE + 0x111B;
const RESET: usize = GRAPHICS_BASE + 0xDA8;
const LOADED_PLACE: usize = GRAPHICS_SECOND_BASE + 0x4E8D;
const CLOCK_PLACE: usize = GRAPHICS_SECOND_BASE + 0x4C24;
const ANSWERS: [usize; 2] = [GRAPHICS_BASE + 0x1655 + 17, HUB_BASE + 0x6F5 + 17];
const SEMAPHORE: usize = HUB_BASE + 0x6D1 + 17;

/// Work that an engine ran: where the commands were, their words and their space's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ran {
    address: u64,
    words: u32,
    space: u32,
}

#[derive(Default)]
struct State {
    registers: HashMap<usize, u32>,
    memory: usize,
    own_start: u64,
    loaded: Vec<u32>,
    protected: Vec<(u64, u32)>,
    ran: Vec<Ran>,
    filled: u64,
    read: [u64; RINGS],
    /// The space whose commands don't end, until its waves are stopped.
    hangs: Option<u32>,
    ignores_stops: bool,
    resets: u32,
    ticks: u64,
}

impl State {
    fn word(&self, address: u64) -> *mut u32 {
        let at = address - VIDEO_START - self.own_start;
        assert!(at < OWN_BYTES && at.is_multiple_of(4));
        (self.memory + at as usize) as *mut u32
    }

    fn load(&self, address: u64) -> u32 {
        // SAFETY: `word` checks that it lies in the window's memory.
        unsafe { self.word(address).read_volatile() }
    }

    fn store(&self, address: u64, value: u32) {
        // SAFETY: as for `load`.
        unsafe { self.word(address).write_volatile(value) };
    }

    fn place(&self, place: window::Place) -> u64 {
        VIDEO_START + self.own_start + place.start
    }

    fn take_command(&mut self, written: u32) {
        let words = window::SECURITY_RING.bytes as u32 / 4;
        let frame =
            self.place(window::SECURITY_RING) + u64::from((written + words - 16) % words) * 4;
        let wide = |low: u64| u64::from(self.load(low)) | u64::from(self.load(low + 4)) << 32;
        let (command, answer) = (wide(frame), wide(frame + 12));
        let body = command + 28;
        match self.load(command + 8) {
            0x20 => self.store(command + 864 + 16, 5 << 20 | 7),
            5 => self.protected.push((wide(body), self.load(body + 8))),
            6 => self.loaded.push(self.load(body + 12)),
            0x21 => {}
            other => panic!("command {other}"),
        }
        self.store(answer, self.load(frame + 20));
    }

    fn say_read(&self, ring: usize, words: u64) {
        let scale = if ring == COPYING { 4 } else { 1 };
        let place = self.place(window::POINTERS) + ring as u64 * 64;
        self.store(place, (words * scale) as u32);
    }

    fn run(&mut self, ring: usize, written: u64) {
        let place = Ring::new(ring).memory();
        let start = self.place(place);
        let words = place.bytes / 4;
        while self.read[ring] < written {
            let packet: [u32; 8] = core::array::from_fn(|word| {
                self.load(start + (self.read[ring] + word as u64) % words * 4)
            });
            let at = |word: usize| packet[word];
            let first = packet[0];
            let wide = |word: usize| u64::from(at(word)) | u64::from(at(word + 1)) << 32;
            let (length, call, signal) = if ring == COPYING {
                let length = match first & 0xFF {
                    0 => 1,
                    4 => 6,
                    5 => 4,
                    6 => 2,
                    11 => 5,
                    other => panic!("copy packet {other}"),
                };
                if first & 0xFF == 11 {
                    self.filled += u64::from(at(4)) + 1;
                }
                let call = (first & 0xFF == 4).then(|| (wide(1), at(3), first >> 16 & 0xF));
                let signal = (first & 0xFF == 5).then(|| (wide(1), at(3), None));
                (length, call, signal)
            } else {
                assert_eq!(first >> 30, 3);
                let length = u64::from(first >> 16 & 0x3FFF) + 2;
                let call =
                    (first >> 8 & 0xFF == 0x3F).then(|| (wide(1), at(3) & 0xF_FFFF, at(3) >> 24));
                let signal = (first >> 8 & 0xFF == 0x49).then(|| (wide(3), at(5), Some(at(6))));
                (length, call, signal)
            };
            if let Some((address, words, space)) = call {
                if self.hangs == Some(space) {
                    return;
                }
                self.ran.push(Ran {
                    address,
                    words,
                    space,
                });
            }
            if let Some((address, low, high)) = signal {
                self.store(address, low);
                if let Some(high) = high {
                    self.store(address + 4, high);
                }
            }
            self.read[ring] += length;
            self.say_read(ring, self.read[ring]);
        }
    }

    fn run_all(&mut self) {
        for ring in 0..RINGS {
            let written = self.place(window::POINTERS) + ring as u64 * 64 + 32;
            self.run(ring, u64::from(self.load(written)));
        }
    }
}

#[derive(Clone, Default)]
struct FakeGpu(Arc<Mutex<State>>);

impl RegisterIo for FakeGpu {
    fn read32(&self, offset: usize) -> u32 {
        let mut state = self.0.lock().unwrap();
        let place = offset / 4;
        match place {
            SECURITY_COMMANDS | LOADED_PLACE => 1 << 31,
            SEMAPHORE => 1,
            _ if ANSWERS.contains(&place) => u32::MAX,
            _ if place == SECURITY_BASE + 0x91 => 1,
            _ if place == SECURITY_BASE + 0x240 + 90 => 1,
            CLOCK_PLACE => {
                state.ticks += 1;
                state.ticks as u32
            }
            _ => state.registers.get(&place).copied().unwrap_or(0),
        }
    }

    fn write32(&self, offset: usize, value: u32) {
        let mut state = self.0.lock().unwrap();
        let place = offset / 4;
        state.registers.insert(place, value);
        match place {
            SECURITY_WRITTEN => state.take_command(value),
            DRAWING_WRITTEN if value > 0 => state.run(DRAWING, value.into()),
            COPY_WRITTEN if value > 0 => state.run(COPYING, u64::from(value) / 4),
            WAVES if !state.ignores_stops && state.hangs == Some(value >> 28) => {
                state.hangs = None;
                state.run_all();
            }
            RESET if value & 1 != 0 => {
                state.resets += 1;
                state.hangs = None;
                state.read = [0; RINGS];
            }
            _ => {}
        }
    }

    fn read8(&self, _: usize) -> u8 {
        unreachable!()
    }
    fn write8(&self, _: usize, _: u8) {
        unreachable!()
    }
    fn read16(&self, _: usize) -> u16 {
        unreachable!()
    }
    fn write16(&self, _: usize, _: u16) {
        unreachable!()
    }
}

/// The doorbells of the same GPU.
struct FakeDoorbells(Arc<Mutex<State>>);

impl RegisterIo for FakeDoorbells {
    fn write64(&self, offset: usize, value: u64) {
        let ring = FIRST_COMPUTE + offset / 8 - 3;
        self.0.lock().unwrap().run(ring, value);
    }
    fn read32(&self, _: usize) -> u32 {
        unreachable!()
    }
    fn write32(&self, _: usize, _: u32) {
        unreachable!()
    }
    fn read8(&self, _: usize) -> u8 {
        unreachable!()
    }
    fn write8(&self, _: usize, _: u8) {
        unreachable!()
    }
    fn read16(&self, _: usize) -> u16 {
        unreachable!()
    }
    fn write16(&self, _: usize, _: u16) {
        unreachable!()
    }
}

struct FakePause(Arc<Mutex<State>>);

impl Pause for FakePause {
    fn microseconds(&mut self, count: u32) {
        self.0.lock().unwrap().ticks += u64::from(count) * CLOCK_IN_MICROSECOND;
    }
}

fn blocks() -> Blocks {
    let block = |hardware_id, version, bases: [u64; 3]| {
        let mut own = IpBlock {
            hardware_id,
            version,
            base_count: 3,
            ..IpBlock::default()
        };
        own.bases[..3].copy_from_slice(&bases);
        own
    };
    let list = [
        block(
            11,
            (10, 1, 10),
            [GRAPHICS_BASE as u64, GRAPHICS_SECOND_BASE as u64, 0],
        ),
        block(34, (2, 0, 0), [HUB_BASE as u64, 0, 0]),
        block(40, (5, 0, 0), [0x10A0, 0, 0]),
        block(41, (5, 0, 0), [0xF20, 0, 0]),
        block(255, (11, 0, 0), [SECURITY_BASE as u64, 0, 0]),
        block(1, (11, 0, 0), [SECURITY_BASE as u64, 0, 0]),
        block(108, (2, 3, 0), [0, 0x14, 0xD20]),
        block(42, (5, 0, 0), [0x1260, 0, 0]),
    ];
    Blocks::found(&list).unwrap()
}

fn card() -> Card {
    Card {
        blocks: blocks(),
        shape: EngineShape {
            engines: 2,
            arrays: 2,
            units: 10,
            backends: 8,
            converters: 2,
            packers: 2,
            cache_blocks: 16,
            registers: 1024,
            waves: 20,
        },
        device: 0x731F,
        revision: 0xC1,
        bus_place: 3 << 16,
        video_bytes: VIDEO_BYTES,
        mapped_at: 0x40_0000_0000,
        mapped_bytes: 256 << 20,
        free_from: FREE_FROM,
        machine_bytes: 1 << 34,
    }
}

/// A file with a header of `header` words after the common one and a body of `body` bytes.
fn file(layout: (u16, u16), header: &[u32], body: usize) -> Vec<u8> {
    let start = 32 + 4 * header.len();
    let mut bytes = Vec::new();
    let mut word = |value: u32| bytes.extend_from_slice(&value.to_le_bytes());
    word((start + body) as u32);
    word(start as u32);
    word(u32::from(layout.0) | u32::from(layout.1) << 16);
    word(0);
    word(1);
    word(body as u32);
    word(start as u32);
    word(0);
    header.iter().copied().for_each(&mut word);
    bytes.resize(start + body, 0xA5);
    bytes
}

fn files() -> Files {
    let system = [0, 64, 64, 0, 128, 64, 0, 192, 64];
    let compute = file((1, 0), &[0, 48, 4], 256);
    let mut lists = alloc::vec![0u32; 31];
    lists[21] = 16;
    lists[22] = 32 + 31 * 4;
    [
        (Role::Security, file((1, 1), &system, 256)),
        (Role::Power, file((1, 0), &[0], 64)),
        (Role::Copy, file((1, 0), &[0; 4], 64)),
        (Role::Constants, file((1, 0), &[0; 3], 64)),
        (Role::Fetch, file((1, 0), &[0; 3], 64)),
        (Role::Draw, file((1, 0), &[0; 3], 64)),
        (Role::Compute, compute),
        (Role::Lists, file((2, 1), &lists, 64)),
    ]
    .into()
}

struct Bench {
    gpu: Amd<FakeGpu, FakeDoorbells>,
    state: Arc<Mutex<State>>,
    pages: TestPages,
    _memory: Vec<u64>,
}

fn bench() -> Bench {
    let card = card();
    let mut memory = alloc::vec![0u64; OWN_BYTES as usize / 8];
    let own_start = card.own_part().unwrap();
    let state = Arc::new(Mutex::new(State {
        memory: memory.as_mut_ptr() as usize,
        own_start,
        ..State::default()
    }));
    let start_unit = (VIDEO_START >> 24) as u32;
    for place in [GRAPHICS_BASE + 0x1720, HUB_BASE + 0x86C] {
        state.lock().unwrap().registers.insert(place, start_unit);
    }
    let mut pages = TestPages::default();
    let gpu = Amd::start(
        &card,
        FakeGpu(Arc::clone(&state)),
        REGISTER_BYTES,
        FakeDoorbells(Arc::clone(&state)),
        memory.as_mut_ptr().cast(),
        &[],
        &files(),
        Box::new(FakePause(Arc::clone(&state))),
        &mut pages,
    );
    let gpu = gpu.unwrap_or_else(|error| panic!("{error:?}"));
    Bench {
        gpu,
        state,
        pages,
        _memory: memory,
    }
}

fn commands(address: u64, bytes: u64) -> Commands {
    Commands {
        address,
        bytes,
        flags: 0,
    }
}

const PROGRAM: u64 = 0x1_0000_0000;

#[test]
fn firmware_is_loaded_in_order_and_protected_memory_kept_apart() {
    let bench = bench();
    let state = bench.state.lock().unwrap();
    use kind::{COMPUTE, CONSTANTS, COPY, DRAW, FETCH, LISTS, POWER, RESTORE_CONTROL};
    let order = [
        POWER,
        COPY[0],
        CONSTANTS,
        FETCH,
        DRAW,
        COMPUTE,
        RESTORE_CONTROL,
        LISTS,
    ];
    assert_eq!(state.loaded, order);
    let asked = 6 << 20;
    let protected = VIDEO_BYTES - KEPT_AT_END - asked;
    assert_eq!(state.protected, [(VIDEO_START + protected, asked as u32)]);
    let local = bench.gpu.local_memory().unwrap();
    assert_eq!(local.start, FREE_FROM + OWN_BYTES);
    assert_eq!(local.end, protected);
}

#[test]
fn a_program_learns_what_the_gpu_has() {
    let bench = bench();
    let info = bench.gpu.info();
    assert_eq!(info.name(), "AMD Radeon RX 5700 Series");
    assert_eq!(info.clock_frequency, 100_000_000);
    assert_eq!(info.queues, [1, 4, 1, 0, 0]);
    assert_eq!(info.facts[facts::GRAPHICS_VERSION], 0x0A_010A);
    assert_eq!(info.facts[facts::RENDER_BACKENDS], 16);
    assert_eq!(info.facts[facts::UNIT_MASKS + 3], 0x3FF);
    assert_eq!(
        info.facts[facts::TILE_STEERING],
        2 << 12 | 2 << 16 | 1 << 20
    );
}

#[test]
fn work_runs_in_its_space_and_is_counted() {
    let mut bench = bench();
    let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
    let spaces = [(); 2].map(|()| gpu.create_space(pages).unwrap());
    let kinds = [
        queue_kind::DRAWING,
        queue_kind::COMPUTE,
        queue_kind::COPYING,
    ];
    for space in spaces {
        for kind in kinds {
            let queue = gpu.create_queue(space, kind, 1, pages).unwrap();
            assert_eq!(gpu.completed(queue), 0);
            let two = [commands(PROGRAM, 256), commands(PROGRAM + 4096, 64)];
            gpu.submit(queue, &two).unwrap();
            gpu.submit(queue, &[]).unwrap();
            assert_eq!(gpu.completed(queue), 2);
        }
    }
    let state = bench.state.lock().unwrap();
    assert_eq!(state.ran.len(), 12);
    let first = Ran {
        address: PROGRAM,
        words: 64,
        space: 1,
    };
    assert_eq!(state.ran[0], first);
    assert_eq!(state.ran[6], Ran { space: 2, ..first });
}

#[test]
fn commands_that_make_no_sense_are_refused() {
    let mut bench = bench();
    let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
    let space = gpu.create_space(pages).unwrap();
    let queue = gpu
        .create_queue(space, queue_kind::COPYING, 1, pages)
        .unwrap();
    for bad in [
        commands(PROGRAM + 4, 64),
        commands(PROGRAM, 0),
        commands(PROGRAM, 6),
        commands(PROGRAM, 1 << 23),
        commands(0x1000, 64),
        commands(ADDRESS_END - 32, 64),
    ] {
        assert_eq!(gpu.submit(queue, &[bad]), Err(RenderError::Invalid));
    }
    let decoding = gpu.create_queue(space, queue_kind::DECODING, 1, pages);
    assert_eq!(decoding, Err(RenderError::Invalid));
}

#[test]
fn more_spaces_than_the_hubs_know_take_turns() {
    let mut bench = bench();
    let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
    let mut queues = Vec::new();
    for _ in 0..SPACES + 4 {
        let space = gpu.create_space(pages).unwrap();
        let queue = gpu
            .create_queue(space, queue_kind::COMPUTE, 1, pages)
            .unwrap();
        gpu.submit(queue, &[commands(PROGRAM, 64)]).unwrap();
        queues.push((space, queue));
    }
    let numbers: Vec<u32> = bench
        .state
        .lock()
        .unwrap()
        .ran
        .iter()
        .map(|ran| ran.space)
        .collect();
    assert_eq!(
        numbers[..15],
        core::array::from_fn::<u32, 15, _>(|at| at as u32 + 1)
    );
    assert_eq!(numbers[15..], [1, 2, 3, 4, 5]);
    for (space, queue) in queues {
        gpu.close_queue(queue, pages);
        gpu.close_space(space, pages);
    }
    assert!(gpu.numbers.iter().all(Option::is_none));
}

#[test]
fn page_tables_lie_in_video_memory() {
    let mut bench = bench();
    let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
    let space = gpu.create_space(pages).unwrap();
    let piece = Piece {
        start: 0x4000_0000,
        bytes: 4 << 20,
        is_local: true,
    };
    let access = access::READ | access::WRITE;
    gpu.bind(space, PROGRAM, &[piece], access, pages).unwrap();
    let queue = gpu
        .create_queue(space, queue_kind::COMPUTE, 1, pages)
        .unwrap();
    gpu.submit(queue, &[commands(PROGRAM, 64)]).unwrap();
    let state = bench.state.lock().unwrap();
    let root = state.registers[&(GRAPHICS_BASE + 0x168D)];
    assert_eq!(root & 0xFFF, 1);
    let mut table = u64::from(root & !0xFFF);
    for shift in [39, 30] {
        let entry = VIDEO_START + table + (PROGRAM >> shift & 0x1FF) * 8;
        let next = state.load(entry);
        assert_eq!(next & 0xFFF, 1);
        table = u64::from(next & !0xFFF);
    }
    let entry = VIDEO_START + table + (PROGRAM >> 21 & 0x1FF) * 8;
    assert_eq!(state.load(entry), 0x4000_0000 | 9 << 7 | 0b110_0001);
    assert_eq!(state.load(entry + 4), 1 << 22);
    assert_eq!(state.load(entry + 8) & !0xFFF, 0x4020_0000);
}

#[test]
fn a_hanging_queue_is_stopped_without_the_others_losing_work() {
    let mut bench = bench();
    let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
    let [bad, good] = [(); 2].map(|()| {
        let space = gpu.create_space(pages).unwrap();
        gpu.create_queue(space, queue_kind::DRAWING, 1, pages)
            .unwrap()
    });
    bench.state.lock().unwrap().hangs = Some(1);
    gpu.submit(bad, &[commands(PROGRAM, 64)]).unwrap();
    gpu.submit(good, &[commands(PROGRAM, 128)]).unwrap();
    assert_eq!((gpu.completed(bad), gpu.completed(good)), (0, 0));
    gpu.recover(bad).unwrap();
    assert_eq!((gpu.completed(bad), gpu.completed(good)), (1, 1));
    let state = bench.state.lock().unwrap();
    assert_eq!(state.resets, 0);
    assert_eq!(state.ran.last().unwrap().words, 32);
}

#[test]
fn an_engine_that_ignores_that_is_reset() {
    let mut bench = bench();
    let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
    let space = gpu.create_space(pages).unwrap();
    let queue = gpu
        .create_queue(space, queue_kind::COMPUTE, 1, pages)
        .unwrap();
    {
        let mut state = bench.state.lock().unwrap();
        state.hangs = Some(1);
        state.ignores_stops = true;
    }
    gpu.submit(queue, &[commands(PROGRAM, 64)]).unwrap();
    gpu.recover(queue).unwrap();
    assert_eq!(gpu.completed(queue), 1);
    assert_eq!(bench.state.lock().unwrap().resets, 1);
    gpu.submit(queue, &[commands(PROGRAM, 64)]).unwrap();
    assert_eq!(gpu.completed(queue), 2);
}

#[test]
fn programs_get_memory_without_what_was_in_it() {
    let mut bench = bench();
    let start = bench.gpu.local_memory().unwrap().start;
    assert!(bench.gpu.clear_local(start, 10 << 20));
    assert_eq!(bench.state.lock().unwrap().filled, 10 << 20);
    assert!(!bench.gpu.clear_local(start - 4096, 4096));
    assert!(!bench.gpu.clear_local(VIDEO_BYTES - 4096, 4096));
}

#[test]
fn a_card_without_room_doesnt_start() {
    let mut small = card();
    small.mapped_bytes = 64 << 20;
    assert_eq!(small.own_part(), None);
    small.mapped_bytes = 80 << 20;
    assert_eq!(small.own_part(), Some(FREE_FROM));
}

#[test]
fn files_have_the_names_that_amd_gives_them() {
    let names = |card: &Card| -> Vec<alloc::string::String> {
        card.wanted().into_iter().map(|one| one.name).collect()
    };
    let old = names(&card());
    assert_eq!(old[0], "navi10_sos.bin");
    assert_eq!(old[1], "navi10_smc.bin");
    assert!(old.contains(&"navi10_sdma1.bin".into()));
    assert_eq!(old.last().unwrap(), "navi10_rlc.bin");
}
