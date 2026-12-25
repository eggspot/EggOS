//! The driver above a kernel that only hands out memory and remembers what is mapped where. The
//! tests walk the packets of the lists that come out, as the engine would.

use super::*;
use crate::command::{
    Barrier, BindPoint, Caches, Draw, DrawCount, LoadTarget, Predicate, Range, Rectangle,
    Rendering, Stages, Target,
};
use crate::driver::ComputePipeline;
use crate::image::{Dimension, Image, ImageUse};
use crate::system::{NOT_THERE, SystemError};
use eggos_gpu_abi::{
    Argument, Bind, Commands, CreateMemory, CreateQueue, Info, Submit, queue_kind,
};
use std::collections::{BTreeMap as Map, HashMap};
use std::sync::Mutex;
use std::sync::atomic::AtomicU32;

const GENERATIONS: [(u32, Generation); 6] = [
    (0x09_0001, Generation::Gfx9),
    (0x0A_010A, Generation::Gfx10),
    (0x0A_0300, Generation::Gfx10_3),
    (0x0B_0000, Generation::Gfx11),
    (0x0B_0500, Generation::Gfx11_5),
    (0x0C_0001, Generation::Gfx12),
];

#[derive(Default)]
struct Shared {
    memory: HashMap<u32, Vec<u64>>,
    /// What is mapped, by the GPU's address: the bytes, the memory and where in it.
    mapped: Map<u64, (u64, u32, u64)>,
    submitted: Vec<Commands>,
    next: u32,
}

struct FakeKernel {
    version: u32,
    shared: Mutex<Shared>,
}

impl core::fmt::Debug for FakeKernel {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("FakeKernel")
    }
}

impl FakeKernel {
    fn word(&self, address: u64) -> u32 {
        let shared = self.shared.lock().unwrap();
        let (start, (bytes, handle, offset)) = shared.mapped.range(..=address).next_back().unwrap();
        assert!(address < start + bytes, "{address:#x} isn't mapped");
        let at = (address - start + offset) as usize;
        let own = shared.memory[handle][at / 8];
        (own >> (8 * (at % 8))) as u32
    }

    fn info(&self) -> Info {
        let mut info = Info::EMPTY;
        info.driver = driver::AMD;
        info.vendor = 0x1002;
        info.queues = [1, 4, 1, 0, 0];
        info.address_start = 1 << 21;
        info.address_end = 1 << 47;
        info.large_page_bytes = 2 << 20;
        info.mapped_bytes = 1 << 30;
        info.set_name("A fake");
        let own = &mut info.facts;
        own[facts::GRAPHICS_VERSION] = self.version;
        own[facts::SHADER_ENGINES] = 2;
        own[facts::SHADER_ARRAYS] = 2;
        own[facts::COMPUTE_UNITS] = 10;
        own[facts::RENDER_BACKEND_MASK] = 0b1011;
        own[facts::ATTRIBUTE_RING_BYTES] = 1400 << 10;
        info
    }
}

impl System for FakeKernel {
    fn open(&self, _path: &str) -> Result<File, SystemError> {
        Ok(File(3))
    }

    fn close(&self, _file: File) {}

    unsafe fn control(&self, _file: File, call: u32, argument: *mut u8) -> Result<(), SystemError> {
        let mut shared = self.shared.lock().unwrap();
        shared.next += 1;
        let next = shared.next;
        // SAFETY: the caller hands the structure that the call names, borrowed until this returns.
        unsafe {
            match call {
                Info::CALL => argument.cast::<Info>().write(self.info()),
                CreateMemory::CALL => {
                    let own = &mut *argument.cast::<CreateMemory>();
                    let words = own.bytes.div_ceil(8) as usize;
                    shared.memory.insert(next, vec![0; words]);
                    own.handle = next;
                    own.map_offset = match own.placement {
                        eggos_gpu_abi::placement::LOCAL => u64::MAX,
                        _ => u64::from(next) << 40,
                    };
                }
                Bind::CALL => {
                    let own = &*argument.cast::<Bind>();
                    match own.handle {
                        0 => shared.mapped.remove(&own.address),
                        handle => shared
                            .mapped
                            .insert(own.address, (own.bytes, handle, own.offset)),
                    };
                }
                CreateQueue::CALL => (*argument.cast::<CreateQueue>()).handle = next,
                Submit::CALL => {
                    let own = &*argument.cast::<Submit>();
                    let commands = own.commands as *const Commands;
                    let commands =
                        core::slice::from_raw_parts(commands, own.command_count as usize);
                    shared.submitted.extend_from_slice(commands);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn map(&self, _file: File, offset: u64, _bytes: usize) -> Result<*mut u8, SystemError> {
        let mut shared = self.shared.lock().unwrap();
        let own = shared.memory.get_mut(&((offset >> 40) as u32));
        own.map(|own| own.as_mut_ptr().cast()).ok_or(NOT_THERE)
    }

    unsafe fn unmap(&self, _start: *mut u8, _bytes: usize) {}

    fn names(&self, _directory: &str) -> Vec<String> {
        Vec::new()
    }

    fn read_file(&self, _path: &str) -> Result<Vec<u8>, SystemError> {
        Err(NOT_THERE)
    }

    fn write_file(&self, _path: &str, _bytes: &[u8]) -> Result<(), SystemError> {
        Ok(())
    }

    fn remove_file(&self, _path: &str) {}

    fn cache_directory(&self) -> Option<String> {
        None
    }

    fn now(&self) -> u64 {
        0
    }

    fn wait(&self, _word: &AtomicU32, _expected: u32, _deadline: Option<u64>) {}

    fn wake(&self, _word: &AtomicU32) {}

    fn start_thread(&self, _work: Box<dyn FnOnce() + Send>) -> Result<(), SystemError> {
        Err(NOT_THERE)
    }

    fn processors(&self) -> usize {
        1
    }
}

struct Bench {
    kernel: Arc<FakeKernel>,
    driver: Arc<AmdDriver>,
}

fn bench(version: u32) -> Bench {
    let kernel = Arc::new(FakeKernel {
        version,
        shared: Mutex::new(Shared {
            next: 10,
            ..Shared::default()
        }),
    });
    let driver = AmdDriver::open(Arc::clone(&kernel) as Arc<dyn System>, "0").unwrap();
    Bench { kernel, driver }
}

/// A packet: its operation, the flags in its first word and what follows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Packet {
    operation: u32,
    flags: u32,
    words: Vec<u32>,
}

/// What a list left in the registers of each bank, and its packets that did something else.
#[derive(Debug, Default)]
struct Walked {
    drawing: HashMap<u32, u32>,
    shader: HashMap<u32, u32>,
    others: Vec<Packet>,
}

impl Bench {
    fn list(&self, kind: u32, commands: &[Command]) -> Native {
        self.driver.encode(kind, commands).unwrap()
    }

    fn walk(&self, native: &Native) -> Walked {
        let list = native.downcast_ref::<List>().unwrap();
        let mut walked = Walked::default();
        for call in &list.calls {
            let end = call.address + u64::from(call.bytes);
            let mut at = call.address;
            while at < end {
                let first = self.kernel.word(at);
                assert_eq!(first >> 30, 3, "no packet at {at:#x}");
                let count = u64::from(first >> 16 & 0x3FFF) + 1;
                let words: Vec<u32> = (1..=count)
                    .map(|word| self.kernel.word(at + word * 4))
                    .collect();
                at += (count + 1) * 4;
                let operation = first >> 8 & 0xFF;
                let bank = match operation {
                    0x69 => Some(&mut walked.drawing),
                    0x76 => Some(&mut walked.shader),
                    _ => None,
                };
                match bank {
                    Some(bank) => {
                        for (place, word) in (words[0]..).zip(&words[1..]) {
                            bank.insert(place, *word);
                        }
                    }
                    None if operation == 0x79 || operation == 0x7A => {}
                    None => walked.others.push(Packet {
                        operation,
                        flags: first & 0xFF,
                        words,
                    }),
                }
            }
            assert_eq!(at, end, "the last packet goes past the end");
        }
        walked
    }

    fn image(&self, format: Format, samples: u32) -> ImageView {
        let is_depth = format.is_depth_or_stencil();
        let description = ImageDescription {
            dimension: Dimension::Two,
            format,
            size: [640, 480, 1],
            levels: 1,
            layers: 1,
            samples,
            uses: match is_depth {
                true => ImageUse::DEPTH_TARGET,
                false => ImageUse::COLOUR_TARGET,
            },
            tiling: Tiling::Best,
        };
        let layout = self.driver.image_layout(&description).unwrap();
        let memory = self
            .driver
            .allocate(layout.bytes, MemoryPlace::Local)
            .unwrap();
        ImageView::whole(Image {
            address: memory.address,
            description,
            layout,
        })
    }

    fn reader(&self) -> Arc<ComputePipeline> {
        let kind = QueryKind::Samples { is_exact: true };
        let native = self.driver.query_pipeline(kind).unwrap();
        Arc::new(ComputePipeline {
            native: Box::new(native),
            workgroup: [1; 3],
        })
    }
}

fn cleared(view: ImageView, words: [u32; 4]) -> Target {
    Target {
        view,
        load: LoadTarget::Clear(words),
        is_kept: true,
        resolve: None,
    }
}

fn pass(colour: Option<Target>, depth: Option<Target>) -> Command {
    Command::BeginRendering(Box::new(Rendering {
        area: Rectangle {
            x: 0,
            y: 0,
            width: 640,
            height: 480,
        },
        layers: 1,
        view_mask: 0,
        colours: vec![colour],
        depth,
        stencil: depth,
        shading_rate: None,
    }))
}

fn count(walked: &Walked, operation: u32) -> usize {
    let own = walked.others.iter();
    own.filter(|packet| packet.operation == operation).count()
}

#[test]
fn every_generation_clears_its_targets() {
    for (version, generation) in GENERATIONS {
        let bench = bench(version);
        let colour = bench.image(Format::Rgba8Unorm, 1);
        let depth = bench.image(Format::D32FloatS8Uint, 1);
        let commands = [
            pass(
                Some(cleared(colour, [0x3F80_0000; 4])),
                Some(cleared(depth, [0, 7, 0, 0])),
            ),
            Command::EndRendering,
        ];
        let native = bench.list(queue_kind::DRAWING, &commands);
        let walked = bench.walk(&native);
        assert_eq!(count(&walked, 0x2D), 1, "{generation:?}");
        let base = (colour.image.address >> 8) as u32;
        assert_eq!(walked.drawing[&0x318], base, "{generation:?}");
        let depth_base = match generation {
            Generation::Gfx9 => 0x10,
            Generation::Gfx12 => 0x8,
            _ => 0x12,
        };
        let base = (depth.image.address >> 8) as u32;
        assert_eq!(walked.drawing[&depth_base], base, "{generation:?}");
        let control = if generation == Generation::Gfx12 {
            0x1C
        } else {
            0x200
        };
        let all_on = walked.drawing[&control];
        assert_eq!(all_on & 0b111, 0b111, "{generation:?}");
    }
}

#[test]
fn a_dispatch_points_at_code_in_the_near_range() {
    for (version, generation) in GENERATIONS {
        let bench = bench(version);
        let commands = [
            Command::SetComputePipeline(bench.reader()),
            Command::PushConstants {
                point: BindPoint::Compute,
                offset: 0,
                bytes: Box::new([0; 16]),
            },
            Command::Dispatch { groups: [3, 2, 1] },
        ];
        let native = bench.list(queue_kind::COMPUTE, &commands);
        let walked = bench.walk(&native);
        let low = u64::from(walked.shader[&0x20C]);
        let high = u64::from(walked.shader[&0x20D]);
        let code = (low | high << 32) << 8;
        assert!(bench.driver.near.holds(code), "{generation:?}");
        let _ = bench.kernel.word(code);
        let start = walked
            .others
            .iter()
            .find(|packet| packet.operation == 0x15)
            .unwrap();
        assert_eq!(start.words[..3], [3, 2, 1]);
        assert_eq!(start.flags, 2);
    }
}

#[test]
fn submitted_lists_are_the_encoded_ones_in_order() {
    let bench = bench(GENERATIONS[3].0);
    let queue = bench.driver.create_queue(queue_kind::COMPUTE, 1).unwrap();
    let fill = |to| Command::FillMemory {
        to,
        bytes: 64,
        word: 0,
    };
    let lists = [0x1000_0000, 0x2000_0000].map(|to| bench.list(queue_kind::COMPUTE, &[fill(to)]));
    let both: Vec<&Native> = lists.iter().collect();
    bench.driver.submit(queue, &both, &[], &[]).unwrap();
    let shared = bench.kernel.shared.lock().unwrap();
    let wanted: Vec<u64> = lists
        .iter()
        .flat_map(|native| &native.downcast_ref::<List>().unwrap().calls)
        .map(|call| call.address)
        .collect();
    let own: Vec<u64> = shared.submitted.iter().map(|call| call.address).collect();
    assert_eq!(own, wanted);
}

#[test]
fn barriers_wait_for_what_was_drawn() {
    let bench = bench(GENERATIONS[2].0);
    let barrier = Command::Barrier(Barrier {
        from: Stages::COLOUR,
        to: Stages::FRAGMENTS | Stages::ARGUMENTS,
        written: Caches::COLOUR,
        read: Caches::SAMPLED,
        images: Vec::new(),
    });
    let native = bench.list(queue_kind::DRAWING, &[barrier.clone(), barrier]);
    let walked = bench.walk(&native);
    let waits: Vec<u32> = walked
        .others
        .iter()
        .filter(|packet| packet.operation == 0x3C)
        .map(|packet| packet.words[3])
        .collect();
    assert_eq!(waits, [1, 2]);
    assert_eq!(count(&walked, 0x49), 2);
    assert_eq!(count(&walked, 0x58), 2);
    assert_eq!(count(&walked, 0x42), 2);
}

#[test]
fn compute_queues_run_by_a_word_that_the_predicate_sets() {
    let bench = bench(GENERATIONS[4].0);
    let predicate = Predicate {
        address: 0x5000_0000,
        runs_at_zero: false,
    };
    let commands = [
        Command::SetComputePipeline(bench.reader()),
        Command::SetPredicate(Some(predicate)),
        Command::Dispatch { groups: [1; 3] },
        Command::SetPredicate(None),
        Command::Dispatch { groups: [1; 3] },
    ];
    let native = bench.list(queue_kind::COMPUTE, &commands);
    let walked = bench.walk(&native);
    assert_eq!(count(&walked, 0x22), 3);
    assert_eq!(count(&walked, 0x15), 2);
}

#[test]
fn counted_draws_come_from_memory() {
    let bench = bench(GENERATIONS[5].0);
    let colour = bench.image(Format::Rgba16Float, 4);
    let clear = clears::clear_of(&Rendering {
        area: Rectangle::default(),
        layers: 1,
        view_mask: 0,
        colours: vec![Some(cleared(colour, [0; 4]))],
        depth: None,
        stencil: None,
        shading_rate: None,
    });
    let own = bench.driver.clear_pipeline(&clear.unwrap().key).unwrap();
    let state = own.state.clone();
    let pipeline = Arc::new(crate::driver::RenderPipeline {
        native: Some(Box::new(own)),
        state,
        expansion: None,
    });
    let kept = Target {
        load: LoadTarget::Keep,
        ..cleared(colour, [0; 4])
    };
    let commands = [
        pass(Some(kept), None),
        Command::SetRenderPipeline(pipeline),
        Command::Draw(Draw::Indirect {
            arguments: 0x6000_0000,
            stride: 32,
            count: DrawCount::At {
                address: 0x7000_0000,
                most: 9,
            },
            has_indices: false,
        }),
        Command::EndRendering,
    ];
    let walked = bench.walk(&bench.list(queue_kind::DRAWING, &commands));
    let draw = walked
        .others
        .iter()
        .find(|packet| packet.operation == 0x2C)
        .unwrap();
    assert_eq!(draw.words[3], 1 << 30);
    assert_eq!(draw.words[4..], [9, 0x7000_0000, 0, 32, 2]);
}

#[test]
fn tables_are_only_taken_from_their_own_memory() {
    let bench = bench(GENERATIONS[1].0);
    let set = |address| Command::SetTable {
        point: BindPoint::Compute,
        table: 0,
        address,
    };
    let own = bench.driver.allocate(4096, MemoryPlace::Tables).unwrap();
    let list = |address| bench.driver.encode(queue_kind::COMPUTE, &[set(address)]);
    assert!(list(own.address).is_ok());
    let other = bench.driver.allocate(4096, MemoryPlace::Upload).unwrap();
    assert!(list(other.address).is_err());
}

#[test]
fn a_query_s_slot_is_marked_when_it_is_complete() {
    for (version, _) in GENERATIONS {
        let bench = bench(version);
        let kind = QueryKind::Samples { is_exact: true };
        let slot = 0x4000_0000;
        let commands = [
            Command::ResetQueries {
                slots: Range {
                    address: slot,
                    bytes: queries::SLOT_BYTES.into(),
                },
            },
            Command::BeginQuery { kind, slot },
            Command::EndQuery { kind, slot },
            Command::ReadQuery {
                kind,
                slot,
                to: 0x4100_0000,
                waits: true,
            },
        ];
        let walked = bench.walk(&bench.list(queue_kind::DRAWING, &commands));
        assert_eq!(count(&walked, 0x3C), 1 + 3);
        assert_eq!(count(&walked, 0x15), 1);
    }
}

#[test]
fn memory_for_lists_is_used_again() {
    let bench = bench(GENERATIONS[0].0);
    let fill = Command::FillMemory {
        to: 0x1000,
        bytes: 8 << 20,
        word: 5,
    };
    let address = |native: &Native| native.downcast_ref::<List>().unwrap().calls[0].address;
    let first = bench.list(queue_kind::COMPUTE, core::slice::from_ref(&fill));
    let place = address(&first);
    drop(first);
    let second = bench.list(queue_kind::COMPUTE, &[fill]);
    assert_eq!(address(&second), place);
    assert_eq!(count(&bench.walk(&second), 0x50), 4);
}

#[test]
fn colours_beyond_the_sides_are_kept_once() {
    let bench = bench(GENERATIONS[3].0);
    let numbers = [[1; 4], [2; 4], [1; 4]].map(|colour| bench.driver.border(colour));
    assert_eq!(numbers, [0, 1, 0]);
    let start = bench.driver.borders.memory.address;
    assert_eq!(bench.kernel.word(start + 16), 2);
}
