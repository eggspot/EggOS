//! Which steps a draw takes, and the shaders between them that say how much the next ones do.

use super::block::{self, Area, Heap, Word, given};
use super::capture::{CAPTURE_AREAS, Capturing};
use super::culling::Culling;
use super::emission::{self, Emission, Source};
use super::layout::Layout;
use super::mesh::{self, MeshLayout, TASK_AREAS, TASK_SUMS};
use super::patches::{self, PLACE_BYTES, PatchLayout, plain_control};
use super::tessellator::{self, Division};
use super::vertices::{self, GROUP, into_compute};
use super::{Expanded, HeapNeeds, LastDraw, MeshPipeline, Pipeline, fetch};
use crate::builder::Builder;
use crate::ir::{Alu, Shader, Stage, Topology, Value};
use crate::steps::code::{self, Counter};
use crate::steps::sums::{self, Sums};
use alloc::borrow::Cow;
use alloc::vec::Vec;

const PATCH_AREAS: [Area; 3] = [Area::PatchCounts, Area::PatchSums, Area::PatchBlocks];
const PATCH_SUMS: Sums = block::sums_of(PATCH_AREAS, 2, Word::Patches);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Start,
    Vertices,
    List,
    Control,
    Count,
    /// The three steps of the sums over patches.
    PatchSums(u32),
    Divide,
    Evaluate,
    Geometry,
    CaptureSums(u32),
    Capture,
}

/// What patches go through.
struct Tessellation<'a> {
    control: Cow<'a, Shader>,
    evaluation: &'a Shader,
    layout: PatchLayout,
    division: Division,
    evaluated: Layout,
}

/// What primitives go through before the last draw.
struct Primitives<'a> {
    shader: Cow<'a, Shader>,
    emission: Emission,
    capturing: Option<Capturing>,
}

struct Plan<'a> {
    pipeline: &'a Pipeline<'a>,
    vertex: Layout,
    tessellation: Option<Tessellation<'a>>,
    primitives: Option<Primitives<'a>>,
    steps: Vec<Step>,
}

pub(super) fn expand(pipeline: &Pipeline) -> Expanded {
    let plan = Plan::of(pipeline);
    Expanded {
        steps: plan.steps.iter().map(|&step| plan.shader(step)).collect(),
        needs: plan.needs(),
        last: pipeline.rasterises.then(|| plan.last()),
    }
}

impl<'a> Plan<'a> {
    fn of(pipeline: &'a Pipeline<'a>) -> Self {
        let vertex = Layout::of(&pipeline.vertex.outputs, |_| true);
        let tessellation = pipeline
            .evaluation
            .map(|evaluation| Tessellation::of(pipeline, evaluation));
        let mut plan = Self {
            primitives: Primitives::of(pipeline, tessellation.as_ref()),
            pipeline,
            vertex,
            tessellation,
            steps: Vec::new(),
        };
        plan.steps = plan.all_steps();
        plan
    }

    fn all_steps(&self) -> Vec<Step> {
        let mut steps = alloc::vec![Step::Start, Step::Vertices];
        if self.pipeline.has_restart {
            steps.push(Step::List);
        }
        if self.tessellation.is_some() {
            steps.extend([Step::Control, Step::Count]);
            steps.extend((0..sums::STEPS).map(Step::PatchSums));
            steps.push(Step::Divide);
        }
        if let Some(primitives) = &self.primitives {
            if self.tessellation.is_some() {
                steps.push(Step::Evaluate);
            }
            steps.push(Step::Geometry);
            if primitives.capturing.is_some() {
                steps.extend((0..sums::STEPS).map(Step::CaptureSums));
                steps.push(Step::Capture);
            }
        }
        steps
    }

    fn needs(&self) -> HeapNeeds {
        /// The most vertices and primitives that a patch is divided into: a square with every
        /// level at 64.
        const MOST_PLACES: u64 = 63 * 63 + 4 * 64;
        const MOST_DIVIDED: u64 = 2 * 64 * 64;
        let each = |emission: &Emission| {
            let sums = 9 * emission.streams.len() as u64;
            u64::from(emission.room() * emission.layout.bytes + emission.indices() * 4)
                + u64::from(emission.captured_bytes())
                + sums
        };
        let of_primitive = self.primitives.as_ref().map_or(0, |primitives| {
            u64::from(primitives.emission.invocations) * each(&primitives.emission)
        });
        let assembly = self.pipeline.assembly;
        let listed = u64::from(assembly.most_corners_of_a_vertex()) * 4;
        let mut needs = HeapNeeds {
            vertex: self.vertex.bytes.into(),
            listed_vertex: if self.pipeline.has_restart { listed } else { 0 },
            draw: block::MOST_AREAS_BYTES,
            ..HeapNeeds::default()
        };
        match &self.tessellation {
            None => needs.primitive = of_primitive,
            Some(patches) => {
                let corners = u64::from(patches.division.corners());
                let evaluated = match self.primitives {
                    Some(_) => u64::from(patches.evaluated.bytes),
                    None => 0,
                };
                needs.patch = u64::from(patches.layout.bytes() + 3 * PATCH_SUMS.bytes());
                needs.divided_patch = MOST_PLACES * (u64::from(PLACE_BYTES) + evaluated)
                    + MOST_DIVIDED * (corners * 4 + of_primitive);
            }
        }
        needs
    }

    /// The number of `step`, or how many there are where it isn't one.
    fn number(&self, step: Step) -> u32 {
        let place = self.steps.iter().position(|&one| one == step);
        crate::ir::number(place.unwrap_or(self.steps.len()))
    }

    fn after(&self, step: Step) -> core::ops::Range<u32> {
        self.number(step) + 1..crate::ir::number(self.steps.len())
    }

    /// How the primitives of the draw, or its patches, are put together.
    const fn drawn(&self) -> Source {
        match self.pipeline.has_restart {
            true => Source::Listed(self.pipeline.assembly.corners()),
            false => Source::Drawn {
                assembly: self.pipeline.assembly,
                provokes_last: self.pipeline.provokes_last,
            },
        }
    }

    fn shader(&self, step: Step) -> Shader {
        let pipeline = self.pipeline;
        match (step, &self.tessellation, &self.primitives) {
            (Step::Vertices, ..) => {
                vertices::as_compute(pipeline.vertex, pipeline.attributes, &self.vertex)
            }
            (Step::List, ..) => self.list(),
            (Step::Control, Some(patches), _) => patches::control(
                &patches.control,
                (pipeline.assembly.corners(), pipeline.has_restart),
                &self.vertex,
                &patches.layout,
            ),
            (Step::Count, Some(patches), _) => {
                tessellator::counting(&patches.layout, patches.division)
            }
            (Step::PatchSums(0), ..) => PATCH_SUMS.add_blocks(),
            (Step::PatchSums(1), Some(patches), _) => self.size_places(patches),
            (Step::PatchSums(_), ..) => PATCH_SUMS.spread(),
            (Step::Divide, Some(patches), _) => {
                tessellator::dividing(&patches.layout, patches.division)
            }
            (Step::Evaluate, Some(patches), _) => {
                patches::evaluation(patches.evaluation, &patches.layout, &patches.evaluated)
            }
            (Step::Geometry, patches, Some(primitives)) => {
                let (source, inputs) = match patches {
                    Some(patches) => (
                        Source::Divided(patches.division.corners()),
                        &patches.evaluated,
                    ),
                    None => (self.drawn(), &self.vertex),
                };
                emission::geometry(&primitives.shader, source, inputs, &primitives.emission)
            }
            (Step::CaptureSums(part), _, Some(primitives)) => match (part, &primitives.capturing) {
                (1, Some(capturing)) => capturing.limit(&primitives.emission),
                (0, Some(capturing)) => capturing.sums.add_blocks(),
                (_, Some(capturing)) => capturing.sums.spread(),
                (_, None) => self.start(),
            },
            (Step::Capture, _, Some(primitives)) => match &primitives.capturing {
                Some(capturing) => capturing.copy(&primitives.emission),
                None => self.start(),
            },
            _ => self.start(),
        }
    }

    /// The first step: how many vertices there are, and what follows from it.
    fn start(&self) -> Shader {
        let mut shader = empty();
        let builder = &mut shader;
        block::clear(builder);
        let heap = Heap::start(builder);
        let [vertices, instances] =
            [given::VERTICES, given::INSTANCES].map(|at| block::word(builder, at));
        let all = code::product(builder, vertices, instances);
        heap.give(builder, Area::Vertices, all, self.vertex.bytes);
        let one = builder.integer(1);
        let groups = code::groups_for(builder, vertices, GROUP);
        let step = self.number(Step::Vertices);
        block::leave_groups(builder, step, [groups, instances, one]);
        if self.pipeline.has_restart {
            let each = builder.integer(self.pipeline.assembly.most_corners_of_a_vertex());
            let corners = code::product(builder, vertices, each);
            heap.give(builder, Area::Corners, corners, 4);
            block::leave_groups(builder, self.number(Step::List), [one; 3]);
        } else {
            let primitives = self.pipeline.assembly.count(builder, vertices);
            self.size_primitives_drawn(builder, &heap, primitives);
        }
        heap.close(builder, self.after(Step::Start));
        into_compute(shader.finish(), [1; 3])
    }

    /// Lists the corners of an instance's primitives where indices say that a strip ends.
    fn list(&self) -> Shader {
        let mut shader = empty();
        let builder = &mut shader;
        let zero = builder.integer(0);
        let vertices = block::word(builder, given::VERTICES);
        let restart = block::word(builder, given::RESTART);
        let index_bytes = block::word(builder, given::INDEX_BYTES);
        let has_indices = builder.is_nonzero(index_bytes);
        let corners = block::area(builder, Area::Corners);
        let [from, listed] = [(); 2].map(|()| Counter::new(builder, zero));
        let places = builder.iadd_constant(vertices, 1);
        code::for_each(builder, places, |builder, place| {
            let is_end = builder.alu(Alu::IEqual, &[place, vertices]);
            let index = vertices::index_at(builder, place);
            let is_restart = builder.alu(Alu::IEqual, &[index, restart]);
            let is_restart = code::both(builder, is_restart, has_indices);
            let ends = builder.alu(Alu::Or, &[is_end, is_restart]);
            code::when(builder, ends, |builder| {
                let first = from.get(builder);
                let count = builder.alu(Alu::ISub, &[place, first]);
                let primitives = self.pipeline.assembly.count(builder, count);
                code::for_each(builder, primitives, |builder, primitive| {
                    let own = self.pipeline.assembly.vertices(
                        builder,
                        primitive,
                        count,
                        self.pipeline.provokes_last,
                    );
                    let own: Vec<Value> = own
                        .into_iter()
                        .map(|vertex| builder.iadd(first, vertex))
                        .collect();
                    let number = listed.add(builder, 1);
                    let bytes = self.pipeline.assembly.corners() * 4;
                    let to = code::element(builder, corners, number, bytes);
                    code::store(builder, to, &own);
                });
                let next = builder.iadd_constant(place, 1);
                from.set(builder, next);
            });
        });
        let primitives = listed.get(builder);
        let heap = Heap::open(builder);
        self.size_primitives_drawn(builder, &heap, primitives);
        heap.close(builder, self.after(Step::List));
        into_compute(shader.finish(), [1; 3])
    }

    /// Sizes what so many primitives, or patches, of each instance go to next.
    fn size_primitives_drawn(&self, builder: &mut Builder, heap: &Heap, each: Value) {
        let instances = block::word(builder, given::INSTANCES);
        match (&self.tessellation, &self.primitives) {
            (Some(patches), _) => self.size_patches(builder, heap, patches, [each, instances]),
            (None, Some(primitives)) => {
                self.size_geometry(builder, heap, primitives, [each, instances]);
            }
            (None, None) => {}
        }
    }

    fn size_patches(
        &self,
        builder: &mut Builder,
        heap: &Heap,
        patches: &Tessellation,
        [each, instances]: [Value; 2],
    ) {
        let one = builder.integer(1);
        let all = code::product(builder, each, instances);
        block::leave_number(builder, Word::PatchesOfInstance, each);
        block::leave_number(builder, Word::Patches, all);
        heap.give(builder, Area::Patches, all, patches.layout.bytes());
        block::leave_groups(builder, self.number(Step::Control), [each, instances, one]);
        let groups = code::groups_for(builder, all, GROUP);
        for step in [Step::Count, Step::Divide] {
            block::leave_groups(builder, self.number(step), [groups, one, one]);
        }
        let first = self.number(Step::PatchSums(0));
        block::size_sums(builder, heap, (&PATCH_SUMS, PATCH_AREAS), first, all);
    }

    /// The step in the middle of the sums over patches: how many vertices and corners they are
    /// divided into.
    fn size_places(&self, patches: &Tessellation) -> Shader {
        PATCH_SUMS.add_all(|builder, totals| {
            let [places, corners] = [totals[0], totals[1]];
            let heap = Heap::open(builder);
            heap.give(builder, Area::Places, places, PLACE_BYTES);
            let start = heap.give(builder, Area::Corners, corners, 4);
            match &self.primitives {
                Some(primitives) => {
                    let one = builder.integer(1);
                    let bytes = patches.evaluated.bytes;
                    heap.give(builder, Area::Evaluated, places, bytes);
                    block::leave_number(builder, Word::Evaluations, places);
                    let groups = code::groups_for(builder, places, GROUP);
                    let step = self.number(Step::Evaluate);
                    block::leave_groups(builder, step, [groups, one, one]);
                    let each = code::divide(builder, corners, patches.division.corners());
                    self.size_geometry(builder, &heap, primitives, [each, one]);
                }
                None => block::leave_draw(builder, corners, Some(start)),
            }
            heap.close(builder, self.after(Step::PatchSums(1)));
        })
    }

    fn size_geometry(
        &self,
        builder: &mut Builder,
        heap: &Heap,
        primitives: &Primitives,
        [each, instances]: [Value; 2],
    ) {
        let emission = &primitives.emission;
        let times = builder.integer(emission.invocations);
        let own = code::product(builder, each, times);
        let all = code::product(builder, own, instances);
        block::leave_number(builder, Word::Primitives, each);
        block::leave_number(builder, Word::Invocations, all);
        let one = builder.integer(1);
        let groups = code::groups_for(builder, own, GROUP);
        let step = self.number(Step::Geometry);
        block::leave_groups(builder, step, [groups, instances, one]);
        let bytes = emission.room() * emission.layout.bytes;
        heap.give(builder, Area::Emitted, all, bytes);
        if emission.is_drawn {
            let indices = emission.indices();
            let start = heap.give(builder, Area::Indices, all, indices * 4);
            let indices = builder.integer(indices);
            let count = code::product(builder, all, indices);
            block::leave_draw(builder, count, Some(start));
        }
        if let Some(capturing) = &primitives.capturing {
            heap.give(builder, Area::Captured, all, emission.captured_bytes());
            let first = self.number(Step::CaptureSums(0));
            let sums = (&capturing.sums, CAPTURE_AREAS);
            block::size_sums(builder, heap, sums, first, all);
            let groups = code::groups_for(builder, all, GROUP);
            let step = self.number(Step::Capture);
            block::leave_groups(builder, step, [groups, one, one]);
        }
    }

    fn last(&self) -> LastDraw {
        let pipeline = self.pipeline;
        match (&self.primitives, &self.tessellation) {
            (Some(primitives), _) => LastDraw {
                vertex: fetch::emitted(
                    &primitives.shader.outputs,
                    &primitives.emission.layout,
                    pipeline.has_cull_distances,
                ),
                topology: primitives.emission.topology(),
                has_indices: true,
            },
            (None, Some(patches)) => LastDraw {
                vertex: patches::last_evaluation(
                    patches.evaluation,
                    &patches.layout,
                    pipeline.gives_primitive_number,
                ),
                topology: match patches.division.corners() {
                    1 => Topology::Points,
                    2 => Topology::Lines,
                    _ => Topology::Triangles,
                },
                has_indices: true,
            },
            (None, None) => LastDraw {
                vertex: pipeline.vertex.clone(),
                topology: Topology::Triangles,
                has_indices: false,
            },
        }
    }
}

fn empty() -> Builder {
    Builder::new(Shader::new(Stage::Compute))
}

impl<'a> Tessellation<'a> {
    fn of(pipeline: &Pipeline<'a>, evaluation: &'a Shader) -> Self {
        let control = match pipeline.control {
            Some(control) => Cow::Borrowed(control),
            None => {
                let vertices = pipeline.assembly.corners();
                Cow::Owned(plain_control(&pipeline.vertex.outputs, vertices))
            }
        };
        Self {
            layout: PatchLayout::of(&control),
            division: Division::of(&control, evaluation),
            evaluated: Layout::of(&evaluation.outputs, |_| true),
            control,
            evaluation,
        }
    }
}

impl<'a> Primitives<'a> {
    /// What becomes of the primitives; `None` where the last draw can take them as they are.
    fn of(pipeline: &Pipeline<'a>, tessellation: Option<&Tessellation<'a>>) -> Option<Self> {
        let before = pipeline.evaluation.unwrap_or(pipeline.vertex);
        let shader = match pipeline.geometry {
            Some(geometry) => Cow::Borrowed(geometry),
            None if tessellation.is_none() || pipeline.follows(before) => {
                const ALL: [u32; 3] = [0, 1, 2];
                let corners = match tessellation {
                    Some(patches) => &ALL[..patches.division.corners() as usize],
                    None => pipeline.assembly.own_corners(),
                };
                let gives_number = pipeline.gives_primitive_number;
                Cow::Owned(emission::pass_through(before, corners, gives_number))
            }
            None => return None,
        };
        let culling = match pipeline.has_cull_distances {
            true => Culling::default(),
            false => Culling::of(&shader.outputs),
        };
        let mut streams: Vec<u8> = shader
            .captures
            .iter()
            .map(|capture| capture.stream)
            .collect();
        if pipeline.counts_primitives {
            streams.extend(0..pipeline.streams());
        }
        streams.sort_unstable();
        streams.dedup();
        let emission = Emission {
            layout: Layout::of(&shader.outputs, |_| true),
            vertices: shader.execution.vertices,
            invocations: shader.execution.invocations.max(1),
            corners: match shader.execution.output {
                Topology::Points => 1,
                Topology::Lines | Topology::LineStrip => 2,
                _ => 3,
            },
            draws_lists: pipeline.geometry.is_none() || !culling.is_empty(),
            culling,
            streams,
            is_drawn: pipeline.rasterises,
            provokes_last: pipeline.provokes_last,
        };
        let capturing =
            (!emission.streams.is_empty()).then(|| Capturing::of(&shader, emission.streams.len()));
        Some(Self {
            shader,
            emission,
            capturing,
        })
    }
}

pub(super) fn expand_mesh(pipeline: &MeshPipeline) -> Expanded {
    let layout = MeshLayout::of(pipeline.mesh);
    let mesh = mesh::mesh(pipeline.mesh, pipeline.task, &layout);
    let steps = match pipeline.task {
        None => alloc::vec![start_meshes(&layout), mesh],
        Some(task) => alloc::vec![
            start_tasks(task),
            mesh::task(task),
            TASK_SUMS.add_blocks(),
            size_started(&layout),
            TASK_SUMS.spread(),
            mesh,
        ],
    };
    let last = pipeline.rasterises.then(|| LastDraw {
        vertex: fetch::meshed(&pipeline.mesh.outputs, &layout, pipeline.has_cull_distances),
        topology: layout.topology(),
        has_indices: false,
    });
    let of_group = u64::from(layout.vertex.bytes * layout.most_vertices)
        + u64::from(layout.primitive.bytes * layout.most_primitives)
        + 8;
    let of_task = |task: &Shader| u64::from(mesh::payload_bytes(task) + 3 * TASK_SUMS.bytes());
    Expanded {
        steps,
        needs: HeapNeeds {
            task: pipeline.task.map_or(0, of_task),
            mesh: of_group,
            draw: block::MOST_AREAS_BYTES,
            ..HeapNeeds::default()
        },
        last,
    }
}

const TASK_STEP: u32 = 1;
const TASK_SUM_STEP: u32 = 2;
const MESH_STEP_AFTER_TASKS: u32 = TASK_SUM_STEP + sums::STEPS;

fn start_meshes(layout: &MeshLayout) -> Shader {
    let mut builder = empty();
    block::clear(&mut builder);
    let heap = Heap::start(&mut builder);
    let groups = mesh::drawn_groups(&mut builder);
    let all = mesh::all_groups(&mut builder, &groups);
    block::leave_groups(&mut builder, 1, groups);
    layout.size(&mut builder, &heap, all);
    heap.close(&mut builder, 1..2);
    into_compute(builder.finish(), [1; 3])
}

fn start_tasks(task: &Shader) -> Shader {
    let mut builder = empty();
    block::clear(&mut builder);
    let heap = Heap::start(&mut builder);
    let groups = mesh::drawn_groups(&mut builder);
    let all = mesh::all_groups(&mut builder, &groups);
    block::leave_number(&mut builder, Word::Tasks, all);
    block::leave_groups(&mut builder, TASK_STEP, groups);
    heap.give(&mut builder, Area::Payloads, all, mesh::payload_bytes(task));
    let sums = (&TASK_SUMS, TASK_AREAS);
    block::size_sums(&mut builder, &heap, sums, TASK_SUM_STEP, all);
    heap.close(&mut builder, TASK_STEP..MESH_STEP_AFTER_TASKS + 1);
    into_compute(builder.finish(), [1; 3])
}

fn size_started(layout: &MeshLayout) -> Shader {
    TASK_SUMS.add_all(|builder, totals| {
        let heap = Heap::open(builder);
        let one = builder.integer(1);
        block::leave_groups(builder, MESH_STEP_AFTER_TASKS, [totals[0], one, one]);
        layout.size(builder, &heap, totals[0]);
        heap.close(builder, TASK_SUM_STEP + 2..MESH_STEP_AFTER_TASKS + 1);
    })
}
