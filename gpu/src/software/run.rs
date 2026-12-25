//! Runs lists of commands on the processor.

use super::SoftwareDriver;
use super::entries::{Entries, Known};
use super::fragments::{Drawing, Parts, TILE, Targets};
use super::host::{Bindings, ShaderHost, Stage};
use super::texture::{self, read_bytes, write_bytes};
use super::vertices::{Buffers, Counts, Flat, Setup, Shading, Varyings, assemble};
use crate::command::{
    BindPoint, COUNTED, Command, Counted, Draw, DrawCount, DynamicState, ImagePart, IndexKind,
    LoadTarget, Predicate, QueryKind, Range, Rectangle, Rendering, Resolve, Target, TexelRows,
    Viewport,
};
use crate::driver::{ComputePipeline, Native, RenderPipeline};
use crate::image::{Aspect, Dimension, ImageView};
use crate::pipeline::{MOST_COLOURS, RenderState};
use crate::texel;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use eggos_shader_compiler::evaluate::{Group, run};
use eggos_shader_compiler::ir::{Shader, SystemValue};

const VERTEX_BUFFERS: usize = 32;
/// How many triangles wait before their tiles are filled.
const MOST_WAITING: usize = 1 << 14;
/// The bytes of a query's slot: what it counted, where its count started, and whether it is
/// done.
pub(super) const QUERY_BYTES: u32 = 256;
const DONE_AT: u64 = 0;
const START_AT: u64 = 8;
const COUNT_AT: u64 = START_AT + COUNTED as u64 * 8;

/// A pipeline of the software device: the shaders themselves.
#[derive(Debug)]
pub(super) struct SoftwareRender {
    pub vertex: Shader,
    pub fragment: Option<Shader>,
    pub varyings: Varyings,
}

#[derive(Debug)]
pub(super) struct SoftwareCompute {
    pub shader: Shader,
}

/// What commands have bound so far.
struct State {
    render: Option<Arc<RenderPipeline>>,
    compute: Option<Arc<ComputePipeline>>,
    drawing: Bindings,
    computing: Bindings,
    vertices: Vec<(Range, Option<u32>)>,
    indices: Option<(Range, IndexKind)>,
    viewports: Vec<Viewport>,
    scissors: Vec<Rectangle>,
    dynamic: Vec<DynamicState>,
    predicate: Option<Predicate>,
    rendering: Option<Box<Rendering>>,
}

/// What queries of a queue count.
#[derive(Debug, Default)]
pub(super) struct Counters {
    samples: AtomicU64,
    pipeline: [AtomicU64; COUNTED],
}

impl Counters {
    fn add(&self, what: Counted, count: u64) {
        self.pipeline[what as usize].fetch_add(count, Ordering::Relaxed);
    }

    fn of(&self, kind: QueryKind) -> Vec<u64> {
        match kind {
            QueryKind::Samples { .. } => alloc::vec![self.samples.load(Ordering::Relaxed)],
            QueryKind::Pipeline => self
                .pipeline
                .iter()
                .map(|own| own.load(Ordering::Relaxed))
                .collect(),
        }
    }
}

fn read_word(address: u64) -> u32 {
    let mut bytes = [0; 4];
    read_bytes(address, &mut bytes);
    u32::from_le_bytes(bytes)
}

fn read_words<const COUNT: usize>(address: u64) -> [u32; COUNT] {
    core::array::from_fn(|place| read_word(address + place as u64 * 4))
}

fn read_wide(address: u64) -> u64 {
    let [low, high] = read_words(address);
    u64::from(low) | u64::from(high) << 32
}

fn write_wide(address: u64, value: u64) {
    write_bytes(address, &value.to_le_bytes());
}

struct ComputeStage {
    group: [u32; 3],
    groups: [u32; 3],
    workgroup: [u32; 3],
}

impl Stage for ComputeStage {
    fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
        let lane = lane as u32;
        let [across, down, _] = self.workgroup;
        u64::from(match value {
            SystemValue::WorkgroupId(axis) => self.group[usize::from(axis % 3)],
            SystemValue::WorkgroupCount(axis) => self.groups[usize::from(axis % 3)],
            SystemValue::LocalInvocationIndex => lane,
            SystemValue::LocalInvocationId(0) => lane % across,
            SystemValue::LocalInvocationId(1) => lane / across % down,
            SystemValue::LocalInvocationId(_) => lane / across / down,
            _ => 0,
        })
    }
}

/// Runs lists for one queue.
pub(super) struct Executor<'a> {
    driver: &'a SoftwareDriver,
    counters: &'a Counters,
    state: State,
}

fn native<T: 'static>(native: &Native) -> Option<&T> {
    native.downcast_ref()
}

impl<'a> Executor<'a> {
    pub(super) fn new(driver: &'a SoftwareDriver, counters: &'a Counters) -> Self {
        Self {
            driver,
            counters,
            state: State {
                render: None,
                compute: None,
                drawing: Bindings::new(),
                computing: Bindings::new(),
                vertices: alloc::vec![Default::default(); VERTEX_BUFFERS],
                indices: None,
                viewports: Vec::new(),
                scissors: Vec::new(),
                dynamic: Vec::new(),
                predicate: None,
                rendering: None,
            },
        }
    }

    fn entries(&self) -> &'a Entries {
        &self.driver.entries
    }

    fn bindings(&mut self, point: BindPoint) -> &mut Bindings {
        match point {
            BindPoint::Drawing => &mut self.state.drawing,
            BindPoint::Compute | BindPoint::Rays => &mut self.state.computing,
        }
    }

    pub(super) fn run(&mut self, commands: &[Command]) {
        for command in commands {
            self.command(command);
        }
    }

    fn command(&mut self, command: &Command) {
        match command {
            Command::BeginRendering(rendering) => self.begin(rendering),
            Command::EndRendering => self.end(),
            Command::SetRenderPipeline(pipeline) => {
                self.state.render = Some(Arc::clone(pipeline));
            }
            Command::SetComputePipeline(pipeline) => {
                self.state.compute = Some(Arc::clone(pipeline));
            }
            &Command::SetTable {
                point,
                table,
                address,
            } => {
                if let Some(own) = self.bindings(point).tables.get_mut(usize::from(table)) {
                    *own = address;
                }
            }
            Command::PushConstants {
                point,
                offset,
                bytes,
            } => {
                let own = &mut self.bindings(*point).push_constants;
                let offset = usize::from(*offset);
                let end = offset + bytes.len();
                if own.len() < end {
                    own.resize(end, 0);
                }
                own[offset..end].copy_from_slice(bytes);
            }
            &Command::SetVertexBuffer {
                slot,
                range,
                stride,
            } => {
                if let Some(own) = self.state.vertices.get_mut(usize::from(slot)) {
                    *own = (range, stride);
                }
            }
            &Command::SetIndexBuffer { range, kind } => self.state.indices = Some((range, kind)),
            Command::SetViewports { first, viewports } => {
                put(&mut self.state.viewports, *first, viewports);
            }
            Command::SetScissors { first, scissors } => {
                put(&mut self.state.scissors, *first, scissors);
            }
            Command::SetDynamic(own) => {
                let kind = core::mem::discriminant(own);
                self.state
                    .dynamic
                    .retain(|known| core::mem::discriminant(known) != kind);
                self.state.dynamic.push(*own);
            }
            Command::Draw(draw) => {
                if self.is_wanted() {
                    self.draw(*draw);
                }
            }
            &Command::Dispatch { groups } => {
                if self.is_wanted() {
                    self.dispatch(groups);
                }
            }
            &Command::DispatchIndirect { arguments } => {
                if self.is_wanted() {
                    self.dispatch(read_words(arguments));
                }
            }
            &Command::SetPredicate(predicate) => self.state.predicate = predicate,
            command => self.copy_or_query(command),
        }
    }

    fn is_wanted(&self) -> bool {
        self.state
            .predicate
            .is_none_or(|own| (read_wide(own.address) == 0) == own.runs_at_zero)
    }

    fn copy_or_query(&mut self, command: &Command) {
        match command {
            &Command::CopyMemory { from, to, bytes } => copy_memory(from, to, bytes),
            &Command::FillMemory { to, bytes, word } => {
                let row: Vec<u8> = word
                    .to_le_bytes()
                    .into_iter()
                    .cycle()
                    .take(bytes.min(4096) as usize)
                    .collect();
                for start in (0..bytes).step_by(row.len().max(1)) {
                    let now = (bytes - start).min(row.len() as u64) as usize;
                    write_bytes(to + start, &row[..now]);
                }
            }
            Command::WriteMemory { to, bytes } => write_bytes(*to, bytes),
            Command::CopyToImage { from, to, size } => copy_rows(to, *from, *size, true),
            Command::CopyFromImage { from, to, size } => copy_rows(from, *to, *size, false),
            Command::CopyImage { from, to, size } => copy_image(from, to, *size),
            &Command::BeginQuery { kind, slot } => {
                for (place, count) in (0..).zip(self.counters.of(kind)) {
                    write_wide(slot + START_AT + place * 8, count);
                }
            }
            &Command::EndQuery { kind, slot } => {
                for (place, count) in (0..).zip(self.counters.of(kind)) {
                    let start = read_wide(slot + START_AT + place * 8);
                    write_wide(slot + COUNT_AT + place * 8, count.wrapping_sub(start));
                }
                write_wide(slot + DONE_AT, 1);
            }
            Command::ResetQueries { slots } => {
                for slot in (0..slots.bytes).step_by(QUERY_BYTES as usize) {
                    write_wide(slots.address + slot + DONE_AT, 0);
                }
            }
            &Command::ReadQuery { kind, slot, to, .. } => {
                let count = match kind {
                    QueryKind::Samples { .. } => 1,
                    QueryKind::Pipeline => COUNTED as u64,
                };
                for place in 0..count {
                    let own = read_wide(slot + COUNT_AT + place * 8);
                    write_wide(to + place * 8, own);
                }
                write_wide(to + count * 8, read_wide(slot + DONE_AT));
            }
            &Command::WriteTime { to, .. } => write_wide(to, self.driver.system.now()),
            &Command::WriteEvent { to, word, .. } => write_bytes(to, &word.to_le_bytes()),
            &Command::WaitEvent { at, word, .. } => {
                while read_word(at) != word {
                    core::hint::spin_loop();
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, groups: [u32; 3]) {
        let Some(pipeline) = self.state.compute.clone() else {
            return;
        };
        let Some(own) = native::<SoftwareCompute>(&pipeline.native) else {
            return;
        };
        let workgroup = own.shader.execution.workgroup;
        let lanes = workgroup.iter().product::<u32>() as usize;
        let [across, down, deep] = groups.map(|count| count as usize);
        let all = across * down * deep;
        const PARTS: usize = 64;
        let each = all.div_ceil(PARTS).max(1);
        let bindings = &self.state.computing;
        let entries = self.entries();
        let atomics = &self.driver.atomics;
        self.driver.threads.run(all.div_ceil(each), &|part| {
            let mut known = Known::new(entries);
            for group in part * each..(part * each + each).min(all) {
                let place = [group % across, group / across % down, group / across / down];
                let mut host = ShaderHost {
                    bindings,
                    known: &mut known,
                    atomics,
                    stage: ComputeStage {
                        group: place.map(|along| along as u32),
                        groups,
                        workgroup,
                    },
                };
                let _ = run(&own.shader, Group::of(lanes), &[], &mut host);
            }
        });
        self.counters
            .add(Counted::ComputeInvocations, all as u64 * lanes as u64);
    }

    fn begin(&mut self, rendering: &Rendering) {
        let targets = rendering
            .colours
            .iter()
            .flatten()
            .chain(&rendering.depth)
            .chain(&rendering.stencil);
        for target in targets {
            if let LoadTarget::Clear(colour) = target.load {
                self.clear(target, rendering, colour);
            }
        }
        self.state.rendering = Some(Box::new(rendering.clone()));
    }

    fn clear(&self, target: &Target, rendering: &Rendering, colour: [u32; 4]) {
        let view = &target.view;
        let own = match view.aspect {
            Aspect::Stencil => [colour[1], 0, 0, 0],
            _ => colour,
        };
        let area = rendering.area;
        let [width, height, _] = view.size();
        let right = (area.x as u32 + area.width).min(width);
        let bottom = (area.y as u32 + area.height).min(height);
        let layers = rendering.layers.max(1) as usize;
        let rows = bottom.saturating_sub(area.y as u32) as usize;
        self.driver.threads.run(rows * layers, &|number| {
            let y = area.y as u32 + (number % rows) as u32;
            let layer = view.first_layer + (number / rows) as u32;
            for x in area.x as u32..right {
                for sample in 0..view.image.description.samples.max(1) {
                    texture::write_raw(view, [x, y], layer, sample, own);
                }
            }
        });
    }

    fn end(&mut self) {
        let Some(rendering) = self.state.rendering.take() else {
            return;
        };
        let targets = rendering
            .colours
            .iter()
            .flatten()
            .chain(&rendering.depth)
            .chain(&rendering.stencil);
        for target in targets {
            if let Some((to, resolve)) = &target.resolve {
                resolve_target(&target.view, to, *resolve, &rendering);
            }
        }
    }

    fn draw(&mut self, draw: Draw) {
        let counts = Counts {
            vertices: 0,
            instances: 0,
            first: 0,
            base_vertex: 0,
            first_instance: 0,
            number: 0,
            view: 0,
        };
        match draw {
            Draw::Vertices {
                vertices,
                instances,
                first_vertex,
                first_instance,
            } => self.draw_one(
                Counts {
                    vertices,
                    instances,
                    first: first_vertex,
                    first_instance,
                    ..counts
                },
                false,
            ),
            Draw::Indices {
                indices,
                instances,
                first_index,
                base_vertex,
                first_instance,
            } => self.draw_one(
                Counts {
                    vertices: indices,
                    instances,
                    first: first_index,
                    base_vertex,
                    first_instance,
                    ..counts
                },
                true,
            ),
            Draw::Indirect {
                arguments,
                stride,
                count,
                has_indices,
            } => {
                let count = match count {
                    DrawCount::Known(count) => count,
                    DrawCount::At { address, most } => read_word(address).min(most),
                };
                for number in 0..count {
                    let at = arguments + u64::from(number) * u64::from(stride);
                    let own: [u32; 4] = read_words(at);
                    let (base_vertex, first_instance) = match has_indices {
                        true => (own[3] as i32, read_word(at + 16)),
                        false => (0, own[3]),
                    };
                    self.draw_one(
                        Counts {
                            vertices: own[0],
                            instances: own[1],
                            first: own[2],
                            base_vertex,
                            first_instance,
                            number,
                            ..counts
                        },
                        has_indices,
                    );
                }
            }
            Draw::Meshes { .. } | Draw::IndirectMeshes { .. } => {}
        }
    }

    /// The pipeline's state with what commands said since.
    fn render_state(&self, pipeline: &RenderPipeline) -> Changed {
        let mut state = pipeline.state.clone();
        let mut written = [0xF; MOST_COLOURS];
        for own in &self.state.dynamic {
            apply(&mut state, &mut written, own);
        }
        Changed { state, written }
    }

    fn draw_one(&mut self, mut counts: Counts, has_indices: bool) {
        let Some(pipeline) = self.state.render.clone() else {
            return;
        };
        let Some(own) = pipeline.native.as_ref().and_then(native::<SoftwareRender>) else {
            return;
        };
        let Some(rendering) = self.state.rendering.as_deref() else {
            return;
        };
        counts.view = rendering.view_mask.trailing_zeros() % u32::BITS;
        let Changed { state, written } = self.render_state(&pipeline);
        let shading = Shading {
            shader: &own.vertex,
            varyings: &own.varyings,
            state: &state,
            buffers: Buffers {
                vertices: &self.state.vertices,
                indices: self.state.indices,
            },
            bindings: &self.state.drawing,
            entries: self.entries(),
            atomics: &self.driver.atomics,
        };
        let targets = Targets::of(rendering);
        let depth_format = targets.depth.map(|view| view.format);
        let depth_bits = depth_format.and_then(|format| match format.bytes() {
            2 => Some(16),
            _ if format.layout().numbers == crate::format::Numbers::Float => None,
            _ => Some(24),
        });
        let depths: Vec<[f32; 2]> = self
            .state
            .viewports
            .iter()
            .map(|viewport| [viewport.near, viewport.far])
            .collect();
        for instance in 0..counts.instances {
            let shaded = shading.shade(&counts, has_indices, instance);
            let each = own.varyings.count();
            self.counters
                .add(Counted::Vertices, shaded.places.len() as u64);
            self.counters.add(
                Counted::VertexInvocations,
                (shaded.outputs.len() / each.max(1)) as u64,
            );
            if state.raster.discards_all {
                continue;
            }
            let setup = Setup {
                varyings: &own.varyings,
                outputs: &shaded.outputs,
                raster: &state.raster,
                viewports: &self.state.viewports,
                depth_bits,
            };
            let drawing = Drawing::new(Parts {
                shader: own.fragment.as_ref(),
                state: &state,
                depth_stencil: state.depth_stencil,
                blend_constant: state.blend_constant.map(|own| own.get()),
                sample_mask: state.multisampling.mask,
                written,
                varyings: &own.varyings,
                outputs: &shaded.outputs,
                targets: &targets,
                scissors: &self.state.scissors,
                viewport_depths: &depths,
                bindings: &self.state.drawing,
                entries: self.entries(),
                atomics: &self.driver.atomics,
                counts,
                passed: &self.counters.samples,
                invocations: &self.counters.pipeline[Counted::FragmentInvocations as usize],
            });
            let mut waiting: Vec<Flat> = Vec::new();
            let mut number = 0;
            let assembly = state.assembly;
            let last = state.raster.provokes_last;
            assemble(assembly, &shaded.places, last, |corners| {
                let vertices: Vec<usize> = corners
                    .iter()
                    .map(|&corner| corner as usize * each)
                    .collect();
                setup.primitive(&vertices, number, 0, &mut |flat| waiting.push(flat));
                number += 1;
                if waiting.len() >= MOST_WAITING {
                    self.fill(&drawing, &waiting);
                    waiting.clear();
                }
            });
            self.fill(&drawing, &waiting);
            self.counters.add(Counted::Primitives, number.into());
            self.counters
                .add(Counted::ClippingInvocations, number.into());
        }
    }

    /// Fills the tiles that triangles touch, side by side.
    fn fill(&self, drawing: &Drawing<'_>, flats: &[Flat]) {
        let area = drawing.targets.area;
        let columns = (area.x as u32 + area.width).div_ceil(TILE) as usize;
        let rows = (area.y as u32 + area.height).div_ceil(TILE) as usize;
        let mut tiles: Vec<Vec<&Flat>> = alloc::vec![Vec::new(); columns * rows];
        for flat in flats {
            let Some([left, top, right, bottom]) = drawing.bounds(flat) else {
                continue;
            };
            for row in top / TILE..bottom.div_ceil(TILE) {
                for column in left / TILE..right.div_ceil(TILE) {
                    tiles[row as usize * columns + column as usize].push(flat);
                }
            }
        }
        self.counters
            .add(Counted::ClippingPrimitives, flats.len() as u64);
        let touched: Vec<usize> = (0..tiles.len())
            .filter(|&tile| !tiles[tile].is_empty())
            .collect();
        self.driver.threads.run(touched.len(), &|number| {
            let tile = touched[number];
            let corner = [tile % columns, tile / columns].map(|along| along as u32 * TILE);
            drawing.fill_tile(corner, &tiles[tile]);
        });
    }
}

struct Changed {
    state: RenderState,
    written: [u8; MOST_COLOURS],
}

/// Puts a part of the state that a command said in place of the pipeline's.
fn apply(state: &mut RenderState, written: &mut [u8; MOST_COLOURS], own: &DynamicState) {
    use crate::image::Float;
    use crate::pipeline::Dynamic;
    let says = |bit: Dynamic| state.dynamic.has(bit);
    match *own {
        DynamicState::LineWidth(width) if says(Dynamic::LINE_WIDTH) => {
            state.raster.line_width = Float::of(width);
        }
        DynamicState::DepthBias(bias) if says(Dynamic::DEPTH_BIAS) => state.raster.bias = bias,
        DynamicState::BlendConstant(own) if says(Dynamic::BLEND_CONSTANT) => {
            state.blend_constant = own.map(Float::of);
        }
        DynamicState::DepthBounds(bounds) if says(Dynamic::DEPTH_BOUNDS) => {
            state.depth_stencil.depth_bounds = bounds.map(|own| own.map(Float::of));
        }
        DynamicState::DepthStencil(own) if says(Dynamic::DEPTH_TEST | Dynamic::STENCIL_TEST) => {
            state.depth_stencil = own;
        }
        DynamicState::StencilReadMask(masks) if says(Dynamic::STENCIL_READ_MASK) => {
            for (side, mask) in state.depth_stencil.stencil.iter_mut().flatten().zip(masks) {
                side.read_mask = mask;
            }
        }
        DynamicState::StencilWriteMask(masks) if says(Dynamic::STENCIL_WRITE_MASK) => {
            for (side, mask) in state.depth_stencil.stencil.iter_mut().flatten().zip(masks) {
                side.write_mask = mask;
            }
        }
        DynamicState::StencilReference(own) if says(Dynamic::STENCIL_REFERENCE) => {
            for (side, own) in state.depth_stencil.stencil.iter_mut().flatten().zip(own) {
                side.reference = own;
            }
        }
        DynamicState::Cull(cull) if says(Dynamic::CULL) => state.raster.cull = cull,
        DynamicState::FrontIsClockwise(is) if says(Dynamic::FRONT) => {
            state.raster.front_is_clockwise = is;
        }
        DynamicState::Topology(assembly) if says(Dynamic::TOPOLOGY) => state.assembly = assembly,
        DynamicState::DiscardsAll(discards) if says(Dynamic::DISCARDS_ALL) => {
            state.raster.discards_all = discards;
        }
        DynamicState::HasRestart(has) if says(Dynamic::RESTART) => state.has_restart = has,
        DynamicState::Fill(fill) if says(Dynamic::FILL) => state.raster.fill = fill,
        DynamicState::WrittenChannels(own) if says(Dynamic::WRITTEN_CHANNELS) => {
            for (number, target) in written.iter_mut().enumerate() {
                *target = (own >> (number * 4) & 0xF) as u8;
            }
        }
        DynamicState::SampleMask(mask) if says(Dynamic::SAMPLE_MASK) => {
            state.multisampling.mask = mask;
        }
        _ => {}
    }
}

fn put<T: Clone + Default>(known: &mut Vec<T>, first: u32, new: &[T]) {
    let first = first as usize;
    if known.len() < first + new.len() {
        known.resize(first + new.len(), T::default());
    }
    known[first..first + new.len()].clone_from_slice(new);
}

fn copy_memory(from: u64, to: u64, bytes: u64) {
    if from == 0 || to == 0 {
        return;
    }
    // SAFETY: both ranges are in memory of the device that the program named; they may overlap.
    unsafe { core::ptr::copy(from as *const u8, to as *mut u8, bytes as usize) };
}

/// The view of one level of a part of an image, in its own format.
fn part_view(part: &ImagePart) -> ImageView {
    ImageView {
        aspect: part.aspect,
        first_level: part.level,
        levels: 1,
        ..ImageView::whole(part.image)
    }
}

/// The first slice or layer of a part, and how many a copy of `depth` slices takes.
fn slices(part: &ImagePart, depth: u32) -> (u32, u32) {
    match part.image.description.dimension {
        Dimension::Three => (part.origin[2], depth),
        _ => (part.first_layer, part.layers.max(1)),
    }
}

fn copy_rows(part: &ImagePart, rows: TexelRows, size: [u32; 3], is_to_image: bool) {
    let view = part_view(part);
    let format = part.image.description.format;
    let [across, down] = format.layout().block;
    let [width, height] = [size[0].div_ceil(across), size[1].div_ceil(down)];
    let [x, y] = [part.origin[0] / across, part.origin[1] / down];
    let (first, count) = slices(part, size[2]);
    for slice in 0..count {
        let start = rows.address + u64::from(slice) * rows.image_bytes;
        if !format.is_depth_or_stencil() {
            let area = [x, y, width, height];
            texture::copy_rows(
                &view,
                first + slice,
                area,
                (start, rows.row_bytes),
                is_to_image,
            );
            continue;
        }
        for row in 0..height {
            for column in 0..width {
                let place = [x + column, y + row];
                let line = start + u64::from(row) * u64::from(rows.row_bytes);
                copy_depth(&view, place, first + slice, (line, column), is_to_image);
            }
        }
    }
}

/// Copies a depth or a stencil on its own: in memory a depth has two or four bytes and a
/// stencil one.
fn copy_depth(
    view: &ImageView,
    place: [u32; 2],
    slice: u32,
    (line, column): (u64, u32),
    is_to_image: bool,
) {
    use crate::format::Format;
    let packed = match (view.aspect, view.format) {
        (Aspect::Stencil, _) => Format::S8Uint,
        (_, Format::D16Unorm) => Format::D16Unorm,
        (_, Format::X8D24Unorm | Format::D24UnormS8Uint) => Format::X8D24Unorm,
        _ => Format::D32Float,
    };
    let size = packed.bytes() as usize;
    let at = line + u64::from(column) * size as u64;
    let mut bytes = [0; 4];
    if is_to_image {
        read_bytes(at, &mut bytes[..size]);
        let own = texel::decode(packed, &bytes);
        texture::write_raw(view, place, slice, 0, own);
    } else {
        let own = texture::read_raw(view, view.first_level, place, slice, 0);
        texel::encode(packed, own, &mut bytes);
        write_bytes(at, &bytes[..size]);
    }
}

fn copy_image(from: &ImagePart, to: &ImagePart, size: [u32; 3]) {
    let [source, target] = [from, to].map(part_view);
    let block = from.image.description.format.layout().block;
    let [width, height] = [size[0].div_ceil(block[0]), size[1].div_ceil(block[1])];
    let (first, count) = slices(from, size[2]);
    let (to_first, to_count) = slices(to, size[2]);
    let samples = from.image.description.samples.max(1);
    let row_bytes = width * from.image.description.format.bytes() * samples;
    let mut rows = alloc::vec![0u8; (row_bytes * height) as usize];
    let in_blocks = |part: &ImagePart| {
        let block = part.image.description.format.layout().block;
        [part.origin[0] / block[0], part.origin[1] / block[1]]
    };
    let [from_x, from_y] = in_blocks(from);
    let [to_x, to_y] = in_blocks(to);
    for slice in 0..count.max(to_count) {
        let memory = (rows.as_mut_ptr() as u64, row_bytes);
        if samples > 1 || from.image.description.format.is_depth_or_stencil() {
            for row in 0..height {
                for column in 0..width {
                    for sample in 0..samples {
                        let place = [from_x + column, from_y + row];
                        let level = source.first_level;
                        let own = texture::read_raw(&source, level, place, first + slice, sample);
                        let place = [to_x + column, to_y + row];
                        texture::write_raw(&target, place, to_first + slice, sample, own);
                    }
                }
            }
            continue;
        }
        let area = [from_x, from_y, width, height];
        texture::copy_rows(&source, first + slice, area, memory, false);
        let area = [to_x, to_y, width, height];
        texture::copy_rows(&target, to_first + slice, area, memory, true);
    }
}

fn resolve_target(from: &ImageView, to: &ImageView, resolve: Resolve, rendering: &Rendering) {
    let samples = from.image.description.samples.max(1);
    let area = rendering.area;
    let is_float = !from.format.is_whole() && from.aspect != Aspect::Stencil;
    for layer in 0..rendering.layers.max(1) {
        for y in area.y as u32..area.y as u32 + area.height {
            for x in area.x as u32..area.x as u32 + area.width {
                let read = |sample: u32| {
                    let layer = from.first_layer + layer;
                    texture::read_raw(from, from.first_level, [x, y], layer, sample)
                };
                let first = read(0);
                let own = match resolve {
                    Resolve::First => first,
                    _ if !is_float => first,
                    _ => {
                        let mut sums = first.map(f32::from_bits);
                        for sample in 1..samples {
                            for (sum, own) in sums.iter_mut().zip(read(sample)) {
                                let own = f32::from_bits(own);
                                *sum = match resolve {
                                    Resolve::Least => sum.min(own),
                                    Resolve::Most => sum.max(own),
                                    _ => *sum + own,
                                };
                            }
                        }
                        let count = if resolve == Resolve::Average {
                            samples
                        } else {
                            1
                        };
                        sums.map(|sum| (sum / count as f32).to_bits())
                    }
                };
                texture::write_raw(to, [x, y], to.first_layer + layer, 0, own);
            }
        }
    }
}
