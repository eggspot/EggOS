//! Turns commands into words for a channel. State that commands set is kept until a draw or a
//! dispatch needs it, and only what has changed since the last is written.

use super::NvidiaDriver;
use super::macros::{number, see_memory};
use super::pipelines::{ComputeNative, GROUPS_AT, Loaded, RenderNative};
use super::queries;
use super::words::{Engine, Words, channel, compute, draw, halves};
use crate::bound::{Bound, native_of};
use crate::clears::{clear_draw, clear_of};
use crate::command::{Barrier, Bytes, Caches, Command, Predicate, QueryKind, Rendering, Stages};
use crate::driver::GpuError;
use crate::near::{ListMemory, Piece};
use crate::spill::HeldSpill;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::Commands;
use eggos_shader_compiler::nvidia::{Generation, LANES, USER_DATA_AT, UserData};

/// A list that can be submitted again and again.
#[derive(Debug)]
pub(super) struct List {
    pub calls: Vec<Commands>,
    _pieces: Vec<Piece>,
    _scratch: Option<HeldSpill>,
}

/// The numbers of a draw that shaders may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct DrawNumbers {
    pub base_vertex: u32,
    pub base_instance: u32,
    pub draw_index: u32,
}

/// How many workgroups to start: so many along each axis, or as memory says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Counts {
    Known([u32; 3]),
    At(u64),
}

pub(super) struct Encoder<'a> {
    pub(super) driver: &'a NvidiaDriver,
    pub(super) words: Words,
    pub(super) bound: Bound,
    pub(super) render: Option<Arc<RenderNative>>,
    pub(super) is_pipeline_changed: bool,
    pub(super) are_indices_changed: bool,
    pub(super) numbers: DrawNumbers,
    /// The first vertex and instance as last written.
    pub(super) bases: Option<(u32, u32)>,
    /// The buffers of vertices that are on, a bit each.
    pub(super) vertex_buffers: u32,
    pub(super) sample_queries: u32,
    pub(super) stage_queries: u32,
    memory: ListMemory,
    compute: Option<Arc<ComputeNative>>,
    /// Whether what is dispatched has to be counted.
    counts_dispatches: bool,
    engine: Engine,
    /// Whether something was copied since the last wait for all engines.
    has_copied: bool,
}

/// What the engines need for constants and for what describes a dispatch.
const PART_ALIGNMENT: u64 = 256;
const LIST_ALIGNMENT: u64 = 64;

impl<'a> Encoder<'a> {
    pub(super) fn new(driver: &'a NvidiaDriver) -> Self {
        Self {
            driver,
            words: Words::default(),
            bound: Bound::new(),
            render: None,
            is_pipeline_changed: true,
            are_indices_changed: true,
            numbers: DrawNumbers::default(),
            bases: None,
            vertex_buffers: 0,
            sample_queries: 0,
            stage_queries: 0,
            memory: ListMemory::aligned(&driver.lists, PART_ALIGNMENT),
            compute: None,
            counts_dispatches: false,
            engine: Engine::Drawing,
            has_copied: false,
        }
    }

    pub(super) fn encode(mut self, commands: &[Command]) -> Result<List, GpuError> {
        const MOST_BYTES: u64 = 4 << 20;
        let scratch = self.start(commands)?;
        for command in commands {
            self.command(command)?;
        }
        let words = core::mem::take(&mut self.words.list);
        let bytes = words.len() as u64 * 4;
        let piece = self.driver.lists.piece(bytes, LIST_ALIGNMENT)?;
        piece.write_words(0, &words);
        let mut calls = alloc::vec![self.driver.start_call];
        for start in (0..bytes).step_by(MOST_BYTES as usize) {
            calls.push(Commands {
                address: piece.address + start,
                bytes: (bytes - start).min(MOST_BYTES) as u32,
                flags: 0,
            });
        }
        let mut pieces = self.memory.into_pieces();
        pieces.push(piece);
        Ok(List {
            calls,
            _pieces: pieces,
            _scratch: scratch,
        })
    }

    /// Looks through a list for the scratch memory and the queries in it, and has the caches
    /// forget what lists before it have left.
    fn start(&mut self, commands: &[Command]) -> Result<Option<HeldSpill>, GpuError> {
        let mut scratch = 0;
        for command in commands {
            match command {
                Command::SetRenderPipeline(pipeline) => {
                    if let Some(native) = &pipeline.native {
                        let own = native_of::<RenderNative>(native)?;
                        scratch = scratch.max(own.vertex.compiled.scratch_bytes);
                        if let Some((fragment, _)) = &own.fragment {
                            scratch = scratch.max(fragment.compiled.scratch_bytes);
                        }
                    }
                }
                Command::SetComputePipeline(pipeline) => {
                    let own = native_of::<ComputeNative>(&pipeline.native)?;
                    scratch = scratch.max(own.shader.compiled.scratch_bytes);
                }
                Command::BeginQuery {
                    kind: QueryKind::Pipeline,
                    ..
                }
                | Command::EndQuery {
                    kind: QueryKind::Pipeline,
                    ..
                } => self.counts_dispatches = true,
                _ => {}
            }
        }
        const CODE_DATA_AND_CONSTANTS: u32 = 1 | 1 << 4 | 1 << 12;
        let words = &mut self.words;
        for (method, value) in [
            (draw::STALE_SAMPLERS, 0),
            (draw::STALE_HEADERS, 0),
            (draw::STALE_IMAGES, 0),
            (draw::STALE_SHADER_CACHES, CODE_DATA_AND_CONSTANTS),
        ] {
            words.one(Engine::Drawing, method, value);
        }
        see_memory(words);
        for (method, value) in [
            (compute::STALE_SAMPLERS, 0),
            (compute::STALE_HEADERS, 0),
            (compute::STALE_IMAGES, 0),
            (compute::STALE_SHADER_CACHES, CODE_DATA_AND_CONSTANTS),
            (compute::STALE_DISPATCHES, 0),
        ] {
            words.one(Engine::Computing, method, value);
        }
        self.engine = Engine::Computing;
        self.write_condition();
        self.write_scratch(scratch)
    }

    /// Points both engines at scratch memory of so many bytes for each invocation.
    fn write_scratch(&mut self, bytes: u32) -> Result<Option<HeldSpill>, GpuError> {
        const WARP_ALIGNMENT: u64 = 0x200;
        const CLUSTER_ALIGNMENT: u64 = 0x8000;
        const LEAST: u64 = 2 << 20;
        const EVERY_MODULE: u32 = 0xFF;
        if bytes == 0 {
            return Ok(None);
        }
        let driver = self.driver;
        let warp = (u64::from(bytes) * u64::from(LANES)).next_multiple_of(WARP_ALIGNMENT);
        let cluster = warp * u64::from(driver.warps * driver.modules);
        let cluster = cluster.next_multiple_of(CLUSTER_ALIGNMENT);
        let all = (cluster * u64::from(driver.clusters)).next_multiple_of(LEAST);
        let held = driver.scratch.take(all)?;
        let [low, high] = halves(held.address());
        let [cluster_low, cluster_high] = halves(cluster);
        let [all_low, all_high] = halves(all);
        let words = &mut self.words;
        words.run(Engine::Computing, compute::SCRATCH, &[high, low]);
        let share = [cluster_high, cluster_low, EVERY_MODULE];
        words.run(Engine::Computing, compute::SCRATCH_SHARE, &share);
        let values = [high, low, all_high, all_low, warp as u32];
        words.run(Engine::Drawing, draw::SCRATCH, &values);
        Ok(Some(held))
    }

    /// Takes note of which engine the next words are for.
    pub(super) fn enter(&mut self, engine: Engine) {
        self.engine = engine;
    }

    fn command(&mut self, command: &Command) -> Result<(), GpuError> {
        match command {
            Command::BeginRendering(rendering) => self.begin(rendering)?,
            Command::EndRendering => self.bound.rendering = None,
            Command::SetRenderPipeline(pipeline) => {
                if let Some(native) = &pipeline.native {
                    let own = Arc::clone(native_of::<RenderNative>(native)?);
                    self.set_render(own);
                }
            }
            Command::SetComputePipeline(pipeline) => {
                let own = native_of::<ComputeNative>(&pipeline.native)?;
                self.compute = Some(Arc::clone(own));
            }
            Command::SetIndexBuffer { .. } => {
                self.bound.take(command)?;
                self.are_indices_changed = true;
            }
            Command::SetTable { .. }
            | Command::SetHeaps { .. }
            | Command::PushConstants { .. }
            | Command::SetVertexBuffer { .. }
            | Command::SetViewports { .. }
            | Command::SetScissors { .. }
            | Command::SetDynamic(_) => self.bound.take(command)?,
            Command::Draw(draw) => self.draw(*draw)?,
            Command::Dispatch { groups } => {
                if !groups.contains(&0) {
                    self.dispatch(Counts::Known(*groups))?;
                }
            }
            Command::DispatchIndirect { arguments } => {
                self.dispatch(Counts::At(*arguments))?;
            }
            Command::CopyMemory { from, to, bytes } => self.copy(*from, *to, *bytes),
            Command::FillMemory { to, bytes, word } => {
                self.enter_copies();
                self.words.fill(*to, *word, *bytes);
            }
            Command::WriteMemory { to, bytes } => self.write_memory(*to, bytes)?,
            Command::CopyToImage { .. }
            | Command::CopyFromImage { .. }
            | Command::CopyImage { .. } => {
                return Err(GpuError::Invalid("a copy that shaders do"));
            }
            Command::Barrier(barrier) => self.barrier(barrier),
            Command::BeginQuery { kind, slot } => queries::begin(self, *kind, *slot),
            Command::EndQuery { kind, slot } => queries::end(self, *kind, *slot),
            Command::ResetQueries { slots } => queries::reset(self, *slots),
            Command::ReadQuery {
                kind,
                slot,
                to,
                waits,
            } => queries::read(self, *kind, *slot, *to, *waits),
            Command::WriteTime { to, .. } => self.write_time(*to)?,
            Command::WriteEvent { to, word, .. } => {
                self.wait_for_all();
                self.enter(Engine::Drawing);
                self.words.write_word(*to, *word);
            }
            Command::WaitEvent { at, word, .. } => {
                self.words.wait_for_word(self.engine, *at, *word);
            }
            Command::SetPredicate(predicate) => self.set_predicate(*predicate)?,
            Command::BeginLabel(_) | Command::EndLabel => {}
        }
        Ok(())
    }

    fn set_render(&mut self, own: Arc<RenderNative>) {
        self.bound.take_pipeline(&own.state, own.written);
        self.render = Some(own);
        self.is_pipeline_changed = true;
    }

    /// Puts the constants of a shader in memory: what the program pushed, then what the shader
    /// asks the driver for, and a word that nobody reads. Where they are, and their bytes.
    pub(super) fn put_constants(
        &mut self,
        shader: &Loaded,
        point: usize,
        groups: Counts,
    ) -> Result<(u64, u32), GpuError> {
        const UNIT: usize = 256;
        let own = &self.bound.points[point];
        let either = |address: u64, is_high: bool| halves(address)[usize::from(is_high)];
        let known = match groups {
            Counts::Known(groups) => groups,
            Counts::At(_) => [0; 3],
        };
        let word = |data: &UserData| match *data {
            UserData::Table { table, is_high } => {
                let table = own.tables.get(usize::from(table));
                either(table.copied().unwrap_or(0), is_high)
            }
            UserData::Constants { is_high } => either(shader.constants(), is_high),
            UserData::BaseVertex => self.numbers.base_vertex,
            UserData::BaseInstance => self.numbers.base_instance,
            UserData::DrawIndex => self.numbers.draw_index,
            UserData::ViewIndex => self.bound.view_index,
            UserData::WorkgroupCount(axis) => known[usize::from(axis.min(2))],
        };
        let mut bytes = own.constants.to_vec();
        bytes.resize(USER_DATA_AT as usize, 0);
        let words = shader.compiled.user_data.iter().map(word);
        bytes.extend(words.flat_map(u32::to_le_bytes));
        bytes.resize((bytes.len() + 4).next_multiple_of(UNIT), 0);
        let address = self.memory.put(&bytes)?;
        Ok((address, bytes.len() as u32))
    }

    fn begin(&mut self, rendering: &Rendering) -> Result<(), GpuError> {
        self.write_targets(rendering)?;
        self.bound.begin(rendering);
        let Some(clear) = clear_of(rendering) else {
            return Ok(());
        };
        const ALWAYS: u32 = 1;
        let native = self.driver.clear_pipeline(&clear.key)?;
        let render = self.render.take();
        let before = self
            .bound
            .start_clear(&native.state, &clear, rendering.area);
        self.render = Some(native);
        self.is_pipeline_changed = true;
        self.words
            .one(Engine::Drawing, draw::CONDITION_OVERRIDE, ALWAYS);
        self.draw(clear_draw(rendering))?;
        self.words.one(Engine::Drawing, draw::CONDITION_OVERRIDE, 0);
        self.bound.end_clear(before);
        self.render = render;
        self.is_pipeline_changed = true;
        Ok(())
    }

    fn dispatch(&mut self, groups: Counts) -> Result<(), GpuError> {
        const INVALIDATES_AND_STARTS: u32 = 3;
        let Some(native) = self.compute.clone() else {
            return Ok(());
        };
        let constants = self.put_constants(&native.shader, 1, groups)?;
        let known = match groups {
            Counts::Known(groups) => groups,
            Counts::At(_) => [0; 3],
        };
        let description = native.dispatch_words(self.driver, known, constants);
        let description = self.memory.put_words(&description)?;
        if self.counts_dispatches {
            self.count_dispatch(&native, groups);
        }
        if let Counts::At(from) = groups {
            self.copy(from, description + GROUPS_AT, 12);
            for axis in 0..3 {
                let data = UserData::WorkgroupCount(axis);
                if native.shader.compiled.user_data.contains(&data) {
                    let place = u64::from(native.shader.place_of(data));
                    let from = from + u64::from(axis) * 4;
                    self.copy(from, constants.0 + place, 4);
                }
            }
            self.wait_for_all();
            let words = &mut self.words;
            words.one(Engine::Computing, compute::STALE_DISPATCHES, 0);
            const CONSTANTS: u32 = 1 << 12;
            words.one(Engine::Computing, compute::STALE_SHADER_CACHES, CONSTANTS);
        }
        self.enter(Engine::Computing);
        let place = (description >> 8) as u32;
        self.words
            .run(Engine::Computing, compute::DISPATCH, &[place]);
        let method = match self.driver.generation == Generation::Turing {
            true => compute::STARTS,
            false => compute::STARTS_SINCE_AMPERE,
        };
        self.words
            .one(Engine::Computing, method, INVALIDATES_AND_STARTS);
        Ok(())
    }

    fn count_dispatch(&mut self, native: &ComputeNative, groups: Counts) {
        self.enter(Engine::Drawing);
        let each = native.invocations();
        match groups {
            Counts::Known(groups) => {
                let all = groups.map(u64::from).iter().product::<u64>() * u64::from(each);
                self.words.call(number::ADD_DISPATCHED, &halves(all));
            }
            Counts::At(from) => {
                let [low, high] = halves(from);
                let values = [high, low, each];
                self.words.call(number::ADD_FROM_MEMORY, &values);
            }
        }
    }

    fn enter_copies(&mut self) {
        self.enter(Engine::Copying);
        self.has_copied = true;
    }

    fn copy(&mut self, from: u64, to: u64, bytes: u64) {
        self.enter_copies();
        self.words.copy(from, to, bytes);
    }

    fn write_memory(&mut self, to: u64, bytes: &Bytes) -> Result<(), GpuError> {
        let from = self.memory.put(bytes)?;
        self.copy(from, to, bytes.len() as u64);
        Ok(())
    }

    fn wait_for_all(&mut self) {
        self.words.wait_for_all(self.engine);
        self.has_copied = false;
    }

    fn barrier(&mut self, barrier: &Barrier) {
        const WRITTEN_DATA: u32 = 1 << 2 | 1 << 4;
        const DATA: u32 = 1 << 4;
        const CONSTANTS: u32 = 1 << 12;
        let Barrier {
            from,
            to,
            written,
            read,
            ..
        } = *barrier;
        if self.has_copied {
            self.wait_for_all();
        }
        let engine = match self.engine {
            Engine::Copying => Engine::Drawing,
            own => own,
        };
        self.enter(engine);
        let [wait, shader_caches, stale_caches, stale_images] = match engine {
            Engine::Computing => [
                compute::WAIT_FOR_IDLE,
                compute::SHADER_CACHES,
                compute::STALE_SHADER_CACHES,
                compute::STALE_IMAGES,
            ],
            _ => [
                draw::WAIT_FOR_IDLE,
                draw::SHADER_CACHES,
                draw::STALE_SHADER_CACHES,
                draw::STALE_IMAGES,
            ],
        };
        let shades =
            Stages::VERTICES | Stages::FRAGMENTS | Stages::COMPUTE | Stages::COPY | Stages::BUILD;
        let words = &mut self.words;
        if written.has_any(Caches::STORAGE | Caches::COPY) || from.has_any(shades) {
            words.one(engine, shader_caches, WRITTEN_DATA);
        } else {
            words.one(engine, wait, 0);
        }
        if read.has_any(Caches::SAMPLED | Caches::STORAGE | Caches::COPY) {
            words.one(engine, stale_images, 0);
        }
        let mut stale = 0;
        if read.has_any(Caches::STORAGE | Caches::CONSTANTS | Caches::COPY) {
            stale |= DATA;
        }
        if read.has_any(Caches::CONSTANTS | Caches::ARGUMENTS) {
            stale |= CONSTANTS;
        }
        if stale != 0 {
            words.one(engine, stale_caches, stale);
        }
        let early = Stages::ARGUMENTS | Stages::PREDICATE;
        if read.has_any(Caches::ARGUMENTS) || to.has_any(early) {
            see_memory(words);
            words.one(Engine::Computing, compute::STALE_DISPATCHES, 0);
            self.enter(Engine::Computing);
        }
        if read.has_any(Caches::MACHINE | Caches::SHOWN) || to.has_any(Stages::MACHINE) {
            self.write_out();
        }
    }

    /// Has the machine see all that was written.
    fn write_out(&mut self) {
        const WRITES_ARE_SEEN: u32 = 5 << 27;
        self.wait_for_all();
        let values = [0, 0, 0, WRITES_ARE_SEEN];
        self.words.run(self.engine, channel::MEMORY, &values);
    }

    /// The time comes along with a word, so both go to memory of the list's first.
    fn write_time(&mut self, to: u64) -> Result<(), GpuError> {
        const TIME_AT: u64 = 8;
        let first = self.memory.put_words(&[0; 4])?;
        self.words.write_time(self.engine, first);
        self.wait_for_all();
        self.copy(first + TIME_AT, to, 8);
        Ok(())
    }

    /// Has draws and dispatches that follow run only where memory says so. The engines compare
    /// two reports, so the number goes next to one of zeros.
    fn set_predicate(&mut self, predicate: Option<Predicate>) -> Result<(), GpuError> {
        const IF_EQUAL: u32 = 3;
        const IF_DIFFERENT: u32 = 4;
        let Some(own) = predicate else {
            self.write_condition();
            return Ok(());
        };
        let reports = self.memory.put_words(&[0; 8])?;
        self.copy(own.address, reports, 8);
        self.wait_for_all();
        let [low, high] = halves(reports);
        let how = match own.runs_at_zero {
            true => IF_EQUAL,
            false => IF_DIFFERENT,
        };
        for (engine, method) in [
            (Engine::Drawing, draw::CONDITION),
            (Engine::Computing, compute::CONDITION),
        ] {
            self.words.run(engine, method, &[high, low, how]);
        }
        self.enter(Engine::Computing);
        Ok(())
    }

    /// Lets everything run.
    fn write_condition(&mut self) {
        const ALWAYS: u32 = 1;
        self.words.one(Engine::Drawing, draw::CONDITION + 8, ALWAYS);
        self.words
            .one(Engine::Computing, compute::CONDITION + 8, ALWAYS);
        self.enter(Engine::Computing);
    }
}
