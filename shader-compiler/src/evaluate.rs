//! Runs a [`Shader`] on the CPU, all lanes of a group together, one operation at a time for
//! every active lane: as a GPU does it, so derivatives, barriers and subgroups mean the same.
//! What a lane reads and writes outside itself goes through a [`Host`].

use crate::fold::{float_bits, float_value, fold};
use crate::ir::{
    Alu, AtomicOperation, BindingClass, Combine, ImageAccess, ImageQuery, ImageShape, InputPlace,
    Kind, Label, Level, Number, RayQuery, Region, Resource, Results, Sample, SampleKind, Shader,
    Slot, Space, SubgroupOperation, SystemValue, TexelFormat, TraceRay, Value, Width,
};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// A resource with its place worked out for one lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bound {
    Binding {
        class: BindingClass,
        set: u32,
        binding: u32,
        index: u32,
    },
    Table {
        table: u8,
        offset: u32,
    },
    At(u64),
}

/// Memory a lane reaches through its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Memory {
    Global,
    Buffer(Bound),
    Table(u8),
    PushConstant,
    TaskPayload,
    RayPayload,
    HitAttribute,
}

/// Where a fragment's input is taken, worked out for one lane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputAt {
    Declared,
    Centroid,
    Sample(u32),
    Offset(f32, f32),
}

/// One component of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Component {
    pub slot: Slot,
    pub component: u8,
    /// The vertex, for the slots of a patch or a primitive.
    pub vertex: Option<u32>,
}

/// How one lane's sample chooses its level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LevelAt {
    /// From how the place changes across and down, with a bias added.
    Change {
        across: [f32; 3],
        down: [f32; 3],
        bias: f32,
    },
    Explicit(f32),
}

/// One lane's read of a sampled image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SampleRequest {
    pub kind: SampleKind,
    pub image: Bound,
    pub sampler: Option<Bound>,
    pub shape: ImageShape,
    /// The place and the layer, as floats.
    pub place: [f32; 4],
    /// The same as integers, for [`SampleKind::Fetch`].
    pub texel: [i32; 4],
    pub level: LevelAt,
    pub least_level: f32,
    pub compare: Option<f32>,
    pub offset: [i32; 3],
    pub sample: u32,
}

/// One lane's access to a storage image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TexelRequest {
    pub image: Bound,
    pub shape: ImageShape,
    pub format: Option<TexelFormat>,
    pub texel: [i32; 4],
    pub sample: u32,
}

/// What the lanes reach outside themselves.
pub trait Host {
    /// Fills `bytes` from `memory`; what is past its end is zero.
    fn read(&mut self, memory: Memory, address: u64, bytes: &mut [u8]);
    /// Puts `bytes` into `memory`; what is past its end is dropped.
    fn write(&mut self, memory: Memory, address: u64, bytes: &[u8]);
    /// Runs before and after an atomic operation reads and writes, so that no other group comes
    /// in between.
    fn begin_atomic(&mut self) {}
    fn end_atomic(&mut self) {}
    /// How many bytes a buffer has.
    fn buffer_size(&mut self, _buffer: Bound) -> u32 {
        0
    }
    /// The bits of an input.
    fn input(&mut self, _lane: usize, _from: Component, _at: InputAt) -> u64 {
        0
    }
    /// The bits of an output written before.
    fn output(&mut self, _lane: usize, _from: Component) -> u64 {
        0
    }
    fn set_output(&mut self, _lane: usize, _to: Component, _bits: u64) {}
    /// A value the pipeline gives; the evaluator answers those about subgroups itself.
    fn system(&mut self, _lane: usize, _value: SystemValue) -> u64 {
        0
    }
    /// The components, then 1 when every texel was there.
    fn sample(&mut self, _request: &SampleRequest) -> [u32; 5] {
        [0; 5]
    }
    fn read_texel(&mut self, _request: &TexelRequest) -> [u32; 4] {
        [0; 4]
    }
    fn write_texel(&mut self, _request: &TexelRequest, _texel: [u32; 4]) {}
    /// The size at a level, then the layers; or the levels; or the samples.
    fn image(&mut self, _image: Bound, _query: ImageQuery, _level: u32) -> [u32; 4] {
        [0; 4]
    }
    /// The lane writes nothing any more.
    fn demoted(&mut self, _lane: usize) {}
    fn vertex(&mut self, _lane: usize, _stream: u8) {}
    fn end_primitive(&mut self, _lane: usize, _stream: u8) {}
    fn mesh_outputs(&mut self, _lane: usize, _vertices: u32, _primitives: u32) {}
    fn mesh_tasks(&mut self, _lane: usize, _groups: [u32; 3]) {}
    /// Answers a step of a ray query with its results' bits.
    fn ray_query(&mut self, _lane: usize, _query: &RayQuery, _arguments: &[u64]) -> [u64; 12] {
        [0; 12]
    }
    /// Sends a ray, with the bits of its arguments in the operation's order, and lets the
    /// shaders it runs change `payload`.
    fn trace_ray(&mut self, _lane: usize, _: &TraceRay, _arguments: &[u64], _payload: &mut [u8]) {}
    fn call(&mut self, _lane: usize, _shader: u32, _data: &mut [u8]) {}
    fn report_hit(&mut self, _lane: usize, _distance: f32, _kind: u32) -> bool {
        false
    }
    fn end_any_hit(&mut self, _lane: usize, _is_hit: bool) {}
}

/// How a group of lanes is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Group {
    pub lanes: usize,
    /// How many of them are a subgroup.
    pub subgroup: usize,
    /// The most operations run before the group is given up.
    pub most_operations: u64,
}

impl Group {
    /// `lanes` lanes, all one subgroup, with room for any sensible shader.
    pub const fn of(lanes: usize) -> Self {
        Self {
            lanes,
            subgroup: lanes,
            most_operations: 1 << 32,
        }
    }
}

/// The group ran its most operations without ending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stuck;

type Mask = Vec<bool>;

struct Run<'a, H> {
    shader: &'a Shader,
    host: &'a mut H,
    group: Group,
    values: Vec<u64>,
    locals: Vec<Vec<u64>>,
    shared: Vec<u8>,
    scratch: Vec<u8>,
    is_helper: Mask,
    arrivals: BTreeMap<Label, (Results, Mask)>,
    operations: u64,
}

/// Runs `shader` once for every lane of `group`; the lanes in `helpers` write nothing.
///
/// # Errors
/// When it doesn't end.
pub fn run<H: Host>(
    shader: &Shader,
    group: Group,
    helpers: &[usize],
    host: &mut H,
) -> Result<(), Stuck> {
    let lanes = group.lanes;
    let mut is_helper = alloc::vec![false; lanes];
    for &lane in helpers {
        is_helper[lane] = true;
    }
    let mut run = Run {
        values: alloc::vec![0; shader.widths.len() * lanes],
        locals: shader
            .locals
            .iter()
            .map(|local| alloc::vec![0; local.length as usize * lanes])
            .collect(),
        shared: alloc::vec![0; shader.shared_bytes as usize],
        scratch: alloc::vec![0; shader.scratch_bytes as usize * lanes],
        is_helper,
        arrivals: BTreeMap::new(),
        operations: 0,
        shader,
        host,
        group,
    };
    run.region(&shader.body, &alloc::vec![true; lanes], Results::NONE)
        .map(|_| ())
}

fn lanes_of(mask: &[bool]) -> impl Iterator<Item = usize> {
    mask.iter()
        .enumerate()
        .filter(|&(_, &is_active)| is_active)
        .map(|(lane, _)| lane)
}

fn is_any(mask: &[bool]) -> bool {
    mask.iter().any(|&is_active| is_active)
}

fn join(mask: &mut [bool], other: &[bool]) {
    for (lane, &is_active) in mask.iter_mut().zip(other) {
        *lane |= is_active;
    }
}

fn single(bits: u64) -> f32 {
    f32::from_bits(bits as u32)
}

fn from_bytes(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0, |bits, &byte| bits << 8 | u64::from(byte))
}

fn in_memory(width: Width, bits: u64) -> u64 {
    match width {
        Width::Bool => u64::from(bits != 0),
        _ => bits,
    }
}

/// The arithmetic that combines two values.
pub(crate) fn combine_alu(combine: Combine) -> Alu {
    match combine {
        Combine::IAdd => Alu::IAdd,
        Combine::FAdd => Alu::FAdd,
        Combine::IMul => Alu::IMul,
        Combine::FMul => Alu::FMul,
        Combine::UMin => Alu::UMin,
        Combine::SMin => Alu::SMin,
        Combine::FMin => Alu::FMin,
        Combine::UMax => Alu::UMax,
        Combine::SMax => Alu::SMax,
        Combine::FMax => Alu::FMax,
        Combine::And => Alu::And,
        Combine::Or => Alu::Or,
        Combine::Xor => Alu::Xor,
    }
}

/// What combining nothing gives, as the bits of a value of `width`.
pub fn identity(combine: Combine, width: Width) -> u64 {
    let all = width.mask();
    match combine {
        Combine::IAdd | Combine::Or | Combine::Xor | Combine::UMax => 0,
        Combine::FAdd => 1 << (width.bits() - 1),
        Combine::IMul => 1,
        Combine::FMul => float_bits(1.0, width),
        Combine::And | Combine::UMin => all,
        Combine::SMin => all >> 1,
        Combine::SMax => all ^ all >> 1,
        Combine::FMin => float_bits(f64::INFINITY, width),
        Combine::FMax => float_bits(f64::NEG_INFINITY, width),
    }
}

/// What an atomic operation leaves of `old`.
pub fn atomic_result(
    operation: AtomicOperation,
    old: u64,
    value: u64,
    compare: Option<u64>,
    width: Width,
) -> u64 {
    if let Some(alu) = operation.alu() {
        return fold(alu, &[(old, width), (value, width)], width);
    }
    match operation {
        AtomicOperation::Load => old,
        AtomicOperation::CompareExchange if compare != Some(old) => old,
        _ => value,
    }
}

impl<H: Host> Run<'_, H> {
    fn at(&self, value: Value, lane: usize) -> usize {
        value.index() * self.group.lanes + lane
    }

    fn get(&self, value: Value, lane: usize) -> u64 {
        self.values[self.at(value, lane)]
    }

    fn word(&self, value: Value, lane: usize) -> u32 {
        self.get(value, lane) as u32
    }

    fn set(&mut self, value: Value, lane: usize, bits: u64) {
        let bits = bits & self.shader.width(value).mask();
        let place = self.at(value, lane);
        self.values[place] = bits;
    }

    /// Gives `lane` the results `values` all at once.
    fn hand_over(&mut self, results: Results, values: &[Value], lane: usize) {
        let bits: Vec<u64> = values.iter().map(|&value| self.get(value, lane)).collect();
        for (result, bits) in results.iter().zip(bits) {
            self.set(result, lane, bits);
        }
    }

    fn bound(&self, resource: &Resource, lane: usize) -> Bound {
        match *resource {
            Resource::Binding {
                class,
                set,
                binding,
                index,
                ..
            } => Bound::Binding {
                class,
                set,
                binding,
                index: index.map_or(0, |index| self.word(index, lane)),
            },
            Resource::Table { table, offset, .. } => Bound::Table {
                table,
                offset: self.word(offset, lane),
            },
            Resource::At(address) => Bound::At(self.get(address, lane)),
        }
    }

    /// The lanes of `mask` that yield at the end of `region`; their values become `results`.
    fn region(&mut self, region: &Region, mask: &[bool], results: Results) -> Result<Mask, Stuck> {
        let mut active = mask.to_vec();
        for operation in &region.operations {
            if !is_any(&active) {
                break;
            }
            self.operations += 1;
            if self.operations > self.group.most_operations {
                return Err(Stuck);
            }
            match &operation.kind {
                Kind::If {
                    condition,
                    then,
                    otherwise,
                } => {
                    let mut yes = active.clone();
                    let mut no = active.clone();
                    for lane in lanes_of(&active) {
                        let holds = self.get(*condition, lane) != 0;
                        yes[lane] = holds;
                        no[lane] = !holds;
                    }
                    active = self.region(then, &yes, operation.results)?;
                    let others = self.region(otherwise, &no, operation.results)?;
                    join(&mut active, &others);
                }
                Kind::Block { label, body } => {
                    let nobody = alloc::vec![false; active.len()];
                    self.arrivals.insert(*label, (operation.results, nobody));
                    active = self.region(body, &active, operation.results)?;
                    if let Some((_, left)) = self.arrivals.remove(label) {
                        join(&mut active, &left);
                    }
                }
                Kind::Loop {
                    label,
                    initial,
                    parameters,
                    body,
                } => {
                    for lane in lanes_of(&active) {
                        self.hand_over(*parameters, initial, lane);
                    }
                    let mut going = active;
                    active = alloc::vec![false; going.len()];
                    while is_any(&going) {
                        let nobody = alloc::vec![false; going.len()];
                        self.arrivals.insert(*label, (*parameters, nobody));
                        let done = self.region(body, &going, operation.results)?;
                        join(&mut active, &done);
                        going = match self.arrivals.remove(label) {
                            Some((_, again)) => again,
                            None => break,
                        };
                    }
                }
                Kind::Yield(values) => {
                    for lane in lanes_of(&active) {
                        self.hand_over(results, values, lane);
                    }
                    return Ok(active);
                }
                Kind::Branch { label, values } => {
                    if let Some(&(results, _)) = self.arrivals.get(label) {
                        for lane in lanes_of(&active) {
                            self.hand_over(results, values, lane);
                        }
                    }
                    if let Some((_, arrived)) = self.arrivals.get_mut(label) {
                        join(arrived, &active);
                    }
                    break;
                }
                Kind::Return | Kind::Unreachable => break,
                kind => self.plain(kind, operation.results, &active),
            }
        }
        Ok(alloc::vec![false; mask.len()])
    }

    fn plain(&mut self, kind: &Kind, results: Results, active: &[bool]) {
        match kind {
            Kind::Derivative(derivative, value) => {
                for lane in lanes_of(active) {
                    let (across, down) = self.changes(*value, lane, derivative.fine);
                    let change = match derivative.vertical {
                        true => down,
                        false => across,
                    };
                    let width = self.shader.width(*value);
                    self.set(results.first, lane, float_bits(change, width));
                }
            }
            Kind::Subgroup {
                operation,
                value,
                index,
                cluster,
            } => self.subgroup(*operation, *value, *index, *cluster, results, active),
            Kind::Barrier { .. } => {}
            _ => {
                for lane in lanes_of(active) {
                    self.lane(kind, results, lane);
                }
            }
        }
    }

    /// How `value` changes across and down the quad `lane` is in.
    fn changes(&self, value: Value, lane: usize, fine: bool) -> (f64, f64) {
        let width = self.shader.width(value);
        let quad = lane & !3;
        let float = |place: usize| match quad + place < self.group.lanes {
            true => float_value(self.get(value, quad + place), width),
            false => float_value(self.get(value, lane), width),
        };
        let (row, column) = match fine {
            true => (lane & 2, lane & 1),
            false => (0, 0),
        };
        (
            float(row + 1) - float(row),
            float(column + 2) - float(column),
        )
    }

    fn lane(&mut self, kind: &Kind, results: Results, lane: usize) {
        match kind {
            Kind::Constant(bits) => self.set(results.first, lane, *bits),
            Kind::Alu { alu, arguments, .. } => {
                let mut known = [(0, Width::W32); 3];
                let values = arguments.as_slice();
                for (known, &value) in known.iter_mut().zip(values) {
                    *known = (self.get(value, lane), self.shader.width(value));
                }
                let width = self.shader.width(results.first);
                let bits = fold(*alu, &known[..values.len()], width);
                self.set(results.first, lane, bits);
            }
            Kind::ReadInput {
                slot,
                component,
                index,
                vertex,
                place,
            } => {
                let at = match *place {
                    InputPlace::Declared => InputAt::Declared,
                    InputPlace::Centroid => InputAt::Centroid,
                    InputPlace::Sample(sample) => InputAt::Sample(self.word(sample, lane)),
                    InputPlace::Offset(x, y) => {
                        InputAt::Offset(single(self.get(x, lane)), single(self.get(y, lane)))
                    }
                };
                for (result, from) in
                    self.components(results, *slot, *component, *index, *vertex, lane)
                {
                    let bits = self.host.input(lane, from, at);
                    self.set(result, lane, bits);
                }
            }
            Kind::ReadOutput {
                slot,
                component,
                index,
                vertex,
            } => {
                for (result, from) in
                    self.components(results, *slot, *component, *index, *vertex, lane)
                {
                    let bits = self.host.output(lane, from);
                    self.set(result, lane, bits);
                }
            }
            Kind::WriteOutput {
                slot,
                component,
                index,
                vertex,
                values,
            } => {
                let slot = self.slot(*slot, *index, lane);
                let vertex = vertex.map(|vertex| self.word(vertex, lane));
                for (component, &value) in (*component..).zip(values.as_slice()) {
                    let to = Component {
                        slot,
                        component,
                        vertex,
                    };
                    let bits = self.get(value, lane);
                    self.host.set_output(lane, to, bits);
                }
            }
            Kind::System(value) => {
                let bits = self.system(*value, lane);
                self.set(results.first, lane, bits);
            }
            Kind::ReadLocal { local, index } => {
                let bits = self
                    .local_place(local.0, self.word(*index, lane), lane)
                    .map_or(0, |place| self.locals[local.0 as usize][place]);
                self.set(results.first, lane, bits);
            }
            Kind::WriteLocal {
                local,
                index,
                value,
            } => {
                if let Some(place) = self.local_place(local.0, self.word(*index, lane), lane) {
                    self.locals[local.0 as usize][place] = self.get(*value, lane);
                }
            }
            Kind::Read { space, address, .. } => {
                let mut address = self.get(*address, lane);
                for result in results.iter() {
                    let width = self.shader.width(result);
                    let bits = self.load(space, address, width, lane);
                    self.set(result, lane, bits);
                    address = address.wrapping_add(u64::from(width.bytes()));
                }
            }
            Kind::Write {
                space,
                address,
                values,
                ..
            } => {
                let mut address = self.get(*address, lane);
                for &value in values.as_slice() {
                    let width = self.shader.width(value);
                    let bits = self.get(value, lane);
                    self.store(space, address, width, bits, lane);
                    address = address.wrapping_add(u64::from(width.bytes()));
                }
            }
            Kind::Atomic {
                space,
                operation,
                address,
                value,
                compare,
            } => {
                let address = self.get(*address, lane);
                let width = self.shader.width(*value);
                self.host.begin_atomic();
                let old = self.load(space, address, width, lane);
                let compare = compare.map(|compare| self.get(compare, lane));
                let new = atomic_result(*operation, old, self.get(*value, lane), compare, width);
                if *operation != AtomicOperation::Load {
                    self.store(space, address, width, new, lane);
                }
                self.host.end_atomic();
                for result in results.iter() {
                    self.set(result, lane, old);
                }
            }
            Kind::BufferSize(buffer) => {
                let buffer = self.bound(buffer, lane);
                let size = self.host.buffer_size(buffer);
                self.set(results.first, lane, u64::from(size));
            }
            _ => self.image_or_event(kind, results, lane),
        }
    }

    fn slot(&self, slot: Slot, index: Option<Value>, lane: usize) -> Slot {
        let further = index.map_or(0, |index| self.word(index, lane));
        slot.saturating_add(Slot::try_from(further).unwrap_or(Slot::MAX))
    }

    fn components(
        &self,
        results: Results,
        slot: Slot,
        component: u8,
        index: Option<Value>,
        vertex: Option<Value>,
        lane: usize,
    ) -> Vec<(Value, Component)> {
        let slot = self.slot(slot, index, lane);
        let vertex = vertex.map(|vertex| self.word(vertex, lane));
        results
            .iter()
            .zip(component..)
            .map(|(result, component)| {
                (
                    result,
                    Component {
                        slot,
                        component,
                        vertex,
                    },
                )
            })
            .collect()
    }

    fn system(&mut self, value: SystemValue, lane: usize) -> u64 {
        let subgroup = self.group.subgroup.max(1);
        match value {
            SystemValue::SubgroupInvocation => (lane % subgroup) as u64,
            SystemValue::SubgroupSize => subgroup as u64,
            SystemValue::SubgroupId => (lane / subgroup) as u64,
            SystemValue::SubgroupCount => self.group.lanes.div_ceil(subgroup) as u64,
            SystemValue::HelperInvocation => u64::from(self.is_helper[lane]),
            _ => self.host.system(lane, value),
        }
    }

    fn local_place(&self, local: u32, index: u32, lane: usize) -> Option<usize> {
        let length = self.shader.locals[local as usize].length;
        (index < length).then(|| index as usize * self.group.lanes + lane)
    }

    /// Where an address of the group's own memory is in `shared` or `scratch`.
    fn own_place(&self, space: &Space, address: u64, bytes: usize, lane: usize) -> Option<usize> {
        let size = match space {
            Space::Shared => self.shared.len(),
            _ => self.shader.scratch_bytes as usize,
        };
        let address = usize::try_from(address).ok()?;
        let end = address.checked_add(bytes)?;
        let first = match space {
            Space::Shared => 0,
            _ => lane * size,
        };
        (end <= size).then_some(first + address)
    }

    fn memory(&self, space: &Space, lane: usize) -> Memory {
        match space {
            Space::Buffer(buffer) => Memory::Buffer(self.bound(buffer, lane)),
            Space::Table(table) => Memory::Table(*table),
            Space::PushConstant => Memory::PushConstant,
            Space::TaskPayload => Memory::TaskPayload,
            Space::RayPayload => Memory::RayPayload,
            Space::HitAttribute => Memory::HitAttribute,
            Space::Global | Space::Constants | Space::Shared | Space::Scratch => Memory::Global,
        }
    }

    fn load(&mut self, space: &Space, address: u64, width: Width, lane: usize) -> u64 {
        let mut bytes = [0u8; 8];
        let bytes = &mut bytes[..width.bytes() as usize];
        match space {
            Space::Shared | Space::Scratch => {
                let own = match space {
                    Space::Shared => &self.shared,
                    _ => &self.scratch,
                };
                if let Some(place) = self.own_place(space, address, bytes.len(), lane) {
                    bytes.copy_from_slice(&own[place..place + bytes.len()]);
                }
            }
            Space::Constants => {
                let data = &self.shader.constant_data;
                let first = usize::try_from(address).unwrap_or(usize::MAX);
                for (place, byte) in (first..).zip(&mut *bytes) {
                    *byte = data.get(place).copied().unwrap_or(0);
                }
            }
            _ => {
                let memory = self.memory(space, lane);
                self.host.read(memory, address, bytes);
            }
        }
        in_memory(width, from_bytes(bytes))
    }

    fn store(&mut self, space: &Space, address: u64, width: Width, bits: u64, lane: usize) {
        if self.is_helper[lane] && !matches!(space, Space::Scratch) {
            return;
        }
        let bytes = in_memory(width, bits).to_le_bytes();
        let bytes = &bytes[..width.bytes() as usize];
        match space {
            Space::Shared | Space::Scratch => {
                if let Some(place) = self.own_place(space, address, bytes.len(), lane) {
                    let own = match space {
                        Space::Shared => &mut self.shared,
                        _ => &mut self.scratch,
                    };
                    own[place..place + bytes.len()].copy_from_slice(bytes);
                }
            }
            Space::Constants => {}
            _ => {
                let memory = self.memory(space, lane);
                self.host.write(memory, address, bytes);
            }
        }
    }

    fn floats<const COUNT: usize>(&self, values: &[Value], lane: usize) -> [f32; COUNT] {
        let mut floats = [0.0; COUNT];
        for (float, &value) in floats.iter_mut().zip(values) {
            *float = float_value(self.get(value, lane), self.shader.width(value)) as f32;
        }
        floats
    }

    fn integers<const COUNT: usize>(&self, values: &[Value], lane: usize) -> [i32; COUNT] {
        let mut integers = [0; COUNT];
        for (integer, &value) in integers.iter_mut().zip(values) {
            let bits = self.get(value, lane);
            *integer = crate::fold::signed_value(bits, self.shader.width(value)) as i32;
        }
        integers
    }

    fn sample_request(&self, sample: &Sample, lane: usize) -> SampleRequest {
        let place = sample.coordinates.as_slice();
        let level = match &sample.level {
            Level::Implicit | Level::Bias(_) => {
                let mut across = [0.0; 3];
                let mut down = [0.0; 3];
                let places = place.iter().take(sample.shape.offsets()).enumerate();
                for (axis, &value) in places {
                    let (x, y) = self.changes(value, lane, false);
                    across[axis] = x as f32;
                    down[axis] = y as f32;
                }
                let bias = match sample.level {
                    Level::Bias(bias) => self.floats::<1>(&[bias], lane)[0],
                    _ => 0.0,
                };
                LevelAt::Change { across, down, bias }
            }
            Level::Explicit(level) if sample.kind == SampleKind::Fetch => {
                LevelAt::Explicit(self.integers::<1>(&[*level], lane)[0] as f32)
            }
            Level::Explicit(level) => LevelAt::Explicit(self.floats::<1>(&[*level], lane)[0]),
            Level::Gradient(across, down) => LevelAt::Change {
                across: self.floats(across.as_slice(), lane),
                down: self.floats(down.as_slice(), lane),
                bias: 0.0,
            },
            Level::Base => LevelAt::Explicit(0.0),
        };
        SampleRequest {
            kind: sample.kind,
            image: self.bound(&sample.image, lane),
            sampler: sample
                .sampler
                .as_ref()
                .map(|sampler| self.bound(sampler, lane)),
            shape: sample.shape,
            place: self.floats(place, lane),
            texel: self.integers(place, lane),
            level,
            least_level: sample
                .least_level
                .map_or(0.0, |level| self.floats::<1>(&[level], lane)[0]),
            compare: sample
                .compare
                .map(|compare| self.floats::<1>(&[compare], lane)[0]),
            offset: self.integers(sample.offset.as_slice(), lane),
            sample: sample.sample.map_or(0, |sample| self.word(sample, lane)),
        }
    }

    fn texel_request(&self, access: &ImageAccess, lane: usize) -> TexelRequest {
        TexelRequest {
            image: self.bound(&access.image, lane),
            shape: access.shape,
            format: access.format,
            texel: self.integers(access.coordinates.as_slice(), lane),
            sample: access.sample.map_or(0, |sample| self.word(sample, lane)),
        }
    }

    fn set_words(&mut self, results: Results, lane: usize, words: &[u32], number: Number) {
        for (result, &word) in results.iter().zip(words) {
            let bits = match self.shader.width(result) {
                Width::W16 if number == Number::Float => {
                    float_bits(f64::from(f32::from_bits(word)), Width::W16)
                }
                _ => u64::from(word),
            };
            self.set(result, lane, bits);
        }
    }

    fn image_or_event(&mut self, kind: &Kind, results: Results, lane: usize) {
        match kind {
            Kind::Sample(sample) => {
                let request = self.sample_request(sample, lane);
                let texel = self.host.sample(&request);
                match sample.residency {
                    true => {
                        let count = results.count.saturating_sub(1) as usize;
                        let mut words = texel[..count.min(4)].to_vec();
                        words.push(texel[4]);
                        self.set_words(results, lane, &words, sample.number);
                    }
                    false => self.set_words(results, lane, &texel, sample.number),
                }
            }
            Kind::ReadImage(access) => {
                let request = self.texel_request(access, lane);
                let texel = self.host.read_texel(&request);
                self.set_words(results, lane, &texel, access.number);
            }
            Kind::WriteImage(access, values) if !self.is_helper[lane] => {
                let request = self.texel_request(access, lane);
                let mut texel = [0; 4];
                for (word, &value) in texel.iter_mut().zip(values.as_slice()) {
                    *word = match self.shader.width(value) {
                        Width::W16 if access.number == Number::Float => {
                            let own = float_value(self.get(value, lane), Width::W16);
                            (own as f32).to_bits()
                        }
                        _ => self.word(value, lane),
                    };
                }
                self.host.write_texel(&request, texel);
            }
            Kind::AtomicImage {
                image,
                operation,
                value,
                compare,
            } => {
                let request = self.texel_request(image, lane);
                self.host.begin_atomic();
                let mut texel = self.host.read_texel(&request);
                let old = u64::from(texel[0]);
                let compare = compare.map(|compare| self.get(compare, lane));
                let value = self.get(*value, lane);
                let new = atomic_result(*operation, old, value, compare, Width::W32);
                if *operation != AtomicOperation::Load && !self.is_helper[lane] {
                    texel[0] = new as u32;
                    self.host.write_texel(&request, texel);
                }
                self.host.end_atomic();
                for result in results.iter() {
                    self.set(result, lane, old);
                }
            }
            Kind::QueryImage {
                image,
                query,
                level,
                ..
            } => {
                let image = self.bound(image, lane);
                let level = level.map_or(0, |level| self.word(level, lane));
                let answer = self.host.image(image, *query, level);
                self.set_words(results, lane, &answer, Number::Unsigned);
            }
            Kind::Demote(condition) => {
                let holds = condition.is_none_or(|condition| self.get(condition, lane) != 0);
                if holds && !core::mem::replace(&mut self.is_helper[lane], true) {
                    self.host.demoted(lane);
                }
            }
            Kind::EmitVertex { stream } => self.host.vertex(lane, *stream),
            Kind::EndPrimitive { stream } => self.host.end_primitive(lane, *stream),
            Kind::SetMeshOutputs {
                vertices,
                primitives,
            } => {
                let counts = [vertices, primitives].map(|&count| self.word(count, lane));
                self.host.mesh_outputs(lane, counts[0], counts[1]);
            }
            Kind::EmitMeshTasks(counts) => {
                let groups: [i32; 3] = self.integers(counts.as_slice(), lane);
                self.host.mesh_tasks(lane, groups.map(|count| count as u32));
            }
            Kind::ShaderClock => {
                let ticks = self.operations;
                for (result, half) in results.iter().zip([ticks, ticks >> 32]) {
                    self.set(result, lane, half);
                }
            }
            Kind::RayQuery(query) => {
                let mut arguments = Vec::new();
                kind.operands(&mut |&value| arguments.push(self.get(value, lane)));
                let answer = self.host.ray_query(lane, query, &arguments);
                for (result, bits) in results.iter().zip(answer) {
                    self.set(result, lane, bits);
                }
            }
            Kind::TraceRay(trace) => {
                let mut arguments = Vec::new();
                kind.operands(&mut |&value| arguments.push(self.get(value, lane)));
                let bytes = trace.payload_bytes as usize;
                let payload = u64::from(self.word(trace.payload, lane));
                if let Some(place) = self.own_place(&Space::Scratch, payload, bytes, lane) {
                    let payload = &mut self.scratch[place..place + bytes];
                    self.host.trace_ray(lane, trace, &arguments, payload);
                }
            }
            Kind::CallShader {
                shader,
                data,
                bytes,
            } => {
                let shader = self.word(*shader, lane);
                let data = u64::from(self.word(*data, lane));
                if let Some(place) = self.own_place(&Space::Scratch, data, *bytes as usize, lane) {
                    let data = &mut self.scratch[place..place + *bytes as usize];
                    self.host.call(lane, shader, data);
                }
            }
            Kind::ReportHit { distance, kind } => {
                let distance = single(self.get(*distance, lane));
                let kind = self.word(*kind, lane);
                let is_taken = self.host.report_hit(lane, distance, kind);
                self.set(results.first, lane, u64::from(is_taken));
            }
            Kind::EndAnyHit { is_hit } => self.host.end_any_hit(lane, *is_hit),
            _ => {}
        }
    }

    fn subgroup(
        &mut self,
        operation: SubgroupOperation,
        value: Option<Value>,
        index: Option<Value>,
        cluster: u32,
        results: Results,
        active: &[bool],
    ) {
        let whole = self.group.subgroup.max(1);
        let size = match (operation, cluster) {
            (
                SubgroupOperation::QuadSwapHorizontal
                | SubgroupOperation::QuadSwapVertical
                | SubgroupOperation::QuadSwapDiagonal
                | SubgroupOperation::QuadRead,
                _,
            ) => 4,
            (_, 0) => whole,
            (_, cluster) => (cluster as usize).min(whole),
        };
        for first in (0..self.group.lanes).step_by(size) {
            let end = (first + size).min(self.group.lanes);
            let lanes: Vec<usize> = (first..end).filter(|&lane| active[lane]).collect();
            if !lanes.is_empty() {
                self.partners(operation, value, index, results, first, &lanes);
            }
        }
    }

    /// One subgroup's or cluster's answers; `lanes` are its active ones, `first` its first.
    fn partners(
        &mut self,
        operation: SubgroupOperation,
        value: Option<Value>,
        index: Option<Value>,
        results: Results,
        first: usize,
        lanes: &[usize],
    ) {
        let given: Vec<u64> = lanes
            .iter()
            .map(|&lane| value.map_or(0, |value| self.get(value, lane)))
            .collect();
        let of = |run: &Self, lane: usize| match lane < run.group.lanes {
            true => value.map_or(0, |value| run.get(value, lane)),
            false => 0,
        };
        let width = value.map_or(Width::Bool, |value| self.shader.width(value));
        let mut answers: Vec<u64> = Vec::with_capacity(lanes.len());
        match operation {
            SubgroupOperation::Elect => {
                answers.extend(lanes.iter().map(|&lane| u64::from(lane == lanes[0])));
            }
            SubgroupOperation::All => {
                let all = given.iter().all(|&bits| bits != 0);
                answers.resize(lanes.len(), u64::from(all));
            }
            SubgroupOperation::Any => {
                let any = given.iter().any(|&bits| bits != 0);
                answers.resize(lanes.len(), u64::from(any));
            }
            SubgroupOperation::AllEqual => {
                let equal = given.iter().all(|&bits| bits == given[0]);
                answers.resize(lanes.len(), u64::from(equal));
            }
            SubgroupOperation::BroadcastFirst => answers.resize(lanes.len(), given[0]),
            SubgroupOperation::Read | SubgroupOperation::QuadRead => {
                for &lane in lanes {
                    let place = index.map_or(0, |index| self.word(index, lane)) as usize;
                    answers.push(of(self, first.saturating_add(place)));
                }
            }
            SubgroupOperation::Ballot => {
                let mut ballot = [0u32; 4];
                for (&lane, &bits) in lanes.iter().zip(&given) {
                    let place = lane - first;
                    if let Some(word) = ballot.get_mut(place / 32) {
                        *word |= u32::from(bits != 0) << (place % 32);
                    }
                }
                for &lane in lanes {
                    self.set_words(results, lane, &ballot, Number::Unsigned);
                }
                return;
            }
            SubgroupOperation::Reduce(combine) => {
                let alu = combine_alu(combine);
                let whole = given.iter().fold(identity(combine, width), |whole, &bits| {
                    fold(alu, &[(whole, width), (bits, width)], width)
                });
                answers.resize(lanes.len(), whole);
            }
            SubgroupOperation::InclusiveScan(combine)
            | SubgroupOperation::ExclusiveScan(combine) => {
                let alu = combine_alu(combine);
                let is_inclusive = matches!(operation, SubgroupOperation::InclusiveScan(_));
                let mut so_far = identity(combine, width);
                for &bits in &given {
                    let before = so_far;
                    so_far = fold(alu, &[(so_far, width), (bits, width)], width);
                    answers.push(match is_inclusive {
                        true => so_far,
                        false => before,
                    });
                }
            }
            SubgroupOperation::QuadSwapHorizontal
            | SubgroupOperation::QuadSwapVertical
            | SubgroupOperation::QuadSwapDiagonal => {
                let other = match operation {
                    SubgroupOperation::QuadSwapHorizontal => 1,
                    SubgroupOperation::QuadSwapVertical => 2,
                    _ => 3,
                };
                answers.extend(lanes.iter().map(|&lane| of(self, lane ^ other)));
            }
        }
        for (&lane, bits) in lanes.iter().zip(answers) {
            self.set(results.first, lane, bits);
        }
    }
}

#[cfg(test)]
pub(crate) use words::{Words, compute_words, read_word, write_word};

#[cfg(test)]
mod words {
    use super::*;
    use crate::builder::Builder;
    use crate::ir::{Access, Few};

    const GIVEN: u32 = 0;
    const TAKEN: u32 = 1;

    /// A host with one buffer of words given and one taken.
    #[derive(Debug, Default)]
    pub(crate) struct Words {
        pub given: Vec<u8>,
        pub taken: Vec<u8>,
        pub push_constants: Vec<u8>,
    }

    impl Words {
        fn bytes(&mut self, memory: Memory) -> &mut Vec<u8> {
            match memory {
                Memory::Buffer(Bound::Binding { binding: GIVEN, .. }) => &mut self.given,
                Memory::PushConstant => &mut self.push_constants,
                _ => &mut self.taken,
            }
        }
    }

    impl Host for Words {
        fn read(&mut self, memory: Memory, address: u64, bytes: &mut [u8]) {
            let from = self.bytes(memory);
            for (place, byte) in (address as usize..).zip(bytes) {
                *byte = from.get(place).copied().unwrap_or(0);
            }
        }

        fn write(&mut self, memory: Memory, address: u64, bytes: &[u8]) {
            let to = self.bytes(memory);
            for (place, &byte) in (address as usize..).zip(bytes) {
                if let Some(place) = to.get_mut(place) {
                    *place = byte;
                }
            }
        }

        fn buffer_size(&mut self, buffer: Bound) -> u32 {
            self.bytes(Memory::Buffer(buffer)).len() as u32
        }

        fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
            match value {
                SystemValue::LocalInvocationIndex | SystemValue::LocalInvocationId(0) => {
                    lane as u64
                }
                _ => 0,
            }
        }
    }

    fn space(binding: u32) -> Space {
        Space::Buffer(Resource::Binding {
            class: BindingClass::Storage,
            set: 0,
            binding,
            index: None,
            divergent: false,
        })
    }

    /// The word at `index` of what the test gives.
    pub(crate) fn read_word(builder: &mut Builder, index: u32) -> Value {
        let address = builder.integer(4 * index);
        builder.one(
            Kind::Read {
                space: space(GIVEN),
                address,
                alignment: 4,
                access: Access::default(),
            },
            Width::W32,
        )
    }

    /// Hands `value` to the test as the word at `index`.
    pub(crate) fn write_word(builder: &mut Builder, index: u32, value: Value) {
        let address = builder.integer(4 * index);
        builder.effect(Kind::Write {
            space: space(TAKEN),
            address,
            values: Few::new(&[value]),
            alignment: 4,
            access: Access::default(),
        });
    }

    /// The `count` words `shader` hands over when one lane runs it on `given`.
    pub(crate) fn compute_words(shader: &Shader, given: &[u32], count: usize) -> Vec<u32> {
        let mut host = Words {
            given: given.iter().flat_map(|word| word.to_le_bytes()).collect(),
            taken: vec![0; 4 * count],
            push_constants: Vec::new(),
        };
        run(shader, Group::of(1), &[], &mut host).unwrap();
        host.taken
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::ir::{Access, Few, Stage};

    fn taken_by_lane(builder: &mut Builder, value: Value) {
        let lane = builder.system(SystemValue::LocalInvocationIndex);
        let address = builder.imul_constant(lane, 4);
        builder.effect(Kind::Write {
            space: Space::Buffer(Resource::Binding {
                class: BindingClass::Storage,
                set: 0,
                binding: 1,
                index: None,
                divergent: false,
            }),
            address,
            values: Few::new(&[value]),
            alignment: 4,
            access: Access::default(),
        });
    }

    fn lanes(builder: Builder, count: usize) -> Vec<u32> {
        let mut host = Words {
            taken: vec![0; 4 * count],
            ..Words::default()
        };
        run(&builder.finish(), Group::of(count), &[], &mut host).unwrap();
        host.taken
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
            .collect()
    }

    #[test]
    fn lanes_go_round_a_loop_as_often_as_each_needs() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let lane = builder.system(SystemValue::LocalInvocationIndex);
        let one = builder.integer(1);
        let (again, values) = builder.begin_loop(vec![lane, one]);
        let [left, product] = [0, 1].map(|index| values.get(index).unwrap());
        let goes_on = builder.is_nonzero(left);
        builder.begin_if(goes_on);
        let next = builder.alu(Alu::ISub, &[left, one]);
        let doubled = builder.iadd(product, product);
        builder.branch(again, vec![next, doubled]);
        builder.end();
        builder.effect(Kind::Yield(vec![product]));
        let results = builder.end_with([Width::W32]);
        taken_by_lane(&mut builder, results.first);
        assert_eq!(lanes(builder, 5), [1, 2, 4, 8, 16]);
    }

    #[test]
    fn a_scan_counts_only_the_lanes_that_are_there() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let lane = builder.system(SystemValue::LocalInvocationIndex);
        let one = builder.integer(1);
        let low = builder.alu(Alu::And, &[lane, one]);
        let is_odd = builder.is_nonzero(low);
        builder.begin_if(is_odd);
        let sum = builder.one(
            Kind::Subgroup {
                operation: SubgroupOperation::ExclusiveScan(Combine::IAdd),
                value: Some(lane),
                index: None,
                cluster: 0,
            },
            Width::W32,
        );
        taken_by_lane(&mut builder, sum);
        builder.end();
        assert_eq!(lanes(builder, 6), [0, 0, 0, 1, 0, 4]);
    }

    #[test]
    fn a_derivative_is_the_neighbour_s_difference() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let lane = builder.system(SystemValue::LocalInvocationIndex);
        let square = builder.alu(Alu::IMul, &[lane, lane]);
        let value = builder.alu_to(Alu::UToF, &[square], Width::W32);
        let down = builder.one(
            Kind::Derivative(
                crate::ir::Derivative {
                    vertical: true,
                    fine: true,
                },
                value,
            ),
            Width::W32,
        );
        let whole = builder.alu_to(Alu::FToU, &[down], Width::W32);
        taken_by_lane(&mut builder, whole);
        assert_eq!(lanes(builder, 4), [4, 8, 4, 8]);
    }

    #[test]
    fn a_loop_without_end_is_given_up() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let (again, _) = builder.begin_loop(Vec::new());
        builder.branch(again, Vec::new());
        builder.end();
        builder.effect(Kind::Unreachable);
        let group = Group {
            most_operations: 1000,
            ..Group::of(1)
        };
        let result = run(&builder.finish(), group, &[], &mut Words::default());
        assert_eq!(result, Err(Stuck));
    }
}
