use super::*;
use crate::check::check;
use crate::evaluate::{self, Group, Host, Memory};
use crate::ir::{Alu, Capture, Few, Slot, Space, Spacing, Stage, SystemValue, Value, Width, slot};
use alloc::collections::BTreeMap;

const BLOCK: usize = 0x1000;
const CAPTURED: usize = 0x4000;
const COUNTER: usize = 0x3F00;
const INDICES: usize = 0x3000;
const HEAP: usize = 0x1_0000;
const MEMORY: usize = 1 << 23;

type Vertex = BTreeMap<(Slot, u8), u32>;

/// A GPU that has one draw block and the memory after it.
struct Machine {
    memory: Vec<u8>,
    group: [u32; 3],
    groups: [u32; 3],
    workgroup: [u32; 3],
    vertex: u32,
    outputs: Vertex,
}

impl Host for Machine {
    fn read(&mut self, memory: Memory, address: u64, bytes: &mut [u8]) {
        let start = self.place(memory, address);
        bytes.copy_from_slice(&self.memory[start..start + bytes.len()]);
    }

    fn write(&mut self, memory: Memory, address: u64, bytes: &[u8]) {
        let start = self.place(memory, address);
        self.memory[start..start + bytes.len()].copy_from_slice(bytes);
    }

    fn set_output(&mut self, _lane: usize, to: evaluate::Component, bits: u64) {
        self.outputs.insert((to.slot, to.component), bits as u32);
    }

    fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
        let lane = lane as u32;
        let [across, down, _] = self.workgroup;
        u64::from(match value {
            SystemValue::VertexIndex => self.vertex,
            SystemValue::WorkgroupId(axis) => self.group[usize::from(axis)],
            SystemValue::WorkgroupCount(axis) => self.groups[usize::from(axis)],
            SystemValue::LocalInvocationIndex => lane,
            SystemValue::LocalInvocationId(0) => lane % across,
            SystemValue::LocalInvocationId(1) => lane / across % down,
            SystemValue::LocalInvocationId(_) => lane / across / down,
            other => panic!("{other:?} isn't known in the steps of a draw"),
        })
    }
}

impl Machine {
    /// A draw of so many vertices and instances, or of groups.
    fn drawing(counts: [u32; 3]) -> Self {
        let mut machine = Self {
            memory: vec![0; MEMORY],
            group: [0; 3],
            groups: [1; 3],
            workgroup: [1; 3],
            vertex: 0,
            outputs: Vertex::new(),
        };
        machine.give(given::SELF, BLOCK as u32);
        machine.give(given::HEAP, HEAP as u32);
        machine.give(given::HEAP_END, MEMORY as u32);
        for (at, count) in [given::VERTICES, given::INSTANCES, given::FIRST]
            .into_iter()
            .zip(counts)
        {
            machine.give(at, count);
        }
        machine
    }

    fn place(&self, memory: Memory, address: u64) -> usize {
        match memory {
            Memory::Global => address as usize,
            Memory::Table(DRAW_TABLE) => BLOCK + address as usize,
            other => panic!("the steps of a draw don't reach {other:?}"),
        }
    }

    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.memory[at..at + 4].try_into().unwrap())
    }

    fn set(&mut self, at: usize, word: u32) {
        self.memory[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }

    fn give(&mut self, at: u32, word: u32) {
        self.set(BLOCK + at as usize, word);
    }

    fn left(&self, at: u32) -> u32 {
        self.word(BLOCK + at as usize)
    }

    fn give_indices(&mut self, indices: &[u32], restart: u32) {
        self.give(given::INDEX_BYTES, 4);
        self.give(given::INDICES, INDICES as u32);
        self.give(given::INDEX_COUNT, indices.len() as u32);
        self.give(given::RESTART, restart);
        for (place, &index) in indices.iter().enumerate() {
            self.set(INDICES + place * 4, index);
        }
    }

    /// Runs the steps as a driver does.
    fn run(&mut self, expanded: &Expanded) {
        for (number, step) in expanded.steps.iter().enumerate() {
            check(step).unwrap_or_else(|fault| panic!("step {number}: {fault:?}"));
            assert_eq!(step.stage, Stage::Compute);
            self.groups = match number {
                0 => [1; 3],
                _ => [0, 4, 8].map(|at| self.left(left::STEPS + number as u32 * 16 + at)),
            };
            self.workgroup = step.execution.workgroup;
            let lanes = self.workgroup.iter().product::<u32>() as usize;
            let [across, down, deep] = self.groups;
            for group in 0..across * down * deep {
                self.group = [group % across, group / across % down, group / across / down];
                evaluate::run(step, Group::of(lanes), &[], self).unwrap();
            }
        }
    }

    /// The primitives of the last draw that are anywhere on the screen.
    fn draw(&mut self, last: &LastDraw) -> Vec<Vec<Vertex>> {
        check(&last.vertex).unwrap();
        let count = self.left(left::DRAW);
        let first = self.left(left::DRAW + 8);
        let numbers: Vec<u32> = (0..count)
            .map(|place| match last.has_indices {
                true => self.word(HEAP + (first + place) as usize * 4),
                false => place,
            })
            .collect();
        let mut primitives = Vec::new();
        for strip in numbers.split(|&number| last.has_indices && number == u32::MAX) {
            let vertices: Vec<Vertex> = strip
                .iter()
                .map(|&number| self.shade(last, number))
                .collect();
            primitives.extend(put_together(last.topology, &vertices));
        }
        let is_on_screen =
            |primitive: &Vec<Vertex>| primitive.iter().any(|vertex| place(vertex)[3] > 0.0);
        primitives.retain(is_on_screen);
        primitives
    }

    fn shade(&mut self, last: &LastDraw, number: u32) -> Vertex {
        self.vertex = number;
        self.outputs.clear();
        evaluate::run(&last.vertex, Group::of(1), &[], self).unwrap();
        core::mem::take(&mut self.outputs)
    }
}

fn put_together(topology: Topology, vertices: &[Vertex]) -> Vec<Vec<Vertex>> {
    let in_turn = |size: usize| {
        vertices
            .chunks_exact(size)
            .map(<[Vertex]>::to_vec)
            .collect()
    };
    match topology {
        Topology::Points => in_turn(1),
        Topology::Lines => in_turn(2),
        Topology::Triangles => in_turn(3),
        Topology::LineStrip => vertices.windows(2).map(<[Vertex]>::to_vec).collect(),
        _ => vertices
            .windows(3)
            .enumerate()
            .map(|(number, own)| {
                let mut own = own.to_vec();
                if number % 2 == 1 {
                    own.swap(0, 1);
                }
                own
            })
            .collect(),
    }
}

fn place(vertex: &Vertex) -> [f32; 4] {
    [0, 1, 2, 3].map(|component| f32::from_bits(vertex[&(slot::POSITION, component)]))
}

/// Twice the area of a triangle, more than zero where it goes counterclockwise.
fn area(triangle: &[Vertex]) -> f32 {
    let [a, b, c] = [0, 1, 2].map(|corner| place(&triangle[corner]));
    (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])
}

fn write(builder: &mut Builder, slot: Slot, vertex: Option<Value>, values: &[Value]) {
    builder.effect(Kind::WriteOutput {
        slot,
        component: 0,
        index: None,
        vertex,
        values: Few::new(values),
    });
}

fn write_place(builder: &mut Builder, vertex: Option<Value>, x: Value, y: Value) {
    let [zero, one] = [0.0, 1.0].map(|number| builder.float(number, Width::W32));
    write(builder, slot::POSITION, vertex, &[x, y, zero, one]);
}

fn as_float(builder: &mut Builder, number: Value) -> Value {
    builder.alu_to(Alu::UToF, &[number], Width::W32)
}

/// A shader of `stage` with a position.
fn positioned(stage: Stage) -> Shader {
    let mut shader = Shader::new(stage);
    shader.outputs.push(Varying::float(slot::POSITION, 0xF));
    shader
}

/// Vertices up a ladder: even ones on the left, odd ones on the right.
fn ladder(also: impl FnOnce(&mut Builder, Value), outputs: &[Varying]) -> Shader {
    let mut shader = positioned(Stage::Vertex);
    shader.outputs.extend(outputs);
    let mut builder = Builder::new(shader);
    let vertex = builder.system(SystemValue::VertexIndex);
    let one = builder.integer(1);
    let column = builder.alu(Alu::And, &[vertex, one]);
    let row = builder.alu(Alu::ShiftRight, &[vertex, one]);
    let [x, y] = [column, row].map(|number| as_float(&mut builder, number));
    write_place(&mut builder, None, x, y);
    also(&mut builder, vertex);
    builder.finish()
}

fn plain(vertex: &Shader, assembly: Assembly) -> Pipeline<'_> {
    Pipeline {
        vertex,
        control: None,
        evaluation: None,
        geometry: None,
        attributes: &[],
        assembly,
        has_restart: false,
        provokes_last: false,
        rasterises: true,
        gives_primitive_number: false,
        counts_primitives: false,
        has_cull_distances: false,
    }
}

/// An evaluation shader that puts vertices where they are in the patch.
fn flat_patch(domain: Topology, spacing: Spacing) -> Shader {
    let mut shader = positioned(Stage::TessellationEvaluation);
    shader.execution.input = domain;
    shader.execution.spacing = spacing;
    let mut builder = Builder::new(shader);
    let [u, v] = [0, 1].map(|axis| builder.system(SystemValue::TessCoordinate(axis)));
    write_place(&mut builder, None, u, v);
    builder.finish()
}

fn divide(evaluation: &Shader, levels: [f32; 6], instances: u32) -> Vec<Vec<Vertex>> {
    let vertex = ladder(|_, _| {}, &[]);
    let pipeline = Pipeline {
        evaluation: Some(evaluation),
        ..plain(&vertex, Assembly::Patches(4))
    };
    assert!(pipeline.needs_expansion());
    let expanded = expand(&pipeline);
    let mut machine = Machine::drawing([8, instances, 0]);
    for (at, level) in (0..).zip(levels) {
        machine.give(given::LEVELS + at * 4, level.to_bits());
    }
    machine.run(&expanded);
    machine.draw(&expanded.last.unwrap())
}

const SPACINGS: [Spacing; 3] = [
    Spacing::Equal,
    Spacing::FractionalOdd,
    Spacing::FractionalEven,
];

const LEVELS: [[f32; 6]; 8] = [
    [1.0; 6],
    [3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
    [1.0, 1.0, 1.0, 1.0, 2.0, 1.0],
    [2.0, 3.0, 4.0, 5.0, 2.0, 5.0],
    [7.0, 2.0, 1.0, 9.0, 3.0, 2.0],
    [2.5, 3.7, 1.2, 6.1, 4.3, 5.9],
    [1.0, 16.0, 2.0, 1.0, 7.0, 8.0],
    [0.3, 0.7, 5.5, 2.2, 0.0, 6.5],
];

#[test]
fn divided_patches_are_covered_once() {
    for (domain, twice_whole) in [(Topology::Triangles, 1.0), (Topology::Quads, 2.0)] {
        for spacing in SPACINGS {
            let shader = flat_patch(domain, spacing);
            for levels in LEVELS {
                let triangles = divide(&shader, levels, 1);
                let areas: Vec<f32> = triangles.iter().map(|one| area(one)).collect();
                let what = format!("{domain:?} {spacing:?} {levels:?}");
                assert!(areas.iter().all(|&area| area > -1e-5), "{what}: {areas:?}");
                let sum: f32 = areas.iter().sum();
                let patches = 2.0;
                assert!((sum - patches * twice_whole).abs() < 1e-3, "{what}: {sum}");
            }
        }
    }
}

#[test]
fn an_edge_is_divided_the_same_from_either_side() {
    for spacing in SPACINGS {
        let shader = flat_patch(Topology::Quads, spacing);
        for level in [1.0, 2.3, 5.0, 6.8, 11.5] {
            let triangles = divide(&shader, [level, 2.0, level, 3.0, 4.0, 2.0], 1);
            let on_side = |x: f32| {
                let mut places: Vec<u32> = triangles
                    .iter()
                    .flatten()
                    .map(place)
                    .filter(|place| place[0] == x)
                    .map(|place| place[1].to_bits())
                    .collect();
                places.sort_unstable();
                places.dedup();
                places
            };
            assert_eq!(on_side(0.0), on_side(1.0), "{spacing:?} {level}");
        }
    }
}

#[test]
fn whole_levels_give_the_triangles_the_specifications_count() {
    let shader = flat_patch(Topology::Triangles, Spacing::Equal);
    let count = |levels| divide(&shader, levels, 1).len() / 2;
    assert_eq!(count([1.0; 6]), 1);
    assert_eq!(count([3.0, 3.0, 3.0, 0.0, 3.0, 0.0]), 13);
    assert_eq!(count([4.0, 4.0, 4.0, 0.0, 4.0, 0.0]), 24);
    let shader = flat_patch(Topology::Quads, Spacing::Equal);
    let count = |levels| divide(&shader, levels, 1).len() / 2;
    assert_eq!(count([1.0; 6]), 2);
    assert_eq!(count([3.0; 6]), 18);
    assert_eq!(count([4.0, 4.0, 4.0, 4.0, 4.0, 4.0]), 32);
}

#[test]
fn a_patch_without_a_level_is_left_out() {
    for level in [0.0, -1.0, f32::NAN] {
        let shader = flat_patch(Topology::Quads, Spacing::Equal);
        assert!(divide(&shader, [2.0, level, 2.0, 2.0, 2.0, 2.0], 1).is_empty());
    }
}

#[test]
fn lines_and_points_of_patches_and_of_every_instance() {
    let lines = flat_patch(Topology::Isolines, Spacing::Equal);
    let divided = divide(&lines, [3.0, 4.0, 0.0, 0.0, 0.0, 0.0], 3);
    assert_eq!(divided.len(), 3 * 4 * 2 * 3);
    let mut points = flat_patch(Topology::Quads, Spacing::Equal);
    points.execution.point_mode = true;
    assert_eq!(divide(&points, [2.0; 6], 1).len(), 2 * 9);
}

/// A geometry shader that gives two strips of two triangles, one after the other's end.
fn two_strips(invocations: u32) -> Shader {
    let mut shader = positioned(Stage::Geometry);
    shader.inputs = shader.outputs.clone();
    shader.execution.input = Topology::Points;
    shader.execution.output = Topology::TriangleStrip;
    shader.execution.vertices = 8;
    shader.execution.invocations = invocations;
    let mut builder = Builder::new(shader);
    let first = builder.integer(0);
    let read = |builder: &mut Builder, component| {
        builder.one(
            Kind::ReadInput {
                slot: slot::POSITION,
                component,
                index: None,
                vertex: Some(first),
                place: InputPlace::Declared,
            },
            Width::W32,
        )
    };
    let [x, y] = [0, 1].map(|component| read(&mut builder, component));
    for strip in [0.0, 100.0] {
        for corner in [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]] {
            let [right, up] = corner.map(|by| builder.float(by + strip, Width::W32));
            let x = builder.fadd(x, right);
            let y = builder.fadd(y, up);
            write_place(&mut builder, None, x, y);
            builder.effect(Kind::EmitVertex { stream: 0 });
        }
        builder.effect(Kind::EndPrimitive { stream: 0 });
    }
    builder.finish()
}

#[test]
fn a_geometry_shader_s_strips_end_where_it_says() {
    let vertex = ladder(|_, _| {}, &[]);
    let geometry = two_strips(2);
    let pipeline = Pipeline {
        geometry: Some(&geometry),
        ..plain(&vertex, Assembly::Points)
    };
    let expanded = expand(&pipeline);
    let mut machine = Machine::drawing([70, 2, 0]);
    machine.run(&expanded);
    let last = expanded.last.unwrap();
    assert_eq!(last.topology, Topology::TriangleStrip);
    let triangles = machine.draw(&last);
    assert_eq!(triangles.len(), 70 * 2 * 2 * 4);
    assert!(triangles.iter().all(|one| area(one) == 1.0));
}

#[test]
fn a_geometry_shader_that_gives_nothing_draws_nothing() {
    let vertex = ladder(|_, _| {}, &[]);
    let mut shader = positioned(Stage::Geometry);
    shader.execution.vertices = 3;
    shader.execution.output = Topology::TriangleStrip;
    let mut builder = Builder::new(shader);
    let yes = builder.truth(true);
    builder.begin_if(yes);
    builder.effect(Kind::Return);
    builder.end();
    builder.effect(Kind::EmitVertex { stream: 0 });
    let geometry = builder.finish();
    let pipeline = Pipeline {
        geometry: Some(&geometry),
        ..plain(&vertex, Assembly::Triangles)
    };
    let expanded = expand(&pipeline);
    let mut machine = Machine::drawing([9, 1, 0]);
    machine.run(&expanded);
    assert!(machine.draw(&expanded.last.unwrap()).is_empty());
}

#[test]
fn a_restart_starts_another_strip() {
    let vertex = ladder(|_, _| {}, &[]);
    let pipeline = Pipeline {
        has_restart: true,
        counts_primitives: true,
        ..plain(&vertex, Assembly::TriangleStrip)
    };
    let expanded = expand(&pipeline);
    let indices = [0, 1, 2, 3, 0xFFFF, 0xFFFF, 6, 7, 8, 0xFFFF, 1, 2];
    let mut machine = Machine::drawing([indices.len() as u32, 1, 0]);
    machine.give_indices(&indices, 0xFFFF);
    machine.run(&expanded);
    let triangles = machine.draw(&expanded.last.unwrap());
    assert_eq!(triangles.len(), 3);
    assert!(triangles.iter().all(|one| area(one) == 1.0));
}

/// Tells the ladder to capture its positions into the first buffer.
fn capturing(vertex: &mut Shader) {
    vertex.captures.push(Capture {
        slot: slot::POSITION,
        component: 0,
        components: 2,
        buffer: 0,
        offset: 4,
        stream: 0,
    });
    vertex.capture_strides[0] = 12;
}

#[test]
fn only_whole_primitives_are_captured() {
    let mut vertex = ladder(|_, _| {}, &[]);
    capturing(&mut vertex);
    let pipeline = Pipeline {
        rasterises: false,
        ..plain(&vertex, Assembly::TriangleStrip)
    };
    let expanded = expand(&pipeline);
    assert!(expanded.last.is_none());
    let mut machine = Machine::drawing([6, 1, 0]);
    let room_for_two_and_a_half = 8 + 36 * 5 / 2;
    machine.give(given::CAPTURE_BUFFERS, CAPTURED as u32);
    machine.give(given::CAPTURE_BUFFERS + 8, room_for_two_and_a_half);
    machine.give(given::CAPTURE_BUFFERS + 12, 8);
    machine.give(given::CAPTURE_BUFFERS + 16, COUNTER as u32);
    machine.give(given::COUNTED, COUNTER as u32 + 8);
    machine.run(&expanded);
    assert_eq!(machine.word(COUNTER), 8 + 72);
    assert_eq!(machine.word(COUNTER + 8), 2);
    assert_eq!(machine.word(COUNTER + 16), 4);
    let captured = |vertex: usize| {
        [0, 4].map(|at| f32::from_bits(machine.word(CAPTURED + 8 + vertex * 12 + 4 + at)))
    };
    let places: Vec<[f32; 2]> = (0..6).map(captured).collect();
    let first = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
    let second = [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    assert_eq!(places[..3], first);
    assert_eq!(places[3..], second);
    assert_eq!(machine.word(CAPTURED + 8 + 72 + 4), 0);
}

#[test]
fn a_primitive_outside_by_all_its_distances_is_left_out() {
    let distance = Varying::float(slot::CULL_DISTANCE, 1);
    let vertex = ladder(
        |builder, vertex| {
            let distance = as_float(builder, vertex);
            let four = builder.float(3.5, Width::W32);
            let distance = builder.fsub(four, distance);
            write(builder, slot::CULL_DISTANCE, None, &[distance]);
        },
        &[distance],
    );
    let pipeline = plain(&vertex, Assembly::Triangles);
    assert!(pipeline.needs_expansion());
    let expanded = expand(&pipeline);
    let mut machine = Machine::drawing([9, 1, 0]);
    machine.run(&expanded);
    let last = expanded.last.unwrap();
    assert!(
        last.vertex
            .outputs
            .iter()
            .all(|one| one.slot != slot::CULL_DISTANCE)
    );
    assert_eq!(machine.draw(&last).len(), 2);
    let on_its_own = Pipeline {
        has_cull_distances: true,
        ..pipeline
    };
    assert!(!on_its_own.needs_expansion());
}

#[test]
fn a_draw_that_needs_more_memory_does_nothing_and_says_how_much() {
    let mut vertex = ladder(|_, _| {}, &[]);
    capturing(&mut vertex);
    let expanded = expand(&plain(&vertex, Assembly::Points));
    let mut machine = Machine::drawing([1000, 1, 0]);
    machine.give(given::HEAP_END, HEAP as u32 + 0x1000);
    machine.run(&expanded);
    assert_eq!(machine.left(left::IS_TOO_MUCH), 1);
    assert_eq!(machine.left(left::DRAW), 0);
    let needed = machine.left(left::NEEDED);
    machine.give(given::HEAP_END, HEAP as u32 + needed);
    machine.run(&expanded);
    assert_eq!(machine.left(left::IS_TOO_MUCH), 0);
    assert_eq!(machine.draw(&expanded.last.unwrap()).len(), 1000);
}

/// A mesh shader that gives a triangle as far to the right as `right` says, in a colour that only
/// its primitive has, and one more that it leaves out.
fn one_triangle(right: impl FnOnce(&mut Builder) -> Value) -> Shader {
    let mut shader = positioned(Stage::Mesh);
    shader.execution.output = Topology::Triangles;
    shader.execution.vertices = 3;
    shader.execution.primitives = 4;
    shader.outputs.extend([
        Varying {
            per_primitive: true,
            ..Varying::float(0, 1)
        },
        Varying {
            per_primitive: true,
            width: Width::Bool,
            float: false,
            ..Varying::float(slot::CULL_PRIMITIVE, 1)
        },
    ]);
    let mut builder = Builder::new(shader);
    let [vertices, primitives] = [3, 2].map(|count| builder.integer(count));
    builder.effect(Kind::SetMeshOutputs {
        vertices,
        primitives,
    });
    let right = right(&mut builder);
    for (vertex, [x, y]) in (0..).zip([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]) {
        let vertex = builder.integer(vertex);
        let [x, y] = [x, y].map(|by| builder.float(by, Width::W32));
        let x = builder.fadd(x, right);
        write_place(&mut builder, Some(vertex), x, y);
    }
    for primitive in 0..2 {
        let number = builder.integer(primitive);
        let corners = [0, 1, 2].map(|corner| builder.integer(corner));
        write(
            &mut builder,
            slot::PRIMITIVE_INDICES,
            Some(number),
            &corners,
        );
        write(&mut builder, 0, Some(number), &[right]);
        let is_culled = builder.truth(primitive == 1);
        write(
            &mut builder,
            slot::CULL_PRIMITIVE,
            Some(number),
            &[is_culled],
        );
    }
    builder.finish()
}

fn draw_meshes(task: Option<&Shader>, mesh: &Shader, groups: [u32; 3]) -> Vec<Vec<Vertex>> {
    let expanded = expand_mesh(&MeshPipeline {
        task,
        mesh,
        rasterises: true,
        has_cull_distances: false,
    });
    let mut machine = Machine::drawing(groups);
    machine.run(&expanded);
    machine.draw(&expanded.last.unwrap())
}

fn lefts(triangles: &[Vec<Vertex>]) -> Vec<f32> {
    let mut lefts: Vec<f32> = triangles.iter().map(|one| place(&one[0])[0]).collect();
    lefts.sort_by(f32::total_cmp);
    lefts
}

#[test]
fn every_group_of_a_mesh_shader_draws_its_primitives() {
    let mesh = one_triangle(|builder| {
        let group = builder.system(SystemValue::WorkgroupId(1));
        as_float(builder, group)
    });
    let triangles = draw_meshes(None, &mesh, [1, 3, 1]);
    assert_eq!(lefts(&triangles), [0.0, 1.0, 2.0]);
    for triangle in &triangles {
        let own = place(&triangle[0])[0].to_bits();
        assert!(triangle.iter().all(|vertex| vertex[&(0, 0)] == own));
    }
}

#[test]
fn groups_know_the_task_that_started_them() {
    let mut shader = Shader::new(Stage::Task);
    shader.payload_bytes = 4;
    let mut builder = Builder::new(shader);
    let own = builder.system(SystemValue::WorkgroupId(0));
    let ten = builder.imul_constant(own, 10);
    let start = builder.integer(0);
    builder.effect(Kind::Write {
        space: Space::TaskPayload,
        address: start,
        values: Few::new(&[ten]),
        alignment: 4,
        access: crate::ir::Access::default(),
    });
    let one = builder.integer(1);
    let two = builder.integer(2);
    let odd = builder.alu(Alu::And, &[own, one]);
    builder.effect(Kind::EmitMeshTasks(Few::new(&[one, odd, two])));
    let task = builder.finish();
    let mesh = one_triangle(|builder| {
        let start = builder.integer(0);
        let ten = builder.one(
            Kind::Read {
                space: Space::TaskPayload,
                address: start,
                alignment: 4,
                access: crate::ir::Access::default(),
            },
            Width::W32,
        );
        let group = builder.system(SystemValue::WorkgroupId(2));
        let number = builder.iadd(ten, group);
        as_float(builder, number)
    });
    let triangles = draw_meshes(Some(&task), &mesh, [300, 1, 1]);
    let expected: Vec<f32> = (0..300u16)
        .filter(|task| task % 2 == 1)
        .flat_map(|task| [task * 10, task * 10 + 1])
        .map(f32::from)
        .collect();
    assert_eq!(lefts(&triangles), expected);
}

#[test]
fn a_fragment_takes_the_number_of_its_primitive_from_the_vertices() {
    let mut shader = Shader::new(Stage::Fragment);
    shader.outputs.push(Varying::float(0, 1));
    let mut builder = Builder::new(shader);
    let number = builder.system(SystemValue::PrimitiveId);
    write(&mut builder, 0, None, &[number]);
    let shader = after_expansion(&builder.finish());
    assert_eq!(shader.inputs, [primitive_number()]);
    let mut asks = false;
    shader.body.for_each(&mut |operation| {
        asks |= operation.kind == Kind::System(SystemValue::PrimitiveId);
    });
    assert!(!asks);
}
