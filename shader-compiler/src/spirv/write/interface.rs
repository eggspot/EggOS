//! What passes between stages and what the pipeline gives. Each component of a slot is a
//! variable of its own, so two stages meet whatever each of them uses of a slot.

use super::module::Id;
use super::number::{built_in, capability, code, function, mode};
use super::{Unwritable, Writer};
use crate::ir::{
    DepthPromise, HitProperty, InputPlace, Interpolation, Kind, Results, Sampling, Slot, Spacing,
    Stage, SystemValue, Topology, Value, Varying, Width, slot,
};
use crate::spirv::module::decoration;
use crate::spirv::types::class;
use alloc::collections::BTreeSet;
use alloc::vec::Vec;

/// The most vertices a patch has.
const MOST_PATCH_VERTICES: u32 = 32;
const MOST_LOCATIONS: u32 = 32;
/// A hit's kind when a ray meets a triangle's front.
const FRONT_FACING_TRIANGLE: u32 = 0xfe;
const VOLATILE: u32 = 1;
const NEXT_CLIP: Slot = slot::CLIP_DISTANCE + 1;
const NEXT_CULL: Slot = slot::CULL_DISTANCE + 1;

/// What a variable's scalars are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sort {
    Truth,
    Float,
    Signed,
    Unsigned,
}

/// Where one component of a slot is.
#[derive(Debug, Clone, Copy)]
pub(super) struct Port {
    id: Id,
    class: u32,
    sort: Sort,
    /// Whether there is one for each vertex or primitive.
    is_arrayed: bool,
    /// Its place in a variable of several.
    element: Option<u32>,
}

/// A variable of several components with a fixed meaning.
struct Fixed {
    /// The slot the variable starts with.
    slot: Slot,
    built_in: u32,
    sort: Sort,
    /// None for a single scalar.
    count: Option<u32>,
    is_array: bool,
}

enum Shape {
    Scalar,
    Vector(usize),
    /// An array of one.
    Single,
    Transform,
}

/// Where a value the pipeline gives is.
struct Source {
    built_in: u32,
    sort: Sort,
    shape: Shape,
    component: u32,
}

fn is_of_patch(of: Slot) -> bool {
    of >= slot::FIRST_PATCH || matches!(of, slot::TESS_LEVEL_OUTER | slot::TESS_LEVEL_INNER)
}

fn is_of_primitive(of: Slot) -> bool {
    matches!(
        of,
        slot::LAYER
            | slot::VIEWPORT
            | slot::PRIMITIVE_ID
            | slot::SHADING_RATE
            | slot::PRIMITIVE_INDICES
            | slot::CULL_PRIMITIVE
    )
}

fn vertices_of(topology: Topology) -> u32 {
    match topology {
        Topology::Points => 1,
        Topology::Lines | Topology::LineStrip | Topology::Isolines => 2,
        Topology::LinesAdjacency | Topology::Quads => 4,
        Topology::Triangles | Topology::TriangleStrip => 3,
        Topology::TrianglesAdjacency => 6,
    }
}

fn source_of(value: SystemValue, has_views: bool) -> Option<Source> {
    use Sort::{Float, Truth, Unsigned};
    let scalar = |built_in: u32, sort: Sort| Source {
        built_in,
        sort,
        shape: Shape::Scalar,
        component: 0,
    };
    let vector = |built_in: u32, sort: Sort, count: usize, component: u8| Source {
        built_in,
        sort,
        shape: Shape::Vector(count),
        component: u32::from(component),
    };
    let transform = |built_in: u32, component: u8| Source {
        built_in,
        sort: Float,
        shape: Shape::Transform,
        component: u32::from(component),
    };
    Some(match value {
        SystemValue::VertexIndex => scalar(built_in::VERTEX_INDEX, Unsigned),
        SystemValue::InstanceIndex => scalar(built_in::INSTANCE_INDEX, Unsigned),
        SystemValue::BaseVertex => scalar(built_in::BASE_VERTEX, Unsigned),
        SystemValue::BaseInstance => scalar(built_in::BASE_INSTANCE, Unsigned),
        SystemValue::DrawIndex => scalar(built_in::DRAW_INDEX, Unsigned),
        SystemValue::ViewIndex => scalar(built_in::VIEW_INDEX, Unsigned),
        SystemValue::AttachmentLayer if has_views => scalar(built_in::VIEW_INDEX, Unsigned),
        SystemValue::AttachmentLayer => scalar(built_in::LAYER, Unsigned),
        SystemValue::PrimitiveId => scalar(built_in::PRIMITIVE_ID, Unsigned),
        SystemValue::InvocationId => scalar(built_in::INVOCATION_ID, Unsigned),
        SystemValue::PatchVertices => scalar(built_in::PATCH_VERTICES, Unsigned),
        SystemValue::TessCoordinate(axis) => vector(built_in::TESS_COORD, Float, 3, axis),
        SystemValue::FragmentCoordinate(axis) => vector(built_in::FRAG_COORD, Float, 4, axis),
        SystemValue::PointCoordinate(axis) => vector(built_in::POINT_COORD, Float, 2, axis),
        SystemValue::FrontFacing => scalar(built_in::FRONT_FACING, Truth),
        SystemValue::SampleId => scalar(built_in::SAMPLE_ID, Unsigned),
        SystemValue::SamplePosition(axis) => vector(built_in::SAMPLE_POSITION, Float, 2, axis),
        SystemValue::SampleMaskIn => Source {
            shape: Shape::Single,
            ..scalar(built_in::SAMPLE_MASK, Unsigned)
        },
        SystemValue::Barycentric(axis) => vector(built_in::BARY_COORD, Float, 3, axis),
        SystemValue::BarycentricLinear(axis) => {
            vector(built_in::BARY_COORD_NO_PERSP, Float, 3, axis)
        }
        SystemValue::ShadingRate => scalar(built_in::SHADING_RATE, Unsigned),
        SystemValue::LocalInvocationId(axis) => {
            vector(built_in::LOCAL_INVOCATION_ID, Unsigned, 3, axis)
        }
        SystemValue::LocalInvocationIndex => scalar(built_in::LOCAL_INVOCATION_INDEX, Unsigned),
        SystemValue::WorkgroupId(axis) => vector(built_in::WORKGROUP_ID, Unsigned, 3, axis),
        SystemValue::WorkgroupCount(axis) => vector(built_in::NUM_WORKGROUPS, Unsigned, 3, axis),
        SystemValue::SubgroupInvocation => scalar(built_in::SUBGROUP_LOCAL_INVOCATION_ID, Unsigned),
        SystemValue::SubgroupSize => scalar(built_in::SUBGROUP_SIZE, Unsigned),
        SystemValue::SubgroupId => scalar(built_in::SUBGROUP_ID, Unsigned),
        SystemValue::SubgroupCount => scalar(built_in::NUM_SUBGROUPS, Unsigned),
        SystemValue::LaunchId(axis) => vector(built_in::LAUNCH_ID, Unsigned, 3, axis),
        SystemValue::LaunchSize(axis) => vector(built_in::LAUNCH_SIZE, Unsigned, 3, axis),
        SystemValue::Ray(property, component) => match property {
            HitProperty::Kind | HitProperty::FrontFace => scalar(built_in::HIT_KIND, Unsigned),
            HitProperty::Distance => scalar(built_in::RAY_TMAX, Float),
            HitProperty::LeastDistance => scalar(built_in::RAY_TMIN, Float),
            HitProperty::InstanceCustomIndex => scalar(built_in::INSTANCE_CUSTOM_INDEX, Unsigned),
            HitProperty::InstanceId => scalar(built_in::INSTANCE_ID, Unsigned),
            HitProperty::GeometryIndex => scalar(built_in::RAY_GEOMETRY_INDEX, Unsigned),
            HitProperty::PrimitiveIndex => scalar(built_in::PRIMITIVE_ID, Unsigned),
            HitProperty::Flags => scalar(built_in::INCOMING_RAY_FLAGS, Unsigned),
            HitProperty::ObjectRayDirection => {
                vector(built_in::OBJECT_RAY_DIRECTION, Float, 3, component)
            }
            HitProperty::ObjectRayOrigin => {
                vector(built_in::OBJECT_RAY_ORIGIN, Float, 3, component)
            }
            HitProperty::WorldRayDirection => {
                vector(built_in::WORLD_RAY_DIRECTION, Float, 3, component)
            }
            HitProperty::WorldRayOrigin => vector(built_in::WORLD_RAY_ORIGIN, Float, 3, component),
            HitProperty::ObjectToWorld => transform(built_in::OBJECT_TO_WORLD, component),
            HitProperty::WorldToObject => transform(built_in::WORLD_TO_OBJECT, component),
            HitProperty::ShaderTableOffset
            | HitProperty::Barycentrics
            | HitProperty::CandidateOpaque => return None,
        },
        SystemValue::HelperInvocation | SystemValue::ShaderRecord(_) => return None,
    })
}

impl Writer<'_> {
    fn type_of(&mut self, sort: Sort) -> Id {
        match sort {
            Sort::Truth => self.module.truth(),
            Sort::Float => self.module.single(),
            Sort::Signed => self.module.integer(Width::W32, true),
            Sort::Unsigned => self.module.word(),
        }
    }

    pub(super) fn is_ray_stage(&self) -> bool {
        matches!(
            self.shader.stage,
            Stage::RayGeneration
                | Stage::Intersection
                | Stage::AnyHit
                | Stage::ClosestHit
                | Stage::Miss
                | Stage::Callable
        )
    }

    /// Declares the outputs, what is captured of them, and how the stage is run.
    pub(super) fn declare(&mut self) {
        let shader = self.shader;
        self.stage_needs();
        for varying in &shader.outputs {
            for further in 0..varying.slots.max(1) {
                for component in (0..4).filter(|component| varying.components >> component & 1 != 0)
                {
                    self.port(true, varying.slot.saturating_add(further), component);
                }
            }
        }
        self.capture();
        self.modes();
    }

    fn stage_needs(&mut self) {
        match self.shader.stage {
            Stage::TessellationControl | Stage::TessellationEvaluation => {
                self.module.need(capability::TESSELLATION);
            }
            Stage::Geometry => self.module.need(capability::GEOMETRY),
            Stage::Task | Stage::Mesh => self.need_mesh_shading(),
            _ if self.is_ray_stage() => self
                .module
                .need_extension(capability::RAY_TRACING, "SPV_KHR_ray_tracing"),
            _ => {}
        }
    }

    fn need_mesh_shading(&mut self) {
        self.module
            .need_extension(capability::MESH_SHADING, "SPV_EXT_mesh_shader");
    }

    fn need_barycentrics(&mut self) {
        self.module.need_extension(
            capability::FRAGMENT_BARYCENTRIC,
            "SPV_KHR_fragment_shader_barycentric",
        );
    }

    /// Marks the outputs that also go to the capture buffers. One already marked, or part of a
    /// variable with a fixed meaning, is written a second time to a location of its own.
    fn capture(&mut self) {
        let shader = self.shader;
        if shader.captures.is_empty() {
            return;
        }
        self.module.need(capability::TRANSFORM_FEEDBACK);
        self.module.mode(mode::XFB, &[]);
        let highest = shader
            .outputs
            .iter()
            .filter(|varying| varying.slot < slot::FIRST_BUILT_IN)
            .map(|varying| varying.slot + varying.slots.max(1))
            .max();
        self.next_copy = 4 * u32::from(highest.unwrap_or(0));
        let mut marked = BTreeSet::new();
        for capture in &shader.captures {
            for further in 0..capture.components {
                let key = (capture.slot, capture.component + further);
                let port = self.port(true, key.0, key.1);
                let is_own = port.element.is_none() && key.0 < slot::FIRST_BUILT_IN;
                let id = match is_own && marked.insert(key) {
                    true => port.id,
                    false => self.copy_of(key, port.sort),
                };
                let stride = shader.capture_strides[usize::from(capture.buffer & 3)];
                let offset = capture.offset + 4 * u32::from(further);
                let buffer = u32::from(capture.buffer);
                self.module
                    .decorate(id, decoration::CAPTURE_BUFFER, &[buffer]);
                self.module
                    .decorate(id, decoration::CAPTURE_STRIDE, &[stride]);
                self.module.decorate(id, decoration::OFFSET, &[offset]);
                if capture.stream != 0 {
                    self.module.need(capability::GEOMETRY_STREAMS);
                    let stream = u32::from(capture.stream);
                    self.module.decorate(id, decoration::STREAM, &[stream]);
                }
            }
        }
    }

    fn copy_of(&mut self, key: (Slot, u8), sort: Sort) -> Id {
        let of = self.type_of(sort);
        let id = self.module.variable(class::OUTPUT, of, None);
        let [location, component] = [self.next_copy / 4, self.next_copy % 4];
        self.next_copy += 1;
        if location >= MOST_LOCATIONS {
            self.fail(Unwritable::TooManyOutputs);
        }
        self.module.decorate(id, decoration::LOCATION, &[location]);
        self.module
            .decorate(id, decoration::COMPONENT, &[component]);
        self.copies.entry(key).or_default().push(id);
        id
    }

    fn modes(&mut self) {
        let execution = self.shader.execution;
        let [across, down, deep] = execution.workgroup;
        match self.shader.stage {
            Stage::TessellationControl => self
                .module
                .mode(mode::OUTPUT_VERTICES, &[execution.vertices.max(1)]),
            Stage::TessellationEvaluation => self.tessellation_modes(),
            Stage::Geometry => self.geometry_modes(),
            Stage::Fragment => self.fragment_modes(),
            Stage::Compute | Stage::Task => {
                self.module.mode(mode::LOCAL_SIZE, &[across, down, deep]);
            }
            Stage::Mesh => {
                self.module.mode(mode::LOCAL_SIZE, &[across, down, deep]);
                self.module
                    .mode(mode::OUTPUT_VERTICES, &[execution.vertices.max(1)]);
                self.module
                    .mode(mode::OUTPUT_PRIMITIVES, &[execution.primitives.max(1)]);
                let made = match vertices_of(execution.output) {
                    1 => mode::OUTPUT_POINTS,
                    2 => mode::OUTPUT_LINES,
                    _ => mode::OUTPUT_TRIANGLES,
                };
                self.module.mode(made, &[]);
            }
            _ => {}
        }
        self.float_modes();
    }

    fn tessellation_modes(&mut self) {
        let execution = self.shader.execution;
        let domain = match execution.input {
            Topology::Quads => mode::QUADS,
            Topology::Isolines | Topology::Lines => mode::ISOLINES,
            _ => mode::TRIANGLES,
        };
        let spacing = match execution.spacing {
            Spacing::Equal => mode::SPACING_EQUAL,
            Spacing::FractionalOdd => mode::SPACING_FRACTIONAL_ODD,
            Spacing::FractionalEven => mode::SPACING_FRACTIONAL_EVEN,
        };
        let order = match execution.clockwise {
            true => mode::VERTEX_ORDER_CW,
            false => mode::VERTEX_ORDER_CCW,
        };
        for mode in [domain, spacing, order] {
            self.module.mode(mode, &[]);
        }
        if execution.point_mode {
            self.module.mode(mode::POINT_MODE, &[]);
        }
    }

    fn geometry_modes(&mut self) {
        let execution = self.shader.execution;
        let taken = match execution.input {
            Topology::Points => mode::INPUT_POINTS,
            Topology::Lines | Topology::LineStrip | Topology::Isolines => mode::INPUT_LINES,
            Topology::LinesAdjacency => mode::INPUT_LINES_ADJACENCY,
            Topology::TrianglesAdjacency => mode::INPUT_TRIANGLES_ADJACENCY,
            Topology::Triangles | Topology::TriangleStrip | Topology::Quads => mode::TRIANGLES,
        };
        let made = match vertices_of(execution.output) {
            1 => mode::OUTPUT_POINTS,
            2 => mode::OUTPUT_LINE_STRIP,
            _ => mode::OUTPUT_TRIANGLE_STRIP,
        };
        self.module.mode(taken, &[]);
        self.module
            .mode(mode::INVOCATIONS, &[execution.invocations.max(1)]);
        self.module.mode(made, &[]);
        self.module
            .mode(mode::OUTPUT_VERTICES, &[execution.vertices]);
    }

    fn fragment_modes(&mut self) {
        let shader = self.shader;
        let execution = shader.execution;
        let has = |wanted: Slot| shader.outputs.iter().any(|varying| varying.slot == wanted);
        self.module.mode(mode::ORIGIN_UPPER_LEFT, &[]);
        if execution.early_tests {
            self.module.mode(mode::EARLY_FRAGMENT_TESTS, &[]);
        }
        if has(slot::FRAGMENT_DEPTH) {
            self.module.mode(mode::DEPTH_REPLACING, &[]);
            let promise = match execution.depth {
                DepthPromise::Any => None,
                DepthPromise::Greater => Some(mode::DEPTH_GREATER),
                DepthPromise::Less => Some(mode::DEPTH_LESS),
                DepthPromise::Unchanged => Some(mode::DEPTH_UNCHANGED),
            };
            if let Some(promise) = promise {
                self.module.mode(promise, &[]);
            }
        }
        if has(slot::FRAGMENT_STENCIL) {
            self.module
                .need_extension(capability::STENCIL_EXPORT, "SPV_EXT_shader_stencil_export");
            self.module.mode(mode::STENCIL_REF_REPLACING, &[]);
        }
        if execution.ordered_fragments {
            self.module.need_extension(
                capability::FRAGMENT_SHADER_PIXEL_INTERLOCK,
                "SPV_EXT_fragment_shader_interlock",
            );
            self.module.mode(mode::PIXEL_INTERLOCK_ORDERED, &[]);
        }
    }

    fn float_modes(&mut self) {
        let [wanted, had] = [self.shader.floats, self.host.floats];
        let others: Vec<Width> = [Width::W16, Width::W64]
            .into_iter()
            .filter(|width| match width {
                Width::W16 => self.host.small_types && self.shader.widths.contains(width),
                _ => self.host.doubles && self.shader.widths.contains(width),
            })
            .collect();
        if wanted.keep_small_32 && had.keep_small_32 {
            self.module.need(capability::DENORM_PRESERVE);
            self.module.mode(mode::DENORM_PRESERVE, &[32]);
        } else if wanted.flush_small_32 && had.flush_small_32 {
            self.module.need(capability::DENORM_FLUSH_TO_ZERO);
            self.module.mode(mode::DENORM_FLUSH_TO_ZERO, &[32]);
        }
        if wanted.keep_small_others && had.keep_small_others {
            for &width in &others {
                self.need_float(width);
                self.module.need(capability::DENORM_PRESERVE);
                self.module.mode(mode::DENORM_PRESERVE, &[width.bits()]);
            }
        }
        if wanted.keep_special && had.keep_special {
            self.module.need(capability::SIGNED_ZERO_INF_NAN_PRESERVE);
            for width in core::iter::once(Width::W32).chain(others) {
                self.need_float(width);
                self.module
                    .mode(mode::SIGNED_ZERO_INF_NAN_PRESERVE, &[width.bits()]);
            }
        }
    }

    /// Makes sure floats of `width` are among what the module needs.
    fn need_float(&mut self, width: Width) {
        self.module.float(width);
    }

    fn varying(&self, is_output: bool, wanted: Slot, component: u8) -> Varying {
        let declared = match is_output {
            true => &self.shader.outputs,
            false => &self.shader.inputs,
        };
        declared
            .iter()
            .find(|varying| {
                let end = varying.slot.saturating_add(varying.slots.max(1));
                (varying.slot..end).contains(&wanted) && varying.components >> component & 1 != 0
            })
            .copied()
            .unwrap_or(Varying::float(wanted, 1 << component))
    }

    /// How many vertices or primitives there is a value of `of` for, when there is more than
    /// the one.
    fn copies_of(&self, is_output: bool, of: Slot, varying: &Varying) -> Option<u32> {
        let execution = &self.shader.execution;
        match (self.shader.stage, is_output) {
            (Stage::TessellationControl | Stage::TessellationEvaluation, false)
                if !is_of_patch(of) =>
            {
                Some(MOST_PATCH_VERTICES)
            }
            (Stage::TessellationControl, true) if !is_of_patch(of) => {
                Some(execution.vertices.max(1))
            }
            (Stage::Geometry, false) => Some(vertices_of(execution.input)),
            (Stage::Mesh, true) if varying.per_primitive || is_of_primitive(of) => {
                Some(execution.primitives.max(1))
            }
            (Stage::Mesh, true) => Some(execution.vertices.max(1)),
            (Stage::Fragment, false) if varying.interpolation == Interpolation::PerVertex => {
                Some(3)
            }
            _ => None,
        }
    }

    /// Where `component` of `of` is, its variable declared the first time.
    fn port(&mut self, is_output: bool, of: Slot, component: u8) -> Port {
        let key = (is_output, of, component);
        if let Some(&port) = self.ports.get(&key) {
            return port;
        }
        let varying = self.varying(is_output, of, component);
        let is_colour = is_output
            && self.shader.stage == Stage::Fragment
            && (of < slot::FIRST_BUILT_IN || of == slot::SECOND_COLOUR);
        let port = if is_colour {
            self.colour_port(of, component, &varying)
        } else if let Some(fixed) = self.fixed(is_output, of) {
            self.fixed_port(is_output, of, component, &varying, &fixed)
        } else {
            self.own_port(is_output, of, component, &varying)
        };
        self.ports.insert(key, port);
        port
    }

    fn own_port(&mut self, is_output: bool, of: Slot, component: u8, varying: &Varying) -> Port {
        let is_patch = of >= slot::FIRST_PATCH;
        let location = match is_patch {
            true => of - slot::FIRST_PATCH,
            false => of,
        };
        if location >= slot::FIRST_BUILT_IN {
            self.fail(Unwritable::NotInStage);
        }
        let sort = match (varying.float, varying.signed) {
            (true, _) => Sort::Float,
            (false, true) => Sort::Signed,
            (false, false) => Sort::Unsigned,
        };
        let copies = self.copies_of(is_output, of, varying);
        let id = self.port_variable(is_output, sort, None, false, copies);
        self.module
            .decorate(id, decoration::LOCATION, &[u32::from(location)]);
        if component != 0 {
            self.module
                .decorate(id, decoration::COMPONENT, &[u32::from(component)]);
        }
        if is_patch {
            self.module.decorate(id, decoration::PATCH, &[]);
        }
        if varying.per_primitive {
            self.need_mesh_shading();
            self.module.decorate(id, decoration::PER_PRIMITIVE, &[]);
        }
        if self.shader.stage == Stage::Fragment && !is_output {
            self.mark_interpolated(id, varying);
        }
        Port {
            id,
            class: Self::class_of(is_output),
            sort,
            is_arrayed: copies.is_some(),
            element: None,
        }
    }

    fn class_of(is_output: bool) -> u32 {
        match is_output {
            true => class::OUTPUT,
            false => class::INPUT,
        }
    }

    fn mark_interpolated(&mut self, id: Id, varying: &Varying) {
        match varying.interpolation {
            Interpolation::PerVertex => {
                self.need_barycentrics();
                return self.module.decorate(id, decoration::PER_VERTEX, &[]);
            }
            Interpolation::Smooth | Interpolation::Linear
                if !varying.float || varying.per_primitive =>
            {
                return self.module.decorate(id, decoration::FLAT, &[]);
            }
            Interpolation::Flat => return self.module.decorate(id, decoration::FLAT, &[]),
            Interpolation::Smooth => {}
            Interpolation::Linear => self.module.decorate(id, decoration::NO_PERSPECTIVE, &[]),
        }
        match varying.sampling {
            Sampling::Centre => {}
            Sampling::Centroid => self.module.decorate(id, decoration::CENTROID, &[]),
            Sampling::Sample => {
                self.module.need(capability::SAMPLE_RATE_SHADING);
                self.module.decorate(id, decoration::SAMPLE, &[]);
            }
        }
    }

    fn port_variable(
        &mut self,
        is_output: bool,
        sort: Sort,
        count: Option<u32>,
        is_array: bool,
        copies: Option<u32>,
    ) -> Id {
        let of = self.type_of(sort);
        let one = match (count, is_array) {
            (None, _) => of,
            (Some(count), true) => self.module.array(of, count),
            (Some(count), false) => self.module.vector(of, count as usize),
        };
        let whole = match copies {
            Some(copies) => self.module.array(one, copies),
            None => one,
        };
        self.module.variable(Self::class_of(is_output), whole, None)
    }

    /// A fragment's colours: one variable of four components a slot, as blending wants them.
    fn colour_port(&mut self, of: Slot, component: u8, varying: &Varying) -> Port {
        let sort = match (varying.float, varying.signed) {
            (true, _) => Sort::Float,
            (false, true) => Sort::Signed,
            (false, false) => Sort::Unsigned,
        };
        let id = match self.shared_ports.get(&(true, of)) {
            Some(&id) => id,
            None => {
                let id = self.port_variable(true, sort, Some(4), false, None);
                let (location, index) = match of {
                    slot::SECOND_COLOUR => (0, 1),
                    _ => (u32::from(of), 0),
                };
                self.module.decorate(id, decoration::LOCATION, &[location]);
                self.module.decorate(id, decoration::INDEX, &[index]);
                self.shared_ports.insert((true, of), id);
                id
            }
        };
        Port {
            id,
            class: class::OUTPUT,
            sort,
            is_arrayed: false,
            element: Some(u32::from(component)),
        }
    }

    /// How many clip or cull distances the slots from `first` on have.
    fn distances(&self, is_output: bool, first: Slot) -> u32 {
        let declared = match is_output {
            true => &self.shader.outputs,
            false => &self.shader.inputs,
        };
        declared
            .iter()
            .filter(|varying| (first..first + 2).contains(&varying.slot))
            .map(|varying| {
                let last = varying.slot - first + varying.slots.max(1) - 1;
                4 * u32::from(last) + 8 - varying.components.leading_zeros()
            })
            .max()
            .unwrap_or(4)
            .clamp(1, 8)
    }

    fn fixed(&self, is_output: bool, of: Slot) -> Option<Fixed> {
        let make = |built_in: u32, sort: Sort, count: Option<u32>, is_array: bool| Fixed {
            slot: of,
            built_in,
            sort,
            count,
            is_array,
        };
        let distances = |first: Slot, built_in: u32| Fixed {
            slot: first,
            built_in,
            sort: Sort::Float,
            count: Some(self.distances(is_output, first)),
            is_array: true,
        };
        Some(match of {
            slot::POSITION => make(built_in::POSITION, Sort::Float, Some(4), false),
            slot::POINT_SIZE => make(built_in::POINT_SIZE, Sort::Float, None, false),
            slot::CLIP_DISTANCE | NEXT_CLIP => {
                distances(slot::CLIP_DISTANCE, built_in::CLIP_DISTANCE)
            }
            slot::CULL_DISTANCE | NEXT_CULL => {
                distances(slot::CULL_DISTANCE, built_in::CULL_DISTANCE)
            }
            slot::LAYER => make(built_in::LAYER, Sort::Unsigned, None, false),
            slot::VIEWPORT => make(built_in::VIEWPORT_INDEX, Sort::Unsigned, None, false),
            slot::PRIMITIVE_ID => make(built_in::PRIMITIVE_ID, Sort::Unsigned, None, false),
            slot::SHADING_RATE => make(
                built_in::PRIMITIVE_SHADING_RATE,
                Sort::Unsigned,
                None,
                false,
            ),
            slot::TESS_LEVEL_OUTER => make(built_in::TESS_LEVEL_OUTER, Sort::Float, Some(4), true),
            slot::TESS_LEVEL_INNER => make(built_in::TESS_LEVEL_INNER, Sort::Float, Some(2), true),
            slot::FRAGMENT_DEPTH => make(built_in::FRAG_DEPTH, Sort::Float, None, false),
            slot::SAMPLE_MASK => make(built_in::SAMPLE_MASK, Sort::Unsigned, Some(1), true),
            slot::FRAGMENT_STENCIL => make(built_in::FRAG_STENCIL_REF, Sort::Unsigned, None, false),
            slot::PRIMITIVE_INDICES => match vertices_of(self.shader.execution.output) {
                1 => make(
                    built_in::PRIMITIVE_POINT_INDICES,
                    Sort::Unsigned,
                    None,
                    false,
                ),
                2 => make(
                    built_in::PRIMITIVE_LINE_INDICES,
                    Sort::Unsigned,
                    Some(2),
                    false,
                ),
                _ => make(
                    built_in::PRIMITIVE_TRIANGLE_INDICES,
                    Sort::Unsigned,
                    Some(3),
                    false,
                ),
            },
            slot::CULL_PRIMITIVE => make(built_in::CULL_PRIMITIVE, Sort::Truth, None, false),
            _ => return None,
        })
    }

    fn fixed_port(
        &mut self,
        is_output: bool,
        of: Slot,
        component: u8,
        varying: &Varying,
        fixed: &Fixed,
    ) -> Port {
        let copies = self.copies_of(is_output, of, varying);
        let key = (is_output, fixed.slot);
        let id = match self.shared_ports.get(&key) {
            Some(&id) => id,
            None => {
                let id =
                    self.port_variable(is_output, fixed.sort, fixed.count, fixed.is_array, copies);
                self.need_slot(is_output, fixed.slot);
                self.module
                    .decorate(id, decoration::BUILT_IN, &[fixed.built_in]);
                self.mark_fixed(id, is_output, fixed, varying);
                self.shared_ports.insert(key, id);
                id
            }
        };
        let element = 4 * u32::from(of - fixed.slot) + u32::from(component);
        Port {
            id,
            class: Self::class_of(is_output),
            sort: fixed.sort,
            is_arrayed: copies.is_some(),
            element: fixed.count.map(|count| element.min(count - 1)),
        }
    }

    fn mark_fixed(&mut self, id: Id, is_output: bool, fixed: &Fixed, varying: &Varying) {
        if fixed.slot == slot::POSITION && is_output {
            self.module.decorate(id, decoration::INVARIANT, &[]);
        }
        if is_of_patch(fixed.slot) {
            self.module.decorate(id, decoration::PATCH, &[]);
        }
        let is_mesh_primitive = self.shader.stage == Stage::Mesh
            && is_of_primitive(fixed.slot)
            && fixed.slot != slot::PRIMITIVE_INDICES;
        if is_mesh_primitive || varying.per_primitive {
            self.need_mesh_shading();
            self.module.decorate(id, decoration::PER_PRIMITIVE, &[]);
        }
        let is_whole = matches!(fixed.sort, Sort::Unsigned | Sort::Signed);
        if self.shader.stage == Stage::Fragment && !is_output && is_whole {
            self.module.decorate(id, decoration::FLAT, &[]);
        }
    }

    fn need_slot(&mut self, is_output: bool, of: Slot) {
        let stage = self.shader.stage;
        let is_tessellation = matches!(
            stage,
            Stage::TessellationControl | Stage::TessellationEvaluation
        );
        let wanted = match of {
            slot::POINT_SIZE if stage == Stage::Geometry => capability::GEOMETRY_POINT_SIZE,
            slot::POINT_SIZE if is_tessellation => capability::TESSELLATION_POINT_SIZE,
            slot::CLIP_DISTANCE => capability::CLIP_DISTANCE,
            slot::CULL_DISTANCE => capability::CULL_DISTANCE,
            slot::LAYER | slot::VIEWPORT if stage == Stage::Mesh => return,
            slot::LAYER if stage == Stage::Geometry => return,
            slot::LAYER => capability::SHADER_LAYER,
            slot::VIEWPORT if stage == Stage::Geometry => capability::MULTI_VIEWPORT,
            slot::VIEWPORT => capability::SHADER_VIEWPORT_INDEX,
            slot::PRIMITIVE_ID if stage == Stage::Fragment && !is_output => capability::GEOMETRY,
            slot::SHADING_RATE => return self.need_shading_rate(),
            slot::SAMPLE_MASK | slot::FRAGMENT_DEPTH | slot::FRAGMENT_STENCIL
                if stage != Stage::Fragment =>
            {
                return self.fail(Unwritable::NotInStage);
            }
            _ => return,
        };
        self.module.need(wanted);
    }

    fn need_shading_rate(&mut self) {
        self.module.need_extension(
            capability::FRAGMENT_SHADING_RATE,
            "SPV_KHR_fragment_shading_rate",
        );
    }

    /// Makes `value` what `id`, a scalar of `sort`, is.
    fn give(&mut self, value: Value, id: Id, sort: Sort) {
        match sort {
            Sort::Truth if self.width(value) == Width::Bool => self.set_bits(value, id),
            Sort::Truth => {
                let word = self.module.word();
                let [one, zero] = [1, 0].map(|number| self.module.word_constant(number));
                let number = self.step(code::SELECT, word, &[id, one, zero]);
                self.set_word(value, number);
            }
            Sort::Float if self.width(value) == Width::Bool => {
                let word = self.module.word();
                let bits = self.step(code::BITCAST, word, &[id]);
                self.set_word(value, bits);
            }
            Sort::Float => self.set_single(value, id),
            Sort::Signed => {
                let word = self.module.word();
                let bits = self.step(code::BITCAST, word, &[id]);
                self.set_word(value, bits);
            }
            Sort::Unsigned => self.set_word(value, id),
        }
    }

    /// `value` as a scalar of `sort`.
    fn given_as(&mut self, value: Value, sort: Sort) -> Id {
        let width = self.width(value);
        match sort {
            Sort::Truth if width == Width::Bool => self.bits(value),
            Sort::Truth => {
                let word = self.word(value);
                let truth = self.module.truth();
                let zero = self.module.word_constant(0);
                self.step(code::I_NOT_EQUAL, truth, &[word, zero])
            }
            Sort::Float if width == Width::Bool => {
                let word = self.word(value);
                let single = self.module.single();
                self.step(code::BITCAST, single, &[word])
            }
            Sort::Float => self.single(value),
            Sort::Signed => {
                let word = match width {
                    Width::Bool => self.word(value),
                    _ => self.signed_word(value),
                };
                let of = self.module.integer(Width::W32, true);
                self.step(code::BITCAST, of, &[word])
            }
            Sort::Unsigned => self.word(value),
        }
    }

    fn pointer_to(&mut self, port: Port, vertex: Option<Value>) -> Id {
        let mut operands = alloc::vec![port.id];
        if port.is_arrayed {
            operands.push(match vertex {
                Some(vertex) => self.bits(vertex),
                None if self.shader.stage == Stage::TessellationControl => {
                    self.given_id(SystemValue::InvocationId).0
                }
                None => self.module.word_constant(0),
            });
        }
        if let Some(element) = port.element {
            operands.push(self.module.word_constant(element));
        }
        if operands.len() == 1 {
            return port.id;
        }
        let of = self.type_of(port.sort);
        let pointer = self.module.pointer(port.class, of);
        self.step(code::ACCESS_CHAIN, pointer, &operands)
    }

    /// `first` and the constant number of slots `index` adds; the lowering leaves no other.
    fn slot_at(&mut self, first: Slot, index: Option<Value>) -> Slot {
        let Some(index) = index else {
            return first;
        };
        match self.known[index.index()].and_then(|further| Slot::try_from(further).ok()) {
            Some(further) => first.saturating_add(further),
            None => {
                self.fail(Unwritable::NotInStage);
                first
            }
        }
    }

    /// Reads and writes what passes between stages, and what the pipeline gives.
    pub(super) fn passed(&mut self, kind: &Kind, results: Results) {
        match *kind {
            Kind::ReadInput {
                slot,
                component,
                index,
                vertex,
                place,
            } => {
                let slot = self.slot_at(slot, index);
                for (component, value) in (component..4).zip(results.iter()) {
                    let port = self.port(false, slot, component);
                    let id = self.read_input(port, slot, component, vertex, place);
                    self.give(value, id, port.sort);
                }
            }
            Kind::ReadOutput {
                slot,
                component,
                index,
                vertex,
            } => {
                let slot = self.slot_at(slot, index);
                for (component, value) in (component..4).zip(results.iter()) {
                    let port = self.port(true, slot, component);
                    let pointer = self.pointer_to(port, vertex);
                    let of = self.type_of(port.sort);
                    let id = self.step(code::LOAD, of, &[pointer]);
                    self.give(value, id, port.sort);
                }
            }
            Kind::WriteOutput {
                slot,
                component,
                index,
                vertex,
                values,
            } => {
                let slot = self.slot_at(slot, index);
                self.write_output(slot, component, vertex, values.as_slice());
            }
            Kind::System(value) => {
                let (id, sort) = self.given_id(value);
                self.give(results.first, id, sort);
            }
            _ => {}
        }
    }

    fn read_input(
        &mut self,
        port: Port,
        of: Slot,
        component: u8,
        vertex: Option<Value>,
        place: InputPlace,
    ) -> Id {
        let pointer = self.pointer_to(port, vertex);
        let of_scalar = self.type_of(port.sort);
        let varying = self.varying(false, of, component);
        let is_interpolated = self.shader.stage == Stage::Fragment
            && port.sort == Sort::Float
            && !varying.per_primitive
            && matches!(
                varying.interpolation,
                Interpolation::Smooth | Interpolation::Linear
            );
        let (function, further) = match place {
            InputPlace::Centroid if is_interpolated => (function::INTERPOLATE_AT_CENTROID, None),
            InputPlace::Sample(sample) if is_interpolated => {
                let sample = self.bits(sample);
                (function::INTERPOLATE_AT_SAMPLE, Some(sample))
            }
            InputPlace::Offset(x, y) if is_interpolated => {
                let offset = self.all_floats(&[x, y]);
                let single = self.module.single();
                let offset = self.compose(single, &offset);
                (function::INTERPOLATE_AT_OFFSET, Some(offset))
            }
            _ => return self.step(code::LOAD, of_scalar, &[pointer]),
        };
        self.module.need(capability::INTERPOLATION_FUNCTION);
        let operands: Vec<Id> = core::iter::once(pointer).chain(further).collect();
        self.function(function, of_scalar, &operands)
    }

    fn write_output(&mut self, of: Slot, component: u8, vertex: Option<Value>, values: &[Value]) {
        if of == slot::PRIMITIVE_INDICES && component == 0 && values.len() > 1 {
            return self.write_indices(vertex, values);
        }
        for (component, &value) in (component..4).zip(values) {
            let port = self.port(true, of, component);
            let id = self.given_as(value, port.sort);
            let pointer = self.pointer_to(port, vertex);
            self.act(code::STORE, &[pointer, id]);
            for copy in self
                .copies
                .get(&(of, component))
                .cloned()
                .unwrap_or_default()
            {
                self.act(code::STORE, &[copy, id]);
            }
        }
    }

    /// Writes the vertices of one of a mesh shader's primitives together.
    fn write_indices(&mut self, primitive: Option<Value>, values: &[Value]) {
        let port = self.port(true, slot::PRIMITIVE_INDICES, 0);
        let count = vertices_of(self.shader.execution.output) as usize;
        if values.len() != count {
            return self.fail(Unwritable::NotInStage);
        }
        let ids: Vec<Id> = values.iter().map(|&value| self.word(value)).collect();
        let word = self.module.word();
        let whole = self.compose(word, &ids);
        let vector = self.module.vector(word, count);
        let pointer = self.module.pointer(port.class, vector);
        let primitive = match primitive {
            Some(primitive) => self.bits(primitive),
            None => self.module.word_constant(0),
        };
        let place = self.step(code::ACCESS_CHAIN, pointer, &[port.id, primitive]);
        self.act(code::STORE, &[place, whole]);
    }

    /// A value the pipeline gives, and what it is.
    fn given_id(&mut self, value: SystemValue) -> (Id, Sort) {
        match value {
            SystemValue::ViewIndex if !self.host.views => {
                return (self.module.word_constant(0), Sort::Unsigned);
            }
            SystemValue::HelperInvocation => {
                self.module.need_extension(
                    capability::DEMOTE_TO_HELPER_INVOCATION,
                    "SPV_EXT_demote_to_helper_invocation",
                );
                let truth = self.module.truth();
                let id = self.step(code::IS_HELPER_INVOCATION, truth, &[]);
                return (id, Sort::Truth);
            }
            SystemValue::ShaderRecord(half) => return (self.shader_record(half), Sort::Unsigned),
            _ => {}
        }
        let Some(source) = source_of(value, self.host.views) else {
            self.fail(Unwritable::NotInStage);
            return (self.module.word_constant(0), Sort::Unsigned);
        };
        let id = self.given_part(&source);
        if value == SystemValue::Ray(HitProperty::FrontFace, 0) {
            let truth = self.module.truth();
            let front = self.module.word_constant(FRONT_FACING_TRIANGLE);
            let id = self.step(code::I_EQUAL, truth, &[id, front]);
            return (id, Sort::Truth);
        }
        (id, source.sort)
    }

    /// Whether a value may be another one the next time it is read.
    fn is_changing(&self, number: u32) -> bool {
        number == built_in::RAY_TMAX
            || self.is_ray_stage()
                && matches!(
                    number,
                    built_in::SUBGROUP_LOCAL_INVOCATION_ID
                        | built_in::SUBGROUP_ID
                        | built_in::SUBGROUP_SIZE
                )
    }

    fn given_part(&mut self, source: &Source) -> Id {
        let of = self.type_of(source.sort);
        let whole = match source.shape {
            Shape::Scalar => of,
            Shape::Vector(count) => self.module.vector(of, count),
            Shape::Single => self.module.array(of, 1),
            Shape::Transform => self.module.transform(),
        };
        let variable = self.given_variable(source, whole);
        let component = source.component;
        let places: &[u32] = match source.shape {
            Shape::Scalar => &[],
            Shape::Vector(_) | Shape::Single => &[component],
            Shape::Transform => &[component / 3, component % 3],
        };
        if self.is_changing(source.built_in) {
            let id = self.step(code::LOAD, whole, &[variable, VOLATILE]);
            return match places {
                [] => id,
                _ => self.extract(of, id, places),
            };
        }
        let key = (source.built_in, component, 0);
        if let Some(&id) = self.given_parts.get(&key) {
            return id;
        }
        let whole_key = (source.built_in, 0, 1);
        let loaded = match self.given_parts.get(&whole_key) {
            Some(&id) => id,
            None => {
                let id = self.at_start(|writer| writer.step(code::LOAD, whole, &[variable]));
                self.given_parts.insert(whole_key, id);
                id
            }
        };
        let id = match places {
            [] => loaded,
            _ => self.at_start(|writer| writer.extract(of, loaded, places)),
        };
        self.given_parts.insert(key, id);
        id
    }

    fn given_variable(&mut self, source: &Source, whole: Id) -> Id {
        if let Some(&id) = self.given.get(&source.built_in) {
            return id;
        }
        let id = self.module.variable(class::INPUT, whole, None);
        self.given.insert(source.built_in, id);
        self.module
            .decorate(id, decoration::BUILT_IN, &[source.built_in]);
        let is_fragment = self.shader.stage == Stage::Fragment;
        if is_fragment && source.sort == Sort::Unsigned {
            self.module.decorate(id, decoration::FLAT, &[]);
        }
        let wanted = match source.built_in {
            built_in::BASE_VERTEX | built_in::BASE_INSTANCE | built_in::DRAW_INDEX => {
                capability::DRAW_PARAMETERS
            }
            built_in::VIEW_INDEX => capability::MULTI_VIEW,
            built_in::LAYER => capability::SHADER_LAYER,
            built_in::PRIMITIVE_ID if is_fragment => capability::GEOMETRY,
            built_in::SAMPLE_ID | built_in::SAMPLE_POSITION => capability::SAMPLE_RATE_SHADING,
            built_in::BARY_COORD | built_in::BARY_COORD_NO_PERSP => {
                self.need_barycentrics();
                return id;
            }
            built_in::SHADING_RATE => {
                self.need_shading_rate();
                return id;
            }
            built_in::SUBGROUP_LOCAL_INVOCATION_ID
            | built_in::SUBGROUP_ID
            | built_in::SUBGROUP_SIZE
            | built_in::NUM_SUBGROUPS => capability::GROUP_NON_UNIFORM,
            _ => return id,
        };
        self.module.need(wanted);
        id
    }
}
