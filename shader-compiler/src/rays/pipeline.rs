//! Ray tracing pipelines as one compute shader. Every shader that a ray may run is a part of it,
//! split where it sends rays itself; each part says which one runs next, and a loop goes on until
//! none does. What a shader needs again after the ray it sent waits in its frame, on a stack in
//! the invocation's own memory.

use super::memory::{self, instance, leaf};
use super::queries::{lower_ray_queries, structure_address};
use super::segments::{self, Ends, Graph, bring_in};
use super::walk::{self, KnownHit, REPORTED, Ray, TRIANGLE, Walk, flags, hit};
use crate::builder::Builder;
use crate::ir::{
    Access, Alu, Few, HitProperty, Kind, Label, Local, Region, Shader, Space, Stage, SystemValue,
    TraceRay, Value, Width,
};
use crate::passes::rewrite::{Rewriter, rewrite_into};
use crate::steps::code::{self, Counter};
use crate::steps::{self, into_compute};
use alloc::vec::Vec;

/// Where in the block of a launch the driver puts what it knows. It is bound as
/// [`super::RAY_TABLE`].
pub mod launch {
    /// How many rays start along three axes.
    pub const SIZE: u32 = 0;
    /// The address of the record of the shader that starts them, 64 bits as all addresses.
    pub const RAY_GENERATION: u32 = 16;
    /// The addresses of the tables of records, each with the bytes from one to the next after it.
    pub const MISS: u32 = 24;
    pub const HIT: u32 = 40;
    pub const CALLABLE: u32 = 56;
    pub const BYTES: u32 = 72;
}

/// How many rays along each axis a workgroup starts.
pub const LAUNCH_GROUP: [u32; 3] = [8, 4, 1];

/// The bytes of a record that say which shaders it is for; the program's own data follows.
pub const HANDLE_BYTES: u32 = 32;

/// The shaders a record of a shader table runs, by their numbers in the pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ShaderGroup {
    /// The ray generation, miss, callable or closest hit shader.
    pub main: Option<u32>,
    pub any_hit: Option<u32>,
    pub intersection: Option<u32>,
}

impl ShaderGroup {
    /// What a program copies to the start of a record.
    pub fn handle(&self) -> [u8; HANDLE_BYTES as usize] {
        let mut bytes = [0; HANDLE_BYTES as usize];
        for (place, shader) in [self.main, self.any_hit, self.intersection]
            .into_iter()
            .enumerate()
        {
            let word = shader.map_or(0, |shader| shader + 1);
            bytes[place * 4..place * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }
}

/// The shaders of a pipeline, in the order that their numbers count.
#[derive(Debug, Clone, Copy)]
pub struct RayPipeline<'a> {
    pub shaders: &'a [Shader],
    /// How deep hit and miss shaders send rays: one when only the first shader does.
    pub most_recursion: u32,
    /// The bytes of stack the program asked for, or none to have room for what it may do.
    pub stack_bytes: Option<u32>,
}

/// A pipeline as one compute shader.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledRays {
    pub shader: Shader,
    /// The bytes of stack each shader takes.
    pub frame_bytes: Vec<u32>,
}

/// What a frame starts with, in bytes; the shader's own memory follows.
mod frame {
    /// The segment that goes on afterwards, and its frame.
    pub const NEXT: u32 = 0;
    pub const CALLER: u32 = 4;
    /// Where on the stack what the ray or call carries is.
    pub const PAYLOAD: u32 = 8;
    /// The address of the program's data in the shader's record.
    pub const RECORD: u32 = 16;
    pub const FLAGS: u32 = 24;
    pub const HIT_KIND: u32 = 28;
    pub const RAY: u32 = 32;
    pub const LEAF: u32 = 64;
    pub const INSTANCE: u32 = 72;
    pub const ATTRIBUTES: u32 = 80;
    pub const ATTRIBUTE_BYTES: u32 = 32;
    pub const BYTES: u32 = ATTRIBUTES + ATTRIBUTE_BYTES;
}

const FRAME_ALIGNMENT: u32 = 16;
/// The bottom of the stack holds what an intersection shader says of a candidate.
const CANDIDATE_ATTRIBUTES: u32 = 0;
const STACK_START: u32 = frame::ATTRIBUTE_BYTES;
/// The segment of no shader: the launch is over.
const OVER: u32 = u32::MAX;
const FRONT_TRIANGLE: u32 = 0xFE;
const BACK_TRIANGLE: u32 = 0xFF;

fn load(builder: &mut Builder, address: Value, width: Width, count: usize) -> Vec<Value> {
    let mut values = Vec::with_capacity(count);
    while values.len() < count {
        let now = (count - values.len()).min(4);
        let further = crate::ir::number(values.len()) * width.bytes();
        let address = builder.iadd_constant(address, further);
        let read = Kind::Read {
            space: Space::Scratch,
            address,
            alignment: 4,
            access: Access::default(),
        };
        values.extend(builder.several(read, width, now));
    }
    values
}

fn store(builder: &mut Builder, address: Value, values: &[Value]) {
    let mut further = 0;
    for values in values.chunks(4) {
        let place = builder.iadd_constant(address, further);
        for &value in values {
            further += builder.width(value).bytes();
        }
        builder.effect(Kind::Write {
            space: Space::Scratch,
            address: place,
            values: Few::new(values),
            alignment: 4,
            access: Access::default(),
        });
    }
}

/// What all segments share.
#[derive(Debug, Clone, Copy)]
struct Machine {
    /// The segment that runs next, and the frame it has.
    next: Counter,
    frame: Counter,
    walk: Walk,
    /// Of the ray on its way: what its instances and geometries add to a record's number, and
    /// the number of its miss shader.
    table_offset: Counter,
    table_stride: Counter,
    miss: Counter,
    /// The segment that follows a ray through the structure.
    walking: u32,
}

impl Machine {
    fn in_frame(self, builder: &mut Builder, at: u32) -> Value {
        let frame = self.frame.get(builder);
        builder.iadd_constant(frame, at)
    }

    fn load(self, builder: &mut Builder, at: u32) -> Value {
        let place = self.in_frame(builder, at);
        load(builder, place, Width::W32, 1)[0]
    }

    fn load_wide(self, builder: &mut Builder, at: u32) -> Value {
        let place = self.in_frame(builder, at);
        let halves = load(builder, place, Width::W32, 2);
        code::join(builder, halves[0], halves[1])
    }

    fn store(self, builder: &mut Builder, at: u32, values: &[Value]) {
        let place = self.in_frame(builder, at);
        store(builder, place, values);
    }

    /// Runs `segment` next.
    fn run(self, builder: &mut Builder, segment: u32) {
        let segment = builder.integer(segment);
        self.next.set(builder, segment);
    }

    /// Goes back to whoever has the frame below.
    fn go_back(self, builder: &mut Builder) {
        let next = self.load(builder, frame::NEXT);
        let caller = self.load(builder, frame::CALLER);
        self.next.set(builder, next);
        self.frame.set(builder, caller);
    }

    /// Runs the shader whose handle's first word is `handle` next, or none where it is zero.
    fn run_shader(self, builder: &mut Builder, handle: Value) {
        let is_shader = builder.is_nonzero(handle);
        builder.begin_if(is_shader);
        let segment = builder.iadd_constant(handle, 1u32.wrapping_neg());
        self.next.set(builder, segment);
        builder.begin_else();
        self.go_back(builder);
        builder.end();
    }

    /// What a hit or miss shader knows, from its frame.
    fn known(self, builder: &mut Builder) -> KnownHit {
        let place = self.in_frame(builder, frame::RAY);
        let ray = load(builder, place, Width::W32, 8);
        KnownHit {
            leaf: self.load_wide(builder, frame::LEAF),
            instance: self.load_wide(builder, frame::INSTANCE),
            ray: [0, 1, 2, 3, 4, 5, 6, 7].map(|place: usize| ray[place]),
            flags: self.load(builder, frame::FLAGS),
        }
    }
}

/// The record `number` of a table, by the byte of the block where the table's address is.
fn record_in(builder: &mut Builder, table: u32, number: Value) -> Value {
    let start = steps::address(builder, table);
    let stride = steps::word(builder, table + 8);
    let [number, stride] = [number, stride].map(|word| code::wide(builder, word));
    let far = builder.alu(Alu::IMul, &[number, stride]);
    builder.iadd(start, far)
}

/// The three words of a record that say what it runs; zeros where there is no table.
fn handle_at(builder: &mut Builder, table: u32, record: Value) -> [Value; 3] {
    let start = steps::address(builder, table);
    let is_there = memory::is_address(builder, start);
    let zero = builder.integer(0);
    let words = [(); 3].map(|()| Counter::new(builder, zero));
    code::when(builder, is_there, |builder| {
        let handle = code::load(builder, record, 3);
        for (word, own) in words.into_iter().zip(handle) {
            word.set(builder, own);
        }
    });
    words.map(|word| word.get(builder))
}

fn data_of(builder: &mut Builder, record: Value) -> Value {
    code::after_known(builder, record, HANDLE_BYTES)
}

fn launch_size(builder: &mut Builder, axis: u8) -> Value {
    steps::word(builder, launch::SIZE + u32::from(axis) * 4)
}

fn launch_place(builder: &mut Builder, axis: u8) -> Value {
    let group = builder.system(SystemValue::WorkgroupId(axis));
    let before = builder.imul_constant(group, LAUNCH_GROUP[usize::from(axis)]);
    let own = builder.system(SystemValue::LocalInvocationId(axis));
    builder.iadd(before, own)
}

/// Where a shader is while its code is written.
#[derive(Clone, Copy)]
enum Role {
    /// It has a frame of its own.
    Framed,
    /// It looks at the candidate of the walk: an intersection shader, or an any hit shader for a
    /// triangle or for the hit an intersection shader reported.
    AnyHit {
        candidate: Candidate,
        verdict: Counter,
    },
    Intersection {
        candidate: Candidate,
    },
}

/// A candidate and the shaders it runs.
#[derive(Clone, Copy)]
struct Candidate {
    /// The address of its record's data, and what the record says for any hit shaders.
    data: Value,
    any_hit: Value,
    /// The hit's kind and its distance.
    kind: Value,
    distance: Value,
}

/// What an any hit shader says of a candidate.
mod verdict {
    pub const TAKEN: u32 = 0;
    pub const LEFT: u32 = 1;
    pub const TAKEN_AND_LAST: u32 = 2;
}

/// Writes what a shader's operations mean in the whole.
struct Stager<'a> {
    program: &'a Program<'a>,
    machine: Machine,
    role: Role,
    /// Where the shader's own memory starts after the frame's, and its constants in all.
    scratch: u32,
    constants: u32,
    /// Where a return goes, or none where it stays one.
    end: Option<Label>,
}

/// The shaders of the pipeline, ready to be brought in.
struct Program<'a> {
    shaders: &'a [Shader],
    /// Where the constants of each are in all.
    constants: Vec<u32>,
    /// The most memory of their own that the shaders inside a walk take.
    most_intersection_scratch: u32,
}

impl Program<'_> {
    /// The numbers of the shaders of `stage`.
    fn of_stage(&self, stage: Stage) -> impl Iterator<Item = usize> {
        self.shaders
            .iter()
            .enumerate()
            .filter(move |(_, shader)| shader.stage == stage)
            .map(|(number, _)| number)
    }

    /// Writes shader `number` where the builder is, as `role` has it.
    fn bring(&self, builder: &mut Builder, number: usize, machine: Machine, role: Role) {
        let end = builder.begin_block();
        let body = bring_in(builder, &self.shaders[number]);
        let scratch = match role {
            Role::AnyHit { .. } => self.most_intersection_scratch,
            _ => 0,
        };
        let mut stager = Stager {
            program: self,
            machine,
            role,
            scratch,
            constants: self.constants[number],
            end: Some(end),
        };
        rewrite_into(builder, body, &mut stager);
        builder.end();
    }

    /// Has the any hit shader of `candidate` say what becomes of it.
    fn judge(&self, builder: &mut Builder, machine: Machine, candidate: Candidate) -> Value {
        let taken = builder.integer(verdict::TAKEN);
        let verdict = Counter::new(builder, taken);
        for number in self.of_stage(Stage::AnyHit) {
            let own = crate::ir::number(number) + 1;
            let is_own = code::is_equal(builder, candidate.any_hit, own);
            code::when(builder, is_own, |builder| {
                let role = Role::AnyHit { candidate, verdict };
                self.bring(builder, number, machine, role);
            });
        }
        verdict.get(builder)
    }
}

impl Stager<'_> {
    /// An access to memory that only the shader has, or that it shares with who sent the ray.
    fn place(&self, builder: &mut Builder, space: Space, address: Value) -> (Space, Value) {
        let start = match space {
            Space::Scratch => self.machine.in_frame(builder, frame::BYTES + self.scratch),
            Space::RayPayload => self.machine.load(builder, frame::PAYLOAD),
            Space::HitAttribute => match self.role {
                Role::Framed => self.machine.in_frame(builder, frame::ATTRIBUTES),
                _ => builder.integer(CANDIDATE_ATTRIBUTES),
            },
            Space::Constants => {
                return (space, builder.iadd_constant(address, self.constants));
            }
            _ => return (space, address),
        };
        (Space::Scratch, builder.iadd(start, address))
    }

    fn data(&self, builder: &mut Builder) -> Value {
        match self.role {
            Role::Framed => self.machine.load_wide(builder, frame::RECORD),
            Role::AnyHit { candidate, .. } | Role::Intersection { candidate } => candidate.data,
        }
    }

    fn property(&self, builder: &mut Builder, property: HitProperty, component: u8) -> Value {
        let known = match self.role {
            Role::Framed => self.machine.known(builder),
            _ => self.machine.walk.known(builder, false),
        };
        if let Some(value) = known.property(builder, property, component) {
            return value;
        }
        let kind = match self.role {
            Role::Framed => self.machine.load(builder, frame::HIT_KIND),
            Role::AnyHit { candidate, .. } | Role::Intersection { candidate } => candidate.kind,
        };
        match (property, self.role) {
            (HitProperty::Distance, Role::AnyHit { candidate, .. }) => candidate.distance,
            (HitProperty::Distance, _) => known.ray[7],
            (HitProperty::Kind, _) => kind,
            (HitProperty::FrontFace, _) => {
                let is_front = code::is_equal(builder, kind, FRONT_TRIANGLE);
                let [no, yes] = [0, 1].map(|word| builder.integer(word));
                builder.select(is_front, yes, no)
            }
            (HitProperty::Barycentrics, _) => {
                let place = builder.integer(u32::from(component) * 4);
                let (_, place) = self.place(builder, Space::HitAttribute, place);
                load(builder, place, Width::W32, 1)[0]
            }
            _ => builder.integer(0),
        }
    }

    /// Looks at the hit an intersection shader reports; whether it is taken.
    fn report(&self, builder: &mut Builder, distance: Value, kind: Value) -> Value {
        let Role::Intersection { candidate } = self.role else {
            return builder.truth(false);
        };
        let walk = self.machine.walk;
        let zero = builder.integer(0);
        let is_taken = Counter::new(builder, zero);
        let is_closer = walk.is_closer(builder, distance);
        code::when(builder, is_closer, |builder| {
            let candidate = Candidate {
                kind,
                distance,
                ..candidate
            };
            let taken = builder.integer(verdict::TAKEN);
            let verdict = Counter::new(builder, taken);
            let is_opaque = walk.hit(builder, false, hit::IS_OPAQUE);
            let is_open = code::is_equal(builder, is_opaque, 0);
            code::when(builder, is_open, |builder| {
                let own = self.program.judge(builder, self.machine, candidate);
                verdict.set(builder, own);
            });
            let verdict = verdict.get(builder);
            let is_left = code::is_equal(builder, verdict, verdict::LEFT);
            let is_hit = builder.not(is_left);
            code::when(builder, is_hit, |builder| {
                let one = builder.integer(1);
                is_taken.set(builder, one);
                walk.commit(builder, REPORTED, distance);
                self.machine.store(builder, frame::HIT_KIND, &[kind]);
                keep_attributes(builder, self.machine);
                let is_last = end_after(builder, walk, verdict);
                if let Some(end) = self.end {
                    code::when(builder, is_last, |builder| {
                        builder.branch(end, Vec::new());
                    });
                }
            });
        });
        let is_taken = is_taken.get(builder);
        builder.is_nonzero(is_taken)
    }
}

/// Copies what was said of the candidate into the frame of the shader that will run for the hit.
fn keep_attributes(builder: &mut Builder, machine: Machine) {
    let from = builder.integer(CANDIDATE_ATTRIBUTES);
    let words = load(
        builder,
        from,
        Width::W32,
        frame::ATTRIBUTE_BYTES as usize / 4,
    );
    machine.store(builder, frame::ATTRIBUTES, &words);
}

/// Ends the walk where the any hit shader said so; whether it is over.
fn end_after(builder: &mut Builder, walk: Walk, verdict: Value) -> Value {
    let is_last = code::is_equal(builder, verdict, verdict::TAKEN_AND_LAST);
    code::when(builder, is_last, |builder| walk.terminate(builder));
    walk.is_over(builder)
}

impl Rewriter for Stager<'_> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        Some(match kind {
            Kind::Read {
                space,
                address,
                alignment,
                access,
            } => {
                let (space, address) = self.place(builder, space, address);
                Kind::Read {
                    space,
                    address,
                    alignment,
                    access,
                }
            }
            Kind::Write {
                space,
                address,
                values,
                alignment,
                access,
            } => {
                let (space, address) = self.place(builder, space, address);
                Kind::Write {
                    space,
                    address,
                    values,
                    alignment,
                    access,
                }
            }
            Kind::Atomic {
                space,
                operation,
                address,
                value,
                compare,
            } => {
                let (space, address) = self.place(builder, space, address);
                Kind::Atomic {
                    space,
                    operation,
                    address,
                    value,
                    compare,
                }
            }
            Kind::EndAnyHit { is_hit } => {
                if let Role::AnyHit { verdict, .. } = self.role {
                    let own = match is_hit {
                        true => verdict::TAKEN_AND_LAST,
                        false => verdict::LEFT,
                    };
                    let own = builder.integer(own);
                    verdict.set(builder, own);
                }
                return None;
            }
            Kind::Return => match self.end {
                Some(label) => Kind::Branch {
                    label,
                    values: Vec::new(),
                },
                None => Kind::Return,
            },
            kind => kind,
        })
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        _widths: &[Width],
    ) -> Option<Vec<Value>> {
        let value = match *kind {
            Kind::System(SystemValue::LaunchId(axis)) => launch_place(builder, axis),
            Kind::System(SystemValue::LaunchSize(axis)) => launch_size(builder, axis),
            Kind::System(SystemValue::Ray(property, component)) => {
                self.property(builder, property, component)
            }
            Kind::System(SystemValue::ShaderRecord(half)) => {
                let data = self.data(builder);
                code::halves(builder, data)[usize::from(half)]
            }
            Kind::ReportHit { distance, kind } => self.report(builder, distance, kind),
            _ => return None,
        };
        Some(alloc::vec![value])
    }
}

/// A shader with a frame, brought in.
struct Framed {
    graph: Graph,
    /// Where in the frame each array that waits there starts.
    kept: Vec<(Local, u32)>,
    frame_bytes: u32,
    /// The number of its second segment; its first has the shader's.
    later: u32,
}

impl Framed {
    fn segment(&self, own: u32, segment: usize) -> u32 {
        match segment {
            0 => own,
            _ => self.later + crate::ir::number(segment) - 1,
        }
    }
}

struct FrameEnds<'a> {
    machine: Machine,
    framed: &'a Framed,
    number: u32,
}

impl FrameEnds<'_> {
    /// Puts what `segment` needs into the frame, or takes it out again.
    fn keep(&self, builder: &mut Builder, segment: usize, is_out: bool) {
        for local in self.framed.graph.needed(segment) {
            let kept = self.framed.kept.iter().find(|(kept, _)| *kept == local);
            let Some(&(_, at)) = kept else {
                continue;
            };
            let array = builder.shader().locals[local.0 as usize].clone();
            let start = self.machine.in_frame(builder, at);
            for element in 0..array.length {
                let index = builder.integer(element);
                let place = builder.iadd_constant(start, element * kept_bytes(array.width));
                if is_out {
                    let word = load(builder, place, kept_width(array.width), 1)[0];
                    let value = match array.width {
                        Width::Bool => builder.is_nonzero(word),
                        width if width == kept_width(width) => word,
                        width => builder.alu_to(Alu::UToU, &[word], width),
                    };
                    builder.write_local(local, index, value);
                } else {
                    let value = builder.read_local(local, index);
                    let word = match array.width {
                        Width::Bool => {
                            let [no, yes] = [0, 1].map(|word| builder.integer(word));
                            builder.select(value, yes, no)
                        }
                        width if width == kept_width(width) => value,
                        width => builder.alu_to(Alu::UToU, &[value], kept_width(width)),
                    };
                    store(builder, place, &[word]);
                }
            }
        }
    }

    /// Starts a frame above this one that comes back to `next`; what it carries is at `payload`
    /// of the shader's own memory.
    fn open(&self, builder: &mut Builder, next: usize, payload: Value) {
        let own = self.machine.frame.get(builder);
        let above = builder.iadd_constant(own, self.framed.frame_bytes);
        let next = builder.integer(self.framed.segment(self.number, next));
        let first = builder.iadd_constant(own, frame::BYTES);
        let payload = builder.iadd(first, payload);
        self.machine.frame.set(builder, above);
        self.machine
            .store(builder, frame::NEXT, &[next, own, payload]);
    }

    fn trace(&self, builder: &mut Builder, trace: &TraceRay, next: usize) {
        self.open(builder, next, trace.payload);
        let ray = Ray {
            structure: structure_address(builder, &trace.structure),
            flags: trace.flags,
            mask: trace.mask,
            numbers: trace.ray,
        };
        self.machine.walk.start(builder, &ray);
        for (counter, value, bits) in [
            (self.machine.table_offset, trace.table_offset, 0xF),
            (self.machine.table_stride, trace.table_stride, 0xF),
            (self.machine.miss, trace.miss, 0xFFFF),
        ] {
            let bits = builder.integer(bits);
            let value = builder.alu(Alu::And, &[value, bits]);
            counter.set(builder, value);
        }
        self.machine.run(builder, self.machine.walking);
    }
}

const fn kept_width(width: Width) -> Width {
    match width {
        Width::W64 => Width::W64,
        _ => Width::W32,
    }
}

const fn kept_bytes(width: Width) -> u32 {
    kept_width(width).bytes()
}

impl Ends for FrameEnds<'_> {
    fn suspend(&mut self, builder: &mut Builder, call: &Kind, next: usize) {
        self.keep(builder, next, false);
        match call {
            Kind::TraceRay(trace) => self.trace(builder, trace, next),
            &Kind::CallShader { shader, data, .. } => {
                self.open(builder, next, data);
                let record = record_in(builder, launch::CALLABLE, shader);
                let own_data = data_of(builder, record);
                self.machine.store(builder, frame::RECORD, &[own_data]);
                let handle = handle_at(builder, launch::CALLABLE, record);
                self.machine.run_shader(builder, handle[0]);
            }
            _ => {}
        }
    }

    fn go_on(&mut self, builder: &mut Builder, next: usize) {
        self.keep(builder, next, false);
        let segment = self.framed.segment(self.number, next);
        self.machine.run(builder, segment);
    }

    fn finish(&mut self, builder: &mut Builder) {
        self.machine.go_back(builder);
    }
}

/// The record of the hit group of the candidate or of the closest hit.
fn hit_record(builder: &mut Builder, machine: Machine, is_committed: bool) -> Value {
    let known = machine.walk.known(builder, is_committed);
    let number_at = |builder: &mut Builder, address: Value, at: u32| {
        let place = code::after_known(builder, address, at);
        let word = code::load_word(builder, place);
        let number = builder.integer(leaf::NUMBER);
        builder.alu(Alu::And, &[word, number])
    };
    let of_instance = number_at(builder, known.instance, instance::TABLE);
    let geometry = number_at(builder, known.leaf, leaf::GEOMETRY);
    let [offset, stride] =
        [machine.table_offset, machine.table_stride].map(|counter| counter.get(builder));
    let of_geometry = code::multiply(builder, geometry, stride);
    let number = builder.iadd(of_instance, offset);
    let number = builder.iadd(number, of_geometry);
    record_in(builder, launch::HIT, number)
}

fn triangle_kind(builder: &mut Builder, walk: Walk, is_committed: bool) -> Value {
    let is_front = walk.hit(builder, is_committed, hit::IS_FRONT);
    let is_front = builder.is_nonzero(is_front);
    let [front, back] = [FRONT_TRIANGLE, BACK_TRIANGLE].map(|kind| builder.integer(kind));
    builder.select(is_front, front, back)
}

fn barycentrics(builder: &mut Builder, walk: Walk, is_committed: bool) -> [Value; 2] {
    [0, 1].map(|axis| walk.hit(builder, is_committed, hit::BARYCENTRICS + axis))
}

/// The segment that follows a ray: it has the shaders of its candidates look at them, and then
/// runs the shader for the closest hit or for none.
fn follow_ray(builder: &mut Builder, program: &Program<'_>, machine: Machine) {
    let walk = machine.walk;
    code::repeat(builder, |builder| {
        let has_more = walk.proceed(builder);
        code::when(builder, has_more, |builder| {
            let record = hit_record(builder, machine, false);
            let [_, any_hit, intersection] = handle_at(builder, launch::HIT, record);
            let data = data_of(builder, record);
            let is_box = walk.hit(builder, false, hit::KIND);
            let is_box = builder.is_nonzero(is_box);
            let kind = triangle_kind(builder, walk, false);
            let distance = walk.hit(builder, false, hit::DISTANCE);
            let candidate = Candidate {
                data,
                any_hit,
                kind,
                distance,
            };
            builder.begin_if(is_box);
            for number in program.of_stage(Stage::Intersection) {
                let own = crate::ir::number(number) + 1;
                let is_own = code::is_equal(builder, intersection, own);
                code::when(builder, is_own, |builder| {
                    program.bring(builder, number, machine, Role::Intersection { candidate });
                });
            }
            builder.begin_else();
            let place = builder.integer(CANDIDATE_ATTRIBUTES);
            let weights = barycentrics(builder, walk, false);
            store(builder, place, &weights);
            let verdict = program.judge(builder, machine, candidate);
            let is_left = code::is_equal(builder, verdict, verdict::LEFT);
            let is_hit = builder.not(is_left);
            code::when(builder, is_hit, |builder| {
                walk.commit_triangle(builder);
                end_after(builder, walk, verdict);
            });
            builder.end();
        });
        has_more
    });
    let kind = walk.hit(builder, true, hit::KIND);
    let is_hit = builder.is_nonzero(kind);
    let ray = walk.ray(builder);
    machine.store(builder, frame::RAY, &ray);
    let own_flags = walk.flags(builder);
    machine.store(builder, frame::FLAGS, &[own_flags]);
    builder.begin_if(is_hit);
    finish_hit(builder, machine, kind);
    builder.begin_else();
    let miss = machine.miss.get(builder);
    let record = record_in(builder, launch::MISS, miss);
    let data = data_of(builder, record);
    machine.store(builder, frame::RECORD, &[data]);
    let handle = handle_at(builder, launch::MISS, record);
    machine.run_shader(builder, handle[0]);
    builder.end();
}

fn finish_hit(builder: &mut Builder, machine: Machine, kind: Value) {
    let walk = machine.walk;
    let is_triangle = code::is_equal(builder, kind, TRIANGLE);
    code::when(builder, is_triangle, |builder| {
        let kind = triangle_kind(builder, walk, true);
        machine.store(builder, frame::HIT_KIND, &[kind]);
        let weights = barycentrics(builder, walk, true);
        machine.store(builder, frame::ATTRIBUTES, &weights);
    });
    let known = walk.known(builder, true);
    machine.store(builder, frame::LEAF, &[known.leaf, known.instance]);
    let record = hit_record(builder, machine, true);
    let data = data_of(builder, record);
    machine.store(builder, frame::RECORD, &[data]);
    let [closest, ..] = handle_at(builder, launch::HIT, record);
    let is_unwanted = builder.integer(flags::NO_CLOSEST_SHADER);
    let is_unwanted = builder.alu(Alu::And, &[known.flags, is_unwanted]);
    let is_unwanted = builder.is_nonzero(is_unwanted);
    let none = builder.integer(0);
    let closest = builder.select(is_unwanted, none, closest);
    machine.run_shader(builder, closest);
}

const fn has_frame(stage: Stage) -> bool {
    matches!(
        stage,
        Stage::RayGeneration | Stage::ClosestHit | Stage::Miss | Stage::Callable
    )
}

/// Brings in the shaders that have frames and says which of their arrays wait there.
fn frame_shaders(
    builder: &mut Builder,
    program: &Program<'_>,
    machine: Machine,
    shared: usize,
) -> Vec<Option<Framed>> {
    let mut later = crate::ir::number(program.shaders.len());
    let mut all = Vec::with_capacity(program.shaders.len());
    for (number, shader) in program.shaders.iter().enumerate() {
        if !has_frame(shader.stage) {
            all.push(None);
            continue;
        }
        let body = bring_in(builder, shader);
        let mut stager = Stager {
            program,
            machine,
            role: Role::Framed,
            scratch: 0,
            constants: program.constants[number],
            end: None,
        };
        builder.enter();
        rewrite_into(builder, body, &mut stager);
        let body: Region = builder.leave();
        let graph = Graph::of(builder, body, shared);
        let mut end = frame::BYTES + shader.scratch_bytes.next_multiple_of(8);
        let mut kept = Vec::new();
        for (place, local) in builder.shader().locals.iter().enumerate().skip(shared) {
            if graph.is_kept(place) {
                end = end.next_multiple_of(kept_bytes(local.width));
                kept.push((Local(crate::ir::number(place)), end));
                end += kept_bytes(local.width) * local.length;
            }
        }
        let segments = crate::ir::number(graph.segments());
        all.push(Some(Framed {
            graph,
            kept,
            frame_bytes: end.next_multiple_of(FRAME_ALIGNMENT),
            later,
        }));
        later += segments - 1;
    }
    all
}

/// How much stack the shaders take when they go as deep as they may.
fn stack_bytes(pipeline: &RayPipeline, program: &Program<'_>, frame_bytes: &[u32]) -> u32 {
    const MOST_CALLS: u32 = 2;
    let most = |stages: &[Stage]| {
        let own = pipeline.shaders.iter().zip(frame_bytes);
        own.filter(|(shader, _)| stages.contains(&shader.stage))
            .map(|(_, &bytes)| bytes)
            .max()
            .unwrap_or(0)
    };
    let any_hit = scratch_of(pipeline.shaders, Stage::AnyHit);
    let walk = frame::BYTES + program.most_intersection_scratch + any_hit;
    let needed = most(&[Stage::RayGeneration])
        + pipeline.most_recursion * most(&[Stage::ClosestHit, Stage::Miss])
        + MOST_CALLS * most(&[Stage::Callable]);
    let asked = pipeline.stack_bytes.unwrap_or(needed);
    (STACK_START + asked + walk).next_multiple_of(FRAME_ALIGNMENT)
}

fn scratch_of(shaders: &[Shader], stage: Stage) -> u32 {
    let own = shaders.iter().filter(|shader| shader.stage == stage);
    let most = own.map(|shader| shader.scratch_bytes).max();
    most.unwrap_or(0).next_multiple_of(FRAME_ALIGNMENT)
}

/// Makes one compute shader of `pipeline`, whose workgroups start [`LAUNCH_GROUP`] rays each.
/// The resources of the shaders have their places: [`crate::passes::layout`] went before.
pub fn compile_rays(pipeline: &RayPipeline) -> CompiledRays {
    let mut shaders = pipeline.shaders.to_vec();
    let mut whole = Shader::new(Stage::Compute);
    let mut constants = Vec::with_capacity(shaders.len());
    for shader in &mut shaders {
        lower_ray_queries(shader);
        let first = whole
            .constant_data
            .len()
            .next_multiple_of(FRAME_ALIGNMENT as usize);
        whole.constant_data.resize(first, 0);
        whole.constant_data.extend(&shader.constant_data);
        constants.push(crate::ir::number(first));
    }
    if let Some(first) = shaders.first() {
        whole.floats = first.floats;
    }
    let program = Program {
        most_intersection_scratch: scratch_of(&shaders, Stage::Intersection),
        shaders: &shaders,
        constants,
    };
    let mut main = Builder::new(whole);
    let builder = &mut main;
    let zero = builder.integer(0);
    let mut segments = crate::ir::number(shaders.len());
    let mut machine = Machine {
        next: Counter::new(builder, zero),
        frame: Counter::new(builder, zero),
        walk: Walk::of(walk::locals(builder, 1), zero),
        table_offset: Counter::new(builder, zero),
        table_stride: Counter::new(builder, zero),
        miss: Counter::new(builder, zero),
        walking: OVER - 1,
    };
    let shared = builder.shader().locals.len();
    let framed = frame_shaders(builder, &program, machine, shared);
    for own in framed.iter().flatten() {
        segments = segments.max(own.later + crate::ir::number(own.graph.segments()) - 1);
    }
    machine.walking = segments;
    let mut is_inside = builder.truth(true);
    for axis in 0..3 {
        let place = launch_place(builder, axis);
        let size = launch_size(builder, axis);
        let is_there = code::less(builder, place, size);
        is_inside = code::both(builder, is_inside, is_there);
    }
    code::when(builder, is_inside, |builder| {
        start_launch(builder, machine);
        code::repeat(builder, |builder| {
            write_segments(builder, &program, machine, &framed);
            let next = machine.next.get(builder);
            let over = builder.integer(OVER);
            builder.alu(Alu::INotEqual, &[next, over])
        });
    });
    let frame_bytes: Vec<u32> = framed
        .iter()
        .zip(&shaders)
        .map(|(framed, shader)| match framed {
            Some(framed) => framed.frame_bytes,
            None => shader.scratch_bytes,
        })
        .collect();
    let stack = stack_bytes(pipeline, &program, &frame_bytes);
    let mut shader = into_compute(main.finish(), LAUNCH_GROUP);
    shader.scratch_bytes = stack;
    crate::passes::optimise(&mut shader);
    CompiledRays {
        shader,
        frame_bytes,
    }
}

/// Gives the first shader its frame.
fn start_launch(builder: &mut Builder, machine: Machine) {
    let start = builder.integer(STACK_START);
    machine.frame.set(builder, start);
    let over = builder.integer(OVER);
    machine.store(builder, frame::NEXT, &[over, start]);
    let record = steps::address(builder, launch::RAY_GENERATION);
    let data = data_of(builder, record);
    machine.store(builder, frame::RECORD, &[data]);
    let handle = handle_at(builder, launch::RAY_GENERATION, record);
    machine.run_shader(builder, handle[0]);
}

/// Runs the segments one after another, each only where it is the next, in the order in which
/// they mostly follow each other.
fn write_segments(
    builder: &mut Builder,
    program: &Program<'_>,
    machine: Machine,
    framed: &[Option<Framed>],
) {
    let is_next = |builder: &mut Builder, segment: u32| {
        let next = machine.next.get(builder);
        code::is_equal(builder, next, segment)
    };
    let write = |builder: &mut Builder, stages: &[Stage], is_later: bool| {
        for (number, own) in framed.iter().enumerate() {
            let Some(own) = own else {
                continue;
            };
            if !stages.contains(&program.shaders[number].stage) {
                continue;
            }
            let numbers = match is_later {
                true => 1..own.graph.segments(),
                false => 0..1,
            };
            for segment in numbers {
                let mut ends = FrameEnds {
                    machine,
                    framed: own,
                    number: crate::ir::number(number),
                };
                let is_own = is_next(builder, own.segment(ends.number, segment));
                code::when(builder, is_own, |builder| {
                    if segment != 0 {
                        ends.keep(builder, segment, true);
                    }
                    segments::write_segment(builder, &own.graph, segment, &mut ends);
                });
            }
        }
    };
    write(builder, &[Stage::RayGeneration], false);
    if program
        .shaders
        .iter()
        .any(|one| segments::suspends(&one.body))
    {
        let is_walking = is_next(builder, machine.walking);
        code::when(builder, is_walking, |builder| {
            follow_ray(builder, program, machine);
        });
    }
    let after = [Stage::Callable, Stage::ClosestHit, Stage::Miss];
    write(builder, &after, false);
    write(builder, &after, true);
    write(builder, &[Stage::RayGeneration], true);
}
