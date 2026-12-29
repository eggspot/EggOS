//! Turns commands into a batch for one of the engines. State that commands set is kept until a
//! draw or a dispatch needs it, and only what has changed since the last is written.

use super::IntelDriver;
use super::entries::scratch_words;
use super::pipelines::{ComputeNative, Loaded, RenderNative};
use super::queries;
use super::room::Shares;
use super::words::{After, Predicate as Test, Words, code, flush, halves, register};
use crate::bound::{Bound, native_of};
use crate::clears::{clear_draw, clear_of};
use crate::command::{Barrier, Bytes, Caches, Command, Predicate, Rendering, Stages};
use crate::driver::GpuError;
use crate::moves::{Moved, moves};
use crate::near::{ListMemory, Piece};
use crate::spill::HeldSpill;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::Commands;
use eggos_shader_compiler::intel::{Generation, UserData};

/// A list that can be submitted again and again.
#[derive(Debug)]
pub(super) struct List {
    pub calls: Vec<Commands>,
    _pieces: Vec<Piece>,
    _scratch: Option<HeldSpill>,
}

/// What the engine that can draw is set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Drawing,
    Computing,
}

/// The stages whose threads have scratch memory of their own before Arc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScratchStage {
    Vertices,
    Fragments,
    Computing,
}

#[derive(Debug)]
struct Scratch {
    held: HeldSpill,
    thread_bytes: u32,
    /// The bytes of the threads of one stage.
    stage_bytes: u64,
    threads: u32,
}

/// Memory for what targets are described by, which the GPU finds only near a base address.
#[derive(Debug, Clone, Copy, Default)]
struct SurfaceRoom {
    /// The number of its piece among those kept.
    piece: usize,
    address: u64,
    taken: u64,
    bytes: u64,
}

/// The numbers of a draw that shaders may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct DrawNumbers {
    pub base_vertex: u32,
    pub base_instance: u32,
    pub draw_index: u32,
}

pub(super) struct Encoder<'a> {
    pub(super) driver: &'a IntelDriver,
    pub(super) words: Words,
    pub(super) memory: ListMemory,
    pub(super) kept: Vec<Piece>,
    pub(super) bound: Bound,
    pub(super) render: Option<Arc<RenderNative>>,
    pub(super) is_pipeline_changed: bool,
    pub(super) are_indices_changed: bool,
    pub(super) are_extras_changed: bool,
    pub(super) numbers: DrawNumbers,
    /// Where the targets' names are, from the base address of surfaces.
    pub(super) targets: u32,
    /// The room for each vertex, and for how many there is, as last written.
    pub(super) vertex_room: Option<(u32, u32)>,
    /// The upper half of the last addresses that vertices and indices came from.
    pub(super) fetched_high: Option<u32>,
    pub(super) shares: Shares,
    pub(super) predicate: Option<Predicate>,
    pub(super) counts_samples: u32,
    compute: Option<Arc<ComputeNative>>,
    are_threads_set: bool,
    can_draw: bool,
    mode: Option<Mode>,
    surfaces: SurfaceRoom,
    scratch: Option<Scratch>,
}

/// The bytes that the targets of a pass take: their names, then the state of each.
pub(super) const PASS_BYTES: u64 = 64 + 8 * 64;
const PAGE: u64 = 4096;
const LIST_ALIGNMENT: u64 = 64;

impl<'a> Encoder<'a> {
    pub(super) fn new(driver: &'a IntelDriver, can_draw: bool) -> Self {
        let mut words = Words::new(driver.generation);
        words.only_computes = !can_draw;
        Self {
            driver,
            words,
            memory: ListMemory::new(&driver.lists),
            kept: Vec::new(),
            bound: Bound::new(),
            render: None,
            is_pipeline_changed: true,
            are_indices_changed: true,
            are_extras_changed: true,
            numbers: DrawNumbers::default(),
            targets: 0,
            vertex_room: None,
            fetched_high: None,
            shares: driver.cache.shares(false),
            predicate: None,
            counts_samples: 0,
            compute: None,
            are_threads_set: false,
            can_draw,
            mode: None,
            surfaces: SurfaceRoom::default(),
            scratch: None,
        }
    }

    pub(super) fn generation(&self) -> Generation {
        self.words.generation
    }

    /// Where something is from the start of the range that commands name things in.
    pub(super) const fn near(address: u64) -> u32 {
        address as u32
    }

    pub(super) fn encode(mut self, commands: &[Command]) -> Result<List, GpuError> {
        self.start(commands)?;
        for command in commands {
            self.command(command)?;
        }
        self.words.end();
        let words = core::mem::take(&mut self.words.list);
        let bytes = words.len() as u64 * 4;
        let piece = self.driver.lists.piece(bytes, LIST_ALIGNMENT)?;
        piece.write_words(0, &words);
        let calls = alloc::vec![Commands {
            address: piece.address,
            bytes: bytes as u32,
            flags: 0,
        }];
        let mut pieces = self.memory.into_pieces();
        pieces.append(&mut self.kept);
        pieces.push(piece);
        Ok(List {
            calls,
            _pieces: pieces,
            _scratch: self.scratch.map(|scratch| scratch.held),
        })
    }

    /// Looks through a list for the scratch memory, the shared memory and the passes in it.
    fn start(&mut self, commands: &[Command]) -> Result<(), GpuError> {
        let (mut scratch, mut has_shared, mut passes) = (0, false, 0);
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
                    has_shared |= own.shader.compiled.shared_bytes > 0;
                }
                Command::BeginRendering(_) => passes += 1,
                _ => {}
            }
        }
        self.shares = self.driver.cache.shares(has_shared);
        self.words.spare = self.memory.put_words(&[0; 2])?;
        self.take_scratch(scratch)?;
        self.take_surface_room(passes)?;
        let mode = if self.can_draw {
            Mode::Drawing
        } else {
            Mode::Computing
        };
        self.select(mode);
        self.write_bases();
        self.write_shares();
        if self.generation() >= Generation::Xe2 {
            const WRITES_OUT_NEAR_CACHE: u32 = 1 << 6;
            let bits = WRITES_OUT_NEAR_CACHE << 16 | WRITES_OUT_NEAR_CACHE;
            self.words.command(code::COMPUTE_MODE, &[0, bits]);
        }
        if self.can_draw {
            self.start_drawing()?;
        }
        Ok(())
    }

    fn take_scratch(&mut self, bytes: u32) -> Result<(), GpuError> {
        const LEAST: u32 = 1024;
        if bytes == 0 {
            return Ok(());
        }
        let thread_bytes = bytes.max(LEAST).next_power_of_two();
        let threads = self.driver.scratch_threads;
        let stage_bytes = u64::from(thread_bytes) * u64::from(threads);
        let stages = match self.generation() >= Generation::Gfx12Half {
            true => 1,
            false => 3,
        };
        self.scratch = Some(Scratch {
            held: self.driver.scratch.take(stage_bytes * stages)?,
            thread_bytes,
            stage_bytes,
            threads,
        });
        Ok(())
    }

    /// The two words that name the scratch memory of a stage: before Arc from a base address,
    /// since then by its state.
    pub(super) fn scratch_place(&self, stage: ScratchStage) -> [u32; 2] {
        let Some(scratch) = &self.scratch else {
            return [0; 2];
        };
        if self.generation() >= Generation::Gfx12Half {
            const AT_THE_START: u32 = 64;
            return [AT_THE_START << 4, 0];
        }
        let size = scratch.thread_bytes.ilog2() - 10;
        let start = stage as u64 * scratch.stage_bytes;
        let [low, high] = halves(start);
        [low | size, high]
    }

    /// New room for the targets of so many passes. Since Arc the state of the scratch memory is
    /// at its start, after nothing.
    fn take_surface_room(&mut self, passes: u64) -> Result<(), GpuError> {
        const MOST_BYTES: u64 = 64 << 10;
        const STATE_BYTES: u64 = 128;
        let bytes = (passes * PASS_BYTES + STATE_BYTES).next_multiple_of(PAGE);
        let piece = self.driver.lists.piece(bytes.min(MOST_BYTES), PAGE)?;
        if let Some(scratch) = &self.scratch
            && self.generation() >= Generation::Gfx12Half
        {
            let words = scratch_words(
                scratch.held.address(),
                scratch.thread_bytes,
                scratch.threads,
                self.generation(),
                self.driver.kinds,
            );
            piece.write_words(64, &words);
        }
        self.surfaces = SurfaceRoom {
            piece: self.kept.len(),
            address: piece.address,
            taken: STATE_BYTES,
            bytes: piece.bytes,
        };
        self.kept.push(piece);
        Ok(())
    }

    /// Room for the targets of a pass: the piece, where in it, and from the base address.
    pub(super) fn pass_room(&mut self) -> Result<(usize, u64), GpuError> {
        if self.surfaces.taken + PASS_BYTES > self.surfaces.bytes {
            const PASSES_AT_ONCE: u64 = 100;
            self.take_surface_room(PASSES_AT_ONCE)?;
            self.write_bases();
            self.is_pipeline_changed = true;
            self.are_threads_set = false;
        }
        let start = self.surfaces.taken;
        self.surfaces.taken += PASS_BYTES;
        Ok((self.surfaces.piece, start))
    }

    /// Says where what the commands name is found from.
    fn write_bases(&mut self) {
        const EVERYTHING: u32 = 0xF_FFFF << 12;
        const CHANGES: u32 = 1;
        const SURFACES: u32 = 0xF_FFFF;
        let generation = self.generation();
        let everything = flush::TARGETS
            | flush::DEPTH
            | flush::TILES
            | flush::NEAR_DATA
            | flush::PLAIN_DATA
            | flush::FAR_DATA;
        self.words.finish(everything);
        let kind = self.driver.kinds.usual();
        let place = |address: u64| {
            let [low, high] = halves(address);
            [low | kind << 4 | CHANGES, high]
        };
        let near = place(self.driver.near.start());
        let threads = match &self.scratch {
            Some(scratch) if generation < Generation::Gfx12Half => scratch.held.address(),
            _ => 0,
        };
        let is_half = generation >= Generation::Gfx12Half;
        let writes_back = if is_half { 2 << 23 } else { 0 };
        let mut body = Vec::with_capacity(21);
        body.extend(place(threads));
        body.push(kind << 16 | writes_back);
        body.extend(place(self.surfaces.address));
        const STATES_OBJECTS_AND_CODE: usize = 3;
        for _ in 0..STATES_OBJECTS_AND_CODE {
            body.extend(near);
        }
        body.extend([EVERYTHING | CHANGES; 4]);
        body.extend(place(self.driver.states.window()));
        body.push(match is_half {
            true => SURFACES,
            false => SURFACES << 12,
        });
        if generation >= Generation::Gfx11 {
            body.extend(near);
            body.push(EVERYTHING);
        }
        self.words.command(code::BASE_ADDRESSES, &body);
        let stale =
            flush::STATES | flush::IMAGES | flush::CONSTANTS | flush::CODE | flush::READ_ONLY;
        self.words.flush(stale);
    }

    fn write_shares(&mut self) {
        if let Some((register, value)) = self.shares.register
            && self.can_draw
        {
            self.words.finish(flush::FAR_DATA);
            self.words.set_register(register, value);
        }
    }

    /// Sets the engine to draw or to compute, which it does one at a time before Battlemage.
    pub(super) fn select(&mut self, mode: Mode) {
        if self.mode == Some(mode) || !self.can_draw && mode == Mode::Drawing {
            return;
        }
        let before = self.mode.replace(mode);
        let generation = self.generation();
        if generation >= Generation::Xe2 {
            if before.is_none() && self.can_draw {
                self.write_select(mode);
            }
            return;
        }
        if before.is_some() {
            let written =
                flush::TARGETS | flush::DEPTH | flush::TILES | flush::NEAR_DATA | flush::PLAIN_DATA;
            self.words.finish(written);
            if generation <= Generation::Gfx11 {
                let stale = flush::IMAGES | flush::CONSTANTS | flush::STATES | flush::CODE;
                self.words.flush(stale);
            }
            if generation < Generation::Gfx11 {
                match mode {
                    Mode::Computing => self.words.command(code::BLEND_CONSTANT, &[0]),
                    Mode::Drawing => self.write_threads(0),
                }
            }
        }
        self.write_select(mode);
        self.words.only_computes = mode == Mode::Computing;
        match mode {
            Mode::Computing => self.are_threads_set = false,
            Mode::Drawing => self.bound.is_state_changed = true,
        }
    }

    fn write_select(&mut self, mode: Mode) {
        const SAMPLER_RESTS: u32 = 1 << 4;
        let (mask, more) = match self.generation() {
            Generation::Gfx9Small | Generation::Gfx9 | Generation::Gfx11 => (0x03, 0),
            Generation::Gfx12 => (0x13, SAMPLER_RESTS),
            Generation::Gfx12Half => (0x93, SAMPLER_RESTS),
            Generation::Xe2 | Generation::Xe3 => (0x03, 0),
        };
        let own = match mode {
            Mode::Drawing => 0,
            Mode::Computing => 2,
        };
        let word = code::PIPELINE_SELECT << 16 | mask << 8 | more | own;
        self.words.list.push(word);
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
                let own = Arc::clone(native_of::<ComputeNative>(&pipeline.native)?);
                self.set_compute(Some(own));
            }
            Command::SetIndexBuffer { .. } => {
                self.bound.take(command)?;
                self.are_indices_changed = true;
            }
            Command::SetTable { address, .. } => {
                if *address != 0 && !self.driver.near.holds(*address) {
                    return Err(GpuError::Invalid("a table outside the memory for tables"));
                }
                self.bound.take(command)?;
            }
            Command::SetHeaps { .. }
            | Command::PushConstants { .. }
            | Command::SetVertexBuffer { .. }
            | Command::SetViewports { .. }
            | Command::SetScissors { .. }
            | Command::SetDynamic(_) => self.bound.take(command)?,
            Command::Draw(draw) => self.draw(*draw)?,
            Command::Dispatch { groups } => {
                if !groups.contains(&0) {
                    self.dispatch(Groups::Known(*groups))?;
                }
            }
            Command::DispatchIndirect { arguments } => {
                self.dispatch(Groups::At(*arguments))?;
            }
            Command::CopyMemory { from, to, bytes } => {
                self.move_memory(*to, Moved::From(*from), *bytes)?;
            }
            Command::FillMemory { to, bytes, word } => {
                self.move_memory(*to, Moved::Word(*word), *bytes)?;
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
            Command::WriteTime { to, after } => self.write_time(*to, *after),
            Command::WriteEvent { to, word, .. } => {
                self.finish_writes();
                self.words.store_word(*to, *word);
            }
            Command::WaitEvent { at, word, .. } => self.words.wait(*at, *word),
            Command::SetPredicate(predicate) => {
                self.predicate = *predicate;
                self.write_predicate();
            }
            Command::BeginLabel(_) | Command::EndLabel => {}
        }
        Ok(())
    }

    pub(super) fn set_render(&mut self, own: Arc<RenderNative>) {
        self.bound.take_pipeline(&own.state, own.written);
        self.render = Some(own);
        self.is_pipeline_changed = true;
    }

    fn set_compute(&mut self, own: Option<Arc<ComputeNative>>) {
        self.compute = own;
        self.are_threads_set = false;
        self.bound.points[1].is_changed = true;
    }

    /// The words that a shader wants, in the order it wants them.
    pub(super) fn user_words(
        &mut self,
        shader: &Loaded,
        point: usize,
        groups: [u32; 3],
    ) -> Result<Vec<u32>, GpuError> {
        let data = &shader.compiled.user_data;
        let wants_constants = data.contains(&UserData::PushConstants);
        if wants_constants && self.bound.points[point].constants_at.is_none() {
            let constants = self.bound.points[point].constants;
            self.bound.points[point].constants_at = Some(self.memory.put(&constants)?);
        }
        let own = &self.bound.points[point];
        let word = |data: &UserData| match *data {
            UserData::Table(number) => {
                let table = own.tables.get(usize::from(number));
                Self::near(table.copied().unwrap_or(0))
            }
            UserData::PushConstants => Self::near(own.constants_at.unwrap_or(0)),
            UserData::PushConstant(place) => own.constant(place),
            UserData::Constants => shader.constants(),
            UserData::BaseVertex => self.numbers.base_vertex,
            UserData::BaseInstance => self.numbers.base_instance,
            UserData::DrawIndex => self.numbers.draw_index,
            UserData::ViewIndex => self.bound.view_index,
            UserData::WorkgroupCount(axis) => groups[usize::from(axis.min(2))],
        };
        Ok(data.iter().map(word).collect())
    }

    fn begin(&mut self, rendering: &Rendering) -> Result<(), GpuError> {
        self.write_targets(rendering)?;
        self.bound.begin(rendering);
        let Some(clear) = clear_of(rendering) else {
            return Ok(());
        };
        let native = self.driver.clear_pipeline(&clear.key)?;
        let render = self.render.take();
        let predicate = self.predicate.take();
        let before = self
            .bound
            .start_clear(&native.state, &clear, rendering.area);
        self.render = Some(native);
        self.is_pipeline_changed = true;
        self.draw(clear_draw(rendering))?;
        self.bound.end_clear(before);
        self.predicate = predicate;
        self.render = render;
        self.is_pipeline_changed = true;
        Ok(())
    }

    /// Says how many threads may compute at once, with room for `registers` of words.
    fn write_threads(&mut self, registers: u32) {
        let driver = self.driver;
        let [low, high] = self.scratch_place(ScratchStage::Computing);
        let threads = driver.compute_threads;
        self.words.finish(0);
        if self.generation() >= Generation::Gfx12Half {
            const STARTS_AHEAD: u32 = 2 << 14;
            let body = [low, 0, threads << 16 | STARTS_AHEAD, 0, 0];
            self.words.command(code::COMPUTE_THREADS, &body);
            return;
        }
        const TWO_ENTRIES: u32 = 2 << 8;
        const TWO_REGISTERS_EACH: u32 = 2 << 16;
        const RESETS_TIME: u32 = 1 << 7;
        let resets = match self.generation() < Generation::Gfx11 {
            true => RESETS_TIME,
            false => 0,
        };
        let body = [
            low,
            high,
            (threads - 1) << 16 | TWO_ENTRIES | resets,
            0,
            registers.next_multiple_of(2) | TWO_REGISTERS_EACH,
            0,
            0,
            0,
        ];
        self.words.command(code::THREADS, &body);
    }

    /// Loads how many groups there are from memory, for the engine and for the shader.
    fn load_groups(&mut self, native: &ComputeNative, words_at: Option<u64>, from: u64) {
        for axis in 0..3 {
            let place = register::GROUPS + axis * 4;
            self.words.load_register(place, from + u64::from(axis) * 4);
        }
        let Some(words_at) = words_at else { return };
        let mut is_copied = false;
        for (place, data) in (0..).zip(&native.shader.compiled.user_data) {
            if let UserData::WorkgroupCount(axis) = data {
                let own = from + u64::from(*axis) * 4;
                self.words.copy_word(own, words_at + place * 4);
                is_copied = true;
            }
        }
        if is_copied {
            self.words.finish(0);
            self.words.flush(flush::CONSTANTS | flush::IMAGES);
        }
    }

    fn dispatch(&mut self, groups: Groups) -> Result<(), GpuError> {
        let Some(native) = self.compute.clone() else {
            return Ok(());
        };
        self.select(Mode::Computing);
        let known = match groups {
            Groups::Known(groups) => groups,
            Groups::At(_) => [0; 3],
        };
        let words = self.user_words(&native.shader, 1, known)?;
        match self.generation() >= Generation::Gfx12Half {
            true => self.dispatch_late(&native, groups, &words),
            false => self.dispatch_early(&native, groups, words),
        }
    }

    /// The flags of a command that starts workgroups.
    fn dispatch_flags(&self, groups: Groups) -> u32 {
        const BY_PREDICATE: u32 = 1 << 8;
        const FROM_REGISTERS: u32 = 1 << 10;
        let by_predicate = match self.predicate {
            Some(_) => BY_PREDICATE,
            None => 0,
        };
        match groups {
            Groups::Known(_) => by_predicate,
            Groups::At(_) => by_predicate | FROM_REGISTERS,
        }
    }

    /// Before Arc each thread's words are loaded ahead: those for all, then one with its number.
    fn dispatch_early(
        &mut self,
        native: &ComputeNative,
        groups: Groups,
        words: Vec<u32>,
    ) -> Result<(), GpuError> {
        const REGISTER_WORDS: usize = 8;
        const SIXTEEN_LANES: u32 = 1 << 30;
        let shared = native.shader.word_registers(self.generation());
        let registers = shared + native.threads;
        if !core::mem::replace(&mut self.are_threads_set, true) {
            self.write_threads(registers);
        }
        let mut all = words;
        all.resize(shared as usize * REGISTER_WORDS, 0);
        for thread in 0..native.threads {
            all.push(thread);
            all.resize(all.len() + REGISTER_WORDS - 1, 0);
        }
        let words_at = self.memory.put_words(&all)?;
        if let Groups::At(from) = groups {
            self.load_groups(native, Some(words_at), from);
        }
        let descriptor = native.descriptor(self.driver);
        let descriptor = self.memory.put_words(&descriptor)?;
        let bytes = (registers * 32).next_multiple_of(64);
        self.words
            .command(code::LOAD_CONSTANTS, &[0, bytes, Self::near(words_at)]);
        self.words
            .command(code::LOAD_DESCRIPTOR, &[0, 32, Self::near(descriptor)]);
        let [x, y, z] = match groups {
            Groups::Known(groups) => groups,
            Groups::At(_) => [0; 3],
        };
        let lanes = match native.shader.compiled.lanes {
            16 => SIXTEEN_LANES,
            _ => 0,
        };
        let body = [
            0,
            0,
            0,
            (native.threads - 1) | lanes,
            0,
            0,
            x,
            0,
            0,
            y,
            0,
            z,
            native.last_lanes,
            u32::MAX,
        ];
        let flags = self.dispatch_flags(groups);
        self.words.command_with(code::DISPATCH, flags, &body);
        self.words.command(code::END_OF_GROUPS, &[0]);
        Ok(())
    }

    /// Since Arc a few words go along with the command, and where more are.
    fn dispatch_late(
        &mut self,
        native: &ComputeNative,
        groups: Groups,
        words: &[u32],
    ) -> Result<(), GpuError> {
        const HAS_WORDS: u32 = 1 << 25;
        const SIXTEEN_LANES: u32 = 1 << 17 | 1 << 30;
        const MOST_WORDS: usize = 8;
        if !core::mem::replace(&mut self.are_threads_set, true) {
            self.write_threads(0);
        }
        let words_at = match native.facts.is_in_memory {
            true => Some(self.memory.put_words(words)?),
            false => None,
        };
        if let Groups::At(from) = groups {
            self.load_groups(native, words_at, from);
        }
        let is_xe2 = self.generation() >= Generation::Xe2;
        let (descriptor_at, length) = if is_xe2 { (18, 39) } else { (17, 38) };
        let after_at = descriptor_at + 8;
        let words_place = after_at + 5;
        let mut body = alloc::vec![0; length];
        body[3] = SIXTEEN_LANES | HAS_WORDS;
        body[4] = native.last_lanes;
        let [across, down, deep] = native.facts.workgroup.map(|side| side.max(1) - 1);
        body[5] = across | down << 10 | deep << 20;
        if let Groups::Known(groups) = groups {
            body[6..9].copy_from_slice(&groups);
        }
        let descriptor = native.descriptor(self.driver);
        body[descriptor_at..after_at].copy_from_slice(&descriptor);
        body[after_at] = self.driver.kinds.usual() << 4;
        let inline = match words_at {
            Some(address) => halves(address).to_vec(),
            None => words.iter().copied().take(MOST_WORDS).collect(),
        };
        body[words_place..words_place + inline.len()].copy_from_slice(&inline);
        let flags = self.dispatch_flags(groups);
        self.words
            .command_with(code::COMPUTE_DISPATCH, flags, &body);
        Ok(())
    }

    /// Writes memory by shaders of ours, and leaves what the program had bound.
    fn move_memory(&mut self, to: u64, moved: Moved, bytes: u64) -> Result<(), GpuError> {
        let own = moves(to, moved, bytes);
        if own.is_empty() {
            return Ok(());
        }
        let compute = self.compute.take();
        let point = self.bound.points[1].clone();
        let predicate = self.predicate.take();
        for one in own {
            let native = self.driver.move_pipeline(one.shader)?;
            self.set_compute(Some(native));
            self.bound.points[1].set_constants(&one.constants);
            self.dispatch(Groups::Known([one.groups, 1, 1]))?;
        }
        self.predicate = predicate;
        self.bound.points[1] = point;
        self.set_compute(compute);
        Ok(())
    }

    fn write_memory(&mut self, to: u64, bytes: &Bytes) -> Result<(), GpuError> {
        let from = self.memory.put(bytes)?;
        self.move_memory(to, Moved::From(from), bytes.len() as u64)
    }

    /// Has all that was drawn and written before be in memory.
    fn finish_writes(&mut self) {
        let everything = flush::TARGETS
            | flush::DEPTH
            | flush::TILES
            | flush::NEAR_DATA
            | flush::PLAIN_DATA
            | flush::FAR_DATA;
        self.words.finish(everything);
    }

    fn barrier(&mut self, barrier: &Barrier) {
        let Barrier {
            from,
            to,
            written,
            read,
            ..
        } = *barrier;
        let shades =
            Stages::VERTICES | Stages::FRAGMENTS | Stages::COMPUTE | Stages::COPY | Stages::BUILD;
        let mut out = 0;
        if written.has_any(Caches::COLOUR) || from.has_any(Stages::COLOUR) {
            out |= flush::TARGETS | flush::TILES;
        }
        if written.has_any(Caches::DEPTH) || from.has_any(Stages::DEPTH) {
            out |= flush::DEPTH | flush::TILES;
        }
        if written.has_any(Caches::STORAGE | Caches::COPY) || from.has_any(shades) {
            out |= flush::NEAR_DATA | flush::PLAIN_DATA;
        }
        let far = Caches::ARGUMENTS | Caches::INDICES | Caches::MACHINE | Caches::SHOWN;
        let early = Stages::ARGUMENTS | Stages::INDICES | Stages::PREDICATE | Stages::MACHINE;
        if read.has_any(far) || to.has_any(early) {
            out |= flush::FAR_DATA | flush::TILES;
        }
        self.words.finish(out);
        let mut stale = 0;
        let images = Caches::SAMPLED | Caches::STORAGE | Caches::COPY | Caches::CONSTANTS;
        if read.has_any(images) {
            stale |= flush::IMAGES | flush::CONSTANTS | flush::READ_ONLY | flush::PLAIN_DATA;
        }
        if read.has_any(Caches::INDICES | Caches::ARGUMENTS) || to.has_any(Stages::VERTICES) {
            stale |= flush::VERTICES;
        }
        self.words.flush(stale);
    }

    fn write_time(&mut self, to: u64, after: Stages) {
        if after == Stages::ARGUMENTS || after == Stages::default() {
            self.words.store_register(register::TIME, to);
            self.words.store_register(register::TIME + 4, to + 4);
        } else {
            let after = Some((After::Time, to));
            self.words.flush_then(flush::ENGINE_WAITS, after);
        }
    }

    /// Has the engine's predicate be what the program's says.
    pub(super) fn write_predicate(&mut self) {
        let Some(Predicate {
            address,
            runs_at_zero,
        }) = self.predicate
        else {
            return;
        };
        self.words.load_register(register::PREDICATE_FIRST, address);
        self.words
            .load_register(register::PREDICATE_FIRST + 4, address + 4);
        self.words.set_register(register::PREDICATE_SECOND, 0);
        self.words.set_register(register::PREDICATE_SECOND + 4, 0);
        self.words.predicate(match runs_at_zero {
            true => Test::Equal,
            false => Test::Different,
        });
    }

    pub(super) fn count_samples(&mut self, starts: bool) {
        match starts {
            true => self.counts_samples += 1,
            false => self.counts_samples = self.counts_samples.saturating_sub(1),
        }
        self.are_extras_changed = true;
    }
}

/// How many workgroups to start: so many along each axis, or as memory says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Groups {
    Known([u32; 3]),
    At(u64),
}
