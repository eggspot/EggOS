use super::SoftwareDriver;
use crate::cache::{ShaderCache, key_of};
use crate::command::{
    BindPoint, Blit, Command, Draw, DrawCount, ImagePart, IndexKind, LoadTarget, QueryKind, Range,
    Rectangle, Rendering, Resolve, Target, TexelRows, Viewport,
};
use crate::device::{Device, Robustness};
use crate::driver::{CodeCache as _, Driver as _, Memory, MemoryPlace, Moment, RenderPipeline};
use crate::format::Format;
use crate::image::{
    Aspect, Compare, Dimension, Filter, Float, Image, ImageDescription, ImageUse, ImageView,
    Sampler, Tiling,
};
use crate::pipeline::{
    BlendOperation, BlendPart, ColourTarget, Cull, DepthStencil, Dynamic, Factor, Multisampling,
    Raster, RenderPipelineDescription, Shaders,
};
use crate::recorder::{CaptureBuffer, Recorder};
use crate::testing::TestSystem;
use eggos_shader_compiler::attributes::{
    Attribute, AttributeFormat, AttributeKind, AttributeLayout,
};
use eggos_shader_compiler::builder::Builder;
use eggos_shader_compiler::geometry::Assembly;
use eggos_shader_compiler::ir::{
    Access, Alu, BindingClass, Capture, Few, ImageShape, InputPlace, Kind, Level, Number, Resource,
    Sample, SampleKind, Shader, Slot, Space, Stage, SystemValue, Topology, Value, Varying, Width,
    slot,
};
use std::sync::Arc;

const SIDE: u32 = 100;

fn device() -> Arc<Device> {
    let system = TestSystem::new();
    Arc::new(Device::new(SoftwareDriver::new(system.clone()), system))
}

/// One whose copies go through shaders.
fn copying_device() -> Arc<Device> {
    let system = TestSystem::new();
    let driver = SoftwareDriver::with_shader_copies(system.clone());
    Arc::new(Device::new(driver, system))
}

/// Runs what `record` writes and waits until it is done.
fn run(device: &Arc<Device>, record: impl FnOnce(&mut Recorder)) {
    let mut recorder = device.record();
    record(&mut recorder);
    let list = recorder.finish(0).unwrap();
    let driver = device.driver();
    let queue = driver.create_queue(0, 1).unwrap();
    let timeline = driver.create_timeline(0).unwrap();
    let done = Moment { timeline, value: 1 };
    device.submit(queue, &[&list], &[], &[done]).unwrap();
    driver.wait(&[done], true, u64::MAX).unwrap();
    driver.close_queue(queue);
}

fn description(format: Format, size: [u32; 3]) -> ImageDescription {
    ImageDescription {
        dimension: if size[2] > 1 {
            Dimension::Three
        } else {
            Dimension::Two
        },
        format,
        size,
        levels: 1,
        layers: 1,
        samples: 1,
        uses: ImageUse::SAMPLED | ImageUse::COLOUR_TARGET,
        tiling: Tiling::Best,
    }
}

fn target(device: &Device, format: Format) -> Image {
    let own = description(format, [SIDE, SIDE, 1]);
    device.image(&own).unwrap().0
}

/// The bytes of the texel at a place.
fn texel(image: &Image, x: u32, y: u32) -> Vec<u8> {
    let bytes = image.description.format.bytes();
    let samples = image.description.samples;
    let at = image.layout.block_offset(0, 0, [x, y, 0], bytes * samples);
    let mut own = vec![0; bytes as usize];
    super::texture::read_bytes(image.address + at, &mut own);
    own
}

fn write(builder: &mut Builder, slot: Slot, values: &[Value]) {
    builder.effect(Kind::WriteOutput {
        slot,
        component: 0,
        index: None,
        vertex: None,
        values: Few::new(values),
    });
}

fn read(builder: &mut Builder, slot: Slot, count: usize, vertex: Option<Value>) -> Vec<Value> {
    let read = Kind::ReadInput {
        slot,
        component: 0,
        index: None,
        vertex,
        place: InputPlace::Declared,
    };
    builder.several(read, Width::W32, count)
}

/// Takes a place and a colour from the first two attributes.
fn vertex_shader() -> Shader {
    let mut shader = Shader::new(Stage::Vertex);
    shader.inputs = vec![Varying::float(0, 0xF), Varying::float(1, 0xF)];
    shader.outputs = vec![Varying::float(slot::POSITION, 0xF), Varying::float(1, 0xF)];
    let mut builder = Builder::new(shader);
    let place = read(&mut builder, 0, 4, None);
    let colour = read(&mut builder, 1, 4, None);
    write(&mut builder, slot::POSITION, &place);
    write(&mut builder, 1, &colour);
    builder.finish()
}

fn fragment_shader() -> Shader {
    let mut shader = Shader::new(Stage::Fragment);
    shader.inputs = vec![Varying::float(1, 0xF)];
    shader.outputs = vec![Varying::float(0, 0xF)];
    let mut builder = Builder::new(shader);
    let colour = read(&mut builder, 1, 4, None);
    write(&mut builder, 0, &colour);
    builder.finish()
}

fn attributes() -> Vec<Attribute> {
    [0, 1]
        .map(|slot: u16| Attribute {
            slot,
            format: AttributeFormat {
                kind: AttributeKind::Float,
                layout: AttributeLayout::ThirtyTwo,
                components: 4,
                is_reversed: false,
            },
            buffer: 0,
            offset: u32::from(slot) * 16,
            stride: 32,
            instances: None,
        })
        .to_vec()
}

fn plain<'a>(vertex: &'a Shader, fragment: &'a Shader) -> RenderPipelineDescription<'a> {
    RenderPipelineDescription {
        shaders: Shaders {
            vertex: Some(vertex),
            fragment: Some(fragment),
            ..Shaders::default()
        },
        attributes: attributes(),
        assembly: Assembly::Triangles,
        has_restart: false,
        raster: Raster::default(),
        depth_stencil: DepthStencil::default(),
        depth_format: None,
        multisampling: Multisampling::default(),
        targets: vec![Some(ColourTarget {
            format: Format::Rgba8Unorm,
            blend: None,
            written: 0xF,
        })],
        logic: None,
        blend_constant: Default::default(),
        views: 0,
        dynamic: Dynamic::NONE,
    }
}

fn pipeline(device: &Device, own: &RenderPipelineDescription<'_>) -> Arc<RenderPipeline> {
    Arc::new(device.render_pipeline(own, Robustness::default()).unwrap())
}

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];

/// Vertices with a place each and one colour, in memory.
fn vertices(device: &Device, places: &[[f32; 4]], colour: [f32; 4]) -> (Memory, Range) {
    let bytes = places.len() as u64 * 32;
    let memory = device.allocate(bytes, MemoryPlace::Upload).unwrap();
    for (number, place) in places.iter().enumerate() {
        for (word, own) in place.iter().chain(&colour).enumerate() {
            let at = number as u64 * 32 + word as u64 * 4;
            memory.write(at, &own.to_le_bytes());
        }
    }
    let range = Range {
        address: memory.address,
        bytes,
    };
    (memory, range)
}

fn kept(view: ImageView, load: LoadTarget) -> Target {
    Target {
        view,
        load,
        is_kept: true,
        resolve: None,
    }
}

fn rendering(colour: Target, depth: Option<Target>) -> Rendering {
    Rendering {
        area: Rectangle {
            x: 0,
            y: 0,
            width: SIDE,
            height: SIDE,
        },
        layers: 1,
        view_mask: 0,
        colours: vec![Some(colour)],
        depth,
        stencil: None,
        shading_rate: None,
    }
}

const BLACK: LoadTarget = LoadTarget::Clear([0, 0, 0, 0x3F80_0000]);

fn begin(recorder: &mut Recorder, rendering: Rendering) {
    recorder.push(Command::BeginRendering(Box::new(rendering)));
    recorder.push(Command::SetViewports {
        first: 0,
        viewports: vec![Viewport {
            x: 0.0,
            y: 0.0,
            width: SIDE as f32,
            height: SIDE as f32,
            near: 0.0,
            far: 1.0,
        }],
    });
}

fn draw(recorder: &mut Recorder, pipeline: &Arc<RenderPipeline>, range: Range, count: u32) {
    recorder.push(Command::SetRenderPipeline(Arc::clone(pipeline)));
    recorder.push(Command::SetVertexBuffer {
        slot: 0,
        range,
        stride: None,
    });
    recorder.push(Command::Draw(Draw::Vertices {
        vertices: count,
        instances: 1,
        first_vertex: 0,
        first_instance: 0,
    }));
}

/// The left upper half of the screen.
fn corner(depth: f32) -> [[f32; 4]; 3] {
    [
        [-1.0, -1.0, depth, 1.0],
        [1.0, -1.0, depth, 1.0],
        [-1.0, 1.0, depth, 1.0],
    ]
}

const RED_BYTES: [u8; 4] = [255, 0, 0, 255];
const GREEN_BYTES: [u8; 4] = [0, 255, 0, 255];
const BLACK_BYTES: [u8; 4] = [0, 0, 0, 255];

#[test]
fn a_triangle_covers_its_half() {
    let device = device();
    let image = target(&device, Format::Rgba8Unorm);
    let [vertex, fragment] = [vertex_shader(), fragment_shader()];
    let own = pipeline(&device, &plain(&vertex, &fragment));
    let (_memory, range) = vertices(&device, &corner(0.5), RED);
    run(&device, |recorder| {
        begin(
            recorder,
            rendering(kept(ImageView::whole(image), BLACK), None),
        );
        draw(recorder, &own, range, 3);
        recorder.push(Command::EndRendering);
    });
    assert_eq!(texel(&image, 10, 10), RED_BYTES);
    assert_eq!(texel(&image, 90, 90), BLACK_BYTES);
    let red = (0..SIDE)
        .flat_map(|y| (0..SIDE).map(move |x| (x, y)))
        .filter(|&(x, y)| texel(&image, x, y) == RED_BYTES)
        .count() as u32;
    let half = SIDE * SIDE / 2;
    assert!((half - SIDE / 2..=half + SIDE / 2).contains(&red), "{red}");
}

#[test]
fn two_halves_meet_without_a_gap_or_an_overlap() {
    let device = device();
    let image = target(&device, Format::Rgba32Float);
    let [vertex, fragment] = [vertex_shader(), fragment_shader()];
    let one = BlendPart {
        source: Factor::One,
        target: Factor::One,
        operation: BlendOperation::Add,
    };
    let own = pipeline(
        &device,
        &RenderPipelineDescription {
            assembly: Assembly::TriangleStrip,
            targets: vec![Some(ColourTarget {
                format: Format::Rgba32Float,
                blend: Some([one; 2]),
                written: 0xF,
            })],
            ..plain(&vertex, &fragment)
        },
    );
    let places = [
        [-1.0, -1.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0],
        [-0.93, 0.71, 0.0, 1.0],
        [2.0, 2.0, 0.0, 2.0],
    ];
    let (_memory, range) = vertices(&device, &places, RED);
    run(&device, |recorder| {
        let clear = LoadTarget::Clear([0; 4]);
        begin(
            recorder,
            rendering(kept(ImageView::whole(image), clear), None),
        );
        draw(recorder, &own, range, 4);
        recorder.push(Command::EndRendering);
    });
    for y in 0..SIDE {
        for x in 0..SIDE {
            let own = texel(&image, x, y);
            let red = f32::from_le_bytes(own[..4].try_into().unwrap());
            assert!(red == 0.0 || red == 1.0, "{red} at {x}, {y}");
        }
    }
}

#[test]
fn the_nearer_triangle_stays_and_samples_are_counted() {
    let device = device();
    let image = target(&device, Format::Rgba8Unorm);
    let depth = target(&device, Format::D32Float);
    let [vertex, fragment] = [vertex_shader(), fragment_shader()];
    let own = pipeline(
        &device,
        &RenderPipelineDescription {
            depth_stencil: DepthStencil {
                depth_compare: Some(Compare::Less),
                writes_depth: true,
                ..DepthStencil::default()
            },
            depth_format: Some(Format::D32Float),
            ..plain(&vertex, &fragment)
        },
    );
    let (_near, near) = vertices(&device, &corner(0.25), GREEN);
    let (_far, far) = vertices(&device, &corner(0.75), RED);
    let results = device.allocate(4096, MemoryPlace::Readback).unwrap();
    let kind = QueryKind::Samples { is_exact: true };
    let slot = results.address + 1024;
    run(&device, |recorder| {
        let far_away = LoadTarget::Clear([0x3F80_0000, 0, 0, 0]);
        let depth = kept(ImageView::whole(depth), far_away);
        begin(
            recorder,
            rendering(kept(ImageView::whole(image), BLACK), Some(depth)),
        );
        draw(recorder, &own, near, 3);
        recorder.push(Command::BeginQuery { kind, slot });
        draw(recorder, &own, far, 3);
        recorder.push(Command::EndQuery { kind, slot });
        recorder.push(Command::EndRendering);
        recorder.push(Command::ReadQuery {
            kind,
            slot,
            to: results.address,
            waits: true,
        });
    });
    assert_eq!(texel(&image, 10, 10), GREEN_BYTES);
    let mut own = [0; 16];
    results.read(0, &mut own);
    assert_eq!(own[..8], [0; 8]);
    assert_eq!(own[8], 1);
}

#[test]
fn the_back_is_left_out_and_indices_are_followed() {
    let device = device();
    let image = target(&device, Format::Rgba8Unorm);
    let [vertex, fragment] = [vertex_shader(), fragment_shader()];
    let own = pipeline(
        &device,
        &RenderPipelineDescription {
            raster: Raster {
                cull: Cull::Back,
                front_is_clockwise: true,
                ..Raster::default()
            },
            ..plain(&vertex, &fragment)
        },
    );
    let (memory, range) = vertices(&device, &corner(0.0), RED);
    let indices = device.allocate(64, MemoryPlace::Upload).unwrap();
    for (indices_now, expected) in [([0u16, 1, 2], RED_BYTES), ([0, 2, 1], BLACK_BYTES)] {
        let bytes: Vec<u8> = indices_now
            .iter()
            .flat_map(|own| own.to_le_bytes())
            .collect();
        indices.write(0, &bytes);
        run(&device, |recorder| {
            begin(
                recorder,
                rendering(kept(ImageView::whole(image), BLACK), None),
            );
            recorder.push(Command::SetRenderPipeline(Arc::clone(&own)));
            recorder.push(Command::SetVertexBuffer {
                slot: 0,
                range,
                stride: None,
            });
            recorder.push(Command::SetIndexBuffer {
                range: Range {
                    address: indices.address,
                    bytes: 6,
                },
                kind: IndexKind::Sixteen,
            });
            recorder.push(Command::Draw(Draw::Indices {
                indices: 3,
                instances: 1,
                first_index: 0,
                base_vertex: 0,
                first_instance: 0,
            }));
            recorder.push(Command::EndRendering);
        });
        assert_eq!(texel(&image, 10, 10), expected);
    }
    device.free(&memory);
}

/// Divides a patch of four corners into a square of so many pieces along each side.
fn evaluation_shader() -> Shader {
    let mut shader = Shader::new(Stage::TessellationEvaluation);
    shader.execution.input = Topology::Quads;
    shader.inputs = vec![Varying::float(1, 0xF)];
    shader.outputs = vec![Varying::float(slot::POSITION, 0xF), Varying::float(1, 0xF)];
    let mut builder = Builder::new(shader);
    let first = builder.integer(0);
    let colour = read(&mut builder, 1, 4, Some(first));
    let [u, v] = [0, 1].map(|axis| builder.system(SystemValue::TessCoordinate(axis)));
    let [zero, one, two] = [0.0, 1.0, 2.0].map(|number| builder.float(number, Width::W32));
    let along = |builder: &mut Builder, part: Value| {
        let twice = builder.fmul(part, two);
        builder.fsub(twice, one)
    };
    let x = along(&mut builder, u);
    let y = along(&mut builder, v);
    write(&mut builder, slot::POSITION, &[x, y, zero, one]);
    write(&mut builder, 1, &colour);
    builder.finish()
}

#[test]
fn a_divided_patch_covers_the_screen_in_several_views() {
    let device = device();
    let own = ImageDescription {
        layers: 2,
        ..description(Format::Rgba8Unorm, [SIDE, SIDE, 1])
    };
    let (image, _memory) = device.image(&own).unwrap();
    let [vertex, fragment] = [vertex_shader(), fragment_shader()];
    let evaluation = evaluation_shader();
    let mut whole = plain(&vertex, &fragment);
    whole.shaders.evaluation = Some(&evaluation);
    whole.assembly = Assembly::Patches(4);
    let own = pipeline(&device, &whole);
    assert!(own.expansion.is_some());
    let (_corners, range) = vertices(&device, &[[0.0; 4]; 4], GREEN);
    run(&device, |recorder| {
        let mut both = rendering(kept(ImageView::whole(image), BLACK), None);
        both.view_mask = 0b11;
        begin(recorder, both);
        recorder.set_levels([3.0, 4.0, 5.0, 2.0, 3.0, 4.0]);
        draw(recorder, &own, range, 4);
        recorder.push(Command::EndRendering);
    });
    for layer in 0..2u64 {
        let mut layered = image;
        layered.address += layer * image.layout.layer_bytes;
        for place in [0, 33, 50, 99] {
            assert_eq!(
                texel(&layered, place, 99 - place),
                GREEN_BYTES,
                "layer {layer}"
            );
        }
    }
}

#[test]
fn captured_vertices_arrive_in_their_order() {
    let device = device();
    let [mut vertex, fragment] = [vertex_shader(), fragment_shader()];
    vertex.captures.push(Capture {
        slot: 1,
        component: 0,
        components: 4,
        buffer: 0,
        offset: 0,
        stream: 0,
    });
    vertex.capture_strides[0] = 16;
    let own = pipeline(&device, &plain(&vertex, &fragment));
    let image = target(&device, Format::Rgba8Unorm);
    let (_memory, range) = vertices(&device, &corner(0.0), GREEN);
    let captured = device.allocate(256, MemoryPlace::Readback).unwrap();
    let counter = captured.address + 128;
    run(&device, |recorder| {
        begin(
            recorder,
            rendering(kept(ImageView::whole(image), BLACK), None),
        );
        let buffer = CaptureBuffer {
            range: Range {
                address: captured.address,
                bytes: 128,
            },
            counter,
            goes_on: false,
        };
        let none = CaptureBuffer::default();
        recorder.set_captures([buffer, none, none, none]);
        draw(recorder, &own, range, 3);
        draw(recorder, &own, range, 3);
        recorder.push(Command::EndRendering);
    });
    let mut own = [0; 4];
    captured.read(128, &mut own);
    assert_eq!(u32::from_le_bytes(own), 96);
    let mut green = [0; 4];
    captured.read(5 * 16 + 4, &mut green);
    assert_eq!(f32::from_le_bytes(green), 1.0);
    assert_eq!(texel(&image, 10, 10), GREEN_BYTES);
}

#[test]
fn samples_become_one_texel() {
    let device = device();
    let image = target(&device, Format::Rgba8Unorm);
    let own = ImageDescription {
        samples: 4,
        ..description(Format::Rgba8Unorm, [SIDE, SIDE, 1])
    };
    let (sampled, _memory) = device.image(&own).unwrap();
    let [vertex, fragment] = [vertex_shader(), fragment_shader()];
    let mut whole = plain(&vertex, &fragment);
    whole.multisampling.samples = 4;
    let own = pipeline(&device, &whole);
    let (_corners, range) = vertices(&device, &corner(0.0), RED);
    run(&device, |recorder| {
        let mut colour = kept(ImageView::whole(sampled), BLACK);
        colour.resolve = Some((ImageView::whole(image), Resolve::Average));
        begin(recorder, rendering(colour, None));
        draw(recorder, &own, range, 3);
        recorder.push(Command::EndRendering);
    });
    assert_eq!(texel(&image, 10, 10), RED_BYTES);
    let between = (0..SIDE)
        .map(|x| texel(&image, x, SIDE - 1 - x)[0])
        .filter(|&red| red != 0 && red != 255)
        .count();
    assert!(between > SIDE as usize / 2);
    let again = target(&device, Format::Rgba8Unorm);
    run(&device, |recorder| {
        recorder.resolve(
            (&ImageView::whole(sampled), [0; 2]),
            (&ImageView::whole(again), [0; 2]),
            [SIDE; 2],
            Resolve::Average,
        );
    });
    for place in [10, 50, 90] {
        let other = SIDE - 1 - place;
        assert_eq!(texel(&again, place, other), texel(&image, place, other));
    }
}

/// Fills an image with texels that say where they are, by a copy from memory.
fn fill(device: &Arc<Device>, image: Image) -> Vec<u8> {
    let [width, height, depth] = image.description.size;
    let bytes: Vec<u8> = (0..width * height * depth)
        .flat_map(|number| [number as u8, (number >> 8) as u8, (number * 7) as u8, 255])
        .collect();
    let memory = device
        .allocate(bytes.len() as u64, MemoryPlace::Upload)
        .unwrap();
    memory.write(0, &bytes);
    run(device, |recorder| {
        recorder.push(Command::CopyToImage {
            from: rows_at(memory.address, image),
            to: part(image, [0; 3]),
            size: image.description.size,
        });
    });
    bytes
}

fn rows_at(address: u64, image: Image) -> TexelRows {
    let [width, height, _] = image.description.size;
    TexelRows {
        address,
        row_bytes: width * 4,
        image_bytes: u64::from(width * height * 4),
    }
}

fn part(image: Image, origin: [u32; 3]) -> ImagePart {
    ImagePart {
        image,
        aspect: Aspect::Colour,
        level: 0,
        first_layer: 0,
        layers: 1,
        origin,
    }
}

#[test]
fn copies_by_the_driver_and_by_shaders_are_the_same() {
    for device in [device(), copying_device()] {
        for size in [[13, 9, 1], [7, 6, 5]] {
            let own = description(Format::Rgba8Unorm, size);
            let (first, _first_memory) = device.image(&own).unwrap();
            let (second, _second_memory) = device.image(&own).unwrap();
            let bytes = fill(&device, first);
            let back = device
                .allocate(bytes.len() as u64, MemoryPlace::Readback)
                .unwrap();
            run(&device, |recorder| {
                recorder.push(Command::CopyImage {
                    from: part(first, [0; 3]),
                    to: part(second, [0; 3]),
                    size,
                });
                recorder.push(Command::CopyFromImage {
                    from: part(second, [0; 3]),
                    to: rows_at(back.address, second),
                    size,
                });
            });
            let mut own = vec![0; bytes.len()];
            back.read(0, &mut own);
            assert!(own == bytes, "{size:?} {}", device.facts().copies_images);
        }
    }
}

#[test]
fn a_blit_turns_round_and_changes_the_format() {
    let device = device();
    let own = description(Format::Rgba8Unorm, [8, 8, 1]);
    let (from, _from_memory) = device.image(&own).unwrap();
    let bytes = fill(&device, from);
    let own = description(Format::Bgra8Unorm, [8, 8, 1]);
    let (to, _to_memory) = device.image(&own).unwrap();
    run(&device, |recorder| {
        recorder.blit(&Blit {
            from: ImageView::whole(from),
            to: ImageView::whole(to),
            from_corners: [[0; 3], [8, 8, 1]],
            to_corners: [[8, 0, 0], [0, 8, 1]],
            filter: Filter::Nearest,
        });
    });
    for y in 0..8u32 {
        for x in 0..8u32 {
            let at = ((y * 8 + 7 - x) * 4) as usize;
            let expected = [bytes[at + 2], bytes[at + 1], bytes[at], 255];
            assert_eq!(texel(&to, x, y), expected);
        }
    }
}

#[test]
fn smaller_levels_are_averages() {
    let device = device();
    let own = ImageDescription {
        levels: 4,
        ..description(Format::R32Float, [8, 8, 1])
    };
    let (image, _memory) = device.image(&own).unwrap();
    run(&device, |recorder| {
        let view = ImageView::whole(image);
        for column in 0..8 {
            let rows = device.allocate(256, MemoryPlace::Upload).unwrap();
            let own: Vec<u8> = (0..8).flat_map(|_| (column as f32).to_le_bytes()).collect();
            rows.write(0, &own);
            recorder.push(Command::CopyToImage {
                from: TexelRows {
                    address: rows.address,
                    row_bytes: 4,
                    image_bytes: 32,
                },
                to: part(image, [column, 0, 0]),
                size: [1, 8, 1],
            });
        }
        recorder.make_levels(&view);
    });
    let last = image.layout.levels[3].offset;
    let mut own = [0; 4];
    super::texture::read_bytes(image.address + last, &mut own);
    assert!((f32::from_le_bytes(own) - 3.5).abs() < 1e-5);
}

fn push_constant(builder: &mut Builder, place: u32, width: Width) -> Value {
    let address = builder.integer(place);
    let read = Kind::Read {
        space: Space::PushConstant,
        address,
        alignment: 4,
        access: Access::default(),
    };
    builder.one(read, width)
}

#[test]
fn compute_shaders_read_images_and_run_as_often_as_memory_says() {
    let device = device();
    let own = description(Format::Rgba8Unorm, [16, 4, 1]);
    let (image, _memory) = device.image(&own).unwrap();
    let bytes = fill(&device, image);
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let own = builder.system(SystemValue::WorkgroupId(0));
    let row = builder.integer(2);
    let level = builder.integer(0);
    let offset = builder.integer(0);
    let sample = Sample {
        kind: SampleKind::Fetch,
        image: Resource::Table {
            class: BindingClass::Sampled,
            table: 3,
            offset,
            divergent: false,
        },
        sampler: None,
        shape: ImageShape {
            dimension: eggos_shader_compiler::ir::Dimension::Two,
            arrayed: false,
            multisampled: false,
        },
        number: Number::Float,
        coordinates: Few::new(&[own, row]),
        level: Level::Explicit(level),
        compare: None,
        offset: Few::EMPTY,
        sample: None,
        least_level: None,
        residency: false,
    };
    let taken = builder.several(Kind::Sample(Box::new(sample)), Width::W32, 4);
    let to = push_constant(&mut builder, 0, Width::W64);
    let four = builder.imul_constant(own, 4);
    let far = builder.alu_to(Alu::UToU, &[four], Width::W64);
    let address = builder.iadd(to, far);
    builder.effect(Kind::Write {
        space: Space::Global,
        address,
        values: Few::new(&taken[..1]),
        alignment: 4,
        access: Access::default(),
    });
    let shader = builder.finish();
    let own = device
        .compute_pipeline(&shader, Robustness::default())
        .unwrap();
    let own = Arc::new(own);
    let results = device.allocate(256, MemoryPlace::Readback).unwrap();
    let groups: Vec<u8> = [16u32, 1, 1]
        .iter()
        .flat_map(|own| own.to_le_bytes())
        .collect();
    results.write(128, &groups);
    let table = device.allocate(256, MemoryPlace::Upload).unwrap();
    let mut entry = [0; 16];
    device
        .driver()
        .write_image_entry(&ImageView::whole(image), false, &mut entry);
    table.write(0, &entry);
    run(&device, |recorder| {
        recorder.push(Command::SetComputePipeline(own));
        recorder.push(Command::SetTable {
            point: BindPoint::Compute,
            table: 3,
            address: table.address,
        });
        recorder.push(Command::PushConstants {
            point: BindPoint::Compute,
            offset: 0,
            bytes: results.address.to_le_bytes().into(),
        });
        recorder.push(Command::DispatchIndirect {
            arguments: results.address + 128,
        });
    });
    for x in 0..16 {
        let mut own = [0; 4];
        results.read(x * 4, &mut own);
        let expected = f32::from(bytes[(2 * 16 + x as usize) * 4]) / 255.0;
        assert_eq!(f32::from_le_bytes(own), expected);
    }
}

#[test]
fn an_indirect_draw_with_steps_draws_as_many_as_memory_says() {
    let device = device();
    let image = target(&device, Format::Rgba8Unorm);
    let [vertex, fragment] = [vertex_shader(), fragment_shader()];
    let mut whole = plain(&vertex, &fragment);
    whole.assembly = Assembly::Quads;
    let own = pipeline(&device, &whole);
    let places = [
        [-1.0, -1.0, 0.0, 1.0],
        [0.0, -1.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [-1.0, 1.0, 0.0, 1.0],
        [0.0, -1.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
    ];
    let (_memory, range) = vertices(&device, &places, RED);
    let numbers = device.allocate(256, MemoryPlace::Upload).unwrap();
    let words = [4u32, 1, 0, 0, 4, 1, 4, 0, 1];
    let bytes: Vec<u8> = words.iter().flat_map(|own| own.to_le_bytes()).collect();
    numbers.write(0, &bytes);
    run(&device, |recorder| {
        begin(
            recorder,
            rendering(kept(ImageView::whole(image), BLACK), None),
        );
        recorder.push(Command::SetRenderPipeline(own));
        recorder.push(Command::SetVertexBuffer {
            slot: 0,
            range,
            stride: None,
        });
        recorder.push(Command::Draw(Draw::Indirect {
            arguments: numbers.address,
            stride: 16,
            count: DrawCount::At {
                address: numbers.address + 32,
                most: 2,
            },
            has_indices: false,
        }));
        recorder.push(Command::EndRendering);
    });
    assert_eq!(texel(&image, 20, 50), RED_BYTES);
    assert_eq!(texel(&image, 80, 50), BLACK_BYTES);
}

#[test]
fn the_cache_keeps_code_for_the_next_run() {
    let system = TestSystem::new();
    let driver = SoftwareDriver::new(system.clone());
    let key = key_of(&"a shader");
    let first = ShaderCache::new(system.clone(), driver.facts());
    let made = first.find(&key, &mut || Ok(vec![1, 2, 3])).unwrap();
    assert_eq!(made, [1, 2, 3]);
    let second = ShaderCache::new(system.clone(), driver.facts());
    let known = second
        .find(&key, &mut || panic!("it was made before"))
        .unwrap();
    assert_eq!(known, [1, 2, 3]);
    for file in system.files.lock().unwrap().values_mut() {
        file.pop();
    }
    let third = ShaderCache::new(system, driver.facts());
    let again = third.find(&key, &mut || Ok(vec![4])).unwrap();
    assert_eq!(again, [4]);
}

#[test]
fn a_sampler_filters_between_texels() {
    let device = device();
    let own = description(Format::R32Float, [2, 1, 1]);
    let (image, _memory) = device.image(&own).unwrap();
    for (place, value) in [(0, 1.0f32), (4, 3.0)] {
        super::texture::write_bytes(image.address + place, &value.to_le_bytes());
    }
    let view = ImageView::whole(image);
    let sampler = Sampler {
        larger: Filter::Linear,
        smaller: Filter::Linear,
        most_level: Float::of(0.0),
        ..Sampler::default()
    };
    let request = |x: f32| eggos_shader_compiler::evaluate::SampleRequest {
        kind: SampleKind::Filter,
        image: eggos_shader_compiler::evaluate::Bound::At(0),
        sampler: None,
        shape: ImageShape {
            dimension: eggos_shader_compiler::ir::Dimension::Two,
            arrayed: false,
            multisampled: false,
        },
        place: [x, 0.5, 0.0, 0.0],
        texel: [0; 4],
        level: eggos_shader_compiler::evaluate::LevelAt::Explicit(0.0),
        least_level: 0.0,
        compare: None,
        offset: [0; 3],
        sample: 0,
    };
    for (x, expected) in [
        (0.0, 1.0),
        (0.25, 1.0),
        (0.5, 2.0),
        (0.625, 2.5),
        (1.0, 3.0),
    ] {
        let own = super::texture::sample(&view, &sampler, &request(x));
        assert_eq!(f32::from_bits(own[0]), expected);
    }
}
