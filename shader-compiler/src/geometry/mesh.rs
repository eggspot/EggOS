//! Task and mesh shaders as compute: every group leaves its vertices, its primitives and how many
//! of each there are, and the last draw goes through all the primitives there could be.

use super::block::{self, Area, Heap, Word, given};
use super::layout::{Component, Layout};
use super::patches::order_memory;
use super::vertices::{drawn, into_compute};
use crate::builder::Builder;
use crate::ir::{
    Alu, Kind, Shader, Slot, Space, SystemValue, Topology, Value, Varying, Width, slot,
};
use crate::passes::rewrite::{Rewriter, rewrite_into};
use crate::steps::code;
use crate::steps::sums::Sums;
use alloc::vec::Vec;

/// The bytes before a task's payload: how many groups it starts, along three axes.
const PAYLOAD_AT: u32 = 16;

/// How many groups each task starts.
pub(super) const TASK_SUMS: Sums = block::sums_of(TASK_AREAS, 1, Word::Tasks);
pub(super) const TASK_AREAS: [Area; 3] = [Area::TaskCounts, Area::TaskSums, Area::TaskBlocks];

/// Where what the groups of a mesh shader give is.
#[derive(Debug, Clone)]
pub(super) struct MeshLayout {
    pub vertex: Layout,
    pub primitive: Layout,
    pub most_vertices: u32,
    pub most_primitives: u32,
    pub corners: u32,
}

fn is_of_primitive(varying: &Varying) -> bool {
    varying.per_primitive || is_of_primitive_slot(varying.slot)
}

const fn is_of_primitive_slot(slot: Slot) -> bool {
    matches!(slot, slot::PRIMITIVE_INDICES | slot::CULL_PRIMITIVE)
}

impl MeshLayout {
    pub(super) fn of(mesh: &Shader) -> Self {
        let mut outputs = mesh.outputs.clone();
        outputs.push(Varying {
            float: false,
            ..Varying::float(slot::PRIMITIVE_INDICES, 0b111)
        });
        Self {
            vertex: Layout::of(&outputs, |varying| !is_of_primitive(varying)),
            primitive: Layout::of(&outputs, is_of_primitive),
            most_vertices: mesh.execution.vertices.max(1),
            most_primitives: mesh.execution.primitives.max(1),
            corners: match mesh.execution.output {
                Topology::Points => 1,
                Topology::Lines | Topology::LineStrip => 2,
                _ => 3,
            },
        }
    }

    pub(super) const fn topology(&self) -> Topology {
        match self.corners {
            1 => Topology::Points,
            2 => Topology::Lines,
            _ => Topology::Triangles,
        }
    }

    /// How many vertices and primitives a group has.
    pub(super) fn counts(&self, builder: &mut Builder, group: Value) -> [Value; 2] {
        let place = Self::counts_at(builder, group);
        let words = code::load(builder, place, 2);
        [words[0], words[1]]
    }

    fn counts_at(builder: &mut Builder, group: Value) -> Value {
        let counts = block::area(builder, Area::MeshCounts);
        code::element(builder, counts, group, 8)
    }

    pub(super) fn vertex_record(&self, builder: &mut Builder, group: Value, own: Value) -> Value {
        let of = (Area::MeshVertices, self.most_vertices, self.vertex.bytes);
        Self::record(builder, of, group, own)
    }

    pub(super) fn primitive_record(
        &self,
        builder: &mut Builder,
        group: Value,
        own: Value,
    ) -> Value {
        let of = (
            Area::MeshPrimitives,
            self.most_primitives,
            self.primitive.bytes,
        );
        Self::record(builder, of, group, own)
    }

    /// Where element `own` of the group's is, or its last where it has fewer.
    fn record(
        builder: &mut Builder,
        (area, most, bytes): (Area, u32, u32),
        group: Value,
        own: Value,
    ) -> Value {
        let last = builder.integer(most - 1);
        let own = builder.alu(Alu::UMin, &[own, last]);
        let before = builder.imul_constant(group, most);
        let number = builder.iadd(before, own);
        let start = block::area(builder, area);
        code::element(builder, start, number, bytes)
    }

    pub(super) fn corners_of(&self, builder: &mut Builder, primitive: Value) -> Vec<Value> {
        (0..)
            .take(self.corners as usize)
            .map(|component| {
                let at = Component {
                    slot: slot::PRIMITIVE_INDICES,
                    component,
                    index: None,
                };
                self.primitive.read(builder, primitive, at, Width::W32)
            })
            .collect()
    }

    /// Whether the shader left the primitive out.
    pub(super) fn is_culled(&self, builder: &mut Builder, primitive: Value) -> Value {
        if !self.primitive.has(slot::CULL_PRIMITIVE) {
            return builder.truth(false);
        }
        let at = Component {
            slot: slot::CULL_PRIMITIVE,
            component: 0,
            index: None,
        };
        let word = self.primitive.read(builder, primitive, at, Width::W32);
        builder.is_nonzero(word)
    }

    /// Gives memory for so many groups and says how much is drawn.
    pub(super) fn size(&self, builder: &mut Builder, heap: &Heap, groups: Value) {
        block::leave_number(builder, Word::MeshGroups, groups);
        let bytes = self.vertex.bytes * self.most_vertices;
        heap.give(builder, Area::MeshVertices, groups, bytes);
        let bytes = self.primitive.bytes * self.most_primitives;
        heap.give(builder, Area::MeshPrimitives, groups, bytes);
        heap.give(builder, Area::MeshCounts, groups, 8);
        let each = builder.integer(self.most_primitives * self.corners);
        let count = code::product(builder, groups, each);
        block::leave_draw(builder, count, None);
    }
}

/// The bytes of what a task leaves.
pub(super) const fn payload_bytes(task: &Shader) -> u32 {
    PAYLOAD_AT + task.payload_bytes.next_multiple_of(16)
}

/// How many groups the draw asks for along each axis.
pub(super) fn drawn_groups(builder: &mut Builder) -> [Value; 3] {
    [given::VERTICES, given::INSTANCES, given::FIRST].map(|at| block::word(builder, at))
}

/// The number of the invocation's own group among all of the dispatch.
fn own_group(builder: &mut Builder) -> Value {
    let [x, y, z] = [0, 1, 2].map(|axis| builder.system(SystemValue::WorkgroupId(axis)));
    let [across, down] = [0, 1].map(|axis| builder.system(SystemValue::WorkgroupCount(axis)));
    let rows = code::multiply(builder, z, down);
    let rows = builder.iadd(rows, y);
    let before = code::multiply(builder, rows, across);
    builder.iadd(before, x)
}

/// Has only the group's first invocation run `body`.
fn once(builder: &mut Builder, body: impl FnOnce(&mut Builder)) {
    let own = builder.system(SystemValue::LocalInvocationIndex);
    let is_first = code::is_equal(builder, own, 0);
    code::when(builder, is_first, body);
}

/// An access to the payload as one to the memory at `payload` that holds it.
fn to_payload(builder: &mut Builder, kind: Kind, payload: Value) -> Kind {
    match kind {
        Kind::Read {
            space: Space::TaskPayload,
            address,
            alignment,
            access,
        } => Kind::Read {
            space: Space::Global,
            address: code::after(builder, payload, address),
            alignment,
            access,
        },
        Kind::Write {
            space: Space::TaskPayload,
            address,
            values,
            alignment,
            mut access,
        } => {
            access.coherent = true;
            Kind::Write {
                space: Space::Global,
                address: code::after(builder, payload, address),
                values,
                alignment,
                access,
            }
        }
        Kind::Atomic {
            space: Space::TaskPayload,
            operation,
            address,
            value,
            compare,
        } => Kind::Atomic {
            space: Space::Global,
            operation,
            address: code::after(builder, payload, address),
            value,
            compare,
        },
        kind => order_memory(kind),
    }
}

struct Tasker {
    /// Where the task's count goes, and what it leaves for its groups.
    count: Value,
    record: Value,
    payload: Value,
}

/// `shader`, a task shader, as a compute shader that leaves its payload and its counts.
pub(super) fn task(shader: &Shader) -> Shader {
    let mut shader = shader.clone();
    let bytes = payload_bytes(&shader);
    let body = core::mem::take(&mut shader.body);
    let workgroup = shader.execution.workgroup;
    shader.payload_bytes = 0;
    let mut builder = Builder::new(shader);
    let own = own_group(&mut builder);
    let counts = block::area(&mut builder, Area::TaskCounts);
    let count = code::element(&mut builder, counts, own, 4);
    let records = block::area(&mut builder, Area::Payloads);
    let record = code::element(&mut builder, records, own, bytes);
    let payload = code::after_known(&mut builder, record, PAYLOAD_AT);
    once(&mut builder, |builder| {
        let zero = builder.integer(0);
        code::store(builder, count, &[zero]);
    });
    let mut tasker = Tasker {
        count,
        record,
        payload,
    };
    rewrite_into(&mut builder, body, &mut tasker);
    into_compute(builder.finish(), workgroup)
}

impl Rewriter for Tasker {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::EmitMeshTasks(groups) = kind else {
            return Some(to_payload(builder, kind, self.payload));
        };
        once(builder, |builder| {
            let all = all_groups(builder, groups.as_slice());
            code::store(builder, self.record, groups.as_slice());
            code::store(builder, self.count, &[all]);
        });
        None
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        _widths: &[Width],
    ) -> Option<Vec<Value>> {
        match *kind {
            Kind::System(value) => drawn(builder, value).map(|value| alloc::vec![value]),
            _ => None,
        }
    }
}

/// How many groups there are along all axes together.
pub(super) fn all_groups(builder: &mut Builder, axes: &[Value]) -> Value {
    let one = builder.integer(1);
    axes.iter()
        .fold(one, |all, &axis| code::product(builder, all, axis))
}

/// The task that started a group of a mesh shader.
struct Started {
    payload: Value,
    place: [Value; 3],
    groups: [Value; 3],
}

impl Started {
    /// Looks for the last task before which there are no more groups than `group`.
    fn find(builder: &mut Builder, group: Value, bytes: u32) -> Self {
        let sums = block::area(builder, Area::TaskSums);
        let zero = builder.integer(0);
        let tasks = block::number(builder, Word::Tasks);
        let from = code::Counter::new(builder, zero);
        let to = code::Counter::new(builder, tasks);
        code::repeat(builder, |builder| {
            let [low, high] = [from, to].map(|end| end.get(builder));
            let sum = builder.iadd(low, high);
            let middle = code::divide(builder, sum, 2);
            let place = code::element(builder, sums, middle, 4);
            let before = code::load_word(builder, place);
            let is_later = code::less(builder, group, before);
            let low = builder.select(is_later, low, middle);
            let high = builder.select(is_later, middle, high);
            from.set(builder, low);
            to.set(builder, high);
            let next = builder.iadd_constant(low, 1);
            code::less(builder, next, high)
        });
        let task = from.get(builder);
        let place = code::element(builder, sums, task, 4);
        let before = code::load_word(builder, place);
        let own = builder.alu(Alu::ISub, &[group, before]);
        let records = block::area(builder, Area::Payloads);
        let record = code::element(builder, records, task, bytes);
        let groups = code::load(builder, record, 3);
        let row = builder.alu(Alu::UDiv, &[own, groups[0]]);
        Self {
            payload: code::after_known(builder, record, PAYLOAD_AT),
            place: [
                builder.alu(Alu::URem, &[own, groups[0]]),
                builder.alu(Alu::URem, &[row, groups[1]]),
                builder.alu(Alu::UDiv, &[row, groups[1]]),
            ],
            groups: [groups[0], groups[1], groups[2]],
        }
    }
}

struct Mesher<'a> {
    layout: &'a MeshLayout,
    of_primitives: Vec<Slot>,
    group: Value,
    started: Option<Started>,
}

/// `shader`, a mesh shader, as a compute shader; after `task` its groups are all in one row.
pub(super) fn mesh(shader: &Shader, task: Option<&Shader>, layout: &MeshLayout) -> Shader {
    let mut shader = shader.clone();
    let body = core::mem::take(&mut shader.body);
    let workgroup = shader.execution.workgroup;
    let of_primitives = shader
        .outputs
        .iter()
        .filter(|varying| is_of_primitive(varying))
        .flat_map(|varying| varying.slot..varying.slot + varying.slots.max(1))
        .collect();
    shader.payload_bytes = 0;
    let mut builder = Builder::new(shader);
    let group = own_group(&mut builder);
    let started = task.map(|task| Started::find(&mut builder, group, payload_bytes(task)));
    once(&mut builder, |builder| {
        let place = MeshLayout::counts_at(builder, group);
        let zero = builder.integer(0);
        code::store(builder, place, &[zero; 2]);
    });
    let mut mesher = Mesher {
        layout,
        of_primitives,
        group,
        started,
    };
    rewrite_into(&mut builder, body, &mut mesher);
    into_compute(builder.finish(), workgroup)
}

impl Mesher<'_> {
    fn output(
        &self,
        builder: &mut Builder,
        slot: Slot,
        element: Option<Value>,
    ) -> (&Layout, Value) {
        let element = element.unwrap_or_else(|| builder.integer(0));
        if is_of_primitive_slot(slot) || self.of_primitives.contains(&slot) {
            let record = self.layout.primitive_record(builder, self.group, element);
            (&self.layout.primitive, record)
        } else {
            let record = self.layout.vertex_record(builder, self.group, element);
            (&self.layout.vertex, record)
        }
    }
}

impl Rewriter for Mesher<'_> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        match kind {
            Kind::WriteOutput {
                slot,
                component,
                index,
                vertex,
                values,
            } => {
                let (layout, record) = self.output(builder, slot, vertex);
                for (component, &value) in (component..).zip(values.as_slice()) {
                    let at = Component {
                        slot,
                        component,
                        index,
                    };
                    let value = match builder.width(value) {
                        Width::Bool => {
                            let [no, yes] = [0, 1].map(|word| builder.integer(word));
                            builder.select(value, yes, no)
                        }
                        _ => value,
                    };
                    layout.write(builder, record, at, value);
                }
                None
            }
            Kind::SetMeshOutputs {
                vertices,
                primitives,
            } => {
                once(builder, |builder| {
                    let place = MeshLayout::counts_at(builder, self.group);
                    let most = [self.layout.most_vertices, self.layout.most_primitives];
                    let counts = [vertices, primitives];
                    let counts = [0, 1].map(|at: usize| {
                        let most = builder.integer(most[at]);
                        builder.alu(Alu::UMin, &[counts[at], most])
                    });
                    code::store(builder, place, &counts);
                });
                None
            }
            kind => Some(match &self.started {
                Some(started) => to_payload(builder, kind, started.payload),
                None => order_memory(kind),
            }),
        }
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        match *kind {
            Kind::System(value) => {
                let value = match (value, &self.started) {
                    (SystemValue::WorkgroupId(axis), Some(started)) => {
                        started.place[usize::from(axis)]
                    }
                    (SystemValue::WorkgroupCount(axis), Some(started)) => {
                        started.groups[usize::from(axis)]
                    }
                    (value, _) => drawn(builder, value)?,
                };
                Some(alloc::vec![value])
            }
            Kind::ReadOutput {
                slot,
                component,
                index,
                vertex,
            } => {
                let (layout, record) = self.output(builder, slot, vertex);
                let values = (component..).zip(widths).map(|(component, &width)| {
                    let at = Component {
                        slot,
                        component,
                        index,
                    };
                    layout.read(builder, record, at, width)
                });
                Some(values.collect())
            }
            _ => None,
        }
    }
}
