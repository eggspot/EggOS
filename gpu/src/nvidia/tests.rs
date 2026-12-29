//! The driver above a kernel that only hands out memory and remembers what is mapped where. The
//! tests go through the lists that come out as a channel would.

use super::*;
use crate::command::{
    Barrier, BindPoint, Caches, Draw, DrawCount, IndexKind, LoadTarget, Predicate, QueryKind,
    Range, Rectangle, Rendering, Stages, Target,
};
use crate::driver::{ComputePipeline, RenderPipeline};
use crate::fake_kernel::FakeKernel;
use crate::image::{Aspect, Dimension, Image, ImageUse};
use crate::moves::{MoveShader, Unit};
use eggos_gpu_abi::Info;
use words::{Engine, channel, compute, copy, draw};

const CHIPS: [(u32, Generation); 3] = [
    (0x164, Generation::Turing),
    (0x172, Generation::Ampere),
    (0x192, Generation::Ada),
];

fn info(chip: u32) -> Info {
    let mut info = Info::EMPTY;
    info.driver = driver::NVIDIA;
    info.vendor = 0x10DE;
    info.queues = [1, 1, 1, 0, 0];
    info.address_start = 1 << 21;
    info.address_end = 0xF0_0000_0000;
    info.large_page_bytes = 2 << 20;
    info.local_bytes = 8 << 30;
    info.mapped_bytes = 256 << 20;
    info.set_name("A fake");
    let own = &mut info.facts;
    own[facts::CHIP] = chip;
    own[facts::TEXTURE_CLUSTERS] = 24;
    own[facts::MODULES_PER_CLUSTER] = 2;
    own[facts::WARPS] = 32;
    info
}

struct Bench {
    kernel: Arc<FakeKernel>,
    driver: Arc<NvidiaDriver>,
}

fn bench(chip: u32) -> Bench {
    let kernel = FakeKernel::new(info(chip));
    let driver = NvidiaDriver::open(Arc::clone(&kernel) as Arc<dyn System>, "0").unwrap();
    Bench { kernel, driver }
}

/// A value that a method of an engine gets.
type Sent = (u32, u32, u32);

const DRAWING: u32 = Engine::Drawing as u32;
const COMPUTING: u32 = Engine::Computing as u32;
const COPYING: u32 = Engine::Copying as u32;

impl Bench {
    fn walk_one(&self, call: &Commands) -> Vec<Sent> {
        let mut sent = Vec::new();
        let mut at = call.address;
        let end = at + u64::from(call.bytes);
        while at < end {
            let header = self.kernel.word(at);
            at += 4;
            let (kind, count) = (header >> 29, header >> 16 & 0x1FFF);
            let (engine, method) = (header >> 13 & 7, (header & 0xFFF) << 2);
            if kind == 4 {
                sent.push((engine, method, count));
                continue;
            }
            assert!(matches!(kind, 1 | 5), "no header at {:#x}", at - 4);
            for place in 0..count {
                let further = if kind == 1 { place } else { place.min(1) };
                sent.push((engine, method + further * 4, self.kernel.word(at)));
                at += 4;
            }
        }
        assert_eq!(at, end);
        sent
    }

    /// What a list sends after what every list starts with.
    fn walk(&self, commands: &[Command]) -> Vec<Sent> {
        let native = self.driver.encode(queue_kind::DRAWING, commands).unwrap();
        let list = native.downcast_ref::<List>().unwrap();
        assert_eq!(list.calls[0], self.driver.start_call);
        list.calls[1..]
            .iter()
            .flat_map(|call| self.walk_one(call))
            .collect()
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

    fn mover(&self) -> Command {
        let key = MoveShader {
            unit: Unit::Word,
            is_fill: false,
        };
        let native = self
            .driver
            .load_compute_pipeline(&key.shader(), &NoCache)
            .unwrap();
        Command::SetComputePipeline(Arc::new(ComputePipeline {
            native,
            workgroup: [64, 1, 1],
        }))
    }

    /// A pipeline that draws to a target like `colour`.
    fn drawer(&self, colour: ImageView) -> Command {
        let rendering = rendering(Some(cleared(colour, [0; 4])), None);
        let clear = crate::clears::clear_of(&rendering).unwrap();
        let own = self.driver.clear_pipeline(&clear.key).unwrap();
        let state = own.state.clone();
        Command::SetRenderPipeline(Arc::new(RenderPipeline {
            native: Some(Box::new(own)),
            state,
            expansion: None,
        }))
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

fn rendering(colour: Option<Target>, depth: Option<Target>) -> Rendering {
    Rendering {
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
    }
}

fn pass(colour: Option<Target>, depth: Option<Target>) -> Command {
    Command::BeginRendering(Box::new(rendering(colour, depth)))
}

fn kept(bench: &Bench) -> (ImageView, Target) {
    let colour = bench.image(Format::Rgba16Float, 1);
    let target = Target {
        load: LoadTarget::Keep,
        ..cleared(colour, [0; 4])
    };
    (colour, target)
}

fn all(sent: &[Sent], engine: u32, method: u32) -> Vec<u32> {
    let own = sent
        .iter()
        .filter(|(own, at, _)| (*own, *at) == (engine, method));
    own.map(|(_, _, value)| *value).collect()
}

fn last(sent: &[Sent], engine: u32, method: u32) -> u32 {
    all(sent, engine, method).pop().unwrap()
}

/// An address of which the upper half goes to a method and the lower to the next.
fn address(sent: &[Sent], engine: u32, method: u32) -> u64 {
    let [high, low] = [method, method + 4].map(|method| last(sent, engine, method));
    u64::from(high) << 32 | u64::from(low)
}

const TRIANGLE: Command = Command::Draw(Draw::Vertices {
    vertices: 3,
    instances: 2,
    first_vertex: 6,
    first_instance: 0,
});

#[test]
fn every_generation_clears_its_targets() {
    for (chip, generation) in CHIPS {
        let bench = bench(chip);
        assert_eq!(bench.driver.generation, generation);
        let colour = bench.image(Format::Rgba8Unorm, 1);
        let depth = bench.image(Format::D24UnormS8Uint, 1);
        let sent = bench.walk(&[
            pass(
                Some(cleared(colour, [ONE; 4])),
                Some(cleared(depth, [0, 7, 0, 0])),
            ),
            Command::EndRendering,
        ]);
        let targets = draw::COLOUR_TARGETS;
        let seen = bench.driver.kinds.seen(colour.image.address, 6).unwrap();
        assert_ne!(seen, colour.image.address);
        assert_eq!(address(&sent, DRAWING, targets), seen);
        let size = [8, 12, 16].map(|at| last(&sent, DRAWING, targets + at));
        assert_eq!(size, [640, 480, 0xD5], "{generation:?}");
        assert_eq!(last(&sent, DRAWING, targets + 64 + 16), 0);
        let seen = bench.driver.kinds.seen(depth.image.address, 3).unwrap();
        assert_eq!(address(&sent, DRAWING, draw::DEPTH_TARGET), seen);
        assert_eq!(last(&sent, DRAWING, draw::DEPTH_TARGET + 8), 0x16);
        assert_eq!(last(&sent, DRAWING, draw::DEPTH_TEST), 1);
        assert_eq!(last(&sent, DRAWING, draw::DEPTH_WRITES), 1);
        assert_eq!(last(&sent, DRAWING, draw::FRONT_REFERENCE), 7);
        assert_eq!(last(&sent, DRAWING, draw::DRAW_VERTICES + 4), 4);
        assert_eq!(all(&sent, DRAWING, draw::CONDITION_OVERRIDE), [1, 0]);
        let shader = address(&sent, DRAWING, draw::SHADERS + 64 + 0x14);
        assert!(shader.is_multiple_of(128));
        let _ = bench.kernel.word(shader);
    }
}

const ONE: u32 = 0x3F80_0000;

#[test]
fn a_dispatch_is_described_in_memory() {
    for (chip, generation) in CHIPS {
        let bench = bench(chip);
        let sent = bench.walk(&[
            bench.mover(),
            Command::PushConstants {
                point: BindPoint::Compute,
                offset: 4,
                bytes: Box::new([9; 4]),
            },
            Command::Dispatch { groups: [3, 2, 1] },
        ]);
        let own = u64::from(last(&sent, COMPUTING, compute::DISPATCH)) << 8;
        let word = |at: u64| bench.kernel.word(own + at * 4);
        assert_eq!([word(12), word(13), word(14)], [3, 2, 1]);
        assert_eq!([word(18) >> 16, word(19)], [64, 1 | 1 << 16]);
        let is_turing = generation == Generation::Turing;
        let version = if is_turing { 0x22 } else { 0x30 };
        assert_eq!(word(18) & 0xFF, version, "{generation:?}");
        let constants = u64::from(word(33) & 0x1_FFFF) << 32 | u64::from(word(32));
        assert_eq!(word(33) >> 19, 0x200 >> 4);
        assert_eq!(bench.kernel.word(constants + 4), 0x0909_0909);
        let code = u64::from(word(49)) << 32 | u64::from(word(48));
        assert!(bench.driver.near.holds(code));
        let start = if is_turing {
            compute::STARTS
        } else {
            compute::STARTS_SINCE_AMPERE
        };
        assert_eq!(all(&sent, COMPUTING, start), [3]);
    }
}

#[test]
fn counts_of_groups_can_come_from_memory() {
    let bench = bench(0x172);
    let memory = bench.driver.allocate(4096, MemoryPlace::Local).unwrap();
    let arguments = memory.address + 16;
    let sent = bench.walk(&[bench.mover(), Command::DispatchIndirect { arguments }]);
    let own = u64::from(last(&sent, COMPUTING, compute::DISPATCH)) << 8;
    assert_eq!(address(&sent, COPYING, copy::PLACES), arguments);
    assert_eq!(address(&sent, COPYING, copy::TO), own + 48);
    let place = |engine: u32, method: u32| {
        sent.iter()
            .rposition(|(own, at, _)| (*own, *at) == (engine, method))
            .unwrap()
    };
    let copied = place(COPYING, copy::LAUNCH);
    let waited = place(COPYING, channel::WAIT_FOR_ALL);
    assert!(copied < waited && waited < place(COMPUTING, compute::DISPATCH));
}

#[test]
fn a_list_says_everything_only_once() {
    let bench = bench(0x164);
    let (colour, target) = kept(&bench);
    let sent = bench.walk(&[
        pass(Some(target), None),
        bench.drawer(colour),
        TRIANGLE,
        TRIANGLE,
        Command::EndRendering,
    ]);
    assert_eq!(all(&sent, DRAWING, draw::DRAW_VERTICES), [6, 6]);
    assert_eq!(all(&sent, DRAWING, draw::DRAW_CONTROL + 4), [2, 2]);
    for once in [
        draw::COLOUR_TARGETS,
        draw::SHADERS + 64 + 0x14,
        draw::SHAPE,
        draw::VIEWPORTS,
        draw::BASES,
        draw::BLENDS,
    ] {
        assert_eq!(all(&sent, DRAWING, once).len(), 1, "{once:#x}");
    }
    let nothing = Command::Draw(Draw::Vertices {
        vertices: 0,
        instances: 1,
        first_vertex: 0,
        first_instance: 0,
    });
    let sent = bench.walk(&[pass(Some(target), None), bench.drawer(colour), nothing]);
    assert!(all(&sent, DRAWING, draw::DRAW_CONTROL).is_empty());
}

#[test]
fn draws_from_memory_are_a_macro_s() {
    let bench = bench(0x192);
    let (colour, target) = kept(&bench);
    let memory = bench.driver.allocate(4096, MemoryPlace::Local).unwrap();
    let commands = [
        pass(Some(target), None),
        bench.drawer(colour),
        Command::SetIndexBuffer {
            range: Range {
                address: memory.address,
                bytes: 600,
            },
            kind: IndexKind::Sixteen,
        },
        Command::Draw(Draw::Indirect {
            arguments: memory.address + 1024,
            stride: 32,
            count: DrawCount::At {
                address: memory.address + 2048,
                most: 100,
            },
            has_indices: true,
        }),
        TRIANGLE,
    ];
    let sent = bench.walk(&commands);
    let called = draw::MACROS + macros::number::DRAW_INDICES * 8;
    assert_eq!(all(&sent, DRAWING, called).len(), 1);
    let values = all(&sent, DRAWING, called + 4);
    assert_eq!(values[0], (memory.address + 1024) as u32);
    assert_eq!(values[2], (memory.address + 2048) as u32);
    assert_eq!(values[3..5], [100, 32]);
    assert_eq!(last(&sent, DRAWING, draw::INDEX_SIZE), 1);
    assert_eq!(last(&sent, DRAWING, draw::INDEX_BYTES + 4), 600);
    assert_eq!(last(&sent, DRAWING, draw::RESTARTS + 4), 0xFFFF);
    assert_eq!(all(&sent, DRAWING, draw::BASES).len(), 1);
    let constants = all(&sent, DRAWING, draw::CONSTANTS + 8);
    let [first, second] = [constants[0], constants[constants.len() - 1]];
    assert_ne!(first, second);
}

#[test]
fn queries_are_differences() {
    let bench = bench(0x172);
    let memory = bench.driver.allocate(4096, MemoryPlace::Local).unwrap();
    let slot = memory.address;
    let samples = QueryKind::Samples { is_exact: true };
    let sent = bench.walk(&[
        Command::BeginQuery {
            kind: samples,
            slot,
        },
        Command::EndQuery {
            kind: samples,
            slot,
        },
        Command::ReadQuery {
            kind: samples,
            slot,
            to: slot + 1024,
            waits: true,
        },
    ]);
    assert_eq!(all(&sent, DRAWING, draw::COUNTS_SAMPLES), [1, 0]);
    let ready = slot as u32 + 352;
    let places = all(&sent, DRAWING, draw::REPORT + 4);
    assert_eq!(places, [slot as u32, slot as u32 + 16, ready]);
    assert_eq!(last(&sent, DRAWING, channel::SEMAPHORE), ready);
    let called = draw::MACROS + macros::number::DIFFERENCE * 8;
    assert_eq!(all(&sent, DRAWING, called).len(), 2);
    let values = all(&sent, DRAWING, called + 4);
    assert_eq!(values[..2], [slot as u32, (slot >> 32) as u32]);
    assert_eq!(values[2], slot as u32 + 16);
    assert_eq!(values[4..6], [slot as u32 + 1024, 0]);

    let stages = QueryKind::Pipeline;
    let sent = bench.walk(&[
        Command::BeginQuery { kind: stages, slot },
        bench.mover(),
        Command::Dispatch { groups: [2, 1, 1] },
        Command::EndQuery { kind: stages, slot },
    ]);
    let added = draw::MACROS + macros::number::ADD_DISPATCHED * 8;
    assert_eq!(all(&sent, DRAWING, added), [128]);
    let written = draw::MACROS + macros::number::WRITE_DISPATCHED * 8;
    assert_eq!(all(&sent, DRAWING, written).len(), 2);
}

#[test]
fn barriers_wait_and_forget() {
    let bench = bench(0x172);
    let memory = bench.driver.allocate(4096, MemoryPlace::Local).unwrap();
    let barrier = Command::Barrier(Barrier {
        from: Stages::COLOUR,
        to: Stages::FRAGMENTS,
        written: Caches::COLOUR,
        read: Caches::SAMPLED,
        images: Vec::new(),
    });
    let sent = bench.walk(&[
        Command::FillMemory {
            to: memory.address,
            bytes: 64,
            word: 5,
        },
        barrier,
        Command::Barrier(Barrier::full()),
    ]);
    assert_eq!(all(&sent, COPYING, copy::VALUE), [5]);
    assert_eq!(all(&sent, COPYING, copy::PITCH_TO + 4), [16]);
    assert_eq!(all(&sent, COPYING, channel::WAIT_FOR_ALL).len(), 1);
    assert_eq!(all(&sent, DRAWING, draw::WAIT_FOR_IDLE).len(), 1);
    assert_eq!(all(&sent, DRAWING, draw::SHADER_CACHES), [0b1_0100]);
    assert_eq!(all(&sent, COMPUTING, channel::MEMORY + 12), [5 << 27]);
}

#[test]
fn predicates_compare_a_number_with_zeros() {
    let bench = bench(0x164);
    let memory = bench.driver.allocate(4096, MemoryPlace::Local).unwrap();
    let own = Predicate {
        address: memory.address,
        runs_at_zero: false,
    };
    let sent = bench.walk(&[
        Command::SetPredicate(Some(own)),
        Command::SetPredicate(None),
    ]);
    assert_eq!(address(&sent, COPYING, copy::PLACES), memory.address);
    let compared = address(&sent, COPYING, copy::TO);
    assert_eq!(address(&sent, DRAWING, draw::CONDITION), compared);
    for (engine, method) in [(DRAWING, draw::CONDITION), (COMPUTING, compute::CONDITION)] {
        assert_eq!(all(&sent, engine, method + 8), [1, 4, 1]);
    }
}

#[test]
fn headers_go_with_the_memory_under_them() {
    let bench = bench(0x172);
    let driver = &bench.driver;
    let view = bench.image(Format::D32FloatS8Uint, 1);
    let mut entry = [0; 4];
    driver.write_image_entry(&view, false, &mut entry);
    let depth = u32::from_le_bytes(entry);
    let stencil = ImageView {
        aspect: Aspect::Stencil,
        ..view
    };
    driver.write_image_entry(&stencil, false, &mut entry);
    let stencil = u32::from_le_bytes(entry);
    assert_eq!((depth, stencil), (1, 2));
    let header = driver.images.window() + 32;
    let seen = driver.kinds.seen(view.image.address, 4).unwrap();
    assert_eq!(bench.kernel.word(header + 4), seen as u32);
    let memory = Memory {
        handle: 0,
        place: MemoryPlace::Local,
        bytes: view.image.layout.bytes,
        address: view.image.address,
        pointer: core::ptr::null_mut(),
    };
    driver.free(&memory);
    let other = bench.image(Format::R8Unorm, 1);
    driver.write_image_entry(&other, false, &mut entry);
    assert!(u32::from_le_bytes(entry) <= 2);
    driver.write_sampler_entry(&Sampler::default(), &mut entry);
    assert_eq!(u32::from_le_bytes(entry), 0);
}

#[test]
fn sparse_images_follow_their_memory() {
    let bench = bench(0x172);
    let driver = &bench.driver;
    let empty = driver.reserve(256 << 10).unwrap();
    let seen = driver.kinds.seen(empty, 6).unwrap();
    let memory = driver.allocate(128 << 10, MemoryPlace::Upload).unwrap();
    memory.write(64 << 10, &7u32.to_le_bytes());
    let part = Some((&memory, 64 << 10));
    driver.bind(empty + (128 << 10), 64 << 10, part).unwrap();
    assert_eq!(bench.kernel.word(empty + (128 << 10)), 7);
    assert_eq!(bench.kernel.word(seen + (128 << 10)), 7);
    let late = driver.kinds.seen(empty, 1).unwrap();
    assert_eq!(bench.kernel.word(late + (128 << 10)), 7);
    driver.release(empty, 256 << 10);
    assert!(driver.kinds.seen(empty, 6).is_err());
}
