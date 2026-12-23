//! What invocations do with each other, and what only some stages do.

use super::memory::scope;
use super::module::Id;
use super::number::{capability, code, mode};
use super::{Unwritable, Writer};
use crate::ir::{
    BindingClass, Combine, Derivative, HitProperty, Kind, Ordered, Quads, RayQuery, Resource,
    Results, Scope, Stage, SubgroupOperation, TraceRay, Value, Width,
};
use crate::spirv::types::class;
use alloc::vec::Vec;

/// What a barrier orders and how, by SPIR-V's bits.
mod semantics {
    pub const ACQUIRE_RELEASE: u32 = 8;
    pub const BUFFERS: u32 = 0x40;
    pub const SHARED: u32 = 0x100;
    pub const IMAGES: u32 = 0x800;
    pub const OUTPUTS: u32 = 0x1000;
    pub const MAKE_AVAILABLE_AND_VISIBLE: u32 = 0x6000;
}

/// What a combined value is made of.
mod group {
    pub const ALL: u32 = 0;
    pub const UP_TO_THIS: u32 = 1;
    pub const BEFORE_THIS: u32 = 2;
    pub const CLUSTER: u32 = 3;
}

/// What a query's property is read as.
enum Looks {
    Word,
    Float,
    Truth,
    Floats(usize),
    Transform,
}

fn scope_number(of: Scope) -> u32 {
    match of {
        Scope::Invocation => scope::INVOCATION,
        Scope::Subgroup => scope::SUBGROUP,
        Scope::Workgroup => scope::WORKGROUP,
        Scope::QueueFamily | Scope::Device => scope::QUEUE_FAMILY,
    }
}

fn semantics_of(ordered: Ordered) -> u32 {
    let bits = [
        (ordered.buffers, semantics::BUFFERS),
        (ordered.shared, semantics::SHARED),
        (ordered.images, semantics::IMAGES),
        (ordered.outputs, semantics::OUTPUTS),
    ];
    let memory = bits
        .into_iter()
        .filter(|&(is_ordered, _)| is_ordered)
        .fold(0, |all, (_, bit)| all | bit);
    match memory {
        0 => 0,
        _ => memory | semantics::ACQUIRE_RELEASE | semantics::MAKE_AVAILABLE_AND_VISIBLE,
    }
}

fn is_signed(combine: Combine) -> bool {
    matches!(combine, Combine::SMin | Combine::SMax)
}

fn is_float(combine: Combine) -> bool {
    matches!(
        combine,
        Combine::FAdd | Combine::FMul | Combine::FMin | Combine::FMax
    )
}

fn combine_code(combine: Combine, is_truth: bool) -> u16 {
    match combine {
        Combine::IAdd => code::GROUP_NON_UNIFORM_I_ADD,
        Combine::FAdd => code::GROUP_NON_UNIFORM_F_ADD,
        Combine::IMul => code::GROUP_NON_UNIFORM_I_MUL,
        Combine::FMul => code::GROUP_NON_UNIFORM_F_MUL,
        Combine::UMin => code::GROUP_NON_UNIFORM_U_MIN,
        Combine::SMin => code::GROUP_NON_UNIFORM_S_MIN,
        Combine::FMin => code::GROUP_NON_UNIFORM_F_MIN,
        Combine::UMax => code::GROUP_NON_UNIFORM_U_MAX,
        Combine::SMax => code::GROUP_NON_UNIFORM_S_MAX,
        Combine::FMax => code::GROUP_NON_UNIFORM_F_MAX,
        Combine::And if is_truth => code::GROUP_NON_UNIFORM_LOGICAL_AND,
        Combine::Or if is_truth => code::GROUP_NON_UNIFORM_LOGICAL_OR,
        Combine::Xor if is_truth => code::GROUP_NON_UNIFORM_LOGICAL_XOR,
        Combine::And => code::GROUP_NON_UNIFORM_BITWISE_AND,
        Combine::Or => code::GROUP_NON_UNIFORM_BITWISE_OR,
        Combine::Xor => code::GROUP_NON_UNIFORM_BITWISE_XOR,
    }
}

/// The instruction that reads a query's property, what it gives, and whether it asks which hit.
fn property_code(property: HitProperty) -> (u16, Looks, bool) {
    match property {
        HitProperty::Kind => (code::RAY_QUERY_GET_INTERSECTION_TYPE, Looks::Word, true),
        HitProperty::Distance => (code::RAY_QUERY_GET_INTERSECTION_T, Looks::Float, true),
        HitProperty::InstanceCustomIndex => (
            code::RAY_QUERY_GET_INTERSECTION_INSTANCE_CUSTOM_INDEX,
            Looks::Word,
            true,
        ),
        HitProperty::InstanceId => (
            code::RAY_QUERY_GET_INTERSECTION_INSTANCE_ID,
            Looks::Word,
            true,
        ),
        HitProperty::ShaderTableOffset => (
            code::RAY_QUERY_GET_INTERSECTION_INSTANCE_SHADER_BINDING_TABLE_RECORD_OFFSET,
            Looks::Word,
            true,
        ),
        HitProperty::GeometryIndex => (
            code::RAY_QUERY_GET_INTERSECTION_GEOMETRY_INDEX,
            Looks::Word,
            true,
        ),
        HitProperty::PrimitiveIndex => (
            code::RAY_QUERY_GET_INTERSECTION_PRIMITIVE_INDEX,
            Looks::Word,
            true,
        ),
        HitProperty::Barycentrics => (
            code::RAY_QUERY_GET_INTERSECTION_BARYCENTRICS,
            Looks::Floats(2),
            true,
        ),
        HitProperty::FrontFace => (
            code::RAY_QUERY_GET_INTERSECTION_FRONT_FACE,
            Looks::Truth,
            true,
        ),
        HitProperty::CandidateOpaque => (
            code::RAY_QUERY_GET_INTERSECTION_CANDIDATE_AABB_OPAQUE,
            Looks::Truth,
            false,
        ),
        HitProperty::ObjectRayDirection => (
            code::RAY_QUERY_GET_INTERSECTION_OBJECT_RAY_DIRECTION,
            Looks::Floats(3),
            true,
        ),
        HitProperty::ObjectRayOrigin => (
            code::RAY_QUERY_GET_INTERSECTION_OBJECT_RAY_ORIGIN,
            Looks::Floats(3),
            true,
        ),
        HitProperty::ObjectToWorld => (
            code::RAY_QUERY_GET_INTERSECTION_OBJECT_TO_WORLD,
            Looks::Transform,
            true,
        ),
        HitProperty::WorldToObject => (
            code::RAY_QUERY_GET_INTERSECTION_WORLD_TO_OBJECT,
            Looks::Transform,
            true,
        ),
        HitProperty::WorldRayDirection => (
            code::RAY_QUERY_GET_WORLD_RAY_DIRECTION,
            Looks::Floats(3),
            false,
        ),
        HitProperty::WorldRayOrigin => (
            code::RAY_QUERY_GET_WORLD_RAY_ORIGIN,
            Looks::Floats(3),
            false,
        ),
        HitProperty::LeastDistance => (code::RAY_QUERY_GET_RAY_T_MIN, Looks::Float, false),
        HitProperty::Flags => (code::RAY_QUERY_GET_RAY_FLAGS, Looks::Word, false),
    }
}

impl Writer<'_> {
    /// Whether an invocation has the three others of its quad beside it; the stages that have
    /// none unless they ask for them ask here.
    pub(super) fn has_neighbours(&mut self) -> bool {
        let execution = &self.shader.execution;
        let [across, down, deep] = execution.workgroup;
        match self.shader.stage {
            Stage::Fragment => return true,
            Stage::Compute | Stage::Task | Stage::Mesh => {}
            _ => return false,
        }
        let (wanted, mode) = match execution.quads() {
            Quads::Square if across % 2 == 0 && down % 2 == 0 => (
                capability::COMPUTE_DERIVATIVE_GROUP_QUADS,
                mode::DERIVATIVE_GROUP_QUADS,
            ),
            Quads::Row | Quads::Unsaid if across.wrapping_mul(down).wrapping_mul(deep) % 4 == 0 => {
                (
                    capability::COMPUTE_DERIVATIVE_GROUP_LINEAR,
                    mode::DERIVATIVE_GROUP_LINEAR,
                )
            }
            _ => return false,
        };
        if !self.module.needs(wanted) {
            self.module
                .need_extension(wanted, "SPV_KHR_compute_shader_derivatives");
            self.module.mode(mode, &[]);
        }
        true
    }

    pub(super) fn event(&mut self, kind: &Kind, results: Results) {
        match kind {
            Kind::Derivative(which, value) => self.derivative(*which, *value, results.first),
            Kind::Demote(condition) => self.demote(*condition),
            Kind::Barrier {
                execution,
                memory,
                ordered,
            } => self.barrier(*execution, *memory, *ordered),
            Kind::Subgroup {
                operation,
                value,
                index,
                cluster,
            } => self.subgroup(*operation, *value, *index, *cluster, results),
            Kind::OrderedPart { is_start } => self.act(
                match is_start {
                    true => code::BEGIN_INVOCATION_INTERLOCK,
                    false => code::END_INVOCATION_INTERLOCK,
                },
                &[],
            ),
            Kind::EmitVertex { stream } => {
                self.stream_event(*stream, [code::EMIT_VERTEX, code::EMIT_STREAM_VERTEX])
            }
            Kind::EndPrimitive { stream } => {
                self.stream_event(*stream, [code::END_PRIMITIVE, code::END_STREAM_PRIMITIVE])
            }
            Kind::SetMeshOutputs {
                vertices,
                primitives,
            } => {
                let counts = [*vertices, *primitives].map(|count| self.bits(count));
                self.act(code::SET_MESH_OUTPUTS, &counts);
            }
            Kind::EmitMeshTasks(counts) => {
                let mut operands: Vec<Id> = counts
                    .as_slice()
                    .iter()
                    .map(|&count| self.bits(count))
                    .collect();
                let one = self.module.word_constant(1);
                operands.resize(3, one);
                operands.extend(self.task_payload());
                self.end(code::EMIT_MESH_TASKS, &operands);
            }
            Kind::ShaderClock => self.clock(results),
            Kind::RayQuery(query) => self.ray_query(query, results),
            Kind::TraceRay(trace) => self.trace(trace),
            Kind::CallShader {
                shader,
                data,
                bytes,
            } => {
                let handed = self.handed(class::CALLABLE_DATA, *bytes);
                self.copy_words(*data, handed, false);
                let shader = self.bits(*shader);
                self.act(code::EXECUTE_CALLABLE, &[shader, handed.id()]);
                self.copy_words(*data, handed, true);
            }
            Kind::ReportHit { distance, kind } => {
                let truth = self.module.truth();
                let distance = self.float(*distance);
                let kind = self.bits(*kind);
                let id = self.step(code::REPORT_INTERSECTION, truth, &[distance, kind]);
                self.set_bits(results.first, id);
            }
            Kind::EndAnyHit { is_hit } => self.end(
                match is_hit {
                    true => code::TERMINATE_RAY,
                    false => code::IGNORE_INTERSECTION,
                },
                &[],
            ),
            _ => {}
        }
    }

    fn derivative(&mut self, which: Derivative, value: Value, result: Value) {
        if !self.has_neighbours() {
            let zero = self.module.single_constant(0.0);
            return self.set_single(result, zero);
        }
        self.module.need(capability::DERIVATIVE_CONTROL);
        let opcode = match (which.vertical, which.fine) {
            (false, true) => code::DPDX_FINE,
            (true, true) => code::DPDY_FINE,
            (false, false) => code::DPDX_COARSE,
            (true, false) => code::DPDY_COARSE,
        };
        let value = self.single(value);
        let single = self.module.single();
        let id = self.step(opcode, single, &[value]);
        self.set_single(result, id);
    }

    fn demote(&mut self, condition: Option<Value>) {
        self.module.need_extension(
            capability::DEMOTE_TO_HELPER_INVOCATION,
            "SPV_EXT_demote_to_helper_invocation",
        );
        let Some(condition) = condition else {
            return self.act(code::DEMOTE_TO_HELPER_INVOCATION, &[]);
        };
        let condition = self.bits(condition);
        let [inside, after] = [(); 2].map(|()| self.module.id());
        self.act(code::SELECTION_MERGE, &[after, 0]);
        self.end(code::BRANCH_CONDITIONAL, &[condition, inside, after]);
        self.begin(inside);
        self.act(code::DEMOTE_TO_HELPER_INVOCATION, &[]);
        self.jump(after);
        self.begin(after);
    }

    fn barrier(&mut self, execution: Option<Scope>, memory: Scope, ordered: Ordered) {
        let semantics = semantics_of(ordered);
        let memory = match semantics {
            0 => scope::INVOCATION,
            _ => scope_number(memory),
        };
        let [memory, how] = [memory, semantics].map(|number| self.module.word_constant(number));
        match execution {
            Some(execution) => {
                let execution = self.module.word_constant(scope_number(execution));
                self.act(code::CONTROL_BARRIER, &[execution, memory, how]);
            }
            None if semantics != 0 => self.act(code::MEMORY_BARRIER, &[memory, how]),
            None => {}
        }
    }

    fn stream_event(&mut self, stream: u8, [first, other]: [u16; 2]) {
        if stream == 0 {
            return self.act(first, &[]);
        }
        self.module.need(capability::GEOMETRY_STREAMS);
        let stream = self.module.word_constant(u32::from(stream));
        self.act(other, &[stream]);
    }

    fn clock(&mut self, results: Results) {
        self.module
            .need_extension(capability::SHADER_CLOCK, "SPV_KHR_shader_clock");
        let word = self.module.word();
        let pair = self.module.vector(word, 2);
        let near = self.module.word_constant(scope::SUBGROUP);
        let both = self.step(code::READ_CLOCK, pair, &[near]);
        for (half, value) in (0..2).zip(results.iter()) {
            let id = self.extract(word, both, &[half]);
            self.set_bits(value, id);
        }
    }

    fn subgroup(
        &mut self,
        operation: SubgroupOperation,
        value: Option<Value>,
        index: Option<Value>,
        cluster: u32,
        results: Results,
    ) {
        self.module.need(capability::GROUP_NON_UNIFORM);
        let near = self.module.word_constant(scope::SUBGROUP);
        let truth = self.module.truth();
        let combined = match operation {
            SubgroupOperation::Reduce(combine) => Some((combine, group::ALL)),
            SubgroupOperation::InclusiveScan(combine) => Some((combine, group::UP_TO_THIS)),
            SubgroupOperation::ExclusiveScan(combine) => Some((combine, group::BEFORE_THIS)),
            _ => None,
        };
        let Some(value) = value else {
            let id = self.step(code::GROUP_NON_UNIFORM_ELECT, truth, &[near]);
            return self.set_bits(results.first, id);
        };
        if let Some((combine, group)) = combined {
            return self.combine(combine, group, value, cluster, results.first);
        }
        let given = self.bits(value);
        let of = self.bits_type(self.width(value));
        let direction = |which: u32| (code::GROUP_NON_UNIFORM_QUAD_SWAP, which);
        let (wanted, opcode, of, further) = match operation {
            SubgroupOperation::All => (
                capability::GROUP_NON_UNIFORM_VOTE,
                code::GROUP_NON_UNIFORM_ALL,
                truth,
                None,
            ),
            SubgroupOperation::Any => (
                capability::GROUP_NON_UNIFORM_VOTE,
                code::GROUP_NON_UNIFORM_ANY,
                truth,
                None,
            ),
            SubgroupOperation::AllEqual => (
                capability::GROUP_NON_UNIFORM_VOTE,
                code::GROUP_NON_UNIFORM_ALL_EQUAL,
                truth,
                None,
            ),
            SubgroupOperation::BroadcastFirst => (
                capability::GROUP_NON_UNIFORM_BALLOT,
                code::GROUP_NON_UNIFORM_BROADCAST_FIRST,
                of,
                None,
            ),
            SubgroupOperation::Ballot => return self.ballot(near, given, results),
            SubgroupOperation::Read | SubgroupOperation::QuadRead => {
                let index = match index {
                    Some(index) => self.bits(index),
                    None => self.module.word_constant(0),
                };
                match operation {
                    SubgroupOperation::Read => (
                        capability::GROUP_NON_UNIFORM_SHUFFLE,
                        code::GROUP_NON_UNIFORM_SHUFFLE,
                        of,
                        Some(index),
                    ),
                    _ => (
                        capability::GROUP_NON_UNIFORM_QUAD,
                        code::GROUP_NON_UNIFORM_QUAD_BROADCAST,
                        of,
                        Some(index),
                    ),
                }
            }
            _ => {
                let (opcode, which) = direction(match operation {
                    SubgroupOperation::QuadSwapHorizontal => 0,
                    SubgroupOperation::QuadSwapVertical => 1,
                    _ => 2,
                });
                let which = self.module.word_constant(which);
                (capability::GROUP_NON_UNIFORM_QUAD, opcode, of, Some(which))
            }
        };
        self.module.need(wanted);
        let operands: Vec<Id> = [near, given].into_iter().chain(further).collect();
        let id = self.step(opcode, of, &operands);
        self.set_bits(results.first, id);
    }

    fn ballot(&mut self, near: Id, given: Id, results: Results) {
        self.module.need(capability::GROUP_NON_UNIFORM_BALLOT);
        let word = self.module.word();
        let four = self.module.vector(word, 4);
        let all = self.step(code::GROUP_NON_UNIFORM_BALLOT, four, &[near, given]);
        for (place, value) in (0..4).zip(results.iter()) {
            let id = self.extract(word, all, &[place]);
            self.set_bits(value, id);
        }
    }

    /// Combines `value` over the subgroup, as 32 bits where the host has no smaller type.
    fn combine(&mut self, combine: Combine, group: u32, value: Value, cluster: u32, result: Value) {
        let width = self.width(value);
        let is_widened = self.held(width) != width;
        let (of, given) = match (is_float(combine), is_widened) {
            (true, true) => (self.module.single(), self.single(value)),
            (true, false) => (self.module.float(width), self.float(value)),
            (false, true) if is_signed(combine) => (self.module.word(), self.signed_word(value)),
            (false, _) => (self.bits_type(width), self.bits(value)),
        };
        let near = self.module.word_constant(scope::SUBGROUP);
        let is_clustered = cluster > 1 && group == group::ALL;
        let group = match is_clustered {
            true => group::CLUSTER,
            false => group,
        };
        self.module.need(match is_clustered {
            true => capability::GROUP_NON_UNIFORM_CLUSTERED,
            false => capability::GROUP_NON_UNIFORM_ARITHMETIC,
        });
        let mut operands = alloc::vec![near, group, given];
        if is_clustered {
            operands.push(self.module.word_constant(cluster));
        }
        let id = self.step(combine_code(combine, width == Width::Bool), of, &operands);
        match (is_float(combine), is_widened) {
            (true, true) => self.set_single(result, id),
            (true, false) => self.set_float(result, id),
            (false, true) => self.set_word(result, id),
            (false, false) => self.set_bits(result, id),
        }
    }

    /// The acceleration structure `resource` names, by the address its table holds.
    fn structure(&mut self, resource: Resource) -> Id {
        let of = self.module.acceleration_structure();
        let address = match resource {
            Resource::At(address) => self.bits(address),
            Resource::Table {
                class: BindingClass::AccelerationStructure | BindingClass::Sampled,
                table,
                offset,
                ..
            } => {
                let entry = self.table_address(table, offset);
                self.constant_at(entry, Width::W64)
            }
            Resource::Table { class: kind, .. } => {
                self.fail(Unwritable::WrongClass(kind));
                return 0;
            }
            Resource::Binding { .. } => {
                self.fail(Unwritable::Unplaced);
                return 0;
            }
        };
        self.step(code::CONVERT_U_TO_ACCELERATION_STRUCTURE, of, &[address])
    }

    /// The origin, least distance, direction and greatest distance of a ray.
    fn ray(&mut self, ray: &[Value; 8]) -> [Id; 4] {
        let single = self.module.single();
        let ids = self.all_floats(ray);
        let origin = self.compose(single, &ids[..3]);
        let direction = self.compose(single, &ids[4..7]);
        [origin, ids[3], direction, ids[7]]
    }

    fn query_at(&mut self, query: Value) -> Id {
        let of = self.module.ray_query();
        let count = self.shader.ray_queries.max(1);
        if self.queries == 0 {
            let array = self.module.array(of, count);
            self.queries = self.local(array);
        }
        let pointer = self.module.pointer(class::FUNCTION, of);
        let index = self.bits(query);
        self.step(code::ACCESS_CHAIN, pointer, &[self.queries, index])
    }

    fn ray_query(&mut self, step: &RayQuery, results: Results) {
        self.module
            .need_extension(capability::RAY_QUERY, "SPV_KHR_ray_query");
        match step {
            RayQuery::Start {
                query,
                structure,
                flags,
                mask,
                ray,
            } => {
                let structure = self.structure(*structure);
                let query = self.query_at(*query);
                let [flags, mask] = [*flags, *mask].map(|value| self.bits(value));
                let ray = self.ray(ray);
                let operands = [&[query, structure, flags, mask], &ray[..]].concat();
                self.act(code::RAY_QUERY_INITIALIZE, &operands);
            }
            RayQuery::Proceed { query } => {
                let truth = self.module.truth();
                let query = self.query_at(*query);
                let id = self.step(code::RAY_QUERY_PROCEED, truth, &[query]);
                self.set_bits(results.first, id);
            }
            RayQuery::ConfirmTriangle { query } => {
                let query = self.query_at(*query);
                self.act(code::RAY_QUERY_CONFIRM_INTERSECTION, &[query]);
            }
            RayQuery::GenerateIntersection { query, distance } => {
                let query = self.query_at(*query);
                let distance = self.float(*distance);
                self.act(code::RAY_QUERY_GENERATE_INTERSECTION, &[query, distance]);
            }
            RayQuery::Terminate { query } => {
                let query = self.query_at(*query);
                self.act(code::RAY_QUERY_TERMINATE, &[query]);
            }
            RayQuery::Property {
                query,
                committed,
                property,
            } => self.query_property(*query, *committed, *property, results),
        }
    }

    fn query_property(
        &mut self,
        query: Value,
        is_committed: bool,
        property: HitProperty,
        results: Results,
    ) {
        let (opcode, looks, is_of_a_hit) = property_code(property);
        let query = self.query_at(query);
        let mut operands = alloc::vec![query];
        if is_of_a_hit {
            operands.push(self.module.word_constant(u32::from(is_committed)));
        }
        let [word, single, truth] = [
            self.module.word(),
            self.module.single(),
            self.module.truth(),
        ];
        let of = match looks {
            Looks::Word => word,
            Looks::Float => single,
            Looks::Truth => truth,
            Looks::Floats(count) => self.module.vector(single, count),
            Looks::Transform => self.module.transform(),
        };
        let whole = self.step(opcode, of, &operands);
        for (place, value) in (0..).zip(results.iter()) {
            match looks {
                Looks::Word => self.set_word(value, whole),
                Looks::Float => self.set_single(value, whole),
                Looks::Truth if self.width(value) == Width::Bool => self.set_bits(value, whole),
                Looks::Truth => {
                    let [one, zero] = [1, 0].map(|number| self.module.word_constant(number));
                    let number = self.step(code::SELECT, word, &[whole, one, zero]);
                    self.set_word(value, number);
                }
                Looks::Floats(_) => {
                    let id = self.extract(single, whole, &[place]);
                    self.set_single(value, id);
                }
                Looks::Transform => {
                    let id = self.extract(single, whole, &[place / 3, place % 3]);
                    self.set_single(value, id);
                }
            }
        }
    }

    fn trace(&mut self, trace: &TraceRay) {
        let handed = self.handed(class::RAY_PAYLOAD, trace.payload_bytes);
        self.copy_words(trace.payload, handed, false);
        let structure = self.structure(trace.structure);
        let [flags, mask, offset, stride, miss] = [
            trace.flags,
            trace.mask,
            trace.table_offset,
            trace.table_stride,
            trace.miss,
        ]
        .map(|value| self.bits(value));
        let ray = self.ray(&trace.ray);
        let operands = [
            &[structure, flags, mask, offset, stride, miss],
            &ray[..],
            &[handed.id()],
        ]
        .concat();
        self.act(code::TRACE_RAY, &operands);
        self.copy_words(trace.payload, handed, true);
    }
}
