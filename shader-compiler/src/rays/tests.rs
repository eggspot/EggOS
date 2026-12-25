use super::*;
use crate::builder::Builder;
use crate::check::check;
use crate::ir::{
    Access, Alu, Few, HitProperty, Kind, RayQuery, Resource, Shader, Space, Stage, SystemValue,
    TraceRay, Value, Width,
};
use crate::steps::code::{self, Counter};
use crate::steps::testing::Gpu;
use crate::steps::{for_all, once};

const BLOCK: usize = 0x1000;
const RECORDS: usize = 0x2000;
const TABLE_MEMORY: usize = 0x3000;
const RAYS: usize = 0x1_0000;
const ANSWERS: usize = 0x4_0000;
const DATA: usize = 0x10_0000;
const INSTANCES: usize = 0x20_0000;
const SCRATCH: usize = 0x30_0000;
const BOTTOM: usize = 0x50_0000;
const TOP: usize = 0x60_0000;
const ELSEWHERE: usize = 0x70_0000;
const MEMORY: usize = 0x80_0000;

type Place = [f32; 3];
type Matrix = [[f32; 4]; 3];

const AS_IT_IS: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// Numbers that look random and are the same each time.
struct Numbers(u32);

impl Numbers {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / (1 << 24) as f32
    }

    fn place(&mut self, size: f32) -> Place {
        [(); 3].map(|()| (self.next() - 0.5) * size)
    }
}

fn gpu() -> Gpu {
    let mut gpu = Gpu::new(MEMORY, BLOCK);
    gpu.give(given::SELF, BLOCK as u32);
    gpu.give(given::SCRATCH, SCRATCH as u32);
    gpu.give(given::GEOMETRIES, RECORDS as u32);
    gpu
}

struct Record {
    data: usize,
    stride: u32,
    format: u32,
    count: u32,
    flags: u32,
}

fn describe(gpu: &mut Gpu, records: &[Record]) {
    gpu.give(given::GEOMETRY_COUNT, records.len() as u32);
    gpu.give(
        given::MOST_LEAVES,
        records.iter().map(|one| one.count).sum(),
    );
    for (number, record) in records.iter().enumerate() {
        let at = RECORDS + number * geometry::BYTES as usize;
        gpu.memory[at..at + geometry::BYTES as usize].fill(0);
        for (place, word) in [
            (geometry::DATA, record.data as u32),
            (geometry::STRIDE, record.stride),
            (geometry::FORMAT, record.format),
            (geometry::COUNT, record.count),
            (geometry::FLAGS, record.flags),
        ] {
            gpu.set(at + place as usize, word);
        }
    }
}

fn build(gpu: &mut Gpu, kind: StructureKind, to: usize, records: &[Record]) {
    describe(gpu, records);
    gpu.give(given::DESTINATION, to as u32);
    gpu.run(&build_steps(kind), left::STEPS);
}

fn triangles(data: usize, count: usize, flags: u32) -> Record {
    Record {
        data,
        stride: 12,
        format: VertexFormat::Float32x3 as u32,
        count: count as u32,
        flags,
    }
}

fn set_triangles(gpu: &mut Gpu, at: usize, triangles: &[[Place; 3]]) {
    for (number, corner) in triangles.iter().flatten().enumerate() {
        gpu.set_floats(at + number * 12, corner);
    }
}

struct Instance {
    matrix: Matrix,
    custom: u32,
    mask: u32,
    table: u32,
    flags: u32,
    structure: usize,
}

const fn whole(structure: usize) -> Instance {
    Instance {
        matrix: AS_IT_IS,
        custom: 0,
        mask: 0xFF,
        table: 0,
        flags: 0,
        structure,
    }
}

fn build_top(gpu: &mut Gpu, instances: &[Instance]) {
    for (number, instance) in instances.iter().enumerate() {
        let at = INSTANCES + number * 64;
        for (row, numbers) in instance.matrix.iter().enumerate() {
            gpu.set_floats(at + row * 16, numbers);
        }
        gpu.set(at + 48, instance.custom | instance.mask << 24);
        gpu.set(at + 52, instance.table | instance.flags << 24);
        gpu.set(at + 56, instance.structure as u32);
        gpu.set(at + 60, 0);
    }
    let record = Record {
        data: INSTANCES,
        stride: 64,
        format: geometry::INSTANCES,
        count: instances.len() as u32,
        flags: 0,
    };
    build(gpu, StructureKind::Top, TOP, &[record]);
}

fn run_query(builder: &mut Builder, query: RayQuery) {
    builder.effect(Kind::RayQuery(Box::new(query)));
}

fn property(
    builder: &mut Builder,
    query: Value,
    committed: bool,
    property: HitProperty,
    count: usize,
) -> Vec<Value> {
    let kind = Kind::RayQuery(Box::new(RayQuery::Property {
        query,
        committed,
        property,
    }));
    builder.several(kind, Width::W32, count)
}

/// How many words a ray's answer has: the kind of hit, the distance, the instance and what the
/// program calls it, the geometry, the primitive, the weights, and the ray as the object sees it.
const ANSWER_WORDS: usize = 14;

/// A shader that sends the rays there are, has `judge` look at every candidate, and writes the
/// answers.
fn asking(flags: u32, judge: impl FnOnce(&mut Builder, Value)) -> Shader {
    let mut shader = for_all(given::MOST_LEAVES, |builder, number| {
        builder.shader_mut().ray_queries = 2;
        let query = builder.integer(1);
        let rays = builder.constant(RAYS as u64, Width::W64);
        let place = code::element(builder, rays, number, 32);
        let ray = code::load(builder, place, 8);
        let [flags, mask] = [flags, 1].map(|word| builder.integer(word));
        let structure = Resource::At(builder.constant(TOP as u64, Width::W64));
        let start = RayQuery::Start {
            query,
            structure,
            flags,
            mask,
            ray: Box::new(core::array::from_fn(|place| ray[place])),
        };
        run_query(builder, start);
        code::repeat(builder, |builder| {
            let proceed = Kind::RayQuery(Box::new(RayQuery::Proceed { query }));
            let has_more = builder.one(proceed, Width::Bool);
            code::when(builder, has_more, |builder| judge(builder, query));
            has_more
        });
        let mut words = Vec::new();
        for (what, count) in [
            (HitProperty::Kind, 1),
            (HitProperty::Distance, 1),
            (HitProperty::InstanceId, 1),
            (HitProperty::InstanceCustomIndex, 1),
            (HitProperty::GeometryIndex, 1),
            (HitProperty::PrimitiveIndex, 1),
            (HitProperty::Barycentrics, 2),
            (HitProperty::ObjectRayOrigin, 3),
            (HitProperty::ObjectRayDirection, 3),
        ] {
            words.extend(property(builder, query, true, what, count));
        }
        let kind = words[0];
        let answers = builder.constant(ANSWERS as u64, Width::W64);
        let place = code::element(builder, answers, number, ANSWER_WORDS as u32 * 4);
        code::store(builder, place, &[kind]);
        let is_hit = builder.is_nonzero(kind);
        code::when(builder, is_hit, |builder| {
            code::store(builder, place, &words)
        });
    });
    lower_ray_queries(&mut shader);
    check(&shader).unwrap();
    crate::passes::optimise(&mut shader);
    check(&shader).unwrap();
    shader
}

struct Answer {
    kind: u32,
    distance: f32,
    instance: u32,
    custom: u32,
    geometry: u32,
    primitive: u32,
    weights: [f32; 2],
    direction: Place,
}

fn ask(gpu: &mut Gpu, shader: &Shader, rays: &[[Place; 2]]) -> Vec<Answer> {
    for (number, [from, along]) in rays.iter().enumerate() {
        let at = RAYS + number * 32;
        gpu.set_floats(at, from);
        gpu.set_floats(at + 12, &[0.0]);
        gpu.set_floats(at + 16, along);
        gpu.set_floats(at + 28, &[1000.0]);
    }
    gpu.give(given::MOST_LEAVES, rays.len() as u32);
    gpu.dispatch(shader, [rays.len().div_ceil(64) as u32, 1, 1]);
    (0..rays.len())
        .map(|number| {
            let at = |word: usize| ANSWERS + (number * ANSWER_WORDS + word) * 4;
            Answer {
                kind: gpu.word(at(0)),
                distance: gpu.float(at(1)),
                instance: gpu.word(at(2)),
                custom: gpu.word(at(3)),
                geometry: gpu.word(at(4)),
                primitive: gpu.word(at(5)),
                weights: [6, 7].map(|word| gpu.float(at(word))),
                direction: [11, 12, 13].map(|word| gpu.float(at(word))),
            }
        })
        .collect()
}

fn dot(a: Place, b: Place) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

fn less(a: Place, b: Place) -> Place {
    [0, 1, 2].map(|axis| a[axis] - b[axis])
}

fn cross(a: Place, b: Place) -> Place {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn moved(matrix: &Matrix, place: Place) -> Place {
    matrix.map(|[x, y, z, by]| dot([x, y, z], place) + by)
}

/// The distance at which a ray meets a triangle, the plain way.
fn meet([from, along]: [Place; 2], [a, b, c]: [Place; 3]) -> Option<f32> {
    let [ab, ac] = [less(b, a), less(c, a)];
    let across = cross(along, ac);
    let whole = dot(ab, across);
    let to = less(from, a);
    let u = dot(to, across) / whole;
    let up = cross(to, ab);
    let v = dot(along, up) / whole;
    let distance = dot(ac, up) / whole;
    (whole != 0.0 && u >= 0.0 && v >= 0.0 && u + v <= 1.0 && distance > 0.0).then_some(distance)
}

fn some_triangles(numbers: &mut Numbers, count: usize) -> Vec<[Place; 3]> {
    (0..count)
        .map(|_| {
            let middle = numbers.place(10.0);
            [(); 3].map(|()| {
                let by = numbers.place(3.0);
                [0, 1, 2].map(|axis| middle[axis] + by[axis])
            })
        })
        .collect()
}

fn some_rays(numbers: &mut Numbers, count: usize) -> Vec<[Place; 2]> {
    (0..count)
        .map(|_| {
            let from = numbers.place(40.0);
            let to = numbers.place(8.0);
            [from, less(to, from)]
        })
        .collect()
}

fn matrices() -> Vec<Matrix> {
    vec![
        AS_IT_IS,
        [
            [0.0, -2.0, 0.0, 9.0],
            [1.5, 0.0, 0.5, -3.0],
            [0.0, 0.25, 1.0, 1.0],
        ],
        [
            [-1.0, 0.0, 0.0, -8.0],
            [0.0, 1.0, 0.0, 4.0],
            [0.0, 0.0, 0.5, 2.0],
        ],
    ]
}

/// Builds the triangles in two geometries and three instances of them, the last with a mask that
/// the rays don't have.
fn scene(gpu: &mut Gpu, all: &[[Place; 3]], flags: u32) {
    set_triangles(gpu, DATA, all);
    let first = all.len() / 3;
    let records = [
        triangles(DATA, first, flags),
        triangles(DATA + first * 36, all.len() - first, flags),
    ];
    build(gpu, StructureKind::Bottom, BOTTOM, &records);
    place_scene(gpu);
}

fn place_scene(gpu: &mut Gpu) {
    let mut instances: Vec<Instance> = (0..)
        .zip(matrices())
        .map(|(number, matrix)| Instance {
            matrix,
            custom: 100 + number,
            ..whole(BOTTOM)
        })
        .collect();
    instances.push(Instance {
        mask: 0xFE,
        ..whole(BOTTOM)
    });
    instances.push(whole(0));
    build_top(gpu, &instances);
}

/// The nearest triangle that `is_wanted` says each ray meets: its distance, instance, geometry
/// and primitive.
fn nearest(
    all: &[[Place; 3]],
    ray: [Place; 2],
    is_wanted: impl Fn(u32) -> bool,
) -> Option<(f32, [u32; 3])> {
    let first = all.len() / 3;
    let mut nearest: Option<(f32, [u32; 3])> = None;
    for (instance, matrix) in (0..).zip(matrices()) {
        for (number, triangle) in all.iter().enumerate() {
            let (geometry, primitive) = match number.checked_sub(first) {
                Some(after) => (1, after as u32),
                None => (0, number as u32),
            };
            let corners = triangle.map(|corner| moved(&matrix, corner));
            let Some(distance) = meet(ray, corners) else {
                continue;
            };
            if is_wanted(primitive) && nearest.is_none_or(|(best, _)| distance < best) {
                nearest = Some((distance, [instance, geometry, primitive]));
            }
        }
    }
    nearest
}

fn compare(
    answers: &[Answer],
    all: &[[Place; 3]],
    rays: &[[Place; 2]],
    is_wanted: impl Fn(u32) -> bool,
) {
    let mut hits = 0;
    for (answer, &ray) in answers.iter().zip(rays) {
        let expected = nearest(all, ray, &is_wanted);
        assert_eq!(answer.kind != 0, expected.is_some());
        let Some((distance, place)) = expected else {
            continue;
        };
        hits += 1;
        assert!((answer.distance - distance).abs() < 1e-3 * distance.max(1.0));
        let own = [answer.instance, answer.geometry, answer.primitive];
        assert_eq!(own, place);
        assert_eq!(answer.custom, 100 + answer.instance);
        let first = all.len() / 3 * answer.geometry as usize;
        let [a, b, c] = all[first + answer.primitive as usize];
        let [u, v] = answer.weights;
        let met = [0, 1, 2].map(|axis| a[axis] * (1.0 - u - v) + b[axis] * u + c[axis] * v);
        let met = moved(&matrices()[answer.instance as usize], met);
        let there = [0, 1, 2].map(|axis| ray[0][axis] + ray[1][axis] * distance);
        assert!(less(met, there).iter().all(|far| far.abs() < 1e-2));
        let turned = matrices()[answer.instance as usize].map(|[x, y, z, _]| [x, y, z, 0.0]);
        let back = moved(&turned, answer.direction);
        assert!(less(back, ray[1]).iter().all(|far| far.abs() < 1e-3));
    }
    assert!(hits > rays.len() / 4, "only {hits} rays hit anything");
}

#[test]
fn a_ray_finds_the_nearest_triangle_of_all_instances() {
    let mut numbers = Numbers(1);
    let mut gpu = gpu();
    for count in [1, 2, 3, 70, 700] {
        let all = some_triangles(&mut numbers, count);
        scene(&mut gpu, &all, geometry::IS_OPAQUE);
        let rays = some_rays(&mut numbers, 100);
        let shader = asking(0, |_, _| {});
        let answers = ask(&mut gpu, &shader, &rays);
        if count > 3 {
            compare(&answers, &all, &rays, |_| true);
        } else {
            for (answer, &ray) in answers.iter().zip(&rays) {
                let expected = nearest(&all, ray, |_| true);
                assert_eq!(answer.kind != 0, expected.is_some());
            }
        }
    }
}

#[test]
fn a_structure_is_as_large_as_said() {
    let mut numbers = Numbers(2);
    let mut gpu = gpu();
    let all = some_triangles(&mut numbers, 300);
    scene(&mut gpu, &all, 0);
    let sizes = structure_sizes(StructureKind::Bottom, 300);
    let at = |field: u32| BOTTOM + field as usize;
    assert_eq!(u64::from(gpu.word(at(header::SIZE))), sizes.structure);
    assert_eq!(gpu.word(at(header::COUNT)), 300);
    for axis in 0..3 {
        let own = all.iter().flatten().map(|corner| corner[axis]);
        let least = own.clone().fold(f32::INFINITY, f32::min);
        let most = own.fold(f32::NEG_INFINITY, f32::max);
        let bounds = at(header::BOUNDS) + axis * 4;
        assert_eq!([gpu.float(bounds), gpu.float(bounds + 12)], [least, most]);
    }
    let end = SCRATCH + sizes.build_scratch as usize;
    assert!(gpu.memory[end..end + 64].iter().all(|&byte| byte == 0));
}

#[test]
fn the_shader_chooses_among_triangles_that_are_not_opaque() {
    let mut numbers = Numbers(3);
    let mut gpu = gpu();
    let all = some_triangles(&mut numbers, 200);
    scene(&mut gpu, &all, 0);
    let rays = some_rays(&mut numbers, 100);
    let shader = asking(0, |builder, query| {
        let primitive = property(builder, query, false, HitProperty::PrimitiveIndex, 1)[0];
        let odd = code::remainder(builder, primitive, 2);
        let is_odd = builder.is_nonzero(odd);
        code::when(builder, is_odd, |builder| {
            run_query(builder, RayQuery::ConfirmTriangle { query });
        });
    });
    let answers = ask(&mut gpu, &shader, &rays);
    compare(&answers, &all, &rays, |primitive| primitive % 2 == 1);
    let all_opaque = asking(1, |_, _| {});
    let answers = ask(&mut gpu, &all_opaque, &rays);
    compare(&answers, &all, &rays, |_| true);
}

#[test]
fn an_edge_between_two_triangles_lets_no_ray_through() {
    let mut gpu = gpu();
    let corners = [
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
    ];
    let middle = [0.137, -0.291, 0.0];
    let fan: Vec<[Place; 3]> = (0..4)
        .map(|side| [corners[side], corners[(side + 1) % 4], middle])
        .collect();
    set_triangles(&mut gpu, DATA, &fan);
    let record = triangles(DATA, 4, geometry::IS_OPAQUE);
    build(&mut gpu, StructureKind::Bottom, BOTTOM, &[record]);
    build_top(&mut gpu, &[whole(BOTTOM)]);
    let rays: Vec<[Place; 2]> = (0..128)
        .map(|number| {
            let part = (number / 4) as f32 / 32.0;
            let corner = corners[number % 4];
            let at = [0, 1, 2].map(|axis| corner[axis] * part + middle[axis] * (1.0 - part));
            let from = [0.3, 0.2, -5.0];
            [from, less(at, from)]
        })
        .collect();
    let answers = ask(&mut gpu, &asking(0, |_, _| {}), &rays);
    assert!(answers.iter().all(|answer| answer.kind == 1));
}

#[test]
fn a_side_can_be_left_out() {
    let mut gpu = gpu();
    let triangle = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    set_triangles(&mut gpu, DATA, &[triangle]);
    let record = triangles(DATA, 1, geometry::IS_OPAQUE);
    build(&mut gpu, StructureKind::Bottom, BOTTOM, &[record]);
    build_top(&mut gpu, &[whole(BOTTOM)]);
    let front = [[0.2, 0.2, 3.0], [0.0, 0.0, -1.0]];
    let back = [[0.2, 0.2, -3.0], [0.0, 0.0, 1.0]];
    for (flags, expected) in [(0, [1, 1]), (0x10, [1, 0]), (0x20, [0, 1]), (0x100, [0, 0])] {
        let answers = ask(&mut gpu, &asking(flags, |_, _| {}), &[front, back]);
        assert_eq!([answers[0].kind, answers[1].kind], expected);
    }
}

#[test]
fn boxes_are_hit_where_the_shader_says() {
    let mut gpu = gpu();
    for number in 0..5 {
        let near = 2.0 * number as f32;
        let own = [-1.0, -1.0, near, 1.0, 1.0, near + 1.0];
        gpu.set_floats(DATA + number * 32, &own);
    }
    let record = Record {
        data: DATA,
        stride: 32,
        format: geometry::BOXES,
        count: 5,
        flags: 0,
    };
    build(&mut gpu, StructureKind::Bottom, BOTTOM, &[record]);
    build_top(&mut gpu, &[whole(BOTTOM)]);
    let shader = asking(0, |builder, query| {
        let primitive = property(builder, query, false, HitProperty::PrimitiveIndex, 1)[0];
        let two = builder.integer(2);
        let is_wanted = builder.alu(Alu::ULess, &[two, primitive]);
        code::when(builder, is_wanted, |builder| {
            let number = builder.alu_to(Alu::UToF, &[primitive], Width::W32);
            let [twice, half] = [2.0, 10.5].map(|by| builder.float(by, Width::W32));
            let far = builder.fmul(number, twice);
            let distance = builder.fadd(far, half);
            run_query(builder, RayQuery::GenerateIntersection { query, distance });
        });
    });
    let rays = [
        [[0.0, 0.0, -10.0], [0.0, 0.0, 1.0]],
        [[0.0, 3.0, -10.0], [0.0, 0.0, 1.0]],
    ];
    let answers = ask(&mut gpu, &shader, &rays);
    assert_eq!([answers[0].kind, answers[1].kind], [2, 0]);
    assert_eq!((answers[0].primitive, answers[0].distance), (3, 16.5));
}

#[test]
fn an_update_follows_the_vertices() {
    let mut numbers = Numbers(4);
    let mut gpu = gpu();
    let before = some_triangles(&mut numbers, 90);
    scene(&mut gpu, &before, geometry::IS_OPAQUE);
    let after = some_triangles(&mut numbers, 90);
    set_triangles(&mut gpu, DATA, &after);
    describe(
        &mut gpu,
        &[
            triangles(DATA, 30, geometry::IS_OPAQUE),
            triangles(DATA + 30 * 36, 60, geometry::IS_OPAQUE),
        ],
    );
    gpu.give(given::SOURCE, BOTTOM as u32);
    gpu.give(given::DESTINATION, ELSEWHERE as u32);
    gpu.run(&update_steps(StructureKind::Bottom), left::STEPS);
    let size = structure_sizes(StructureKind::Bottom, 90).structure as usize;
    gpu.memory.copy_within(ELSEWHERE..ELSEWHERE + size, BOTTOM);
    place_scene(&mut gpu);
    let rays = some_rays(&mut numbers, 100);
    let answers = ask(&mut gpu, &asking(0, |_, _| {}), &rays);
    compare(&answers, &after, &rays, |_| true);
}

#[test]
fn a_structure_comes_back_from_a_file() {
    let mut numbers = Numbers(5);
    let mut gpu = gpu();
    let all = some_triangles(&mut numbers, 40);
    scene(&mut gpu, &all, geometry::IS_OPAQUE);
    let size = gpu.word(TOP + header::SIZE as usize) as usize;
    let serialised = gpu.word(TOP + header::SERIALISED_SIZE as usize) as usize;
    let handles = gpu.word(TOP + header::HANDLES as usize) as usize;
    assert_eq!(handles, 5);
    assert_eq!(
        serialised,
        SERIALISED_HEADER_BYTES as usize + handles * 8 + size
    );
    let before = gpu.memory[TOP..TOP + size].to_vec();
    let copy = |gpu: &mut Gpu, kind: StructureCopy, from: usize, to: usize| {
        gpu.give(given::SOURCE, from as u32);
        gpu.give(given::DESTINATION, to as u32);
        gpu.give(given::IDENTIFIER, 77);
        gpu.run(&copy_steps(kind), left::STEPS);
    };
    copy(&mut gpu, StructureCopy::Serialise, TOP, ELSEWHERE);
    assert_eq!(gpu.word(ELSEWHERE), 77);
    assert_eq!(gpu.word(ELSEWHERE + 32) as usize, serialised);
    assert_eq!(gpu.word(ELSEWHERE + 56) as usize, BOTTOM);
    gpu.memory[TOP..TOP + size].fill(0);
    copy(&mut gpu, StructureCopy::Deserialise, ELSEWHERE, TOP);
    assert!(gpu.memory[TOP..TOP + size] == before);
    copy(&mut gpu, StructureCopy::Whole, TOP, ELSEWHERE);
    assert!(gpu.memory[ELSEWHERE..ELSEWHERE + size] == before);
}

fn scratch(builder: &mut Builder, space: Space, at: u32) -> Value {
    let address = builder.integer(at);
    let read = Kind::Read {
        space,
        address,
        alignment: 4,
        access: Access::default(),
    };
    builder.one(read, Width::W32)
}

fn set_scratch(builder: &mut Builder, space: Space, at: u32, value: Value) {
    let address = builder.integer(at);
    builder.effect(Kind::Write {
        space,
        address,
        values: Few::new(&[value]),
        alignment: 4,
        access: Access::default(),
    });
}

/// Sends a ray up from (`x`, 0, `z`) with a payload of one word at `payload`.
fn send(builder: &mut Builder, x: Value, z: f64, miss: u32, payload: u32) {
    let [zero, one, far, z] = [0.0, 1.0, 100.0, z].map(|by| builder.float(by, Width::W32));
    let [none, all, miss, payload] = [0, 0xFF, miss, payload].map(|word| builder.integer(word));
    let structure = Resource::At(builder.constant(TOP as u64, Width::W64));
    builder.effect(Kind::TraceRay(Box::new(TraceRay {
        structure,
        flags: none,
        mask: all,
        table_offset: none,
        table_stride: none,
        miss,
        ray: [x, zero, z, zero, zero, zero, one, far],
        payload,
        payload_bytes: 4,
    })));
}

fn with_payload(stage: Stage, scratch_bytes: u32) -> Builder {
    let mut shader = Shader::new(stage);
    shader.payload_bytes = 4;
    shader.scratch_bytes = scratch_bytes;
    Builder::new(shader)
}

/// Sends three rays one after another and adds up what comes back, then has a callable shader
/// double it.
fn first_shader() -> Shader {
    let mut whole = with_payload(Stage::RayGeneration, 16);
    let builder = &mut whole;
    let own = builder.system(SystemValue::LaunchId(0));
    let x = builder.alu_to(Alu::UToF, &[own], Width::W32);
    let zero = builder.integer(0);
    let three = builder.integer(3);
    let sum = Counter::new(builder, zero);
    code::for_each(builder, three, |builder, turn| {
        set_scratch(builder, Space::Scratch, 4, turn);
        send(builder, x, -5.0, 1, 4);
        let back = scratch(builder, Space::Scratch, 4);
        let more = builder.iadd(back, turn);
        sum.add_value(builder, more);
    });
    let all = sum.get(builder);
    set_scratch(builder, Space::Scratch, 8, all);
    let [shader, data] = [0, 8].map(|word| builder.integer(word));
    builder.effect(Kind::CallShader {
        shader,
        data,
        bytes: 4,
    });
    let twice = scratch(builder, Space::Scratch, 8);
    let answers = builder.constant(ANSWERS as u64, Width::W64);
    let place = code::element(builder, answers, own, 4);
    code::store(builder, place, &[twice]);
    whole.finish()
}

/// Adds `amount` and the word of the shader's record to the payload.
fn adding(stage: Stage, amount: u32) -> Shader {
    let mut builder = with_payload(stage, 0);
    let before = scratch(&mut builder, Space::RayPayload, 0);
    let more = builder.iadd_constant(before, amount);
    let halves = [0, 1].map(|half| builder.system(SystemValue::ShaderRecord(half)));
    let record = code::join(&mut builder, halves[0], halves[1]);
    let own = code::load_word(&mut builder, record);
    let sum = builder.iadd(more, own);
    set_scratch(&mut builder, Space::RayPayload, 0, sum);
    builder.finish()
}

/// Sends a ray of its own from behind everything, and adds what that finds, its instance's
/// number in the program and the hit's kind.
fn hit_shader() -> Shader {
    let mut whole = with_payload(Stage::ClosestHit, 8);
    let builder = &mut whole;
    let custom = HitProperty::InstanceCustomIndex;
    let custom = builder.system(SystemValue::Ray(custom, 0));
    let kind = builder.system(SystemValue::Ray(HitProperty::Kind, 0));
    let zero = builder.integer(0);
    let x = builder.system(SystemValue::Ray(HitProperty::WorldRayOrigin, 0));
    set_scratch(builder, Space::Scratch, 0, zero);
    send(builder, x, 50.0, 0, 0);
    let shadow = scratch(builder, Space::Scratch, 0);
    let before = scratch(builder, Space::RayPayload, 0);
    let sum = builder.iadd(before, shadow);
    let sum = builder.iadd(sum, custom);
    let sum = builder.iadd(sum, kind);
    set_scratch(builder, Space::RayPayload, 0, sum);
    whole.finish()
}

/// Leaves out what is closer than a distance of four, and stops at the first that isn't.
fn choosing_shader() -> Shader {
    let mut builder = with_payload(Stage::AnyHit, 0);
    let distance = builder.system(SystemValue::Ray(HitProperty::Distance, 0));
    let four = builder.float(4.0, Width::W32);
    let is_close = builder.alu(Alu::FLess, &[distance, four]);
    builder.begin_if(is_close);
    builder.effect(Kind::EndAnyHit { is_hit: false });
    builder.effect(Kind::Return);
    builder.end();
    builder.effect(Kind::EndAnyHit { is_hit: true });
    builder.finish()
}

/// Reports a hit in front of the box and one inside it, which the chooser leaves out and takes.
fn box_shader() -> Shader {
    let mut builder = with_payload(Stage::Intersection, 4);
    for (distance, kind) in [(3.0, 5), (6.0, 7), (5.0, 9)] {
        let distance = builder.float(distance, Width::W32);
        let kind = builder.integer(kind);
        set_scratch(&mut builder, Space::HitAttribute, 0, kind);
        let taken = builder.one(Kind::ReportHit { distance, kind }, Width::Bool);
        let [no, yes] = [0, 1].map(|word| builder.integer(word));
        let taken = builder.select(taken, yes, no);
        set_scratch(&mut builder, Space::Scratch, 0, taken);
    }
    builder.finish()
}

fn set_record(gpu: &mut Gpu, at: usize, group: ShaderGroup, data: u32) {
    let handle = group.handle();
    gpu.memory[at..at + handle.len()].copy_from_slice(&handle);
    gpu.set(at + handle.len(), data);
}

#[test]
fn a_pipeline_runs_the_shaders_each_ray_asks_for() {
    const STRIDE: usize = 64;
    let mut gpu = gpu();
    let wide = [[-0.5, -5.0, 1.0], [1.5, -5.0, 1.0], [0.5, 9.0, 1.0]];
    set_triangles(&mut gpu, DATA, &[wide]);
    build(
        &mut gpu,
        StructureKind::Bottom,
        BOTTOM,
        &[triangles(DATA, 1, 0)],
    );
    gpu.set_floats(DATA, &[2.0, -1.0, 0.0, 4.5, 1.0, 1.0]);
    let boxes = Record {
        data: DATA,
        stride: 24,
        format: geometry::BOXES,
        count: 1,
        flags: 0,
    };
    let own_boxes = BOTTOM + 0x1000;
    build(&mut gpu, StructureKind::Bottom, own_boxes, &[boxes]);
    build_top(
        &mut gpu,
        &[
            Instance {
                custom: 1000,
                ..whole(BOTTOM)
            },
            Instance {
                custom: 2000,
                table: 1,
                ..whole(own_boxes)
            },
        ],
    );
    let shaders = [
        first_shader(),
        adding(Stage::Miss, 10),
        adding(Stage::Miss, 20),
        hit_shader(),
        choosing_shader(),
        box_shader(),
        adding(Stage::Callable, 1),
    ];
    let compiled = compile_rays(&RayPipeline {
        shaders: &shaders,
        most_recursion: 2,
        stack_bytes: None,
    });
    check(&compiled.shader).unwrap();
    assert_eq!(compiled.frame_bytes.len(), shaders.len());
    let main = |shader: u32| ShaderGroup {
        main: Some(shader),
        ..ShaderGroup::default()
    };
    let table = |number: usize| TABLE_MEMORY + number * STRIDE;
    set_record(&mut gpu, table(0), main(0), 0);
    set_record(&mut gpu, table(1), main(1), 3);
    set_record(&mut gpu, table(2), main(2), 4);
    let of_triangles = ShaderGroup {
        any_hit: Some(4),
        ..main(3)
    };
    set_record(&mut gpu, table(3), of_triangles, 0);
    let of_boxes = ShaderGroup {
        intersection: Some(5),
        ..of_triangles
    };
    set_record(&mut gpu, table(4), of_boxes, 0);
    set_record(&mut gpu, table(5), main(6), 7);
    gpu.memory[BLOCK..BLOCK + launch::BYTES as usize].fill(0);
    for (at, word) in [
        (launch::SIZE, 11),
        (launch::SIZE + 4, 1),
        (launch::SIZE + 8, 1),
        (launch::RAY_GENERATION, table(0) as u32),
        (launch::MISS, table(1) as u32),
        (launch::MISS + 8, STRIDE as u32),
        (launch::HIT, table(3) as u32),
        (launch::HIT + 8, STRIDE as u32),
        (launch::CALLABLE, table(5) as u32),
        (launch::CALLABLE + 8, STRIDE as u32),
    ] {
        gpu.give(at, word);
    }
    gpu.dispatch(&compiled.shader, [2, 1, 1]);
    let missed = 20 + 4;
    let shadow = 10 + 3;
    let triangle = shadow + 1000 + 0xFF;
    let boxed = shadow + 2000 + 7;
    for (x, each) in [
        (0, triangle),
        (1, triangle),
        (2, boxed),
        (4, boxed),
        (5, missed),
        (10, missed),
    ] {
        let turns = 2 * (1 + 2);
        let expected = 3 * each + turns + 1 + 7;
        assert_eq!(gpu.word(ANSWERS + x * 4), expected, "ray {x}");
    }
    assert_eq!(gpu.word(ANSWERS + 11 * 4), 0);
}

#[test]
fn an_empty_scene_has_nothing_to_hit() {
    let mut gpu = gpu();
    build_top(&mut gpu, &[]);
    let rays = [[[0.0, 0.0, -10.0], [0.0, 0.0, 1.0]]];
    let shader = asking(0, |_, _| {});
    assert_eq!(ask(&mut gpu, &shader, &rays)[0].kind, 0);
    let idle = once(|_| {});
    check(&idle).unwrap();
}
