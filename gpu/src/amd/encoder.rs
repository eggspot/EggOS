//! Turns commands into the packets of a list. State that commands set is kept until a draw or a
//! dispatch needs it, and only what has changed since the last is written.

use super::AmdDriver;
use super::entries::{buffer_end, compare_code};
use super::formats::depth_format;
use super::heap::Piece;
use super::pipelines::{
    ComputeNative, FRAGMENT_USER_DATA, Loaded, RenderNative, compute, vertex_user_data,
};
use super::queries;
use super::scratch::HeldScratch;
use super::surfaces::{write_start, write_targets};
use super::words::{Drawing, Words, halves};
use crate::command::{
    Barrier, BindPoint, Bytes, Caches, Command, Draw, DrawCount, DynamicState, IndexKind,
    Predicate, Range, Rectangle, Rendering, Stages, Viewport,
};
use crate::driver::GpuError;
use crate::image::{Compare, Float};
use crate::pipeline::{
    Cull, DepthBias, DepthStencil, Dynamic, Fill, MOST_PUSH_CONSTANTS, StencilChange, StencilSide,
    TABLES,
};
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::Commands;
use eggos_shader_compiler::amd::{Generation, UserData};
use eggos_shader_compiler::geometry::Assembly;

/// The tables of ours come after the program's.
const ALL_TABLES: usize = 16;
const DATA_BYTES: u64 = 64 << 10;
const DATA_ALIGNMENT: u64 = 64;
const MOST_VIEWPORTS: usize = 16;
const _: () = assert!(TABLES < ALL_TABLES);

mod packet {
    pub(super) const SET_BASE: u32 = 0x11;
    pub(super) const INDEX_BYTES: u32 = 0x13;
    pub(super) const DISPATCH: u32 = 0x15;
    pub(super) const DISPATCH_FROM_MEMORY: u32 = 0x16;
    pub(super) const PREDICATE: u32 = 0x20;
    pub(super) const RUN_IF: u32 = 0x22;
    pub(super) const INDEX_BASE: u32 = 0x26;
    pub(super) const DRAW_INDICES: u32 = 0x27;
    pub(super) const INDEX_KIND: u32 = 0x2A;
    pub(super) const DRAW_FROM_MEMORY: u32 = 0x2C;
    pub(super) const DRAW_VERTICES: u32 = 0x2D;
    pub(super) const INSTANCES: u32 = 0x2F;
    pub(super) const WRITE: u32 = 0x37;
    pub(super) const DRAW_INDICES_FROM_MEMORY: u32 = 0x38;
    pub(super) const WAIT: u32 = 0x3C;
    pub(super) const COPY_WORD: u32 = 0x40;
    pub(super) const FETCHER_WAITS: u32 = 0x42;
    pub(super) const EVENT: u32 = 0x46;
    pub(super) const RELEASE: u32 = 0x49;
    pub(super) const COPY: u32 = 0x50;
    pub(super) const ACQUIRE: u32 = 0x58;
}

/// What the engine is told of, by its numbers, with how each is told.
pub(super) mod event {
    pub(crate) const COMPUTE_DONE: u32 = 0x07 | 4 << 8;
    pub(crate) const VERTICES_DONE: u32 = 0x0F | 4 << 8;
    pub(crate) const FRAGMENTS_DONE: u32 = 0x10 | 4 << 8;
    pub(crate) const TARGETS_WRITTEN: u32 = 0x14 | 5 << 8;
    pub(crate) const COUNT_SAMPLES: u32 = 0x15 | 1 << 8;
    pub(crate) const START_COUNTING: u32 = 0x19;
    pub(crate) const COUNT_WORK: u32 = 0x1E | 2 << 8;
    pub(crate) const ALL_DONE: u32 = 0x28 | 5 << 8;
}

/// A list that can be submitted again and again.
#[derive(Debug)]
pub(super) struct List {
    pub calls: Vec<Commands>,
    _pieces: Vec<Piece>,
    _scratch: Option<HeldScratch>,
}

/// What is bound for a kind of pipelines.
#[derive(Debug, Clone)]
struct Point {
    tables: [u64; ALL_TABLES],
    constants: [u8; MOST_PUSH_CONSTANTS],
    /// Where the constants are in memory, once a shader has wanted them there.
    constants_at: Option<u64>,
    is_changed: bool,
}

impl Point {
    const NEW: Self = Self {
        tables: [0; ALL_TABLES],
        constants: [0; MOST_PUSH_CONSTANTS],
        constants_at: None,
        is_changed: true,
    };
}

/// All of the drawing state that commands or pipelines say.
#[derive(Debug, Clone, Copy)]
struct State {
    line_width: f32,
    bias: Option<DepthBias>,
    blend_constant: [f32; 4],
    depth_stencil: DepthStencil,
    cull: Cull,
    front_is_clockwise: bool,
    topology: Assembly,
    discards_all: bool,
    has_restart: bool,
    fill: Fill,
    written: u32,
    sample_mask: u32,
}

struct Indices {
    range: Range,
    kind: IndexKind,
}

/// The registers of a vertex shader that change with each draw.
#[derive(Debug, Clone, Copy, Default)]
struct DrawPlaces {
    base_vertex: Option<u32>,
    base_instance: Option<u32>,
    draw_index: Option<u32>,
}

pub(super) struct Encoder<'a> {
    driver: &'a AmdDriver,
    pub(super) words: Words,
    pieces: Vec<Piece>,
    /// How much of the last piece is taken.
    taken: u64,
    points: [Point; 2],
    render: Option<Arc<RenderNative>>,
    compute: Option<Arc<ComputeNative>>,
    state: State,
    is_state_changed: bool,
    is_pipeline_changed: bool,
    vertices: Vec<(Range, Option<u32>)>,
    are_vertices_changed: bool,
    indices: Option<Indices>,
    viewports: Vec<Viewport>,
    scissors: Vec<Rectangle>,
    is_view_changed: bool,
    rendering: Option<Rendering>,
    view_index: u32,
    /// A word that the engine writes when what came before is done, and its last value.
    fence: Option<(u64, u32)>,
    /// A word that says whether to run, for queues that only compute.
    runs: Option<u64>,
    has_predicate: bool,
    counts_samples: u32,
    scratch: Option<HeldScratch>,
    places: DrawPlaces,
}

fn rounded_down(value: f32) -> u32 {
    value.max(0.0) as u32
}

/// A piece of ours in [`Command::SetRenderPipeline`]: the driver's part of a pipeline.
fn native_of<T: 'static>(native: &crate::driver::Native) -> Result<&Arc<T>, GpuError> {
    native
        .downcast_ref::<Arc<T>>()
        .ok_or(GpuError::Invalid("a pipeline of another driver"))
}

impl<'a> Encoder<'a> {
    pub(super) fn new(driver: &'a AmdDriver, is_compute: bool) -> Self {
        Self {
            driver,
            words: Words::new(driver.generation, is_compute),
            pieces: Vec::new(),
            taken: 0,
            points: [Point::NEW; 2],
            render: None,
            compute: None,
            state: State {
                line_width: 1.0,
                bias: None,
                blend_constant: [0.0; 4],
                depth_stencil: DepthStencil::default(),
                cull: Cull::None,
                front_is_clockwise: false,
                topology: Assembly::Triangles,
                discards_all: false,
                has_restart: false,
                fill: Fill::Solid,
                written: u32::MAX,
                sample_mask: u32::MAX,
            },
            is_state_changed: true,
            is_pipeline_changed: true,
            vertices: Vec::new(),
            are_vertices_changed: true,
            indices: None,
            viewports: Vec::new(),
            scissors: Vec::new(),
            is_view_changed: true,
            rendering: None,
            view_index: 0,
            fence: None,
            runs: None,
            has_predicate: false,
            counts_samples: 0,
            scratch: None,
            places: DrawPlaces::default(),
        }
    }

    fn generation(&self) -> Generation {
        self.words.generation
    }

    /// Memory for data that goes with the list.
    pub(super) fn room(&mut self, bytes: u64) -> Result<(usize, u64, u64), GpuError> {
        let start = self.taken.next_multiple_of(DATA_ALIGNMENT);
        let fits = self
            .pieces
            .last()
            .is_some_and(|piece| start + bytes <= piece.bytes);
        let start = if fits { start } else { 0 };
        if !fits {
            let piece = self.driver.lists.piece(bytes.max(DATA_BYTES), 4096)?;
            self.pieces.push(piece);
        }
        self.taken = start + bytes;
        let number = self.pieces.len() - 1;
        Ok((number, start, self.pieces[number].address + start))
    }

    /// Puts bytes in memory for shaders; where they are.
    pub(super) fn data(&mut self, bytes: &[u8]) -> Result<u64, GpuError> {
        let (piece, start, address) = self.room(bytes.len() as u64)?;
        self.pieces[piece].write(start, bytes);
        Ok(address)
    }

    fn data_words(&mut self, words: &[u32]) -> Result<u64, GpuError> {
        let (piece, start, address) = self.room(words.len() as u64 * 4)?;
        self.pieces[piece].write_words(start, words);
        Ok(address)
    }

    /// The scratch memory that the pipelines of a list need at most, for all waves.
    fn prepare_scratch(&mut self, commands: &[Command]) -> Result<(), GpuError> {
        let generation = self.generation();
        let mut wave = 0;
        for command in commands {
            match command {
                Command::SetRenderPipeline(pipeline) => {
                    if let Some(native) = &pipeline.native {
                        let own = native_of::<RenderNative>(native)?;
                        let shaders = [Some(&own.vertex), own.fragment.as_ref()];
                        for shader in shaders.into_iter().flatten() {
                            wave = wave.max(shader.wave_scratch(generation));
                        }
                    }
                }
                Command::SetComputePipeline(pipeline) => {
                    let own = native_of::<ComputeNative>(&pipeline.native)?;
                    wave = wave.max(own.shader.wave_scratch(generation));
                }
                _ => {}
            }
        }
        if wave == 0 {
            return Ok(());
        }
        let unit = match generation >= Generation::Gfx11 {
            true => 256,
            false => 1024,
        };
        let wave = wave.next_multiple_of(unit);
        let [waves, waves_in_engine] = self.driver.scratch_waves;
        let held = self
            .driver
            .scratch
            .take(u64::from(wave) * u64::from(waves))?;
        let size = waves_in_engine.min(0xFFF) | (wave / unit) << 12;
        let [low, high] = halves(held.address() >> 8);
        self.scratch = Some(held);
        if generation >= Generation::Gfx11 {
            self.words.shader(compute::SCRATCH, &[low, high]);
        }
        self.words.shader(compute::SCRATCH_SIZE, &[size]);
        if !self.words.is_compute {
            self.words.drawing(Drawing::same(0x1BA), &[size]);
            if generation >= Generation::Gfx11 {
                self.words.drawing(Drawing::same(0x1BB), &[low, high]);
            }
        }
        Ok(())
    }

    fn start(&mut self) {
        let generation = self.generation();
        if !self.words.is_compute {
            write_start(&mut self.words, self.driver.tile_steering);
            if generation >= Generation::Gfx11 {
                let [base, size] = self.driver.attribute_ring_words();
                self.words.shared(0x446, &[base, size]);
                queries::start(self);
            }
            let [low, high] = halves(self.driver.border_address());
            self.words.drawing(Drawing::same(0x20), &[low, high]);
            self.words.packet(packet::EVENT, &[event::START_COUNTING]);
        }
        const EVERY_UNIT: u32 = u32::MAX;
        const COMPUTE_BORDERS: u32 = 0x380;
        let borders = halves(self.driver.border_address());
        self.words.shared(COMPUTE_BORDERS, &borders);
        self.words.shader(compute::COUNTS_WORK, &[1]);
        self.words.shader(compute::LIMITS, &[0]);
        self.words.shader(compute::UNITS, &[EVERY_UNIT; 2]);
        self.words.shader(compute::MORE_UNITS, &[EVERY_UNIT; 2]);
        if generation >= Generation::Gfx11 {
            self.words.shader(compute::LAST_UNITS, &[EVERY_UNIT; 4]);
        }
    }

    pub(super) fn encode(mut self, commands: &[Command]) -> Result<List, GpuError> {
        self.start();
        self.prepare_scratch(commands)?;
        for command in commands {
            self.command(command)?;
        }
        let words = core::mem::take(&mut self.words.list);
        const MOST_WORDS: usize = (1 << 20) - 16;
        let mut calls = Vec::new();
        for own in split_packets(&words, MOST_WORDS) {
            let piece = self
                .driver
                .lists
                .piece(own.len() as u64 * 4, DATA_ALIGNMENT)?;
            piece.write_words(0, own);
            calls.push(Commands {
                address: piece.address,
                bytes: own.len() as u32 * 4,
                flags: 0,
            });
            self.pieces.push(piece);
        }
        Ok(List {
            calls,
            _pieces: self.pieces,
            _scratch: self.scratch,
        })
    }

    fn command(&mut self, command: &Command) -> Result<(), GpuError> {
        match command {
            Command::BeginRendering(rendering) => self.begin(rendering)?,
            Command::EndRendering => self.rendering = None,
            Command::SetRenderPipeline(pipeline) => {
                if let Some(native) = &pipeline.native {
                    let own = Arc::clone(native_of::<RenderNative>(native)?);
                    self.set_render(own);
                }
            }
            Command::SetComputePipeline(pipeline) => {
                let own = native_of::<ComputeNative>(&pipeline.native)?;
                self.words.list.extend_from_slice(&own.words);
                self.compute = Some(Arc::clone(own));
                self.points[1].is_changed = true;
            }
            Command::SetTable {
                point,
                table,
                address,
            } => {
                if *address != 0 && !self.driver.near.holds(*address) {
                    return Err(GpuError::Invalid("a table outside the memory for tables"));
                }
                let point = self.point(*point);
                if let Some(own) = point.tables.get_mut(usize::from(*table)) {
                    point.is_changed |= *own != *address;
                    *own = *address;
                }
            }
            Command::SetHeaps { .. } => {}
            Command::PushConstants {
                point,
                offset,
                bytes,
            } => {
                let point = self.point(*point);
                let start = usize::from(*offset);
                if let Some(own) = point.constants.get_mut(start..start + bytes.len()) {
                    own.copy_from_slice(bytes);
                }
                point.constants_at = None;
                point.is_changed = true;
            }
            Command::SetVertexBuffer {
                slot,
                range,
                stride,
            } => {
                let slot = usize::from(*slot);
                if slot >= self.vertices.len() {
                    self.vertices.resize(slot + 1, (Range::default(), None));
                }
                self.vertices[slot] = (*range, *stride);
                self.are_vertices_changed = true;
            }
            Command::SetIndexBuffer { range, kind } => {
                self.indices = Some(Indices {
                    range: *range,
                    kind: *kind,
                });
                let code = match kind {
                    IndexKind::Sixteen => 0,
                    IndexKind::ThirtyTwo => 1,
                    IndexKind::Eight => 2,
                };
                match self.generation() {
                    Generation::Gfx9 => self.words.shared_by_index(0x243, 2, code),
                    _ => self.words.packet(packet::INDEX_KIND, &[code]),
                }
            }
            Command::SetViewports { first, viewports } => {
                place_all(&mut self.viewports, *first, viewports);
                self.is_view_changed = true;
            }
            Command::SetScissors { first, scissors } => {
                place_all(&mut self.scissors, *first, scissors);
                self.is_view_changed = true;
            }
            Command::SetDynamic(state) => self.set_dynamic(*state),
            Command::Draw(draw) => self.draw(*draw)?,
            Command::Dispatch { groups } => self.dispatch(*groups)?,
            Command::DispatchIndirect { arguments } => self.dispatch_from(*arguments)?,
            Command::CopyMemory { from, to, bytes } => self.copy(*from, *to, *bytes),
            Command::FillMemory { to, bytes, word } => self.fill(*to, *bytes, *word),
            Command::WriteMemory { to, bytes } => self.write_memory(*to, bytes)?,
            Command::CopyToImage { .. }
            | Command::CopyFromImage { .. }
            | Command::CopyImage { .. } => {
                return Err(GpuError::Invalid("a copy that shaders do"));
            }
            Command::Barrier(barrier) => self.barrier(barrier)?,
            Command::BeginQuery { kind, slot } => queries::begin(self, *kind, *slot),
            Command::EndQuery { kind, slot } => queries::end(self, *kind, *slot),
            Command::ResetQueries { slots } => self.fill(slots.address, slots.bytes, 0),
            Command::ReadQuery {
                kind,
                slot,
                to,
                waits,
            } => queries::read(self, *kind, *slot, *to, *waits)?,
            Command::WriteTime { to, after } => self.write_time(*to, *after),
            Command::WriteEvent { to, word, after } => {
                let _ = after;
                self.release(event::ALL_DONE, 1, *to, (*word).into());
            }
            Command::WaitEvent { at, word, .. } => self.wait(*at, *word, u32::MAX),
            Command::SetPredicate(predicate) => self.set_predicate(*predicate)?,
            Command::BeginLabel(_) | Command::EndLabel => {}
        }
        Ok(())
    }

    fn point(&mut self, point: BindPoint) -> &mut Point {
        &mut self.points[match point {
            BindPoint::Drawing => 0,
            BindPoint::Compute | BindPoint::Rays => 1,
        }]
    }

    /// Whether an address, or none, can be reached by half of it.
    fn low_half(address: u64) -> u32 {
        address as u32
    }

    /// The words that a shader wants, but for those that change with each draw.
    fn user_words(
        &mut self,
        shader: &Loaded,
        point: usize,
        attributes: u64,
        passed: usize,
        groups: [u32; 3],
    ) -> Result<Vec<u32>, GpuError> {
        let data = &shader.compiled.user_data;
        let wants_constants = data.contains(&UserData::PushConstants);
        if wants_constants && self.points[point].constants_at.is_none() {
            let constants = self.points[point].constants;
            self.points[point].constants_at = Some(self.data(&constants)?);
        }
        let own = &self.points[point];
        let scratch = self.scratch.as_ref();
        let scratch = scratch.map_or([0; 2], |held| halves(held.address()));
        let word = |data: &UserData| match *data {
            UserData::Table(number) => {
                let table = own.tables.get(usize::from(number));
                Self::low_half(table.copied().unwrap_or(0))
            }
            UserData::PushConstants => Self::low_half(own.constants_at.unwrap_or(0)),
            UserData::PushConstant(place) => {
                let start = place as usize * 4;
                let bytes = own.constants.get(start..start + 4);
                bytes.map_or(0, |four| {
                    u32::from_le_bytes([four[0], four[1], four[2], four[3]])
                })
            }
            UserData::Attributes => Self::low_half(attributes),
            UserData::BaseVertex | UserData::BaseInstance | UserData::DrawIndex => 0,
            UserData::ViewIndex => self.view_index,
            UserData::WorkgroupCount(axis) => groups[usize::from(axis.min(2))],
            UserData::ScratchLow => scratch[0],
            UserData::ScratchHigh => scratch[1],
            UserData::AttributeRing => Self::low_half(self.driver.ring_entry(passed)),
        };
        Ok(data.iter().map(word).collect())
    }

    fn set_render(&mut self, own: Arc<RenderNative>) {
        let state = &own.state;
        let has = |part: Dynamic| state.dynamic.has(part);
        let current = &mut self.state;
        if !has(Dynamic::LINE_WIDTH) {
            current.line_width = state.raster.line_width.get();
        }
        if !has(Dynamic::DEPTH_BIAS) {
            current.bias = state.raster.bias;
        }
        if !has(Dynamic::BLEND_CONSTANT) {
            current.blend_constant = state.blend_constant.map(Float::get);
        }
        let given = state.depth_stencil;
        let kept = current.depth_stencil;
        let mut next = given;
        if has(Dynamic::DEPTH_TEST) {
            next.depth_compare = kept.depth_compare;
            next.writes_depth = kept.writes_depth;
        }
        if has(Dynamic::DEPTH_BOUNDS) {
            next.depth_bounds = kept.depth_bounds;
        }
        if has(Dynamic::STENCIL_TEST) {
            next.stencil = kept.stencil;
        }
        if let (Some(sides), Some(before)) = (&mut next.stencil, kept.stencil) {
            for (side, before) in sides.iter_mut().zip(before) {
                if has(Dynamic::STENCIL_READ_MASK) {
                    side.read_mask = before.read_mask;
                }
                if has(Dynamic::STENCIL_WRITE_MASK) {
                    side.write_mask = before.write_mask;
                }
                if has(Dynamic::STENCIL_REFERENCE) {
                    side.reference = before.reference;
                }
            }
        }
        if next.stencil.is_none() {
            next.stencil = kept.stencil.map(|sides| {
                sides.map(|side| StencilSide {
                    compare: Compare::Always,
                    on_fail: StencilChange::Keep,
                    on_depth_fail: StencilChange::Keep,
                    on_pass: StencilChange::Keep,
                    ..side
                })
            });
        }
        current.depth_stencil = next;
        if !has(Dynamic::CULL) {
            current.cull = state.raster.cull;
        }
        if !has(Dynamic::FRONT) {
            current.front_is_clockwise = state.raster.front_is_clockwise;
        }
        if !has(Dynamic::TOPOLOGY) {
            current.topology = state.assembly;
        }
        if !has(Dynamic::DISCARDS_ALL) {
            current.discards_all = state.raster.discards_all;
        }
        if !has(Dynamic::RESTART) {
            current.has_restart = state.has_restart;
        }
        if !has(Dynamic::FILL) {
            current.fill = state.raster.fill;
        }
        if !has(Dynamic::WRITTEN_CHANNELS) {
            current.written = own.written;
        }
        if !has(Dynamic::SAMPLE_MASK) {
            current.sample_mask = state.multisampling.mask;
        }
        self.render = Some(own);
        self.is_pipeline_changed = true;
        self.is_state_changed = true;
        self.is_view_changed = true;
        self.are_vertices_changed = true;
        self.points[0].is_changed = true;
    }

    fn set_dynamic(&mut self, state: DynamicState) {
        let own = &mut self.state;
        let mut sides = own.depth_stencil.stencil.unwrap_or_default();
        let mut is_stencil = true;
        match state {
            DynamicState::StencilReadMask([front, back]) => {
                (sides[0].read_mask, sides[1].read_mask) = (front, back);
            }
            DynamicState::StencilWriteMask([front, back]) => {
                (sides[0].write_mask, sides[1].write_mask) = (front, back);
            }
            DynamicState::StencilReference([front, back]) => {
                (sides[0].reference, sides[1].reference) = (front, back);
            }
            _ => is_stencil = false,
        }
        if is_stencil {
            own.depth_stencil.stencil = Some(sides);
        }
        match state {
            DynamicState::LineWidth(width) => own.line_width = width,
            DynamicState::DepthBias(bias) => own.bias = bias,
            DynamicState::BlendConstant(constant) => own.blend_constant = constant,
            DynamicState::DepthBounds(bounds) => {
                own.depth_stencil.depth_bounds = bounds.map(|ends| ends.map(Float::of));
            }
            DynamicState::Cull(cull) => own.cull = cull,
            DynamicState::FrontIsClockwise(is_clockwise) => own.front_is_clockwise = is_clockwise,
            DynamicState::Topology(topology) => own.topology = topology,
            DynamicState::DepthStencil(all) => own.depth_stencil = all,
            DynamicState::DiscardsAll(discards) => own.discards_all = discards,
            DynamicState::HasRestart(has_restart) => own.has_restart = has_restart,
            DynamicState::Fill(fill) => own.fill = fill,
            DynamicState::WrittenChannels(written) => own.written = written,
            DynamicState::SampleMask(mask) => own.sample_mask = mask,
            DynamicState::StencilReadMask(_)
            | DynamicState::StencilWriteMask(_)
            | DynamicState::StencilReference(_) => {}
        }
        self.is_state_changed = true;
        self.is_view_changed = true;
    }

    fn begin(&mut self, rendering: &Rendering) -> Result<(), GpuError> {
        self.view_index = rendering.view_mask.trailing_zeros() % u32::BITS;
        write_targets(&mut self.words, rendering);
        self.rendering = Some(rendering.clone());
        self.is_state_changed = true;
        self.is_view_changed = true;
        self.points[0].is_changed = true;
        self.clear(rendering)
    }

    /// Draws the first colours, depths and stencils.
    fn clear(&mut self, rendering: &Rendering) -> Result<(), GpuError> {
        let Some(clear) = super::clears::clear_of(rendering) else {
            return Ok(());
        };
        let native = self.driver.clear_pipeline(&clear.key)?;
        let before = (
            self.render.take(),
            self.state,
            self.points[0].clone(),
            core::mem::take(&mut self.viewports),
            core::mem::take(&mut self.scissors),
            self.has_predicate,
        );
        self.has_predicate = false;
        self.set_render(native);
        let point = &mut self.points[0];
        for (to, word) in point.constants.chunks_exact_mut(4).zip(&clear.constants) {
            to.copy_from_slice(&word.to_le_bytes());
        }
        point.constants_at = None;
        if let Some(sides) = &mut self.state.depth_stencil.stencil {
            for side in sides {
                side.reference = clear.stencil;
            }
        }
        let area = rendering.area;
        self.viewports = alloc::vec![Viewport {
            x: area.x as f32,
            y: area.y as f32,
            width: area.width as f32,
            height: area.height as f32,
            near: 0.0,
            far: 1.0,
        }];
        self.scissors = alloc::vec![area];
        self.draw(Draw::Vertices {
            vertices: 4,
            instances: rendering.layers.max(1),
            first_vertex: 0,
            first_instance: 0,
        })?;
        let (render, state, point, viewports, scissors, has_predicate) = before;
        self.state = state;
        self.points[0] = point;
        self.points[0].is_changed = true;
        self.viewports = viewports;
        self.scissors = scissors;
        self.has_predicate = has_predicate;
        self.render = render;
        self.is_pipeline_changed = true;
        self.is_state_changed = true;
        self.is_view_changed = true;
        self.are_vertices_changed = true;
        Ok(())
    }

    fn write_view(&mut self, native: &RenderNative) {
        const LARGEST: f32 = 32767.0;
        let area = self.rendering.as_ref().map_or(
            Rectangle {
                x: 0,
                y: 0,
                width: 16384,
                height: 16384,
            },
            |rendering| rendering.area,
        );
        let is_twelve = self.words.is_twelve();
        let raster = &native.state.raster;
        let none = Viewport {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            near: 0.0,
            far: 1.0,
        };
        let count = match native.vertex_facts.has_viewport {
            true => self.viewports.len().clamp(1, MOST_VIEWPORTS),
            false => 1,
        };
        let mut guard = [LARGEST; 2];
        for number in 0..count {
            let own = self.viewports.get(number).copied().unwrap_or(none);
            let scale = [own.width / 2.0, own.height / 2.0];
            let centre = [own.x + scale[0], own.y + scale[1]];
            let (deep, start) = match raster.has_negative_depth {
                true => ((own.far - own.near) / 2.0, (own.far + own.near) / 2.0),
                false => (own.far - own.near, own.near),
            };
            for axis in 0..2 {
                let room = (LARGEST - centre[axis].abs()) / scale[axis].abs().max(0.5);
                guard[axis] = guard[axis].min(room.max(1.0));
            }
            let transform = [scale[0], centre[0], scale[1], centre[1], deep, start];
            let transform = transform.map(f32::to_bits);
            let ends = [own.near.min(own.far), own.near.max(own.far)].map(f32::to_bits);
            let number = number as u16;
            if is_twelve {
                let mut all = [0; 8];
                all[..6].copy_from_slice(&transform);
                all[6..].copy_from_slice(&ends);
                self.words.drawing(Drawing::same(0x10F + 8 * number), &all);
            } else {
                self.words
                    .drawing(Drawing::same(0x10F + 6 * number), &transform);
                self.words.drawing(Drawing::same(0xB4 + 2 * number), &ends);
            }
            let scissor = self.scissors.get(usize::from(number)).copied();
            let corners = overlap(area, scissor.unwrap_or(area));
            let words = match (corners, is_twelve) {
                (Some([left, top, right, bottom]), true) => {
                    [left | top << 16, right - 1 | (bottom - 1) << 16]
                }
                (Some([left, top, right, bottom]), false) => {
                    [left | top << 16 | 1 << 31, right | bottom << 16]
                }
                (None, true) => [1 | 1 << 16, 0],
                (None, false) => [1 | 1 << 16 | 1 << 31, 1 | 1 << 16],
            };
            self.words.drawing(Drawing::same(0x94 + 2 * number), &words);
        }
        let is_area = !matches!(
            self.state.topology,
            Assembly::Points | Assembly::Lines | Assembly::LineStrip | Assembly::LineLoop
        ) && self.state.fill == Fill::Solid;
        let discard = guard.map(|room| if is_area { 1.0 } else { room });
        let words = [guard[1], discard[1], guard[0], discard[0]].map(f32::to_bits);
        self.words.drawing(Drawing(0x2FA, 0x10B), &words);
    }

    fn write_state(&mut self, native: &RenderNative) {
        let own = self.state;
        let given = &native.state;
        let raster = &given.raster;
        let generation = self.generation();
        const DIRECT3D_SPACE: u32 = 1 << 19;
        const DISCARDS: u32 = 1 << 22;
        const LINEAR_CLIPS: u32 = 1 << 24;
        const KEEPS_NEAR_AND_FAR: u32 = 0b11 << 26;
        let clip = LINEAR_CLIPS
            | if raster.has_negative_depth {
                0
            } else {
                DIRECT3D_SPACE
            }
            | if own.discards_all { DISCARDS } else { 0 }
            | if raster.clips_depth {
                0
            } else {
                KEEPS_NEAR_AND_FAR
            };
        self.words.drawing(Drawing::same(0x204), &[clip]);
        let culls = match own.cull {
            Cull::None => 0,
            Cull::Front => 1,
            Cull::Back => 2,
            Cull::Both => 3,
        };
        let (fills, shape) = match own.fill {
            Fill::Solid => (0, 2),
            Fill::Lines => (1, 1),
            Fill::Points => (1, 0),
        };
        let has_bias = if own.bias.is_some() { 0b111 } else { 0 };
        const KEEPS_QUADS: u32 = 1 << 24;
        let keeps = match generation {
            Generation::Gfx9 | Generation::Gfx12 => 0,
            _ if fills != 0 => KEEPS_QUADS,
            _ => 0,
        };
        let sides = culls
            | u32::from(own.front_is_clockwise) << 2
            | fills << 3
            | shape << 5
            | shape << 8
            | has_bias << 11
            | u32::from(raster.provokes_last) << 19
            | keeps;
        self.words.drawing(Drawing(0x205, 0x207), &[sides]);
        let half_width = rounded_down(own.line_width * 8.0).clamp(1, 0xFFFF);
        self.words.drawing(Drawing::same(0x282), &[half_width]);
        if let Some(bias) = own.bias {
            let depth = given
                .depth_format
                .and_then(|format| depth_format(format, generation));
            let (_, bits, is_float) = depth.unwrap_or((0, 24, false));
            let counts = 0u32.wrapping_sub(bits.into()) & 0xFF | u32::from(is_float) << 8;
            let slope = (bias.slope.get() * 16.0).to_bits();
            let constant = bias.constant.get().to_bits();
            let clamp = bias.clamp.get().to_bits();
            let words = [counts, clamp, slope, constant, slope, constant];
            self.words.drawing(Drawing::same(0x2DE), &words);
        }
        self.write_depth_state(&own.depth_stencil);
        let constant = own.blend_constant.map(f32::to_bits);
        self.words.drawing(Drawing::same(0x105), &constant);
        let written = own.written & native.written;
        self.words.drawing(Drawing(0x8E, 0x214), &[written]);
        self.write_samples(native, own.sample_mask);
        let shape = match own.topology {
            Assembly::Points => 1,
            Assembly::Lines => 2,
            Assembly::LineStrip => 3,
            Assembly::Triangles => 4,
            Assembly::TriangleFan => 5,
            Assembly::TriangleStrip => 6,
            Assembly::LinesAdjacency => 10,
            Assembly::LineStripAdjacency => 11,
            Assembly::TrianglesAdjacency => 12,
            Assembly::TriangleStripAdjacency => 13,
            Assembly::LineLoop => 18,
            Assembly::Quads => 19,
            Assembly::QuadStrip => 20,
            Assembly::Patches(_) => 1,
        };
        match generation {
            Generation::Gfx9 => self.words.shared(0x242, &[shape]),
            _ => self.words.shared_by_index(0x242, 1, shape),
        }
        self.words.shared(0x24B, &[own.has_restart.into()]);
        self.write_counting();
    }

    fn write_depth_state(&mut self, own: &DepthStencil) {
        let change = |change: StencilChange| match change {
            StencilChange::Keep => 0,
            StencilChange::Zero => 1,
            StencilChange::Replace => 3,
            StencilChange::IncreaseToMost => 5,
            StencilChange::DecreaseToZero => 6,
            StencilChange::Invert => 7,
            StencilChange::Increase => 8,
            StencilChange::Decrease => 9,
        };
        let mut control = 0;
        if let Some(compare) = own.depth_compare {
            control |= 1 << 1 | u32::from(own.writes_depth) << 2 | compare_code(compare) << 4;
        }
        if let Some(bounds) = own.depth_bounds {
            control |= 1 << 3;
            let ends = bounds.map(|end| end.get().to_bits());
            self.words.drawing(Drawing(0x8, 0x14), &ends);
        }
        if let Some([front, back]) = own.stencil {
            control |=
                1 | 1 << 7 | compare_code(front.compare) << 8 | compare_code(back.compare) << 20;
            let changes = [
                front.on_fail,
                front.on_pass,
                front.on_depth_fail,
                back.on_fail,
                back.on_pass,
                back.on_depth_fail,
            ];
            let changes = changes
                .into_iter()
                .enumerate()
                .fold(0, |all, (place, own)| all | change(own) << (4 * place));
            self.words.drawing(Drawing(0x10B, 0x1D), &[changes]);
            const BY_ONE: u32 = 1;
            if self.words.is_twelve() {
                let both = |part: fn(&StencilSide) -> u8| {
                    u32::from(part(&front)) | u32::from(part(&back)) << 8
                };
                let words = [
                    both(|side| side.reference),
                    BY_ONE | BY_ONE << 8,
                    both(|side| side.read_mask),
                    both(|side| side.write_mask),
                ];
                self.words.drawing(Drawing::same(0x22), &words);
            } else {
                let words = [front, back].map(|side| {
                    u32::from(side.reference)
                        | u32::from(side.read_mask) << 8
                        | u32::from(side.write_mask) << 16
                        | BY_ONE << 24
                });
                self.words.drawing(Drawing::same(0x10C), &words);
            }
        }
        self.words.drawing(Drawing(0x200, 0x1C), &[control]);
    }

    /// The places of samples in a pixel, how many there are and which count.
    fn write_samples(&mut self, native: &RenderNative, mask: u32) {
        const TWO: &[[i8; 2]] = &[[4, 4], [-4, -4]];
        const FOUR: &[[i8; 2]] = &[[-2, -6], [6, -2], [-6, 2], [2, 6]];
        const EIGHT: &[[i8; 2]] = &[
            [1, -3],
            [-1, 3],
            [5, 1],
            [-3, -5],
            [-5, 5],
            [-7, -1],
            [3, 7],
            [7, -7],
        ];
        let own = &native.state.multisampling;
        let count = own.samples.clamp(1, 8);
        let log = count.ilog2();
        let mut places = [[0i8; 2]; 16];
        let usual = match count {
            2 => TWO,
            4 => FOUR,
            8 => EIGHT,
            _ => &[],
        };
        places[..usual.len()].copy_from_slice(usual);
        if let Some(chosen) = &own.places {
            for (to, from) in places.iter_mut().zip(chosen) {
                *to = from.map(|side| side.min(15) as i8 - 8);
            }
        }
        let nibble = |side: i8| u32::from(side as u8 & 0xF);
        let four: [u32; 4] = core::array::from_fn(|word| {
            (0..4).fold(0, |all, place| {
                let [x, y] = places[word * 4 + place];
                all | (nibble(x) | nibble(y) << 4) << (8 * place)
            })
        });
        let pixels: [u32; 16] = core::array::from_fn(|word| four[word % 4]);
        self.words.drawing(Drawing::same(0x2FE), &pixels);
        let far = |place: &[i8; 2]| {
            let [x, y] = place.map(|side| u32::from(side.unsigned_abs()));
            x.max(y)
        };
        let farthest = places[..count as usize].iter().map(far).max().unwrap_or(0);
        let mut order: Vec<u32> = (0..count).collect();
        order.sort_by_key(|&sample| {
            let [x, y] = places[sample as usize].map(i32::from);
            x * x + y * y
        });
        let nearest = (0..8).fold(0, |all, place| {
            all | order[place % order.len()] << (4 * place)
        });
        self.words
            .drawing(Drawing(0x2F5, 0x2FC), &[nearest, nearest]);
        let is_late = self.words.is_twelve();
        let shaded = own.shades_samples.map_or(1, |part| {
            let wanted = (part.get().clamp(0.0, 1.0) * count as f32) as u32;
            wanted.max(1).next_power_of_two()
        });
        let shaded = shaded.ilog2();
        const SAMPLED: u32 = 1;
        const SCISSORS: u32 = 1 << 1;
        let many = if count > 1 { SAMPLED } else { 0 };
        self.words.drawing(Drawing::same(0x292), &[many | SCISSORS]);
        const WALKS: u32 = 1 << 2 | 1 << 3 | 1 << 7 | 1 << 8;
        const ENDS_VECTORS: u32 = 1 << 25 | 1 << 26;
        const ENGINES_DISCARD: u32 = 1 << 17;
        let fence = 3 << 4;
        let by_sample = u32::from(shaded > 0) << 16;
        let walk = WALKS | fence | ENDS_VECTORS | ENGINES_DISCARD | by_sample;
        self.words.drawing(Drawing::same(0x293), &[walk]);
        let config = match is_late {
            true => log | log << 20 | shaded << 30,
            false => log | farthest << 13 | log << 20,
        };
        self.words.drawing(Drawing::same(0x2F8), &[config]);
        if is_late {
            self.words.drawing(Drawing::same(0x317), &[farthest]);
        }
        const SMOOTH: u32 = 1 << 9 | 1 << 11;
        const DIAMONDS: u32 = 1 << 12;
        let lines = match native.state.raster.has_smooth_lines && count > 1 {
            true => SMOOTH,
            false => DIAMONDS,
        };
        self.words.drawing(Drawing::same(0x2F7), &[lines]);
        const ANCHORED: u32 = 1 << 20 | 1 << 16;
        let quality = match is_late {
            true => ANCHORED | log << 8 | log << 12,
            false => ANCHORED | 1 << 17 | log | shaded << 4 | log << 8 | log << 12,
        };
        self.words.drawing(Drawing(0x201, 0x1E), &[quality]);
        const DITHERS: u32 = 3 << 8 | 1 << 10 | 2 << 14 | 1 << 16;
        let covers = u32::from(own.alpha_covers);
        self.words
            .drawing(Drawing(0x2DC, 0x1F), &[covers | DITHERS]);
        let mask = mask & 0xFFFF;
        self.words
            .drawing(Drawing::same(0x30E), &[mask | mask << 16; 2]);
    }

    /// Has the depth units count samples while a query wants them.
    fn write_counting(&mut self) {
        const EXACT: u32 = 1 << 1;
        const NOT_ROUGHLY: u32 = 1 << 2;
        const EVEN_AND_ODD: u32 = 1 << 24 | 1 << 28;
        const PASSED: u32 = 1 << 8;
        const NOTHING: u32 = 1;
        let own = self.state_samples();
        let is_twelve = self.words.is_twelve();
        let control = match (self.counts_samples, self.generation()) {
            (0, Generation::Gfx9 | Generation::Gfx10 | Generation::Gfx10_3) => NOTHING,
            (0, _) => 0,
            (_, Generation::Gfx9) => EXACT | EVEN_AND_ODD | PASSED | own << 4,
            _ if is_twelve => EXACT | NOT_ROUGHLY | EVEN_AND_ODD | PASSED,
            _ => EXACT | NOT_ROUGHLY | EVEN_AND_ODD | PASSED | own << 4,
        };
        self.words.drawing(Drawing(1, 0x18), &[control]);
    }

    fn state_samples(&self) -> u32 {
        self.render.as_ref().map_or(0, |native| {
            native.state.multisampling.samples.max(1).ilog2()
        })
    }

    pub(super) fn count_samples(&mut self, starts: bool) {
        match starts {
            true => self.counts_samples += 1,
            false => self.counts_samples = self.counts_samples.saturating_sub(1),
        }
        self.write_counting();
    }

    /// The descriptors of the attributes that a draw fetches.
    fn attribute_table(&mut self, native: &RenderNative) -> Result<u64, GpuError> {
        let generation = self.generation();
        let has_strides = native.state.dynamic.has(Dynamic::STRIDES);
        let mut words = Vec::with_capacity(native.attributes.len() * 4);
        for own in &native.attributes {
            let (range, stride) = self
                .vertices
                .get(usize::from(own.buffer))
                .copied()
                .unwrap_or_default();
            let stride = match has_strides {
                true => stride.unwrap_or(own.stride),
                false => own.stride,
            };
            let address = range.address + u64::from(own.offset);
            let bytes = range.bytes.saturating_sub(own.offset.into());
            let bytes = bytes.min(u32::MAX.into()) as u32;
            let records = match stride {
                0 => bytes,
                _ if bytes < own.format.bytes => 0,
                _ => (bytes - own.format.bytes) / stride + 1,
            };
            let end = buffer_end(own.format.code, own.format.places, stride != 0, generation);
            let [low, high] = halves(address);
            words.extend([low, high | (stride & 0x3FFF) << 16, records, end]);
        }
        if words.is_empty() {
            return Ok(0);
        }
        self.data_words(&words)
    }

    /// Writes all that has changed since the last draw.
    fn prepare_draw(&mut self) -> Result<Option<Arc<RenderNative>>, GpuError> {
        let Some(native) = self.render.clone() else {
            return Ok(None);
        };
        if core::mem::take(&mut self.is_pipeline_changed) {
            self.words.list.extend_from_slice(&native.words);
        }
        if core::mem::take(&mut self.is_state_changed) {
            self.write_state(&native);
        }
        if core::mem::take(&mut self.is_view_changed) {
            self.write_view(&native);
        }
        let are_vertices_changed = core::mem::take(&mut self.are_vertices_changed);
        if core::mem::take(&mut self.points[0].is_changed) || are_vertices_changed {
            let attributes = self.attribute_table(&native)?;
            let first = vertex_user_data(self.generation());
            let passed = native.passed_count();
            let words = self.user_words(&native.vertex, 0, attributes, passed, [0; 3])?;
            if !words.is_empty() {
                self.words.shader(first, &words);
            }
            let place = |wanted: UserData| {
                let data = &native.vertex.compiled.user_data;
                let own = data.iter().position(|data| *data == wanted);
                own.map(|own| first + own as u32)
            };
            self.places = DrawPlaces {
                base_vertex: place(UserData::BaseVertex),
                base_instance: place(UserData::BaseInstance),
                draw_index: place(UserData::DrawIndex),
            };
            if let Some(fragment) = &native.fragment {
                let words = self.user_words(fragment, 0, 0, 0, [0; 3])?;
                if !words.is_empty() {
                    self.words.shader(FRAGMENT_USER_DATA, &words);
                }
            }
        }
        Ok(Some(native))
    }

    fn give_draw(&mut self, base_vertex: u32, base_instance: u32) {
        let DrawPlaces {
            base_vertex: vertex,
            base_instance: instance,
            draw_index,
        } = self.places;
        for (place, word) in [
            (vertex, base_vertex),
            (instance, base_instance),
            (draw_index, 0),
        ] {
            if let Some(place) = place {
                self.words.shader(place, &[word]);
            }
        }
    }

    fn draw(&mut self, draw: Draw) -> Result<(), GpuError> {
        const FROM_MEMORY: u32 = 0;
        const COUNTED_UP: u32 = 2;
        if self.prepare_draw()?.is_none() {
            return Ok(());
        }
        let flags = u32::from(self.has_predicate);
        match draw {
            Draw::Vertices {
                vertices,
                instances,
                first_vertex,
                first_instance,
            } => {
                if vertices == 0 || instances == 0 {
                    return Ok(());
                }
                self.give_draw(first_vertex, first_instance);
                self.words.packet(packet::INSTANCES, &[instances]);
                self.words
                    .packet_with(packet::DRAW_VERTICES, flags, &[vertices, COUNTED_UP]);
            }
            Draw::Indices {
                indices,
                instances,
                first_index,
                base_vertex,
                first_instance,
            } => {
                let Some(own) = &self.indices else {
                    return Ok(());
                };
                if indices == 0 || instances == 0 {
                    return Ok(());
                }
                let bytes = u64::from(own.kind.bytes());
                let all = own.range.bytes / bytes;
                let left = all.saturating_sub(first_index.into()).min(u32::MAX.into());
                let [low, high] = halves(own.range.address + u64::from(first_index) * bytes);
                self.give_draw(base_vertex as u32, first_instance);
                self.words.packet(packet::INSTANCES, &[instances]);
                self.words.packet_with(
                    packet::DRAW_INDICES,
                    flags,
                    &[left as u32, low, high, indices, FROM_MEMORY],
                );
            }
            Draw::Indirect {
                arguments,
                stride,
                count,
                has_indices,
            } => self.draw_from(arguments, stride, count, has_indices),
            Draw::Meshes { .. } | Draw::IndirectMeshes { .. } => {
                return Err(GpuError::Invalid(
                    "a draw of meshes that wasn't written out",
                ));
            }
        }
        if self.places.draw_index.is_some() || matches!(draw, Draw::Indirect { .. }) {
            self.points[0].is_changed = true;
        }
        Ok(())
    }

    fn draw_from(&mut self, arguments: u64, stride: u32, count: DrawCount, has_indices: bool) {
        const DRAWS: u32 = 1;
        let [low, high] = halves(arguments);
        self.words.packet(packet::SET_BASE, &[DRAWS, low, high]);
        let (operation, source, own_bytes) = match has_indices {
            true => {
                let Some(own) = &self.indices else { return };
                let [low, high] = halves(own.range.address);
                let all = own.range.bytes / u64::from(own.kind.bytes());
                let all = all.min(u32::MAX.into()) as u32;
                self.words.packet(packet::INDEX_BASE, &[low, high]);
                self.words.packet(packet::INDEX_BYTES, &[all]);
                (packet::DRAW_INDICES_FROM_MEMORY, 0, 20)
            }
            false => (packet::DRAW_FROM_MEMORY, 2, 16),
        };
        /// A register that no shader here reads, for numbers that this one doesn't want.
        const UNREAD: u32 = 31;
        let unread = vertex_user_data(self.generation()) + UNREAD;
        let DrawPlaces {
            base_vertex,
            base_instance,
            draw_index,
        } = self.places;
        let index = draw_index.map_or(0, |place| place | 1 << 31);
        const COUNT_IN_MEMORY: u32 = 1 << 30;
        let (more, most, [count_low, count_high]) = match count {
            DrawCount::Known(count) => (0, count, [0; 2]),
            DrawCount::At { address, most } => (COUNT_IN_MEMORY, most, halves(address)),
        };
        if most == 0 {
            return;
        }
        let stride = if stride == 0 { own_bytes } else { stride };
        let flags = u32::from(self.has_predicate);
        self.words.packet_with(
            operation,
            flags,
            &[
                0,
                base_vertex.unwrap_or(unread),
                base_instance.unwrap_or(unread),
                index | more,
                most,
                count_low,
                count_high,
                stride,
                source,
            ],
        );
    }

    /// Writes the words of a compute shader, and says how the workgroups are started.
    fn prepare_dispatch(&mut self, groups: Option<[u32; 3]>) -> Result<Option<u32>, GpuError> {
        const RUNS: u32 = 1;
        const FROM_ZERO: u32 = 1 << 2;
        const IN_ORDER: u32 = 1 << 6;
        const SMALL_WAVES: u32 = 1 << 15;
        let Some(native) = self.compute.clone() else {
            return Ok(None);
        };
        let data = &native.shader.compiled.user_data;
        let wants_counts = data
            .iter()
            .any(|data| matches!(data, UserData::WorkgroupCount(_)));
        if core::mem::take(&mut self.points[1].is_changed) || wants_counts {
            let given = groups.unwrap_or([0; 3]);
            let words = self.user_words(&native.shader, 1, 0, 0, given)?;
            if !words.is_empty() {
                self.words.shader(compute::USER_DATA, &words);
            }
        }
        Ok(Some(match self.generation() {
            Generation::Gfx9 => RUNS | FROM_ZERO | IN_ORDER,
            _ => RUNS | FROM_ZERO | IN_ORDER | SMALL_WAVES,
        }))
    }

    /// What a packet that starts workgroups has in its first word.
    fn dispatch_flags(&self) -> u32 {
        const COMPUTES: u32 = 1 << 1;
        COMPUTES | u32::from(self.has_predicate && !self.words.is_compute)
    }

    /// Has the next words, `count` of them, run only where the predicate says so.
    fn run_if(&mut self, count: u32) {
        if let Some(runs) = self.runs {
            let [low, high] = halves(runs);
            self.words.packet(packet::RUN_IF, &[low, high, 0, count]);
        }
    }

    fn dispatch(&mut self, groups: [u32; 3]) -> Result<(), GpuError> {
        if groups.contains(&0) {
            return Ok(());
        }
        let Some(start) = self.prepare_dispatch(Some(groups))? else {
            return Ok(());
        };
        let flags = self.dispatch_flags();
        self.run_if(5);
        let [x, y, z] = groups;
        self.words
            .packet_with(packet::DISPATCH, flags, &[x, y, z, start]);
        Ok(())
    }

    fn dispatch_from(&mut self, arguments: u64) -> Result<(), GpuError> {
        let Some(start) = self.prepare_dispatch(None)? else {
            return Ok(());
        };
        let native = self.compute.clone();
        let data = native
            .iter()
            .flat_map(|native| &native.shader.compiled.user_data);
        for (place, data) in (0..).zip(data) {
            if let UserData::WorkgroupCount(axis) = data {
                let from = arguments + u64::from(*axis) * 4;
                self.words
                    .shader_from_memory(compute::USER_DATA + place, from);
            }
        }
        let flags = self.dispatch_flags();
        let [low, high] = halves(arguments);
        if self.words.is_compute {
            self.run_if(4);
            self.words
                .packet_with(packet::DISPATCH_FROM_MEMORY, flags, &[low, high, start]);
        } else {
            const DISPATCHES: u32 = 1;
            const COMPUTES: u32 = 1 << 1;
            self.words
                .packet_with(packet::SET_BASE, COMPUTES, &[DISPATCHES, low, high]);
            self.words
                .packet_with(packet::DISPATCH_FROM_MEMORY, flags, &[0, start]);
        }
        self.points[1].is_changed = true;
        Ok(())
    }

    /// The most bytes that one packet copies.
    const MOST_COPIED: u64 = 1 << 21;

    fn copy_engine(&mut self, source: u32, [low, high]: [u32; 2], to: u64, bytes: u32, last: bool) {
        const TO_CACHE: u32 = 3 << 20;
        const WAITS: u32 = 1 << 31;
        let waits = if last { WAITS } else { 0 };
        let [to_low, to_high] = halves(to);
        let control = source << 29 | TO_CACHE | waits;
        self.words
            .packet(packet::COPY, &[control, low, high, to_low, to_high, bytes]);
    }

    fn copy(&mut self, from: u64, to: u64, bytes: u64) {
        const FROM_CACHE: u32 = 3;
        let mut done = 0;
        while done < bytes {
            let own = (bytes - done).min(Self::MOST_COPIED);
            let is_last = done + own == bytes;
            self.copy_engine(
                FROM_CACHE,
                halves(from + done),
                to + done,
                own as u32,
                is_last,
            );
            done += own;
        }
    }

    pub(super) fn fill(&mut self, to: u64, bytes: u64, word: u32) {
        const FROM_PACKET: u32 = 2;
        let mut done = 0;
        while done < bytes {
            let own = (bytes - done).min(Self::MOST_COPIED);
            let is_last = done + own == bytes;
            self.copy_engine(FROM_PACKET, [word, 0], to + done, own as u32, is_last);
            done += own;
        }
    }

    pub(super) fn write_words(&mut self, to: u64, values: &[u32]) {
        const TO_MEMORY: u32 = 5 << 8;
        const CONFIRMED: u32 = 1 << 20;
        const MOST_WORDS: usize = 1 << 12;
        for (part, own) in (0..).zip(values.chunks(MOST_WORDS)) {
            let [low, high] = halves(to + part * MOST_WORDS as u64 * 4);
            let mut words = alloc::vec![TO_MEMORY | CONFIRMED, low, high];
            words.extend_from_slice(own);
            self.words.packet(packet::WRITE, &words);
        }
    }

    fn write_memory(&mut self, to: u64, bytes: &Bytes) -> Result<(), GpuError> {
        if to.is_multiple_of(4) && bytes.len().is_multiple_of(4) {
            let words: Vec<u32> = bytes
                .chunks_exact(4)
                .map(|four| u32::from_le_bytes([four[0], four[1], four[2], four[3]]))
                .collect();
            self.write_words(to, &words);
            return Ok(());
        }
        let from = self.data(bytes)?;
        self.copy(from, to, bytes.len() as u64);
        Ok(())
    }

    pub(super) fn event(&mut self, event: u32) {
        self.words.packet(packet::EVENT, &[event]);
    }

    /// Has the engine write what it counts to memory.
    pub(super) fn event_to(&mut self, event: u32, to: u64) {
        let [low, high] = halves(to);
        self.words.packet(packet::EVENT, &[event, low, high]);
    }

    /// Writes once all before is done: a word (1), two (2) or the time (3).
    pub(super) fn release(&mut self, event: u32, what: u32, to: u64, value: u64) {
        let caches = match (event, self.generation()) {
            (event::TARGETS_WRITTEN, Generation::Gfx9) => 0,
            (event::TARGETS_WRITTEN, Generation::Gfx12) => 1 << 22,
            (event::TARGETS_WRITTEN, _) => 1 << 12 | 1 << 13 | 1 << 22,
            _ => 0,
        };
        let [low, high] = halves(to);
        let [value_low, value_high] = halves(value);
        let words = [
            event | caches,
            what << 29,
            low,
            high,
            value_low,
            value_high,
            0,
        ];
        self.words.packet(packet::RELEASE, &words);
    }

    /// Waits until the bits of a word are as they should be.
    pub(super) fn wait(&mut self, at: u64, word: u32, mask: u32) {
        const IS_EQUAL: u32 = 3;
        const IN_MEMORY: u32 = 1 << 4;
        const OFTEN: u32 = 4;
        let [low, high] = halves(at);
        let words = [IS_EQUAL | IN_MEMORY, low, high, word, mask, OFTEN];
        self.words.packet(packet::WAIT, &words);
    }

    /// Lets shaders see what is new in memory.
    fn acquire(&mut self, reads_code: bool, writes_back: bool) {
        const POLL: u32 = 10;
        let everything = [u32::MAX, 0xFF_FFFF, 0, 0, POLL];
        let generation = self.generation();
        if generation == Generation::Gfx9 {
            const CONSTANTS: u32 = 1 << 27;
            const FIRST_LEVEL: u32 = 1 << 22;
            const CODE: u32 = 1 << 29;
            const WRITES_BACK: u32 = 1 << 18;
            let mut caches = CONSTANTS | FIRST_LEVEL;
            caches |= if reads_code { CODE } else { 0 };
            caches |= if writes_back { WRITES_BACK } else { 0 };
            let mut words = alloc::vec![caches];
            words.extend(everything);
            self.words.packet(packet::ACQUIRE, &words);
            return;
        }
        const CONSTANTS: u32 = 1 << 7;
        const VECTORS: u32 = 1 << 8;
        const ARRAYS: u32 = 1 << 9;
        const WRITES_BACK: u32 = 1 << 15;
        let mut caches = CONSTANTS | VECTORS | u32::from(reads_code);
        caches |= if generation < Generation::Gfx12 {
            ARRAYS
        } else {
            0
        };
        caches |= if writes_back { WRITES_BACK } else { 0 };
        let mut words = alloc::vec![0];
        words.extend(everything);
        words.push(caches);
        self.words.packet(packet::ACQUIRE, &words);
    }

    pub(super) fn barrier(&mut self, barrier: &Barrier) -> Result<(), GpuError> {
        let Barrier {
            from,
            to,
            written,
            read,
            ..
        } = *barrier;
        let draws = !self.words.is_compute;
        let targets = Caches::COLOUR | Caches::DEPTH;
        let ends_targets = written.has_any(targets) || from.has_any(Stages::COLOUR | Stages::DEPTH);
        if draws && ends_targets {
            let (address, value) = match self.fence {
                Some((address, value)) => (address, value + 1),
                None => {
                    let address = self.data_words(&[0])?;
                    self.write_words(address, &[0]);
                    (address, 1)
                }
            };
            self.fence = Some((address, value));
            self.release(event::TARGETS_WRITTEN, 1, address, value.into());
            self.wait(address, value, u32::MAX);
        } else if draws {
            if from.has_any(Stages::FRAGMENTS) {
                self.event(event::FRAGMENTS_DONE);
            } else if from.has_any(Stages::VERTICES) {
                self.event(event::VERTICES_DONE);
            }
        }
        let computes = Stages::COMPUTE | Stages::BUILD | Stages::COPY;
        if from.has_any(computes) {
            self.event(event::COMPUTE_DONE);
        }
        let reads_shaders = Caches::CONSTANTS | Caches::SAMPLED | Caches::STORAGE | Caches::COPY;
        let for_machine = read.has_any(Caches::MACHINE | Caches::SHOWN);
        if read.has_any(reads_shaders) || for_machine {
            self.acquire(false, for_machine);
        }
        let early = Stages::ARGUMENTS | Stages::INDICES | Stages::PREDICATE;
        if draws && to.has_any(early) {
            self.words.packet(packet::FETCHER_WAITS, &[0]);
        }
        Ok(())
    }

    fn write_time(&mut self, to: u64, after: Stages) {
        const THE_TIME: u32 = 3;
        if after == Stages::ARGUMENTS || after == Stages::default() {
            const FROM_CLOCK: u32 = 9;
            const TO_MEMORY: u32 = 5 << 8;
            const TWO_WORDS: u32 = 1 << 16;
            const CONFIRMED: u32 = 1 << 20;
            let [low, high] = halves(to);
            let control = FROM_CLOCK | TO_MEMORY | TWO_WORDS | CONFIRMED;
            self.words
                .packet(packet::COPY_WORD, &[control, 0, 0, low, high]);
        } else {
            self.release(event::ALL_DONE, THE_TIME, to, 0);
        }
    }

    fn set_predicate(&mut self, predicate: Option<Predicate>) -> Result<(), GpuError> {
        let Some(Predicate {
            address,
            runs_at_zero,
        }) = predicate
        else {
            if self.has_predicate && !self.words.is_compute {
                self.words.packet(packet::PREDICATE, &[0, 0, 0]);
            }
            self.has_predicate = false;
            self.runs = None;
            return Ok(());
        };
        self.has_predicate = true;
        if !self.words.is_compute {
            const NUMBER_OF_64_BITS: u32 = 3 << 16;
            const RUNS_AT_OTHERS: u32 = 1 << 8;
            let runs = if runs_at_zero { 0 } else { RUNS_AT_OTHERS };
            let [low, high] = halves(address);
            self.words
                .packet(packet::PREDICATE, &[NUMBER_OF_64_BITS | runs, low, high]);
            return Ok(());
        }
        let runs = self.data_words(&[0])?;
        self.write_words(runs, &[runs_at_zero.into()]);
        const WORDS_OF_A_WRITE: u32 = 5;
        for half in [address, address + 4] {
            let [low, high] = halves(half);
            self.words
                .packet(packet::RUN_IF, &[low, high, 0, WORDS_OF_A_WRITE]);
            self.write_words(runs, &[(!runs_at_zero).into()]);
        }
        self.runs = Some(runs);
        Ok(())
    }

    /// Runs a compute shader of ours, and leaves what the program had bound.
    pub(super) fn run_own(
        &mut self,
        native: &Arc<ComputeNative>,
        constants: &[u32],
    ) -> Result<(), GpuError> {
        let before = (self.compute.take(), self.points[1].clone());
        let predicate = (self.has_predicate, self.runs.take());
        self.has_predicate = false;
        self.words.list.extend_from_slice(&native.words);
        self.compute = Some(Arc::clone(native));
        let point = &mut self.points[1];
        for (to, word) in point.constants.chunks_exact_mut(4).zip(constants) {
            to.copy_from_slice(&word.to_le_bytes());
        }
        point.constants_at = None;
        point.is_changed = true;
        self.dispatch([1; 3])?;
        (self.has_predicate, self.runs) = predicate;
        (self.compute, self.points[1]) = before;
        self.points[1].is_changed = true;
        if let Some(own) = &self.compute {
            self.words.list.extend_from_slice(&own.words);
        }
        Ok(())
    }

    pub(super) fn driver(&self) -> &'a AmdDriver {
        self.driver
    }
}

fn place_all<T: Copy + Default>(all: &mut Vec<T>, first: u32, own: &[T]) {
    let end = first as usize + own.len();
    if all.len() < end {
        all.resize(end, T::default());
    }
    all[first as usize..end].copy_from_slice(own);
}

/// The corners of what two rectangles share: left, top, right and bottom.
fn overlap(a: Rectangle, b: Rectangle) -> Option<[u32; 4]> {
    const LARGEST: i64 = 16384;
    let end = |start: i32, size: u32| (i64::from(start) + i64::from(size)).clamp(0, LARGEST);
    let left = a.x.max(b.x).max(0) as u32;
    let top = a.y.max(b.y).max(0) as u32;
    let right = end(a.x, a.width).min(end(b.x, b.width)) as u32;
    let bottom = end(a.y, a.height).min(end(b.y, b.height)) as u32;
    (left < right && top < bottom).then_some([left, top, right, bottom])
}

/// Cuts a list between packets into parts of at most so many words.
fn split_packets(words: &[u32], most: usize) -> Vec<&[u32]> {
    let mut parts = Vec::new();
    let (mut start, mut at) = (0, 0);
    while at < words.len() {
        let mut length = (words[at] >> 16 & 0x3FFF) as usize + 2;
        if words[at] >> 8 & 0xFF == packet::RUN_IF {
            length += words[at + 4] as usize;
        }
        if at + length - start > most {
            parts.push(&words[start..at]);
            start = at;
        }
        at += length;
    }
    if start < words.len() {
        parts.push(&words[start..]);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_overlap_in_what_both_have() {
        let own = |x, y, width, height| Rectangle {
            x,
            y,
            width,
            height,
        };
        let shared = overlap(own(-10, 5, 30, 20), own(10, 0, 100, 10));
        assert_eq!(shared, Some([10, 5, 20, 10]));
        assert_eq!(overlap(own(0, 0, 10, 10), own(10, 0, 5, 5)), None);
    }

    #[test]
    fn long_lists_are_cut_between_packets() {
        let mut words = Words::new(Generation::Gfx10, false);
        for value in 0..4 {
            words.packet(packet::INSTANCES, &[value]);
        }
        let parts = split_packets(&words.list, 5);
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|part| part.len() == 4));
    }
}
