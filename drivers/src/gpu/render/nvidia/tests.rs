//! The driver on a GPU made of a few rules: a GSP-RM that keeps what it is told of channels, and
//! channels that go through their lists by the driver's own page tables.

use super::*;
use crate::gpu::nvidia_gsp_display::{ALLOC, CONTROL, STATIC_INFO, STATIC_INFO_BYTES};
use crate::gpu::nvidia_gsp_queue::Message;
use crate::gpu::render::radix::tests::TestPages;
use alloc::sync::Arc;
use alloc::vec;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

const VIDEO_BYTES: u64 = 8 << 30;
const FREE_FROM: u64 = 32 << 20;
const APERTURE_ROOT: u64 = 0x1_FFF2_3000;
const DRAWING_LIST: u32 = 0;
const COPYING_LIST: u32 = 3;
const STATE_BYTES: u32 = 0x30_0000;
const SHARED_STATE: [(usize, u32); 3] = [(19, 0x60_0000), (23, 0x1000), (24, 0x8_0000)];
const DOORBELL: usize = 0xBB_0090;

#[derive(Debug, Clone, Copy)]
struct Channel {
    client: u32,
    engine: u32,
    list: u64,
    entries: u64,
    ends: u64,
    next: u64,
    has_state: bool,
}

#[derive(Default)]
struct State {
    registers: HashMap<usize, u32>,
    rings: Vec<u32>,
    memory: usize,
    own_start: u64,
    roots: HashMap<u32, u64>,
    clients: HashSet<u32>,
    channels: HashMap<u32, Channel>,
    /// The classes of the objects made, with the channels they are on.
    objects: Vec<(u32, u32)>,
    ran: Vec<(u32, u64)>,
    cleared: Vec<(u64, u64)>,
    /// The channel that stops at the next piece of a program.
    hangs: Option<u32>,
    refuses: Option<u32>,
    events: Vec<Message>,
}

fn at(bytes: &[u8], place: usize) -> u32 {
    u32::from_le_bytes(bytes[place..place + 4].try_into().unwrap())
}

fn wide_at(bytes: &[u8], place: usize) -> u64 {
    u64::from(at(bytes, place)) | u64::from(at(bytes, place + 4)) << 32
}

fn set(bytes: &mut [u8], place: usize, value: u32) {
    bytes[place..place + 4].copy_from_slice(&value.to_le_bytes());
}

fn set_wide(bytes: &mut [u8], place: usize, value: u64) {
    bytes[place..place + 8].copy_from_slice(&value.to_le_bytes());
}

fn load(physical: u64) -> u64 {
    // SAFETY: the tests' pages of the machine are at their physical addresses.
    unsafe { (physical as *const u64).read_volatile() }
}

impl State {
    /// Where a channel's address is, in the machine's memory or the GPU's.
    fn translate(&self, client: u32, address: u64) -> Option<(u64, bool)> {
        const LEVELS: [(u32, u32); 5] = [(47, 2), (38, 9), (29, 9), (21, 8), (12, 9)];
        let mut table = *self.roots.get(&client)?;
        for (level, (shift, bits)) in LEVELS.into_iter().enumerate() {
            let place = address >> shift & ((1 << bits) - 1);
            let is_double = level == 3;
            let step = if is_double { 16 } else { 8 };
            let entry = load(table + place * step);
            let physical = (entry & 0xFF_FFFF_FFFF_FF00) << 4;
            if level >= 3 && entry & 1 != 0 {
                let within = address & ((1 << shift) - 1);
                return Some((physical + within, entry & 0b110 == 0));
            }
            let entry = if is_double {
                load(table + place * step + 8)
            } else {
                entry
            };
            if entry & 0b110 == 0 {
                return None;
            }
            table = (entry & 0xFF_FFFF_FFFF_FF00) << 4;
        }
        None
    }

    fn word(&self, client: u32, address: u64) -> *mut u32 {
        let (physical, is_local) = self.translate(client, address).expect("a mapped address");
        assert!(!is_local);
        physical as *mut u32
    }

    fn run(&mut self, number: u32) {
        let Some(mut own) = self.channels.get(&number).copied() else {
            return;
        };
        assert!(own.engine != DRAWING_ENGINE || own.has_state);
        let place = own.ends - self.own_start + 0x8C;
        // SAFETY: the end is in the driver's part of the GPU's memory, which the test keeps.
        let end = unsafe { ((self.memory + place as usize) as *const u32).read_volatile() };
        while own.next != u64::from(end) {
            let entry = self.word(own.client, own.list + own.next * 8);
            // SAFETY: the driver mapped the list, whose pages the test keeps.
            let entry = unsafe { entry.cast::<u64>().read_volatile() };
            let address = entry & 0xFF_FFFF_FFFF;
            if address < ADDRESS_END {
                if self.hangs == Some(number) {
                    return;
                }
                self.ran.push((number, address));
            }
            self.execute(own.client, address, entry >> 42);
            own.next = (own.next + 1) % own.entries;
            self.channels.insert(number, own);
        }
    }

    fn execute(&mut self, client: u32, address: u64, words: u64) {
        // SAFETY: the driver mapped the commands, whose pages the test keeps.
        let read = |place: u64| unsafe { self.word(client, address + place * 4).read_volatile() };
        let words: Vec<u32> = (0..words).map(read).collect();
        let mut values: HashMap<(u32, u32), u32> = HashMap::new();
        let mut next = 0;
        while next < words.len() {
            let header = words[next];
            let (place, count) = (header >> 13 & 7, header >> 16 & 0x1FFF);
            for one in 0..count {
                let method = (header & 0x1FFF) * 4 + one * 4;
                next += 1;
                values.insert((place, method), words[next]);
                let value = |method| u64::from(values[&(place, method)]);
                if (place, method) == (0, 0x6C) {
                    let target = value(0x5C) | value(0x60) << 32;
                    let number = value(0x64) | value(0x68) << 32;
                    let target = self.word(client, target).cast::<u64>();
                    // SAFETY: as for reading the commands.
                    unsafe { target.write_volatile(number) };
                }
                if (place, method) == (COPY_PLACE, 0x300) {
                    let target = value(0x408) << 32 | value(0x40C);
                    let bytes = value(0x418) * 16 * value(0x41C);
                    let (start, is_local) = self.translate(client, target).unwrap();
                    assert!(is_local);
                    self.cleared.push((start, bytes));
                }
            }
            next += 1;
        }
    }

    fn has_cleared(&self, start: u64, bytes: u64) -> bool {
        let mut sorted = self.cleared.clone();
        sorted.sort_unstable();
        let end = sorted.iter().fold(start, |end, &(own, length)| {
            if own <= end {
                end.max(own + length)
            } else {
                end
            }
        });
        end >= start + bytes
    }

    fn alloc(&mut self, payload: &[u8]) -> u32 {
        let [client, object, class] = [0, 8, 12].map(|place| at(payload, place));
        let own = &payload[32..];
        if self.refuses == Some(class) {
            return 0x51;
        }
        if class == 0 {
            assert!(self.clients.insert(client));
        }
        assert!(self.clients.contains(&client));
        if class & 0xFF == 0x6F {
            let number = object & 0xFFFF;
            let flags = at(own, 20);
            assert_eq!((flags >> 12 & 0x1FF) * 8 + (flags >> 8 & 7), number);
            let channel = Channel {
                client,
                engine: at(own, 128),
                list: wide_at(own, 8),
                entries: at(own, 16).into(),
                ends: wide_at(own, 168),
                next: 0,
                has_state: false,
            };
            assert!(self.channels.insert(number, channel).is_none());
        }
        if object >> 24 == 0x97 {
            self.objects.push((class, object >> 4 & 0xFFFF));
        }
        0
    }

    fn control(&mut self, payload: &[u8], answer: &mut [u8]) {
        let [client, command] = [0, 8].map(|place| at(payload, place));
        let own = &payload[40..];
        let answer = &mut answer[40..];
        match command {
            0x80_1813 => {
                self.roots.insert(client, wide_at(own, 0));
            }
            0x90F1_0106 => {
                self.roots.insert(client, wide_at(own, 40));
            }
            0x80_1814 => {
                self.roots.remove(&client);
            }
            0x2080_1112 => {
                let engines = [
                    (DRAWING_ENGINE, DRAWING_LIST),
                    (9, DRAWING_LIST),
                    (11, COPYING_LIST),
                ];
                set(answer, 4, engines.len() as u32);
                for (place, (number, list)) in engines.into_iter().enumerate() {
                    set(answer, 12 + place * 100 + 8, number);
                    set(answer, 12 + place * 100 + 12, list);
                }
            }
            0x2080_2A08 => set(answer, 0, 0x3000),
            0x2080_0A32 => {
                set(answer, 0, STATE_BYTES);
                for (kind, bytes) in SHARED_STATE {
                    set(answer, kind * 8, bytes);
                }
            }
            0x2080_012B => {
                let number = at(own, 16) & 0xFFFF;
                for entry in own[48..].chunks(32).take(at(own, 40) as usize) {
                    let [start, address, bytes] = [0, 8, 16].map(|place| wide_at(entry, place));
                    if entry[30] != 0 {
                        assert!(self.has_cleared(start, bytes));
                    }
                    if entry[31] == 0 {
                        let mapped = self.translate(client, address).unwrap();
                        assert!(mapped.1 && (entry[30] == 0 || mapped.0 == start));
                    }
                }
                self.channels.get_mut(&number).unwrap().has_state = true;
            }
            _ => {}
        }
    }

    fn free(&mut self, payload: &[u8]) {
        let [client, object] = [0, 8].map(|place| at(payload, place));
        if object == client {
            self.clients.remove(&client);
            self.channels.retain(|_, own| own.client != client);
            self.roots.remove(&client);
        } else if object >> 16 == 0xF1F0 {
            self.channels.remove(&(object & 0xFFFF));
        }
    }
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

impl Rm for Fake {
    fn call(&mut self, function: u32, payload: &[u8]) -> Result<Vec<u8>, &'static str> {
        const FREE: u32 = 10;
        let mut state = self.0.lock().unwrap();
        let mut answer = payload.to_vec();
        match function {
            STATIC_INFO => {
                assert_eq!(payload.len(), STATIC_INFO_BYTES);
                set(&mut answer, 292, 1);
                set(&mut answer, 300, 0b11);
                set(&mut answer, 840, 1);
                set_wide(&mut answer, 856, VIDEO_BYTES - (64 << 20) - 1);
                answer[876..878].fill(1);
                set(&mut answer, 1720, 32);
                set(&mut answer, 1724, 32);
                set_wide(&mut answer, 1752, VIDEO_BYTES);
                answer[1820..1824].copy_from_slice(b"Test");
                set_wide(&mut answer, 2088, APERTURE_ROOT);
            }
            ALLOC => {
                let status = state.alloc(payload);
                set(&mut answer, 16, status);
            }
            CONTROL => state.control(payload, &mut answer),
            FREE => state.free(payload),
            _ => return Err("a call that the test doesn't know"),
        }
        Ok(answer)
    }

    fn take_events(&mut self) -> Vec<Message> {
        core::mem::take(&mut self.0.lock().unwrap().events)
    }
}

impl RegisterIo for Fake {
    fn read8(&self, offset: usize) -> u8 {
        self.read32(offset) as u8
    }
    fn write8(&self, offset: usize, value: u8) {
        self.write32(offset, value.into());
    }
    fn read16(&self, offset: usize) -> u16 {
        self.read32(offset) as u16
    }
    fn write16(&self, offset: usize, value: u16) {
        self.write32(offset, value.into());
    }
    fn read32(&self, offset: usize) -> u32 {
        const FLUSH: usize = 0xB8_30B0;
        let state = self.0.lock().unwrap();
        match offset {
            FLUSH => 0,
            _ => state.registers.get(&offset).copied().unwrap_or(0),
        }
    }
    fn write32(&self, offset: usize, value: u32) {
        let mut state = self.0.lock().unwrap();
        state.registers.insert(offset, value);
        if offset == DOORBELL {
            state.rings.push(value);
            state.run(value & 0xFFFF);
        }
    }
}

struct NoPause;

impl Pause for NoPause {
    fn microseconds(&mut self, _: u32) {}
}

struct Machine {
    fake: Fake,
    pages: TestPages,
    _memory: Vec<u32>,
}

impl Machine {
    fn new() -> Self {
        let mut memory = vec![0u32; OWN_BYTES as usize / 4];
        let fake = Fake::default();
        {
            let mut state = fake.0.lock().unwrap();
            state.memory = memory.as_mut_ptr() as usize;
            state.own_start = FREE_FROM;
        }
        Self {
            fake,
            pages: TestPages::default(),
            _memory: memory,
        }
    }

    fn start(&mut self) -> Result<Nvidia<Fake>, StartError> {
        let card = Card {
            chip: Chip { id: 0x172 },
            device: 0x2204,
            revision: 0xA1,
            bus_place: 1 << 16,
            mapped_at: 0xE000_0000,
            mapped_bytes: 256 << 20,
            free_from: FREE_FROM - 5,
            machine_bytes: 16 << 30,
        };
        let pointer = self.state(|state| state.memory) as *mut u8;
        Nvidia::start(
            &card,
            self.fake.clone(),
            pointer,
            Box::new(self.fake.clone()),
            Box::new(NoPause),
            &mut self.pages,
        )
    }

    fn state<T>(&self, look: impl FnOnce(&mut State) -> T) -> T {
        look(&mut self.fake.0.lock().unwrap())
    }

    /// A space with a page of commands that do nothing at the first address.
    fn space(&mut self, gpu: &mut Nvidia<Fake>) -> (u32, Page) {
        let space = gpu.create_space(&mut self.pages).unwrap();
        let page = self.pages.take(4096).unwrap();
        page.write32(0, channels::method(COMPUTE_PLACE, 0x100, 1));
        let piece = Piece {
            start: page.physical,
            bytes: page.bytes,
            is_local: false,
        };
        gpu.bind(
            space,
            ADDRESS_START,
            &[piece],
            access::READ,
            &mut self.pages,
        )
        .unwrap();
        (space, page)
    }
}

const COMMANDS: Commands = Commands {
    address: ADDRESS_START,
    bytes: 8,
    flags: 0,
};

#[test]
fn a_gpu_starts_with_the_state_of_what_draws() {
    let mut machine = Machine::new();
    let gpu = machine.start().unwrap();
    let info = gpu.info();
    assert_eq!((info.driver, info.name()), (driver::NVIDIA, "Test"));
    assert_eq!(info.facts[facts::DRAWING_CLASS], 0xC797);
    assert_eq!(info.facts[facts::TEXTURE_CLUSTERS], 2);
    let local = gpu.local_memory().unwrap();
    assert_eq!(local.start, FREE_FROM + OWN_BYTES);
    assert!(local.end < VIDEO_BYTES - (64 << 20) && local.end > VIDEO_BYTES / 10 * 9);
    machine.state(|state| {
        assert_eq!(state.objects, [(0xC7B5, 1), (0xC797, 2)]);
        assert_eq!(state.channels.keys().copied().collect::<Vec<_>>(), [1]);
        assert_eq!(state.clients.len(), 1);
        let entry = state.registers[&(0x70_0000 + 0x3000)];
        assert_eq!(entry & 0xFF, 0b1100);
        assert_eq!(state.registers[&0x1700], 0);
    });
}

#[test]
fn queues_run_what_programs_give_them() {
    let mut machine = Machine::new();
    let mut gpu = machine.start().unwrap();
    let before = machine.pages.taken.len();
    let (space, page) = machine.space(&mut gpu);
    let kinds = [queue_kind::DRAWING, queue_kind::COPYING];
    let [drawing, copying] = kinds.map(|kind| {
        gpu.create_queue(space, kind, 1, &mut machine.pages)
            .unwrap()
    });
    machine.state(|state| state.rings.clear());
    gpu.submit(drawing, &[COMMANDS, COMMANDS]).unwrap();
    gpu.submit(copying, &[COMMANDS]).unwrap();
    gpu.submit(drawing, &[]).unwrap();
    assert_eq!((gpu.completed(drawing), gpu.completed(copying)), (2, 1));
    machine.state(|state| {
        let first = (drawing, ADDRESS_START);
        assert_eq!(state.ran, [first, first, (copying, ADDRESS_START)]);
        let bell = |list: u32, number: u32| list << 16 | number;
        let own = bell(DRAWING_LIST, drawing);
        assert_eq!(state.rings, [own, bell(COPYING_LIST, copying), own]);
        let own: Vec<u32> = state
            .objects
            .iter()
            .filter(|(_, number)| *number == drawing)
            .map(|(class, _)| *class)
            .collect();
        assert_eq!(own[own.len() - 3..], [0xC797, 0xC7C0, 0xC7B5]);
    });
    let outside = Commands {
        address: ADDRESS_END - 4,
        ..COMMANDS
    };
    assert_eq!(gpu.submit(drawing, &[outside]), Err(RenderError::Invalid));
    assert_eq!(gpu.submit(OWN_CHANNEL, &[]), Err(RenderError::Invalid));
    for queue in [drawing, copying] {
        gpu.close_queue(queue, &mut machine.pages);
    }
    gpu.close_space(space, &mut machine.pages);
    machine.pages.give_back(page);
    assert_eq!(machine.pages.taken.len(), before);
    machine.state(|state| assert_eq!((state.clients.len(), state.channels.len()), (1, 1)));
}

#[test]
fn a_stopped_queue_goes_on_after_it_is_made_again() {
    let mut machine = Machine::new();
    let mut gpu = machine.start().unwrap();
    let (space, _) = machine.space(&mut gpu);
    let mut queue = || {
        gpu.create_queue(space, queue_kind::COMPUTE, 0, &mut machine.pages)
            .unwrap()
    };
    let [guilty, other] = [queue(), queue()];
    let mut payload = vec![0; 20];
    set(&mut payload, 4, guilty);
    machine.state(|state| state.hangs = Some(guilty));
    gpu.submit(guilty, &[COMMANDS]).unwrap();
    gpu.submit(other, &[COMMANDS]).unwrap();
    assert_eq!((gpu.completed(guilty), gpu.completed(other)), (0, 1));
    machine.state(|state| {
        state.hangs = None;
        state.events.push(Message {
            function: 0x1004,
            result: 0,
            payload,
        });
    });
    assert_eq!(gpu.look().stopped, [guilty]);
    gpu.recover(guilty).unwrap();
    assert_eq!(gpu.completed(guilty), 1);
    gpu.submit(guilty, &[COMMANDS]).unwrap();
    assert_eq!(gpu.completed(guilty), 2);
    assert!(gpu.look().stopped.is_empty());
}

#[test]
fn only_memory_of_programs_is_cleared_for_them() {
    let mut machine = Machine::new();
    let mut gpu = machine.start().unwrap();
    let local = gpu.local_memory().unwrap();
    machine.state(|state| state.cleared.clear());
    assert!(gpu.clear_local(local.start + 0x1000, 0x12_3000));
    machine.state(|state| {
        assert!(state.has_cleared(local.start + 0x1000, 0x12_3000));
        assert!(!state.has_cleared(local.start + 0x1000, 0x12_4000));
    });
    assert!(!gpu.clear_local(local.start - 0x1000, 0x1000));
    assert!(!gpu.clear_local(local.end - 0x1000, 0x2000));
    assert!(!gpu.clear_local(local.start, 12));
}

#[test]
fn what_gsp_rm_refuses_leaves_nothing_behind() {
    let mut machine = Machine::new();
    let mut gpu = machine.start().unwrap();
    let space = gpu.create_space(&mut machine.pages).unwrap();
    let mut create =
        |machine: &mut Machine| gpu.create_queue(space, queue_kind::DRAWING, 0, &mut machine.pages);
    let first = create(&mut machine).unwrap();
    let before = machine.pages.taken.len();
    machine.state(|state| state.refuses = Some(0xC7C0));
    assert_eq!(create(&mut machine), Err(RenderError::OutOfMemory));
    assert_eq!(machine.pages.taken.len(), before + 3);
    machine.state(|state| {
        assert_eq!(state.channels.len(), 2);
        state.refuses = None;
    });
    assert_eq!(create(&mut machine), Ok(first + 1));
}

#[test]
fn a_gpu_whose_channels_are_refused_doesn_t_start() {
    let mut machine = Machine::new();
    machine.state(|state| state.refuses = Some(0xC797));
    let refused = machine.start().err().unwrap();
    let expected = Refused {
        asked: "an engine's object",
        status: Some(0x51),
    };
    assert_eq!(refused, StartError::Refused(expected));
    machine.state(|state| assert!(state.clients.is_empty() && state.channels.is_empty()));
}
