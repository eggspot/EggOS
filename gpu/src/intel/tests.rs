//! The driver above a kernel that only hands out memory and remembers what is mapped where. The
//! tests walk the commands of the lists that come out, as the engine would.

use super::*;
use crate::command::{
    Barrier, BindPoint, Caches, Draw, DrawCount, LoadTarget, Predicate, QueryKind, Range,
    Rectangle, Rendering, Stages, Target,
};
use crate::driver::{ComputePipeline, RenderPipeline};
use crate::fake_kernel::FakeKernel;
use crate::image::{Aspect, BorderColour, Dimension, Image, ImageUse};
use crate::moves::Unit;
use eggos_gpu_abi::Info;
use words::code;

/// The version of the graphics engine, the chip, and what we call them.
const CHIPS: [(u32, u32, Generation); 7] = [
    (900, family::BROXTON, Generation::Gfx9Small),
    (900, family::SKYLAKE, Generation::Gfx9),
    (1100, family::ICE_LAKE, Generation::Gfx11),
    (1200, family::TIGER_LAKE, Generation::Gfx12),
    (1255, family::ALCHEMIST, Generation::Gfx12Half),
    (2004, family::LUNAR_LAKE, Generation::Xe2),
    (3000, family::PANTHER_LAKE, Generation::Xe3),
];

fn info(version: u32, chip: u32) -> Info {
    let mut info = Info::EMPTY;
    info.driver = driver::INTEL;
    info.vendor = 0x8086;
    info.queues = [1, 1, 1, 0, 0];
    info.address_start = 1 << 21;
    info.address_end = 1 << 47;
    info.large_page_bytes = 2 << 20;
    info.set_name("A fake");
    let own = &mut info.facts;
    own[facts::GRAPHICS_VERSION] = version;
    own[facts::FAMILY] = chip;
    own[facts::SLICES] = 1;
    own[facts::SUBSLICES] = 3;
    own[facts::SUBSLICE_MASK] = 0b111;
    own[facts::EXECUTION_UNITS] = 8;
    own[facts::THREADS] = 7;
    own[facts::CACHE_BANKS] = 4;
    own[facts::CACHED_KIND] = 2;
    own[facts::SCREEN_KIND] = 5;
    own[facts::VERTEX_THREADS] = 336;
    own[facts::FRAGMENT_THREADS] = 64;
    own[facts::COMPUTE_THREADS] = 56;
    info
}

struct Bench {
    kernel: Arc<FakeKernel>,
    driver: Arc<IntelDriver>,
}

fn bench(version: u32, chip: u32) -> Bench {
    let kernel = FakeKernel::new(info(version, chip));
    let driver = IntelDriver::open(Arc::clone(&kernel) as Arc<dyn System>, "0").unwrap();
    Bench { kernel, driver }
}

/// A command: its number, or that of one for the engine itself below 0x100, the other bits of
/// its first word, and what follows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Walked {
    code: u32,
    flags: u32,
    body: Vec<u32>,
}

mod engine {
    pub(super) const END: u32 = 0x0A;
    pub(super) const PREDICATE: u32 = 0x0C;
    pub(super) const WAIT: u32 = 0x1C;
    pub(super) const STORE_WORD: u32 = 0x20;
    pub(super) const LOAD_REGISTER: u32 = 0x29;
    pub(super) const COPY_WORD: u32 = 0x2E;
}

impl Bench {
    fn list(&self, kind: u32, commands: &[Command]) -> Native {
        self.driver.encode(kind, commands).unwrap()
    }

    fn walk(&self, native: &Native) -> Vec<Walked> {
        const ALONE: [u32; 2] = [code::PIPELINE_SELECT, code::VERTEX_FETCH_COUNTS];
        let list = native.downcast_ref::<List>().unwrap();
        let [call] = &list.calls[..] else {
            panic!("a list is one batch");
        };
        assert!(call.address.is_multiple_of(8));
        let end = call.address + u64::from(call.bytes);
        let mut at = call.address;
        let mut walked = Vec::new();
        loop {
            assert!(at < end, "a list ends with a command that says so");
            let first = self.kernel.word(at);
            let is_drawing = first >> 29 == 3;
            assert!(is_drawing || first >> 29 == 0, "no command at {at:#x}");
            let (code, flags) = match is_drawing {
                true => (first >> 16, first & 0xFF00),
                false => (first >> 23, first & 0x7F_FF00),
            };
            let is_alone = match is_drawing {
                true => ALONE.contains(&code),
                false => code < 0x10,
            };
            let count = if is_alone {
                0
            } else {
                u64::from(first & 0xFF) + 1
            };
            let body = (1..=count)
                .map(|word| self.kernel.word(at + word * 4))
                .collect();
            at += (count + 1) * 4;
            let own = Walked { code, flags, body };
            if own.code == engine::END {
                break;
            }
            walked.push(own);
        }
        assert!(end - at <= 4);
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

    fn mover(&self, unit: Unit) -> Arc<ComputePipeline> {
        let key = MoveShader {
            unit,
            is_fill: false,
        };
        let native = self.driver.move_pipeline(key).unwrap();
        Arc::new(ComputePipeline {
            native: Box::new(native),
            workgroup: [64, 1, 1],
        })
    }

    /// A pipeline that draws to a target like `colour`.
    fn drawer(&self, colour: ImageView) -> Arc<RenderPipeline> {
        let rendering = rendering(Some(cleared(colour, [0; 4])), None);
        let clear = crate::clears::clear_of(&rendering).unwrap();
        let own = self.driver.clear_pipeline(&clear.key).unwrap();
        let state = own.state.clone();
        Arc::new(RenderPipeline {
            native: Some(Box::new(own)),
            state,
            expansion: None,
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

fn all(walked: &[Walked], code: u32) -> Vec<&Walked> {
    walked.iter().filter(|own| own.code == code).collect()
}

fn last(walked: &[Walked], code: u32) -> &Walked {
    all(walked, code).pop().unwrap()
}

#[test]
fn every_generation_clears_its_targets() {
    for (version, chip, generation) in CHIPS {
        let bench = bench(version, chip);
        assert_eq!(bench.driver.generation, generation);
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
        let draw = last(&walked, code::DRAW);
        assert_eq!(draw.body, [0, 4, 0, 1, 0, 0], "{generation:?}");
        let own = &last(&walked, code::DEPTH_BUFFER).body;
        assert_eq!(own[1], depth.image.address as u32, "{generation:?}");
        assert_eq!(own[0] >> 28, 0b0011, "{generation:?}");
        let tests = &last(&walked, code::DEPTH_STENCIL).body;
        assert_eq!(tests[0] & 0b1111, 0b1111, "{generation:?}");
        assert_eq!(tests[2], 7 | 7 << 8, "{generation:?}");
        let bases = &last(&walked, code::BASE_ADDRESSES).body;
        let surfaces = u64::from(bases[3] & !0xFFF) | u64::from(bases[4]) << 32;
        let names = u64::from(last(&walked, code::FRAGMENT_BINDINGS).body[0]);
        let first = u64::from(bench.kernel.word(surfaces + names));
        let state = |word: u64| bench.kernel.word(surfaces + first + word * 4);
        assert_eq!(state(8), colour.image.address as u32, "{generation:?}");
        assert_eq!(state(2), 639 | 479 << 16, "{generation:?}");
        let second = u64::from(bench.kernel.word(surfaces + names + 4));
        assert_eq!(bench.kernel.word(surfaces + second) >> 29, 7);
    }
}

#[test]
fn a_dispatch_points_at_code_and_words_in_the_near_range() {
    for (version, chip, generation) in CHIPS {
        let bench = bench(version, chip);
        let commands = [
            Command::SetComputePipeline(bench.mover(Unit::Word)),
            Command::PushConstants {
                point: BindPoint::Compute,
                offset: 0,
                bytes: Box::new([9; 20]),
            },
            Command::Dispatch { groups: [3, 2, 1] },
        ];
        let can_only_compute = generation >= Generation::Gfx12Half;
        let kind = match can_only_compute {
            true => queue_kind::COMPUTE,
            false => queue_kind::DRAWING,
        };
        let walked = bench.walk(&bench.list(kind, &commands));
        let start = bench.driver.near.start();
        if can_only_compute {
            let own = &last(&walked, code::COMPUTE_DISPATCH).body;
            let is_xe2 = generation >= Generation::Xe2;
            assert_eq!(own.len(), if is_xe2 { 39 } else { 38 });
            assert_eq!(own[6..9], [3, 2, 1]);
            assert_eq!(own[5], 63);
            let descriptor = if is_xe2 { 18 } else { 17 };
            let _ = bench.kernel.word(start + u64::from(own[descriptor]));
            assert_eq!(own[descriptor + 5] & 0x3FF, 4);
            assert_eq!(all(&walked, code::COMPUTE_THREADS).len(), 1);
        } else {
            let own = &last(&walked, code::DISPATCH).body;
            assert_eq!([own[6], own[9], own[11]], [3, 2, 1], "{generation:?}");
            assert_eq!(own[3] & 0x3F, 3);
            let place = last(&walked, code::LOAD_DESCRIPTOR).body[2];
            let descriptor = start + u64::from(place);
            let _ = bench
                .kernel
                .word(start + u64::from(bench.kernel.word(descriptor)));
            let shared = bench.kernel.word(descriptor + 28);
            let constants = &last(&walked, code::LOAD_CONSTANTS).body;
            let threads = start + u64::from(constants[2] + shared * 32);
            let numbers = [0, 1, 2, 3].map(|own| bench.kernel.word(threads + own * 32));
            assert_eq!(numbers, [0, 1, 2, 3], "{generation:?}");
            let selects = all(&walked, code::PIPELINE_SELECT).len();
            assert_eq!(selects, 2);
        }
    }
}

#[test]
fn a_list_says_everything_only_once() {
    let bench = bench(1200, family::TIGER_LAKE);
    let colour = bench.image(Format::Rgba16Float, 1);
    let kept = Target {
        load: LoadTarget::Keep,
        ..cleared(colour, [0; 4])
    };
    let draw = Command::Draw(Draw::Vertices {
        vertices: 3,
        instances: 1,
        first_vertex: 0,
        first_instance: 0,
    });
    let commands = [
        pass(Some(kept), None),
        Command::SetRenderPipeline(bench.drawer(colour)),
        draw.clone(),
        draw,
        Command::EndRendering,
    ];
    let walked = bench.walk(&bench.list(queue_kind::DRAWING, &commands));
    assert_eq!(all(&walked, code::DRAW).len(), 2);
    for once in [
        code::BASE_ADDRESSES,
        code::VERTEX_SHADER,
        code::SETUP,
        code::VIEWPORTS,
        code::VERTEX_CONSTANTS,
    ] {
        assert_eq!(all(&walked, once).len(), 1, "{once:#x}");
    }
}

#[test]
fn counted_draws_ask_the_predicate_each_time() {
    let bench = bench(1100, family::ICE_LAKE);
    let colour = bench.image(Format::Rgba16Float, 4);
    let kept = Target {
        load: LoadTarget::Keep,
        ..cleared(colour, [0; 4])
    };
    let commands = [
        pass(Some(kept), None),
        Command::SetRenderPipeline(bench.drawer(colour)),
        Command::Draw(Draw::Indirect {
            arguments: 0x6000_0000,
            stride: 32,
            count: DrawCount::At {
                address: 0x7000_0000,
                most: 3,
            },
            has_indices: false,
        }),
        Command::EndRendering,
    ];
    let walked = bench.walk(&bench.list(queue_kind::DRAWING, &commands));
    assert_eq!(all(&walked, engine::PREDICATE).len(), 3);
    let draws = all(&walked, code::DRAW);
    assert_eq!(draws.len(), 3);
    assert!(draws.iter().all(|draw| draw.flags == 1 << 8 | 1 << 10));
    let from: Vec<u32> = all(&walked, engine::LOAD_REGISTER)
        .iter()
        .filter(|own| own.body[0] == 0x434)
        .map(|own| own.body[1])
        .collect();
    assert_eq!(from, [0x6000_0000, 0x6000_0020, 0x6000_0040]);
}

#[test]
fn a_predicate_is_only_asked_while_it_is_set() {
    let bench = bench(2004, family::LUNAR_LAKE);
    let predicate = Predicate {
        address: 0x5000_0000,
        runs_at_zero: false,
    };
    let commands = [
        Command::SetComputePipeline(bench.mover(Unit::Byte)),
        Command::SetPredicate(Some(predicate)),
        Command::Dispatch { groups: [1; 3] },
        Command::SetPredicate(None),
        Command::Dispatch { groups: [1; 3] },
        Command::Dispatch { groups: [1, 0, 1] },
    ];
    let walked = bench.walk(&bench.list(queue_kind::COMPUTE, &commands));
    let flags: Vec<u32> = all(&walked, code::COMPUTE_DISPATCH)
        .iter()
        .map(|own| own.flags)
        .collect();
    assert_eq!(flags, [1 << 8, 0]);
}

#[test]
fn groups_from_memory_reach_the_engine() {
    let bench = bench(1255, family::ALCHEMIST);
    let commands = [
        Command::SetComputePipeline(bench.mover(Unit::Word)),
        Command::DispatchIndirect {
            arguments: 0x6000_0000,
        },
    ];
    let walked = bench.walk(&bench.list(queue_kind::COMPUTE, &commands));
    let loads: Vec<&[u32]> = all(&walked, engine::LOAD_REGISTER)
        .iter()
        .map(|own| &own.body[..2])
        .collect();
    assert_eq!(
        loads,
        [
            [0x500, 0x6000_0000],
            [0x504, 0x6000_0004],
            [0x508, 0x6000_0008]
        ]
    );
    assert_eq!(last(&walked, code::COMPUTE_DISPATCH).flags, 1 << 10);
    assert!(all(&walked, engine::COPY_WORD).is_empty());
}

#[test]
fn barriers_write_back_before_they_throw_away() {
    let bench = bench(1200, family::TIGER_LAKE);
    let barrier = Command::Barrier(Barrier {
        from: Stages::COLOUR,
        to: Stages::FRAGMENTS,
        written: Caches::COLOUR,
        read: Caches::SAMPLED,
        images: Vec::new(),
    });
    let without = bench.walk(&bench.list(queue_kind::DRAWING, &[]));
    let with = bench.walk(&bench.list(queue_kind::DRAWING, &[barrier]));
    let count = all(&without, code::FLUSH).len();
    let own = &all(&with, code::FLUSH)[count..];
    let [out, stale] = own else {
        panic!("two flushes, not {}", own.len());
    };
    assert_ne!(out.body[0] & 1 << 12, 0);
    assert_ne!(out.body[0] & 1 << 20, 0);
    assert_ne!(stale.body[0] & 1 << 10, 0);
    assert_eq!(stale.body[0] & 1 << 12, 0);
}

#[test]
fn a_query_s_slot_is_marked_when_it_is_complete() {
    for (version, chip, generation) in CHIPS {
        let bench = bench(version, chip);
        let kind = QueryKind::Samples { is_exact: false };
        let slot = 0x4000_0000;
        let commands = [
            Command::ResetQueries {
                slots: Range {
                    address: slot,
                    bytes: u64::from(queries::SLOT_BYTES) * 2,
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
        let ready = slot as u32 + 184;
        let resets: Vec<u32> = all(&walked, engine::STORE_WORD)
            .iter()
            .map(|own| own.body[0])
            .collect();
        assert_eq!(resets, [ready, ready + queries::SLOT_BYTES]);
        let wait = last(&walked, engine::WAIT);
        assert_eq!(wait.body[..2], [1, ready], "{generation:?}");
        let marks = all(&walked, code::FLUSH);
        let mark = marks.iter().find(|own| own.body[1] == ready).unwrap();
        assert_eq!(mark.body[0] >> 14 & 3, 1);
        assert_eq!(mark.body[3], 1);
    }
}

#[test]
fn states_are_kept_once_and_go_with_their_memory() {
    for (version, chip, generation) in CHIPS {
        let bench = bench(version, chip);
        let memory = bench.driver.allocate(1 << 20, MemoryPlace::Local).unwrap();
        let view = BufferView {
            address: memory.address,
            format: Format::Rgba8Unorm,
            texels: 100,
        };
        let name = |view: &BufferView| {
            let mut entry = [0; 4];
            bench.driver.write_texels_entry(view, false, &mut entry);
            u32::from_le_bytes(entry)
        };
        let unit = if generation >= Generation::Gfx12Half {
            64
        } else {
            64 << 6
        };
        let other = BufferView {
            texels: 200,
            ..view
        };
        assert_eq!(
            [view, view, other].map(|own| name(&own)),
            [unit, unit, 2 * unit]
        );
        let state = bench.driver.states.window() + 64;
        assert_eq!(bench.kernel.word(state + 32), memory.address as u32);
        bench.driver.free(&memory);
        let elsewhere = BufferView {
            address: 0x1234_5000,
            ..view
        };
        let again = name(&elsewhere);
        assert!(again == unit || again == 2 * unit);
        assert_eq!(name(&BufferView { texels: 0, ..view }), 0);
    }
}

#[test]
fn samplers_and_their_colours_are_near_the_start() {
    let bench = bench(900, family::SKYLAKE);
    let name = |border: BorderColour| {
        let mut entry = [0; 4];
        let sampler = Sampler {
            border,
            ..Sampler::default()
        };
        bench.driver.write_sampler_entry(&sampler, &mut entry);
        u32::from_le_bytes(entry)
    };
    let own = [
        BorderColour::Own([1; 4]),
        BorderColour::White,
        BorderColour::Own([1; 4]),
    ];
    let [first, second, third] = own.map(name);
    assert_eq!((first, second), (third, first + 32));
    let start = bench.driver.near.start();
    let colour = bench.kernel.word(start + u64::from(second) + 8);
    assert!(colour < 16 << 20);
    assert_eq!(
        bench.kernel.word(start + u64::from(colour)),
        1.0f32.to_bits()
    );
}

#[test]
fn tables_are_only_taken_from_their_own_memory() {
    let bench = bench(1255, family::ALCHEMIST);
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
fn many_passes_get_new_room_for_their_targets() {
    let bench = bench(900, family::SKYLAKE);
    let colour = bench.image(Format::Rgba8Unorm, 1);
    let kept = Target {
        load: LoadTarget::Keep,
        ..cleared(colour, [0; 4])
    };
    let commands: Vec<Command> = (0..150)
        .flat_map(|_| [pass(Some(kept), None), Command::EndRendering])
        .collect();
    let walked = bench.walk(&bench.list(queue_kind::DRAWING, &commands));
    assert_eq!(all(&walked, code::BASE_ADDRESSES).len(), 2);
    let names = all(&walked, code::FRAGMENT_BINDINGS);
    assert_eq!(names.len(), 150);
    assert!(names.iter().all(|own| own.body[0] < 64 << 10));
}

#[test]
fn what_formats_can_do_follows_the_generation() {
    let early = bench(900, family::SKYLAKE);
    let late = bench(2004, family::LUNAR_LAKE);
    let of = |bench: &Bench, format| bench.driver.format_use(format, Tiling::Best);
    assert!(of(&early, Format::Astc4x4Unorm).has(FormatUse::SAMPLED));
    assert_eq!(of(&late, Format::Astc4x4Unorm), FormatUse::NONE);
    assert!(!of(&early, Format::Bgra8Unorm).has(FormatUse::STORAGE));
    assert!(of(&late, Format::Bgra8Unorm).has(FormatUse::STORAGE));
    assert!(of(&late, Format::D24UnormS8Uint).has(FormatUse::DEPTH));
    let stencil = ImageView {
        aspect: Aspect::Stencil,
        ..early.image(Format::S8Uint, 1)
    };
    let mut entry = [0; 4];
    early.driver.write_image_entry(&stencil, false, &mut entry);
    assert_ne!(entry, [0; 4]);
}
