//! Writes a list of commands. What a driver doesn't know is written out here: draws whose
//! pipelines have steps of compute shaders before them, several views at once, copies that
//! change size, format or samples, and structures for rays.
//!
//! The draws of a pass are kept until it ends. The steps of all of them then run before it, side
//! by side, because no GPU likes a compute shader in the middle of a pass; when they need more
//! memory than a pass should have, the pass is divided.

use crate::builtin::arguments;
use crate::command::{
    Barrier, BindPoint, Command, Draw, DrawCount, DynamicState, IndexKind, LoadTarget, Predicate,
    Range, Rectangle, Rendering, Target, Viewport,
};
use crate::device::{Device, StepsKey};
use crate::driver::{ComputePipeline, Expansion, GpuError, MemoryPlace, Native, RenderPipeline};
use crate::pipeline::{MOST_PUSH_CONSTANTS, TABLES};
use crate::scratch::{Piece, Scratch};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_shader_compiler::geometry::{
    Assembly, DRAW_BLOCK_BYTES, DRAW_TABLE, HeapNeeds, given, left,
};

/// The most memory that the steps of one part of a pass get, unless a single primitive takes
/// more.
const HEAP_BYTES: u64 = 128 << 20;
const HEAP_ALIGNMENT: u64 = 256;
const BLOCK_ALIGNMENT: u64 = 64;
const VERTEX_BUFFERS: usize = given::VERTEX_BUFFER_COUNT as usize;
const POINTS: usize = 3;

/// A finished list, as the driver has it. It keeps what the GPU needs while it runs: drop it
/// only afterwards.
#[derive(Debug)]
pub struct CommandList {
    native: Native,
    _scratch: Scratch,
    /// The pipelines the commands name.
    _commands: Vec<Command>,
}

impl CommandList {
    pub fn native(&self) -> &Native {
        &self.native
    }
}

/// A buffer that vertices are captured in, and where the byte after the last goes, or zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaptureBuffer {
    pub range: Range,
    pub counter: u64,
    /// Whether it goes on after what the counter says, not at its start.
    pub goes_on: bool,
}

/// What draws and dispatches find bound.
#[derive(Debug, Clone, Default)]
struct Bound {
    render: Option<Arc<RenderPipeline>>,
    compute: Option<Arc<ComputePipeline>>,
    tables: [[Option<u64>; TABLES]; POINTS],
    push_constants: [Vec<u8>; POINTS],
    vertices: Vec<(Range, Option<u32>)>,
    indices: Option<(Range, IndexKind)>,
    captures: [CaptureBuffer; 4],
    counted: [u64; 4],
    predicate: Option<Predicate>,
    viewports: Vec<Viewport>,
    scissors: Vec<Rectangle>,
    topology: Option<Assembly>,
    /// The levels of patches without a control shader.
    levels: [f32; 6],
    /// The vertices of a patch, where a command says them.
    patch_vertices: Option<u8>,
}

const fn point_number(point: BindPoint) -> usize {
    match point {
        BindPoint::Drawing => 0,
        BindPoint::Compute => 1,
        BindPoint::Rays => 2,
    }
}

/// One thing in a pass.
#[derive(Debug, Clone)]
enum InPass {
    Command(Command),
    SetCaptures([CaptureBuffer; 4]),
    SetCounted([u64; 4]),
    SetLevels([f32; 6]),
    SetPatchVertices(u8),
}

/// A part of a pass that steps have been collected for.
#[derive(Default)]
struct Part {
    /// The commands of the steps, by how many steps go before them.
    steps: Vec<Vec<Command>>,
    body: Vec<Command>,
    heap_bytes: u64,
    /// The predicate the pass starts with, and whether steps have changed it since.
    predicate: Option<Predicate>,
    changes_predicate: bool,
}

/// Writes one list.
#[derive(Debug)]
pub struct Recorder {
    device: Arc<Device>,
    pub(crate) commands: Vec<Command>,
    pub(crate) scratch: Scratch,
    bound: Bound,
    /// The pass that is open, and what is in it so far.
    pass: Option<(Box<Rendering>, Vec<InPass>)>,
    error: Option<GpuError>,
}

pub(crate) fn set_table(table: u8, address: u64, point: BindPoint) -> Command {
    Command::SetTable {
        point,
        table,
        address,
    }
}

const fn at(from: u64, to: u64, bytes: u64) -> Command {
    Command::CopyMemory { from, to, bytes }
}

pub(crate) fn words(bytes: &[u32]) -> Box<[u8]> {
    bytes.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// How many primitives, or patches, an instance of so many vertices has at most.
const fn most_primitives(assembly: Assembly, vertices: u64) -> u64 {
    match assembly {
        Assembly::Points | Assembly::LineLoop => vertices,
        Assembly::Lines => vertices / 2,
        Assembly::LineStrip => vertices.saturating_sub(1),
        Assembly::Triangles => vertices / 3,
        Assembly::TriangleStrip | Assembly::TriangleFan => vertices.saturating_sub(2),
        Assembly::LinesAdjacency => vertices / 4,
        Assembly::LineStripAdjacency => vertices.saturating_sub(3),
        Assembly::TrianglesAdjacency => vertices / 6,
        Assembly::TriangleStripAdjacency => vertices.saturating_sub(4) / 2,
        Assembly::Quads => vertices / 4 * 2,
        Assembly::QuadStrip => (vertices / 2).saturating_sub(1) * 2,
        Assembly::Patches(own) => vertices / own as u64,
    }
}

/// A draw with steps, as far as the numbers are known when it is recorded.
#[derive(Debug, Clone, Copy)]
enum DrawNumbers {
    /// The words from [`given::VERTICES`] on, a draw's arguments in the order of indices, and
    /// whether it has some.
    Known([u32; 5], bool),
    /// Arguments in memory, and whether they are those of indices.
    At { address: u64, has_indices: bool },
    /// The same, for one of as many draws as memory says.
    Counted {
        address: u64,
        has_indices: bool,
        count: u64,
        number: u32,
    },
    /// Three counts of groups in memory.
    GroupsAt(u64),
}

impl Recorder {
    pub(crate) fn new(device: Arc<Device>) -> Self {
        Self {
            scratch: Scratch::new(Arc::clone(device.scratch())),
            device,
            commands: Vec::new(),
            bound: Bound {
                vertices: alloc::vec![Default::default(); VERTEX_BUFFERS],
                ..Bound::default()
            },
            pass: None,
            error: None,
        }
    }

    pub fn device(&self) -> &Arc<Device> {
        &self.device
    }

    /// Adds a command.
    pub fn push(&mut self, command: Command) {
        match command {
            Command::BeginRendering(rendering) if self.pass.is_none() => {
                self.pass = Some((rendering, Vec::new()));
            }
            Command::EndRendering => self.end_pass(),
            command => match &mut self.pass {
                Some((_, inside)) => inside.push(InPass::Command(command)),
                None => self.push_outside(command),
            },
        }
    }

    fn push_outside(&mut self, command: Command) {
        self.bound.note(&command);
        match self.is_written_out(&command) {
            true => self.attempt(|recorder| recorder.write_copy(&command)),
            false => self.commands.push(command),
        }
    }

    fn push_state(&mut self, state: InPass) {
        match &mut self.pass {
            Some((_, inside)) => inside.push(state),
            None => self.bound.set(&state),
        }
    }

    /// Says where the vertices of the draws that follow are captured.
    pub fn set_captures(&mut self, buffers: [CaptureBuffer; 4]) {
        self.push_state(InPass::SetCaptures(buffers));
    }

    /// Says where the primitives of each stream are counted, two numbers of 64 bits, or zero.
    pub fn set_counted(&mut self, addresses: [u64; 4]) {
        self.push_state(InPass::SetCounted(addresses));
    }

    /// Says the four outer and two inner levels of patches without a control shader.
    pub fn set_levels(&mut self, levels: [f32; 6]) {
        self.push_state(InPass::SetLevels(levels));
    }

    pub fn set_patch_vertices(&mut self, vertices: u8) {
        self.push_state(InPass::SetPatchVertices(vertices));
    }

    /// Whether a pass is open.
    pub fn is_drawing(&self) -> bool {
        self.pass.is_some()
    }

    /// Binds again what our own pipelines replaced for draws.
    pub(crate) fn restore_drawing(&mut self) {
        let point = BindPoint::Drawing;
        let number = point_number(point);
        if let Some(pipeline) = &self.bound.render
            && pipeline.native.is_some()
            && pipeline.expansion.is_none()
        {
            let pipeline = Arc::clone(pipeline);
            self.commands.push(Command::SetRenderPipeline(pipeline));
        }
        let bytes = &self.bound.push_constants[number];
        if !bytes.is_empty() {
            let bytes = bytes.clone().into_boxed_slice();
            self.commands.push(Command::PushConstants {
                point,
                offset: 0,
                bytes,
            });
        }
        let (viewports, scissors) = (&self.bound.viewports, &self.bound.scissors);
        if !viewports.is_empty() {
            self.commands.push(Command::SetViewports {
                first: 0,
                viewports: viewports.clone(),
            });
        }
        if !scissors.is_empty() {
            self.commands.push(Command::SetScissors {
                first: 0,
                scissors: scissors.clone(),
            });
        }
    }

    /// The tables and push constants bound for rays, for a compute shader that sends them.
    pub(crate) fn bind_rays_for_compute(&mut self) {
        let own = point_number(BindPoint::Rays);
        for (table, address) in (0..).zip(self.bound.tables[own]) {
            if let Some(address) = address {
                self.commands
                    .push(set_table(table, address, BindPoint::Compute));
            }
        }
        let bytes = self.bound.push_constants[own].clone().into_boxed_slice();
        if !bytes.is_empty() {
            self.commands.push(Command::PushConstants {
                point: BindPoint::Compute,
                offset: 0,
                bytes,
            });
        }
    }

    /// Has the driver turn everything into the GPU's own commands.
    ///
    /// # Errors
    /// The first thing that couldn't be done.
    pub fn finish(mut self, queue_kind: u32) -> Result<CommandList, GpuError> {
        if self.pass.is_some() {
            self.end_pass();
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        let native = self.device.driver().encode(queue_kind, &self.commands)?;
        Ok(CommandList {
            native,
            _scratch: self.scratch,
            _commands: self.commands,
        })
    }

    pub(crate) fn attempt(&mut self, body: impl FnOnce(&mut Self) -> Result<(), GpuError>) {
        if let Err(error) = body(self) {
            self.error.get_or_insert(error);
        }
    }

    fn end_pass(&mut self) {
        let Some((rendering, inside)) = self.pass.take() else {
            return;
        };
        self.attempt(|recorder| recorder.write_pass(&rendering, inside));
    }

    /// Writes a pass, once for each view where it has several.
    fn write_pass(&mut self, rendering: &Rendering, inside: Vec<InPass>) -> Result<(), GpuError> {
        if rendering.view_mask == 0 {
            return self.write_view(rendering, inside);
        }
        let before = self.bound.clone();
        for view in 0..u32::BITS {
            if rendering.view_mask >> view & 1 == 0 {
                continue;
            }
            self.bound = before.clone();
            let own = of_view(rendering, view);
            self.write_view(&own, inside.clone())?;
        }
        Ok(())
    }

    fn write_view(&mut self, rendering: &Rendering, inside: Vec<InPass>) -> Result<(), GpuError> {
        let view = rendering.view_mask.trailing_zeros() % u32::BITS;
        let mut part = self.part();
        let mut own = rendering.clone();
        for thing in inside {
            let command = match thing {
                InPass::Command(command) => command,
                state => {
                    self.bound.set(&state);
                    continue;
                }
            };
            match command {
                Command::Draw(draw) if self.bound.has_steps() => {
                    self.write_steps(&mut own, &mut part, draw, view)?;
                }
                Command::Barrier(barrier) if self.divides(&barrier) => {
                    self.write_part(&mut own, &mut part, false);
                    self.commands.push(Command::Barrier(barrier));
                }
                Command::SetRenderPipeline(pipeline) => {
                    if pipeline.native.is_some() && pipeline.expansion.is_none() {
                        part.body
                            .push(Command::SetRenderPipeline(Arc::clone(&pipeline)));
                    }
                    self.bound.render = Some(pipeline);
                }
                command => {
                    self.bound.note(&command);
                    part.body.push(command);
                }
            }
        }
        self.write_part(&mut own, &mut part, true);
        Ok(())
    }

    /// A part of a pass that starts here.
    fn part(&self) -> Part {
        Part {
            predicate: self.bound.predicate,
            ..Part::default()
        }
    }

    /// Whether a barrier in a pass has to end it: what follows may be steps that need what the
    /// pass wrote.
    fn divides(&self, barrier: &Barrier) -> bool {
        use crate::command::Stages;
        let before_fragments = Stages::VERTICES | Stages::ARGUMENTS | Stages::INDICES;
        barrier.from.has_any(Stages::FRAGMENTS) && barrier.to.has_any(before_fragments)
    }

    /// Ends a part of a pass: its steps, then the pass itself. The next part keeps what this one
    /// drew.
    fn write_part(&mut self, rendering: &mut Rendering, part: &mut Part, is_last: bool) {
        let next = self.part();
        let part = core::mem::replace(part, next);
        let has_steps = !part.steps.is_empty();
        for step in part.steps {
            self.commands.extend(step);
            self.commands
                .push(Command::Barrier(Barrier::after_compute()));
        }
        if has_steps {
            self.restore_compute();
        }
        if part.changes_predicate {
            self.commands.push(Command::SetPredicate(part.predicate));
        }
        let mut own = rendering.clone();
        let mut resolves = Vec::new();
        let resolves_here = !self.device.driver().facts().copies_images;
        if !is_last || resolves_here {
            for target in targets_of(&mut own) {
                target.is_kept |= !is_last || target.resolve.is_some();
                let resolve = target.resolve.take();
                if is_last && let Some((to, how)) = resolve {
                    resolves.push((target.view, to, how));
                }
            }
        }
        self.commands.push(Command::BeginRendering(Box::new(own)));
        self.commands.extend(part.body);
        self.commands.push(Command::EndRendering);
        if !resolves.is_empty() {
            self.commands
                .push(Command::Barrier(Barrier::from_targets_to_shaders()));
        }
        let Rectangle {
            x,
            y,
            width,
            height,
        } = rendering.area;
        let corner = [x.max(0) as u32, y.max(0) as u32];
        for (from, to, how) in resolves {
            self.attempt(|recorder| {
                recorder.write_resolve((&from, corner), (&to, corner), [width, height], how)
            });
        }
        for target in targets_of(rendering) {
            target.load = LoadTarget::Keep;
        }
    }

    /// Binds again what the program had bound for compute shaders, after steps of ours.
    pub(crate) fn restore_compute(&mut self) {
        let point = BindPoint::Compute;
        let number = point_number(point);
        if let Some(pipeline) = &self.bound.compute {
            let pipeline = Arc::clone(pipeline);
            self.commands.push(Command::SetComputePipeline(pipeline));
        }
        for (table, address) in (0..).zip(self.bound.tables[number]) {
            if let Some(address) = address {
                self.commands.push(set_table(table, address, point));
            }
        }
        let bytes = &self.bound.push_constants[number];
        if !bytes.is_empty() {
            let bytes = bytes.clone().into_boxed_slice();
            self.commands.push(Command::PushConstants {
                point,
                offset: 0,
                bytes,
            });
        }
    }

    /// Writes the steps of a draw, and the draw itself into the pass.
    fn write_steps(
        &mut self,
        rendering: &mut Rendering,
        part: &mut Part,
        draw: Draw,
        view: u32,
    ) -> Result<(), GpuError> {
        let Some(pipeline) = self.bound.render.clone() else {
            return Ok(());
        };
        let numbers = numbers_of(draw);
        for (draw_index, numbers) in (0..).zip(numbers) {
            for (own, before) in self.divided(&pipeline, numbers) {
                let bytes = self.heap_needed(&pipeline, &own);
                if part.heap_bytes != 0 && part.heap_bytes + bytes > HEAP_BYTES {
                    self.write_part(rendering, part, false);
                }
                part.heap_bytes += bytes;
                self.write_one(part, &pipeline, own, [draw_index, view, before], bytes)?;
            }
        }
        Ok(())
    }

    /// The parts of a draw that each have memory enough, and how many primitives of an instance
    /// come before each.
    fn divided(&self, pipeline: &RenderPipeline, numbers: DrawNumbers) -> Vec<(DrawNumbers, u32)> {
        let whole = alloc::vec![(numbers, 0)];
        let DrawNumbers::Known(own, has_indices) = numbers else {
            return whole;
        };
        let needed = self.heap_needed(pipeline, &numbers);
        if needed <= HEAP_BYTES {
            return whole;
        }
        let Some(expansion) = &pipeline.expansion else {
            return whole;
        };
        let is_mesh = expansion.is_mesh;
        let [vertices, instances, first, base, first_instance] = own;
        if !is_mesh && instances > 1 {
            let each = DrawNumbers::Known([vertices, 1, first, base, first_instance], has_indices);
            let parts = self.divided(pipeline, each);
            return (0..instances)
                .flat_map(|instance| {
                    parts.iter().map(move |&(part, before)| {
                        let DrawNumbers::Known(mut own, has_indices) = part else {
                            return (part, before);
                        };
                        own[4] = first_instance + instance;
                        (DrawNumbers::Known(own, has_indices), before)
                    })
                })
                .collect();
        }
        let corners = match self.bound.assembly(expansion) {
            Assembly::Patches(corners) => u32::from(corners),
            Assembly::Points => 1,
            Assembly::Lines => 2,
            Assembly::Triangles => 3,
            _ => return whole,
        };
        if is_mesh || expansion.has_restart && has_indices {
            return whole;
        }
        let primitives = vertices / corners;
        let parts = needed.div_ceil(HEAP_BYTES).min(primitives.into()) as u32;
        let each = primitives.div_ceil(parts.max(1)).max(1);
        (0..primitives.div_ceil(each))
            .map(|part| {
                let before = part * each;
                let count = each.min(primitives - before);
                let own = [
                    count * corners,
                    instances,
                    first + before * corners,
                    base,
                    first_instance,
                ];
                (DrawNumbers::Known(own, has_indices), before)
            })
            .collect()
    }

    /// The most memory a draw takes; all there is where its numbers aren't known.
    fn heap_needed(&self, pipeline: &RenderPipeline, numbers: &DrawNumbers) -> u64 {
        let Some(expansion) = &pipeline.expansion else {
            return 0;
        };
        let HeapNeeds {
            vertex,
            listed_vertex,
            primitive,
            patch,
            divided_patch,
            task,
            mesh,
            draw,
        } = expansion.needs;
        let DrawNumbers::Known(own, _) = *numbers else {
            return HEAP_BYTES;
        };
        let [vertices, instances, third, ..] = own.map(u64::from);
        if expansion.is_mesh {
            /// How many groups a task is taken to start; one that starts more needs its own
            /// draw's memory to be more than others need.
            const GROUPS_OF_A_TASK: u64 = 64;
            let groups = vertices * instances * third;
            let meshes = match expansion.has_tasks {
                true => groups * GROUPS_OF_A_TASK,
                false => groups,
            };
            return groups * task + meshes * mesh + draw;
        }
        let each = most_primitives(self.bound.assembly(expansion), vertices);
        vertices * instances * vertex
            + vertices * listed_vertex
            + each * instances * (primitive + patch + divided_patch)
            + draw
    }

    fn write_one(
        &mut self,
        part: &mut Part,
        pipeline: &Arc<RenderPipeline>,
        numbers: DrawNumbers,
        [draw_index, view, before]: [u32; 3],
        heap_bytes: u64,
    ) -> Result<(), GpuError> {
        let Some(expansion) = &pipeline.expansion else {
            return Ok(());
        };
        let heap = self
            .scratch
            .piece(MemoryPlace::Local, heap_bytes, HEAP_ALIGNMENT)?;
        let block = self.block(&heap, [draw_index, view, before])?;
        let mut first = Vec::new();
        self.give_numbers(&mut first, &block, numbers)?;
        self.bind_for_steps(&mut first, block.address());
        for (number, step) in expansion.steps.iter().enumerate() {
            let mut commands = core::mem::take(&mut first);
            let predicate = self.bound.predicate;
            if predicate.is_some() {
                commands.push(Command::SetPredicate(predicate));
                part.changes_predicate = true;
            }
            if number > 0 {
                self.bind_for_steps(&mut commands, block.address());
            }
            commands.push(Command::SetComputePipeline(Arc::clone(step)));
            commands.push(match number {
                0 => Command::Dispatch { groups: [1; 3] },
                _ => Command::DispatchIndirect {
                    arguments: block.address() + u64::from(left::STEPS) + number as u64 * 16,
                },
            });
            if predicate.is_some() {
                commands.push(Command::SetPredicate(None));
            }
            match part.steps.get_mut(number) {
                Some(level) => level.extend(commands),
                None => part.steps.push(commands),
            }
        }
        if expansion.draws {
            part.body
                .push(Command::SetRenderPipeline(Arc::clone(pipeline)));
            part.body
                .push(set_table(DRAW_TABLE, block.address(), BindPoint::Drawing));
            if expansion.has_indices {
                part.body.push(Command::SetIndexBuffer {
                    range: Range {
                        address: heap.address(),
                        bytes: heap.bytes,
                    },
                    kind: IndexKind::ThirtyTwo,
                });
            }
            part.body.push(Command::Draw(Draw::Indirect {
                arguments: block.address() + u64::from(left::DRAW),
                stride: 0,
                count: DrawCount::Known(1),
                has_indices: expansion.has_indices,
            }));
            if let (true, Some((range, kind))) = (expansion.has_indices, self.bound.indices) {
                part.body.push(Command::SetIndexBuffer { range, kind });
            }
        }
        Ok(())
    }

    /// The block of a draw with everything the program bound.
    fn block(
        &mut self,
        heap: &Piece,
        [draw_index, view, before]: [u32; 3],
    ) -> Result<Piece, GpuError> {
        let block = self.scratch.piece(
            MemoryPlace::Tables,
            DRAW_BLOCK_BYTES.into(),
            BLOCK_ALIGNMENT,
        )?;
        block.write(0, &[0; given::END as usize]);
        block.write_address(given::SELF, block.address());
        block.write_address(given::HEAP, heap.address());
        block.write_address(given::HEAP_END, heap.address() + heap.bytes);
        block.write_word(given::PRIMITIVES_BEFORE, before);
        block.write_word(given::DRAW_INDEX, draw_index);
        block.write_word(given::VIEW_INDEX, view);
        for (place, level) in (0..).zip(self.bound.levels) {
            block.write_word(given::LEVELS + place * 4, level.to_bits());
        }
        for (slot, (range, _)) in (0..).zip(&self.bound.vertices) {
            let at = given::VERTEX_BUFFERS + slot * 16;
            block.write_address(at, range.address);
            block.write_word(at + 8, range.bytes.min(u32::MAX.into()) as u32);
        }
        if let Some((range, kind)) = self.bound.indices {
            block.write_address(given::INDICES, range.address);
            let count = range.bytes / u64::from(kind.bytes());
            block.write_word(given::INDEX_COUNT, count.min(u32::MAX.into()) as u32);
            let restart = match kind {
                IndexKind::Eight => 0xFF,
                IndexKind::Sixteen => 0xFFFF,
                IndexKind::ThirtyTwo => u32::MAX,
            };
            block.write_word(given::RESTART, restart);
        }
        for (number, capture) in (0..).zip(&self.bound.captures) {
            let at = given::CAPTURE_BUFFERS + number * given::CAPTURE_BUFFER_BYTES;
            block.write_address(at, capture.range.address);
            block.write_word(at + 8, capture.range.bytes.min(u32::MAX.into()) as u32);
            block.write_address(at + 16, capture.counter);
        }
        for (stream, &address) in (0..).zip(&self.bound.counted) {
            block.write_address(given::COUNTED + stream * 8, address);
        }
        Ok(block)
    }

    /// Writes how much a draw draws into its block, now or by the GPU.
    fn give_numbers(
        &mut self,
        commands: &mut Vec<Command>,
        block: &Piece,
        numbers: DrawNumbers,
    ) -> Result<(), GpuError> {
        let to = block.address() + u64::from(given::VERTICES);
        let index_bytes = self.bound.indices.map_or(0, |(_, kind)| kind.bytes());
        let is_changed = self.bound.captures.iter().any(|one| one.goes_on);
        match numbers {
            DrawNumbers::Known(own, _) => {
                for (place, word) in (0..).zip(own) {
                    block.write_word(given::VERTICES + place * 4, word);
                }
            }
            DrawNumbers::At {
                address,
                has_indices: true,
            } => commands.push(at(address, to, 20)),
            DrawNumbers::At {
                address,
                has_indices: false,
            } => {
                commands.push(at(address, to, 12));
                commands.push(at(address + 12, to + 16, 4));
            }
            DrawNumbers::GroupsAt(address) => commands.push(at(address, to, 12)),
            DrawNumbers::Counted {
                address,
                has_indices,
                count,
                number,
            } => {
                let steps = self.device.own_steps(StepsKey::TakeArguments)?;
                let halves = |address: u64| [address as u32, (address >> 32) as u32];
                let mut own = [0; arguments::BYTES / 4];
                for (place, address) in [
                    (arguments::FROM, address),
                    (arguments::COUNT, count),
                    (arguments::BLOCK, block.address()),
                ] {
                    let place = place as usize;
                    own[place..place + 2].copy_from_slice(&halves(address));
                }
                own[arguments::NUMBER as usize] = number;
                own[arguments::HAS_INDICES as usize] = has_indices.into();
                commands.push(Command::SetComputePipeline(Arc::clone(&steps[0])));
                commands.push(Command::PushConstants {
                    point: BindPoint::Compute,
                    offset: 0,
                    bytes: words(&own),
                });
                commands.push(Command::Dispatch { groups: [1; 3] });
            }
        }
        let has_indices = match numbers {
            DrawNumbers::Known(_, has_indices)
            | DrawNumbers::At { has_indices, .. }
            | DrawNumbers::Counted { has_indices, .. } => has_indices,
            DrawNumbers::GroupsAt(_) => false,
        };
        let index_bytes = if has_indices { index_bytes } else { 0 };
        block.write_word(given::INDEX_BYTES, index_bytes);
        for (number, capture) in (0..).zip(&mut self.bound.captures) {
            if capture.goes_on && capture.counter != 0 {
                let to = given::CAPTURE_BUFFERS + number * given::CAPTURE_BUFFER_BYTES + 12;
                commands.push(at(capture.counter, block.address() + u64::from(to), 4));
            }
            capture.goes_on = true;
        }
        if is_changed || !matches!(numbers, DrawNumbers::Known(..)) {
            commands.push(Command::Barrier(Barrier::full()));
        }
        Ok(())
    }

    /// Binds a draw's tables and push constants for its steps.
    fn bind_for_steps(&self, commands: &mut Vec<Command>, block: u64) {
        let own = point_number(BindPoint::Drawing);
        for (table, address) in (0..).zip(self.bound.tables[own]) {
            if let Some(address) = address {
                commands.push(set_table(table, address, BindPoint::Compute));
            }
        }
        commands.push(set_table(DRAW_TABLE, block, BindPoint::Compute));
        let bytes = &self.bound.push_constants[own];
        if !bytes.is_empty() {
            commands.push(Command::PushConstants {
                point: BindPoint::Compute,
                offset: 0,
                bytes: bytes.clone().into_boxed_slice(),
            });
        }
    }
}

impl Bound {
    fn has_steps(&self) -> bool {
        self.render
            .as_ref()
            .is_some_and(|pipeline| pipeline.expansion.is_some())
    }

    /// How the vertices a program draws are put together before the steps.
    fn assembly(&self, expansion: &Expansion) -> Assembly {
        match (expansion.assembly, self.patch_vertices) {
            (Assembly::Patches(_), Some(vertices)) => Assembly::Patches(vertices),
            (own, _) => self.topology.unwrap_or(own),
        }
    }

    fn set(&mut self, state: &InPass) {
        match *state {
            InPass::SetCaptures(captures) => self.captures = captures,
            InPass::SetCounted(counted) => self.counted = counted,
            InPass::SetLevels(levels) => self.levels = levels,
            InPass::SetPatchVertices(vertices) => self.patch_vertices = Some(vertices),
            InPass::Command(_) => {}
        }
    }

    /// Remembers what a command binds.
    fn note(&mut self, command: &Command) {
        match command {
            Command::SetRenderPipeline(pipeline) => self.render = Some(Arc::clone(pipeline)),
            Command::SetComputePipeline(pipeline) => self.compute = Some(Arc::clone(pipeline)),
            &Command::SetTable {
                point,
                table,
                address,
            } => {
                if let Some(own) = self.tables[point_number(point)].get_mut(usize::from(table)) {
                    *own = Some(address);
                }
            }
            Command::PushConstants {
                point,
                offset,
                bytes,
            } => {
                let own = &mut self.push_constants[point_number(*point)];
                let offset = usize::from(*offset);
                let end = (offset + bytes.len()).min(MOST_PUSH_CONSTANTS);
                if own.len() < end {
                    own.resize(end, 0);
                }
                if let Some(own) = own.get_mut(offset..end) {
                    own.copy_from_slice(&bytes[..end - offset]);
                }
            }
            &Command::SetVertexBuffer {
                slot,
                range,
                stride,
            } => {
                if let Some(own) = self.vertices.get_mut(usize::from(slot)) {
                    *own = (range, stride);
                }
            }
            &Command::SetIndexBuffer { range, kind } => self.indices = Some((range, kind)),
            &Command::SetPredicate(predicate) => self.predicate = predicate,
            Command::SetViewports { first, viewports } => {
                put(&mut self.viewports, *first, viewports);
            }
            Command::SetScissors { first, scissors } => put(&mut self.scissors, *first, scissors),
            &Command::SetDynamic(DynamicState::Topology(topology)) => {
                self.topology = Some(topology);
            }
            _ => {}
        }
    }
}

/// Puts `new` into `known` from place `first` on.
fn put<T: Clone + Default>(known: &mut Vec<T>, first: u32, new: &[T]) {
    let first = first as usize;
    if known.len() < first + new.len() {
        known.resize(first + new.len(), T::default());
    }
    known[first..first + new.len()].clone_from_slice(new);
}

fn targets_of(rendering: &mut Rendering) -> impl Iterator<Item = &mut Target> {
    rendering
        .colours
        .iter_mut()
        .flatten()
        .chain(&mut rendering.depth)
        .chain(&mut rendering.stencil)
}

/// The pass of one view: a layer of each target.
fn of_view(rendering: &Rendering, view: u32) -> Rendering {
    let mut own = rendering.clone();
    own.view_mask = 1 << view;
    own.layers = 1;
    for target in targets_of(&mut own) {
        target.view = target.view.part(0, view);
        if let Some((to, _)) = &mut target.resolve {
            *to = to.part(0, view);
        }
    }
    own
}

fn numbers_of(draw: Draw) -> Vec<DrawNumbers> {
    let each = |arguments: u64, stride: u32, count: DrawCount, has_indices: bool| {
        let address = move |number: u32| arguments + u64::from(number) * u64::from(stride);
        match count {
            DrawCount::Known(count) => (0..count)
                .map(|number| DrawNumbers::At {
                    address: address(number),
                    has_indices,
                })
                .collect::<Vec<_>>(),
            DrawCount::At {
                address: count,
                most,
            } => (0..most)
                .map(|number| DrawNumbers::Counted {
                    address: address(number),
                    has_indices,
                    count,
                    number,
                })
                .collect(),
        }
    };
    match draw {
        Draw::Vertices {
            vertices,
            instances,
            first_vertex,
            first_instance,
        } => {
            let own = [vertices, instances, first_vertex, 0, first_instance];
            alloc::vec![DrawNumbers::Known(own, false)]
        }
        Draw::Indices {
            indices,
            instances,
            first_index,
            base_vertex,
            first_instance,
        } => {
            let base = base_vertex as u32;
            let own = [indices, instances, first_index, base, first_instance];
            alloc::vec![DrawNumbers::Known(own, true)]
        }
        Draw::Indirect {
            arguments,
            stride,
            count,
            has_indices,
        } => each(arguments, stride, count, has_indices),
        Draw::Meshes {
            groups: [across, down, deep],
        } => alloc::vec![DrawNumbers::Known([across, down, deep, 0, 0], false)],
        Draw::IndirectMeshes {
            arguments,
            stride,
            count,
        } => match count {
            DrawCount::Known(count) => (0..count)
                .map(|number| {
                    DrawNumbers::GroupsAt(arguments + u64::from(number) * u64::from(stride))
                })
                .collect(),
            count @ DrawCount::At { .. } => each(arguments, stride, count, false),
        },
    }
}
