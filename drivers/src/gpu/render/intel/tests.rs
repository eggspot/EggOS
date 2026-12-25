//! The driver on a GPU made of a few rules: it answers resets and requests for power, and its
//! engines run the rings of the contexts that the lists name.

use super::*;
use crate::gpu::render::radix::tests::TestPages;
use alloc::sync::Arc;
use std::collections::HashMap;
use std::sync::Mutex;

const SKYLAKE: u16 = 0x1912;
const TIGER_LAKE: u16 = 0x9A49;
const BATTLEMAGE: u16 = 0xE20B;
const DEVICES: [u16; 6] = [SKYLAKE, 0x8A52, TIGER_LAKE, 0x56A0, 0x7D55, BATTLEMAGE];
const FREE_FROM: u64 = 32 << 20;
const LOCAL_END: u64 = 15 << 30;
const GLOBAL_START: u64 = 0x1000_0000;
const PROGRAM: u64 = 0x1_0000_0000;
const LONG: u64 = 0x2_0000_0000;
const REGISTERS: u64 = 4096;

/// A program's commands that an engine ran: where, on which engine and with which tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ran {
    engine: usize,
    address: u64,
    tables: u64,
}

#[derive(Default)]
struct FakeEngine {
    written: Vec<u32>,
    events: [(u32, u32); 12],
    last_event: u32,
    /// The context that runs commands without an end, and the list that it doesn't make way for.
    stuck: Option<u64>,
    pending: Option<[u64; 2]>,
}

struct State {
    version: u32,
    registers: HashMap<usize, u32>,
    engines: HashMap<usize, FakeEngine>,
    local: usize,
    ran: Vec<Ran>,
    cleared: Vec<(u64, u64)>,
    resets: Vec<u32>,
    /// Whether the commands at [`LONG`] end, and whether they make way.
    long_ends: bool,
    is_stubborn: bool,
    ticks: u32,
}

impl State {
    fn pointer(&self, address: u64) -> *mut u32 {
        let entry = GLOBAL_TABLE + (address / 4096) as usize * 8;
        let word = |at: usize| u64::from(self.registers.get(&at).copied().unwrap_or(0));
        let entry = word(entry) | word(entry + 4) << 32;
        assert_eq!(entry & 1, 1, "{address:#x} isn't mapped");
        let page = entry & 0xF_FFFF_FFFF_F000;
        let start = match entry & 2 {
            0 => page,
            _ => self.local as u64 + (page - FREE_FROM),
        };
        (start + address % 4096) as *mut u32
    }

    fn load(&self, address: u64) -> u32 {
        // SAFETY: the driver mapped the page, which the test keeps.
        unsafe { self.pointer(address).read_volatile() }
    }

    fn store(&self, address: u64, value: u32) {
        // SAFETY: as for `load`.
        unsafe { self.pointer(address).write_volatile(value) };
    }

    fn store_wide(&self, address: u64, low: u32, high: u32) {
        self.store(address, low);
        self.store(address + 4, high);
    }

    fn name(&self, context: u64) -> u32 {
        (context >> if self.version >= 1255 { 39 } else { 37 }) as u32 & 0x7FF
    }

    fn say(&mut self, engine: usize, is_new: bool, from: Option<u64>, to: Option<u64>) {
        let shift = if self.version >= 1255 { 10 } else { 15 };
        let none = if self.version >= 1255 { 0xFFFF } else { 0x7FF };
        let name =
            |context: Option<u64>| context.map_or(none, |context| self.name(context)) << shift;
        let event = match self.version {
            ..1200 => match (is_new, from) {
                (true, None) => (1, 0),
                (true, Some(_)) => (2, 0),
                (false, _) => (1 << 4 | if to.is_some() { 1 << 2 } else { 1 << 3 }, 0),
            },
            ..1255 => (name(to) | u32::from(is_new), name(from)),
            _ => (name(to), name(from) | u32::from(is_new) << 1),
        };
        let places = if self.version < 1100 { 6 } else { 12 };
        let own = self.engines.entry(engine).or_default();
        own.last_event = (own.last_event + 1) % places;
        own.events[own.last_event as usize] = event;
    }

    fn start_list(&mut self, engine: usize, list: [u64; 2]) {
        let own = self.engines.entry(engine).or_default();
        let from = own.stuck;
        if from.is_some() && self.is_stubborn {
            own.pending = Some(list);
            return;
        }
        own.stuck = None;
        let list: Vec<u64> = list.into_iter().filter(|context| *context != 0).collect();
        self.say(engine, true, from, list.first().copied());
        for (place, &context) in list.iter().enumerate() {
            if !self.run(engine, context) {
                self.engines.entry(engine).or_default().stuck = Some(context);
                return;
            }
            self.say(engine, false, Some(context), list.get(place + 1).copied());
        }
    }

    /// Runs a context's ring; whether it came to the end.
    fn run(&mut self, engine: usize, context: u64) -> bool {
        let image = (context & 0xFFFF_F000) + REGISTERS;
        let value = |own: &Self, place: u64| own.load(image + place * 4);
        assert_eq!(value(self, 2) as usize, engine + 0x244);
        let (tail, ring) = (value(self, 7), u64::from(value(self, 9)));
        let tables = u64::from(value(self, 0x31)) << 32 | u64::from(value(self, 0x33));
        let mut head = value(self, 5);
        while head != tail {
            assert!(head < RING_BYTES && head.is_multiple_of(4));
            let words: [u32; 6] = core::array::from_fn(|at| {
                let place = (head + at as u32 * 4) % RING_BYTES;
                self.load(ring + u64::from(place))
            });
            let first = words[0];
            let wide = |at: usize| u64::from(words[at]) | u64::from(words[at + 1]) << 32;
            let length = match (first >> 29, first >> 23 & 0x3F) {
                (0, 0 | 2 | 5 | 8) => 1,
                (0, 0x22) => (first & 0xFF) + 2,
                (0, 0x26) => {
                    assert_eq!(first & 0x3F, 3);
                    self.store_wide(u64::from(words[1] & !7), words[3], words[4]);
                    5
                }
                (0, 0x31) => {
                    let address = wide(1);
                    if address == LONG && !self.long_ends {
                        self.store(image + 5 * 4, head);
                        return false;
                    }
                    self.ran.push(Ran {
                        engine,
                        address,
                        tables,
                    });
                    3
                }
                (2, _) => {
                    let rows = u64::from(words[3] >> 16);
                    self.cleared.push((wide(4), rows * 4096));
                    (first & 0xFF) + 2
                }
                (3, _) => {
                    if words[1] & 1 << 14 != 0 {
                        self.store_wide(words[2].into(), words[4], words[5]);
                    }
                    6
                }
                other => panic!("command {other:?}"),
            };
            head = (head + length * 4) % RING_BYTES;
        }
        self.store(image + 5 * 4, head);
        true
    }

    fn write(&mut self, register: usize, value: u32) {
        let engine = register & !0xFFF;
        let is_engine = [0x2000, 0x1_A000, 0x2_2000].contains(&engine);
        let answer = if self.version >= 1270 {
            0xDFC
        } else {
            0x13_0044
        };
        match (register, register & 0xFFF) {
            (0xA188, _) => self.change(answer, value),
            (0xA278, _) => self.change(0xD84, value),
            (0x941C, _) => {
                self.resets.push(value);
                let is_copy = |engine: usize| engine == 0x2_2000;
                for (&number, own) in &mut self.engines {
                    let bit = match is_copy(number) {
                        true if self.version < 1100 => 1 << 3,
                        true => 1 << 2,
                        false => 1 << 1,
                    };
                    if value & (1 | bit) != 0 {
                        *own = FakeEngine::default();
                    }
                }
            }
            (0x4260 | 0x426C | 0xCED8 | 0xCEE4 | 0xCF04, _) => {}
            (_, 0x9C | 0xD0 | 0x29C) if is_engine => self.change(register, value),
            (_, 0x3A0) if is_engine => {
                self.engines.entry(engine).or_default().last_event = value & 0xF;
            }
            (_, 0x230) if is_engine && self.version < 1100 => {
                let own = self.engines.entry(engine).or_default();
                own.written.push(value);
                if own.written.len() == 4 {
                    let words = core::mem::take(&mut own.written);
                    let wide = |at: usize| u64::from(words[at]) << 32 | u64::from(words[at + 1]);
                    self.start_list(engine, [wide(2), wide(0)]);
                }
            }
            (_, 0x550) if is_engine => {
                let word = |at: usize| u64::from(self.registers[&(engine + 0x510 + at)]);
                let list = [0, 8].map(|at| word(at) | word(at + 4) << 32);
                self.start_list(engine, list);
            }
            _ => {
                self.registers.insert(register, value);
            }
        }
    }

    fn change(&mut self, register: usize, value: u32) {
        let own = self.registers.entry(register).or_insert(0);
        *own = *own & !(value >> 16) | value & value >> 16 & 0xFFFF;
    }

    fn read(&mut self, register: usize) -> u32 {
        let engine = register & !0xFFF;
        let kept = self.registers.get(&register).copied().unwrap_or(0);
        if [0x2000, 0x1_A000, 0x2_2000].contains(&engine) {
            let own = self.engines.entry(engine).or_default();
            let event = |at: usize| {
                let (low, high) = own.events[at / 8];
                if at.is_multiple_of(8) { low } else { high }
            };
            match register & 0xFFF {
                0x9C if kept & 1 << 8 != 0 => return kept | 1 << 9,
                0xD0 if kept & 1 != 0 => return kept | 1 << 1,
                0x358 if engine == 0x2000 => {
                    self.ticks += 100;
                    return self.ticks;
                }
                0x3A0 => return own.last_event,
                place @ 0x370..0x3A0 => return event(place - 0x370),
                place @ 0x3C0..0x3F0 => return event(place - 0x3C0 + 48),
                _ => {}
            }
        }
        kept
    }
}

#[derive(Clone)]
struct FakeGpu(Arc<Mutex<State>>);

impl RegisterIo for FakeGpu {
    fn read8(&self, _offset: usize) -> u8 {
        unreachable!()
    }
    fn write8(&self, _offset: usize, _value: u8) {
        unreachable!()
    }
    fn read16(&self, _offset: usize) -> u16 {
        unreachable!()
    }
    fn write16(&self, _offset: usize, _value: u16) {
        unreachable!()
    }
    fn read32(&self, offset: usize) -> u32 {
        self.0.lock().unwrap().read(offset)
    }
    fn write32(&self, offset: usize, value: u32) {
        self.0.lock().unwrap().write(offset, value);
    }
}

struct FakePause;

impl Pause for FakePause {
    fn microseconds(&mut self, _count: u32) {}
}

struct Bench {
    gpu: Intel<FakeGpu>,
    state: Arc<Mutex<State>>,
    pages: TestPages,
    _memory: Vec<u64>,
}

fn fuses(version: u32) -> HashMap<usize, u32> {
    let mut all = HashMap::from([
        (0x10_1010, 1 << 7),
        (0x10_8100, 0xF000_0000),
        (0x10_8104, 3),
        (0x4900, 16 << 8),
        (0x4910, (LOCAL_END >> 16) as u32 * 256),
        (0x8800, 0xE000_0000),
        (0x8804, 1),
        (0x9118, 0x3_00F3),
        (0x9114, 0x70),
        (0x14_5998, 6 << 16 | 24),
        (0x13_8000, 18 << 16 | 120),
        (0xD00, 1 << 3 | 3 << 1),
        (0xA26C, 3 << 1),
        (0x8504, 1),
    ]);
    all.extend(match version {
        ..1100 => [(0x9120, 1 << 25 | 8 << 20), (0x9134, 0)],
        ..1200 => [(0x913C, 0), (0x9134, 0)],
        ..1255 => [(0x913C, 0x3F), (0x9134, 0)],
        _ => [(0x913C, 0xFFFF), (0x9134, 0xFF)],
    });
    all
}

fn bench(device: u16) -> Bench {
    let version = Chip::of(device).unwrap().version;
    let card = Card {
        device,
        revision: 4,
        bus_place: 0x1000,
        global_start: GLOBAL_START,
        mapped_at: 0x40_0000_0000,
        mapped_bytes: 16 << 30,
        free_from: FREE_FROM,
        machine_bytes: 8 << 30,
    };
    let mut memory = Vec::new();
    if card.has_local_memory() {
        memory = alloc::vec![0u64; OWN_BYTES as usize / 8];
    }
    let pointer = memory.as_mut_ptr();
    let state = Arc::new(Mutex::new(State {
        version,
        registers: fuses(version),
        engines: HashMap::new(),
        local: pointer as usize,
        ran: Vec::new(),
        cleared: Vec::new(),
        resets: Vec::new(),
        long_ends: false,
        is_stubborn: false,
        ticks: 0,
    }));
    let mut pages = TestPages::default();
    let gpu = Intel::start(
        &card,
        FakeGpu(Arc::clone(&state)),
        card.has_local_memory().then_some(pointer.cast()),
        Box::new(FakePause),
        &mut pages,
    );
    let gpu = gpu.unwrap_or_else(|error| panic!("{device:x}: {error:?}"));
    Bench {
        gpu,
        state,
        pages,
        _memory: memory,
    }
}

fn commands(address: u64) -> Commands {
    Commands {
        address,
        bytes: 64,
        flags: 0,
    }
}

fn queue(bench: &mut Bench, kind: u32, priority: u32) -> u32 {
    let space = bench.gpu.create_space(&mut bench.pages).unwrap();
    bench
        .gpu
        .create_queue(space, kind, priority, &mut bench.pages)
        .unwrap()
}

#[test]
fn every_generation_runs_work_in_its_space() {
    for device in DEVICES {
        let mut bench = bench(device);
        let kinds = [
            queue_kind::DRAWING,
            queue_kind::COMPUTE,
            queue_kind::COPYING,
        ];
        for _ in 0..2 {
            let space = bench.gpu.create_space(&mut bench.pages).unwrap();
            for kind in kinds {
                let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
                let queue = gpu.create_queue(space, kind, 1, pages).unwrap();
                assert_eq!(gpu.completed(queue), 0);
                let two = [commands(PROGRAM), commands(PROGRAM + 4096)];
                gpu.submit(queue, &two).unwrap();
                gpu.submit(queue, &[]).unwrap();
                gpu.look();
                gpu.look();
                assert_eq!(gpu.completed(queue), 2, "{device:x} {kind}");
            }
        }
        let state = bench.state.lock().unwrap();
        assert_eq!(state.ran.len(), 12);
        let has_compute = bench.gpu.chip.has_compute_engine();
        let engines = state.ran[..6].iter().step_by(2).map(|ran| ran.engine);
        let compute = if has_compute { 0x1_A000 } else { 0x2000 };
        assert!(engines.eq([0x2000, compute, 0x2_2000]));
        assert_eq!(state.ran[1].address, PROGRAM + 4096);
        assert_eq!(state.ran[0].tables, state.ran[5].tables);
        assert_ne!(state.ran[0].tables, state.ran[6].tables);
    }
}

#[test]
fn a_program_learns_what_the_gpu_has() {
    let own = bench(TIGER_LAKE);
    let info = own.gpu.info();
    assert_eq!(info.name(), "Intel Iris Xe Graphics (Tiger Lake)");
    assert_eq!(info.queues, [1, 0, 1, 0, 0]);
    assert_eq!(info.clock_frequency, 19_200_000);
    assert_eq!(info.page_bytes, 4096);
    assert_eq!(info.facts[facts::GRAPHICS_VERSION], 1200);
    assert_eq!(info.facts[facts::SUBSLICES], 6);
    assert_eq!(info.facts[facts::EXECUTION_UNITS], 16);
    assert_eq!(info.facts[facts::COMPUTE_THREADS], 112);
    assert_eq!(info.facts[facts::SUBSLICE_MASK], 0x3F);
    assert_eq!(info.facts[facts::FLAGS], facts::flag::SHARES_CACHE);

    let own = bench(BATTLEMAGE);
    let info = own.gpu.info();
    assert_eq!(info.queues, [1, 1, 1, 0, 0]);
    assert_eq!(info.page_bytes, 64 << 10);
    assert_eq!(info.facts[facts::EXECUTION_UNITS], 8);
    let local = own.gpu.local_memory().unwrap();
    assert_eq!(local.start, FREE_FROM + OWN_BYTES);
    assert_eq!(local.end, LOCAL_END);

    let own = bench(SKYLAKE);
    let info = own.gpu.info();
    assert_eq!(info.clock_frequency, 24_000_000);
    assert_eq!(info.facts[facts::SUBSLICE_MASK], 0b111);
    assert_eq!(info.facts[facts::CACHE_BANKS], 4);
}

#[test]
fn page_tables_lead_from_the_context_to_the_memory() {
    for device in [SKYLAKE, 0x7D55] {
        let mut bench = bench(device);
        let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
        let space = gpu.create_space(pages).unwrap();
        let piece = Piece {
            start: 0x4000_0000,
            bytes: 4 << 20,
            is_local: false,
        };
        let access = access::READ | access::WRITE;
        gpu.bind(space, PROGRAM, &[piece], access, pages).unwrap();
        let queue = gpu
            .create_queue(space, queue_kind::DRAWING, 1, pages)
            .unwrap();
        gpu.submit(queue, &[commands(PROGRAM)]).unwrap();
        let mut table = bench.state.lock().unwrap().ran[0].tables;
        let kind = if device == SKYLAKE { 0 } else { 3 << 3 };
        for shift in [39, 30, 21] {
            let at = (table & !0xFFF) + (PROGRAM >> shift & 0x1FF) * 8;
            // SAFETY: the tables are pages of the test's own memory.
            table = unsafe { (at as *const u64).read_volatile() };
            let is_page = if shift == 21 { 1 << 7 } else { 0 };
            assert_eq!(table & 0xFFF, 3 | kind | is_page);
        }
        assert_eq!(table & !0xFFF, 0x4000_0000);
    }
}

#[test]
fn urgent_work_goes_before_what_runs() {
    for device in [TIGER_LAKE, 0x56A0] {
        let mut bench = bench(device);
        let long = queue(&mut bench, queue_kind::DRAWING, 1);
        let urgent = queue(&mut bench, queue_kind::DRAWING, 2);
        let gpu = &mut bench.gpu;
        gpu.submit(long, &[commands(LONG)]).unwrap();
        assert!(gpu.has_started(long));
        gpu.submit(urgent, &[commands(PROGRAM)]).unwrap();
        assert_eq!((gpu.completed(long), gpu.completed(urgent)), (0, 1));
        bench.state.lock().unwrap().long_ends = true;
        for _ in 0..3 {
            bench.gpu.look();
        }
        assert_eq!(bench.gpu.completed(long), 0);
        let again = bench.gpu.submit(long, &[]);
        assert_eq!(again, Ok(()));
        for _ in 0..3 {
            bench.gpu.look();
        }
        assert_eq!(bench.gpu.completed(long), 2);
    }
}

#[test]
fn others_get_their_turn_after_a_while() {
    let mut bench = bench(TIGER_LAKE);
    let long = queue(&mut bench, queue_kind::DRAWING, 1);
    let other = queue(&mut bench, queue_kind::DRAWING, 1);
    let gpu = &mut bench.gpu;
    gpu.submit(long, &[commands(LONG)]).unwrap();
    gpu.look();
    gpu.submit(other, &[commands(PROGRAM)]).unwrap();
    gpu.look();
    assert_eq!(gpu.completed(other), 0);
    assert!(!gpu.has_started(other));
    let slice = (gpu.info.clock_frequency / SLICES_IN_SECOND) as u32;
    bench.state.lock().unwrap().ticks += slice;
    bench.gpu.look();
    assert_eq!(bench.gpu.completed(other), 1);
    assert_eq!(bench.gpu.completed(long), 0);
}

#[test]
fn a_hanging_queue_is_reset_and_the_others_go_on() {
    for device in DEVICES {
        let mut bench = bench(device);
        let bad = queue(&mut bench, queue_kind::DRAWING, 1);
        let good = queue(&mut bench, queue_kind::DRAWING, 1);
        bench.state.lock().unwrap().is_stubborn = true;
        bench.state.lock().unwrap().resets.clear();
        let gpu = &mut bench.gpu;
        gpu.submit(bad, &[commands(LONG)]).unwrap();
        gpu.look();
        gpu.submit(good, &[commands(PROGRAM)]).unwrap();
        gpu.look();
        assert_eq!((gpu.completed(bad), gpu.completed(good)), (0, 0));
        assert!(gpu.has_started(bad) && !gpu.has_started(good));
        gpu.recover(bad).unwrap();
        assert_eq!((gpu.completed(bad), gpu.completed(good)), (1, 1));
        gpu.submit(bad, &[commands(PROGRAM)]).unwrap();
        gpu.look();
        gpu.look();
        assert_eq!(gpu.completed(bad), 2);
        let state = bench.state.lock().unwrap();
        assert!(state.resets.iter().all(|&domains| domains == 1 << 1));
        assert_eq!(state.ran.len(), 2);
    }
}

#[test]
fn a_new_chip_waits_for_the_work_that_uses_a_mapping() {
    let mut bench = bench(BATTLEMAGE);
    let space = bench.gpu.create_space(&mut bench.pages).unwrap();
    let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
    let queue = gpu
        .create_queue(space, queue_kind::COMPUTE, 1, pages)
        .unwrap();
    gpu.submit(queue, &[commands(LONG)]).unwrap();
    gpu.unbind(space, PROGRAM, 1 << 20, pages);
    assert_eq!(gpu.completed(queue), 1);
}

#[test]
fn programs_get_memory_without_what_was_in_it() {
    for device in [0x56A0, BATTLEMAGE] {
        let mut bench = bench(device);
        let start = bench.gpu.local_memory().unwrap().start;
        bench.state.lock().unwrap().cleared.clear();
        assert!(bench.gpu.clear_local(start, 100 << 20));
        let expected = [
            (IDENTITY + start, 64 << 20),
            (IDENTITY + start + (64 << 20), 36 << 20),
        ];
        assert_eq!(bench.state.lock().unwrap().cleared, expected);
        assert!(!bench.gpu.clear_local(start - 4096, 4096));
        assert!(!bench.gpu.clear_local(LOCAL_END, 4096));
    }
    assert!(!bench(SKYLAKE).gpu.clear_local(0, 4096));
}

#[test]
fn what_makes_no_sense_is_refused() {
    let mut bench = bench(0x4571);
    let own = queue(&mut bench, queue_kind::DRAWING, 1);
    let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
    let end = 1 << 36;
    assert_eq!(gpu.info().address_end, end);
    let empty = Commands {
        bytes: 0,
        ..commands(PROGRAM)
    };
    let bad = [commands(PROGRAM + 4), empty, commands(64), commands(end)];
    for bad in bad {
        assert_eq!(gpu.submit(own, &[bad]), Err(RenderError::Invalid));
    }
    assert_eq!(gpu.submit(FIRST_OWN, &[]), Err(RenderError::Invalid));
    let decoding = gpu.create_queue(1, queue_kind::DECODING, 1, pages);
    assert_eq!(decoding, Err(RenderError::Invalid));
}

#[test]
fn what_a_program_leaves_is_given_back() {
    for device in [SKYLAKE, BATTLEMAGE] {
        let mut bench = bench(device);
        let before = bench.pages.taken.len();
        for _ in 0..2 {
            let (gpu, pages) = (&mut bench.gpu, &mut bench.pages);
            let space = gpu.create_space(pages).unwrap();
            let queue = gpu
                .create_queue(space, queue_kind::DRAWING, 1, pages)
                .unwrap();
            assert_eq!(queue, FIRST_FREE);
            gpu.submit(queue, &[commands(LONG)]).unwrap();
            gpu.close_queue(queue, pages);
            gpu.close_space(space, pages);
            assert_eq!(pages.taken.len(), before);
        }
    }
}

#[test]
fn work_goes_on_after_the_machine_has_slept() {
    let mut bench = bench(TIGER_LAKE);
    let own = queue(&mut bench, queue_kind::DRAWING, 1);
    let gpu = &mut bench.gpu;
    gpu.submit(own, &[commands(PROGRAM)]).unwrap();
    gpu.suspend();
    bench
        .state
        .lock()
        .unwrap()
        .registers
        .retain(|&register, _| register < GLOBAL_TABLE && fuses(1200).contains_key(&register));
    bench.gpu.resume().unwrap();
    assert_eq!(bench.gpu.completed(own), 1);
    bench.gpu.submit(own, &[commands(PROGRAM)]).unwrap();
    assert_eq!(bench.gpu.completed(own), 2);
}

#[test]
fn the_engines_addresses_are_clear_of_the_firmware_s_screen() {
    let own = bench(TIGER_LAKE);
    let gpu = FakeGpu(Arc::clone(&own.state));
    let span = 4 << 30;
    let top = span - GLOBAL_BYTES;
    assert_eq!(free_global_range(&gpu, span), Some(top));
    gpu.write32(0x7_1180, 1 << 31);
    gpu.write32(0x7_119C, (top - 0x1000) as u32);
    assert_eq!(free_global_range(&gpu, span), Some(top - 2 * GLOBAL_BYTES));
    assert_eq!(free_global_range(&gpu, 0), None);
}

#[test]
fn a_card_without_room_doesnt_start() {
    let mut card = Card {
        device: BATTLEMAGE,
        revision: 0,
        bus_place: 0,
        global_start: GLOBAL_START,
        mapped_at: 0,
        mapped_bytes: 100 << 20,
        free_from: FREE_FROM,
        machine_bytes: 0,
    };
    assert_eq!(card.own_part(), None);
    card.mapped_bytes = 256 << 20;
    assert_eq!(card.own_part(), Some(FREE_FROM));
}
