//! Reads what Microsoft's compiler makes of HLSL for Direct3D 12: DXIL, LLVM bitcode in a `DXBC`
//! file, of shader models 6.0 to 6.9. Bindings are named as in [`crate::dxbc`]; what is picked
//! from the bound descriptor heaps is binding 0 of set [`HEAP`], by its place in the heap.

mod arithmetic;
mod entry;
mod groups;
mod pipeline;
mod rays;
mod resource;
mod varying;

#[cfg(test)]
mod tests;

use crate::bitcode::lower::{Call, Error as LowerError, Given, Language, Lower, Meaning, Pointer};
use crate::bitcode::{Constant, Function, Global, Instruction, Module, Type, Variable};
use crate::builder::Builder;
use crate::dxbc;
use crate::dxbc::container::{Container, Element, word};
use crate::dxbc::declare::{Cell, Registers};
use crate::dxbc::operand::{kept_factor, write_outputs};
use crate::formulas::as_index;
use crate::ir::{
    Access, Alu, ImageShape, InputPlace, Kind, Local, Operation, Ordered, Resource, Scope, Shader,
    Space, Stage, SystemValue, Value, Width,
};
use crate::passes::{optimise, repair_scopes};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use entry::{Entry, EntryPoint, Range, Side};

pub use dxbc::Error;

/// The set of the resources picked straight from the bound descriptor heaps.
pub const HEAP: u32 = u32::MAX;

const BITCODE_MAGIC: u32 = u32::from_le_bytes(*b"DXIL");
const PROGRAM_HEADER_BYTES: usize = 8;
const LIBRARY: u32 = 6;
/// The mark of a call whose floats are computed exactly.
const PRECISE: u32 = 1;

/// What a pipeline adds to a shader.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options<'a> {
    /// The function to run; a library has several.
    pub entry: Option<&'a str>,
    pub common: dxbc::Options<'a>,
    /// What goes into the stage after a mesh shader, to find where it reads each primitive's
    /// outputs.
    pub next_inputs: &'a [Element],
    /// The registers a fragment shader reads that belong to a mesh shader's primitives, a bit
    /// each.
    pub primitive_inputs: u64,
}

impl From<LowerError> for Error {
    fn from(error: LowerError) -> Self {
        match error {
            LowerError::Malformed => Error::Malformed,
            LowerError::Unsupported(number) => Error::Unsupported(number),
            LowerError::TooLarge => Error::TooLarge,
        }
    }
}

/// The registers Direct3D counts separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Sampled,
    Storage,
    Constants,
    Sampler,
}

/// What a resource holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Image(ImageShape),
    Raw,
    /// The bytes from one element to the next.
    Structured(u32),
    Constants,
    Sampler,
    AccelerationStructure,
    /// Not said yet.
    Unknown,
}

#[derive(Debug, Clone, Copy)]
struct Handle {
    resource: Resource,
    form: Form,
    access: Access,
    is_signed: bool,
}

/// What a value is that has no numbers.
#[derive(Debug, Clone, Copy)]
enum Object {
    Handle(Handle),
    /// A variable that stands for a range of resources, and the place in it.
    Variable {
        range: usize,
        index: Option<Value>,
    },
}

/// What the language keeps while a shader is written.
struct Dxil<'a> {
    stage: Stage,
    options: &'a Options<'a>,
    ranges: Vec<Range>,
    inputs: Vec<Entry>,
    outputs: Vec<Entry>,
    /// What a whole patch has, or each primitive of a mesh shader.
    whole: Vec<Entry>,
    /// The outputs' cells by stream.
    streams: Vec<Registers>,
    output_cells: Local,
    whole_cells: Local,
    /// The inputs read for each vertex, by place.
    per_vertex: BTreeSet<u32>,
    has_ordered_views: bool,
    /// The flags each ray query was made with.
    query_flags: Vec<u32>,
    /// Where payloads of a type are put for the shader called.
    payloads: BTreeMap<u32, u32>,
    sample_places: Option<u32>,
}

/// A shader's kind and its bitcode in the part `bytes`.
fn program(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let kind = word(bytes, 0)? >> 16;
    let header = bytes.get(PROGRAM_HEADER_BYTES..)?;
    if word(header, 0)? != BITCODE_MAGIC {
        return None;
    }
    let first = word(header, 8)? as usize;
    let size = word(header, 12)? as usize;
    Some((kind, header.get(first..first.checked_add(size)?)?))
}

fn stage_of(kind: u32) -> Result<Stage, Error> {
    Ok(match kind {
        0 => Stage::Fragment,
        1 => Stage::Vertex,
        2 => Stage::Geometry,
        3 => Stage::TessellationControl,
        4 => Stage::TessellationEvaluation,
        5 => Stage::Compute,
        7 => Stage::RayGeneration,
        8 => Stage::Intersection,
        9 => Stage::AnyHit,
        10 => Stage::ClosestHit,
        11 => Stage::Miss,
        12 => Stage::Callable,
        13 => Stage::Mesh,
        14 => Stage::Task,
        other => return Err(Error::Unsupported(other)),
    })
}

/// The shader in the file `bytes`, already optimised.
///
/// # Errors
/// When the file can't be used.
pub fn compile(bytes: &[u8], options: &Options<'_>) -> Result<Shader, Error> {
    let container = Container::read(bytes)?;
    let part = container
        .part(b"DXIL")
        .or_else(|| container.part(b"ILDB"))
        .ok_or(Error::NoProgram)?;
    let (kind, bitcode) = program(part).ok_or(Error::Malformed)?;
    compile_bitcode(kind, bitcode, options)
}

fn compile_bitcode(kind: u32, bitcode: &[u8], options: &Options<'_>) -> Result<Shader, Error> {
    let module = Module::read(bitcode, &["dx.precise"]).map_err(LowerError::from)?;
    let entry = EntryPoint::find(&module, options.entry).ok_or(Error::NoProgram)?;
    let mut execution = crate::ir::Execution::default();
    let properties = entry.properties(&module, &mut execution);
    let stage = stage_of(match kind {
        LIBRARY => properties.kind.ok_or(Error::Malformed)?,
        kind => kind,
    })?;
    let mut builder = Builder::new(Shader::new(stage));
    let shader = builder.shader_mut();
    shader.execution = execution;
    shader.payload_bytes = properties.payload_bytes.unwrap_or(0);
    let keeps_small = module
        .attributes
        .iter()
        .any(|(name, value)| name == "fp32-denorm-mode" && value == "preserve");
    shader.floats.flush_small_32 = !keeps_small;
    shader.floats.keep_small_32 = keeps_small;
    shader.floats.keep_small_others = true;
    shader.floats.keep_special = true;
    let used = Used::find(&module);
    let ranges = entry::ranges(&module)?;
    let mut language = Dxil {
        stage,
        options,
        has_ordered_views: ranges.iter().any(|range| range.is_ordered),
        ranges,
        inputs: entry.signature(&module, Side::Input)?,
        outputs: entry.signature(&module, Side::Output)?,
        whole: entry.signature(&module, Side::Whole)?,
        streams: Vec::new(),
        output_cells: Local(0),
        whole_cells: Local(0),
        per_vertex: used.per_vertex,
        query_flags: Vec::new(),
        payloads: BTreeMap::new(),
        sample_places: None,
    };
    language.declare(&mut builder)?;
    let mut lower = Lower::new(&module, language);
    lower.declare_variables(&mut builder)?;
    if let Some(function) = entry.function {
        let arguments = arguments(&mut builder, lower.parameters(function).len());
        lower.run(&mut builder, function, arguments)?;
    } else {
        lower.language.hand_control_points_on(&mut builder);
    }
    if let Some(function) = properties.patch_function {
        lower.language.write_all_outputs(&mut builder, 0);
        if used.reads_control_points {
            builder.effect(Kind::Barrier {
                execution: Some(Scope::Workgroup),
                memory: Scope::Workgroup,
                ordered: Ordered {
                    outputs: true,
                    ..Ordered::default()
                },
            });
        }
        let number = builder.system(SystemValue::InvocationId);
        let zero = builder.integer(0);
        let is_first = builder.alu(Alu::IEqual, &[number, zero]);
        builder.begin_if(is_first);
        lower.run(&mut builder, function, Vec::new())?;
        let (most, rounds) = (properties.most_factor, properties.rounds_factors);
        write_outputs(
            &mut builder,
            &Dxil::registers(&lower.language.whole, 0),
            lower.language.whole_cells,
            None,
            &mut |builder, of, value| kept_factor(builder, of, value, most, rounds),
        );
        builder.end();
    }
    let is_ordered = stage == Stage::Fragment && lower.language.has_ordered_views;
    if is_ordered {
        builder.effect(Kind::OrderedPart { is_start: false });
    }
    if matches!(
        stage,
        Stage::Vertex | Stage::TessellationEvaluation | Stage::Fragment
    ) {
        lower.language.write_all_outputs(&mut builder, 0);
    }
    let mut shader = builder.finish();
    if is_ordered {
        shader.execution.ordered_fragments = true;
        let start = Operation::effect(Kind::OrderedPart { is_start: true });
        shader.body.operations.insert(0, start);
    }
    repair_scopes(&mut shader);
    optimise(&mut shader);
    Ok(shader)
}

/// What the parameters of a ray tracing shader point to: what it was handed, then the hit's
/// attributes.
fn arguments(builder: &mut Builder, count: usize) -> Vec<Meaning<Object>> {
    [Space::RayPayload, Space::HitAttribute]
        .into_iter()
        .take(count)
        .map(|space| memory(builder, space))
        .collect()
}

fn memory(builder: &mut Builder, space: Space) -> Meaning<Object> {
    Meaning::Pointer(Pointer::Memory {
        space,
        address: builder.integer(0),
        access: Access::default(),
    })
}

/// What has to be known about the whole module before its first function is written.
#[derive(Debug, Default)]
struct Used {
    reads_control_points: bool,
    per_vertex: BTreeSet<u32>,
}

impl Used {
    fn find(module: &Module) -> Self {
        const LOAD_OUTPUT_CONTROL_POINT: u64 = 103;
        const ATTRIBUTE_AT_VERTEX: u64 = 137;
        let mut used = Self::default();
        for function in &module.functions {
            for step in function.blocks.iter().flatten() {
                let Instruction::Call {
                    function: called,
                    arguments,
                    ..
                } = &step.instruction
                else {
                    continue;
                };
                let is_ours = matches!(
                    module.globals.get(*called as usize),
                    Some(&Global::Function(place))
                        if module.functions[place].name.starts_with("dx.op.")
                );
                let argument = |index: usize| {
                    let &number = arguments.get(index)?;
                    constant_bits(module, function, number)
                };
                match argument(0) {
                    Some(LOAD_OUTPUT_CONTROL_POINT) if is_ours => used.reads_control_points = true,
                    Some(ATTRIBUTE_AT_VERTEX) if is_ours => {
                        used.per_vertex
                            .extend(argument(1).map(|element| element as u32));
                    }
                    _ => {}
                }
            }
        }
        used
    }
}

/// The bits of the constant number `function` knows as `number`.
fn constant_bits(module: &Module, function: &Function, number: u32) -> Option<u64> {
    let Some(own) = (number as usize).checked_sub(module.globals.len()) else {
        return module.bits(number);
    };
    match function
        .constants
        .get(own.checked_sub(function.parameters.len())?)?
    {
        (_, Constant::Bits(bits)) => Some(*bits),
        (_, Constant::Null) => Some(0),
        _ => None,
    }
}

impl Dxil<'_> {
    /// Writes what the shader put into the outputs of a stream.
    fn write_all_outputs(&self, builder: &mut Builder, stream: usize) {
        let vertex = match self.stage {
            Stage::TessellationControl => Some(builder.system(SystemValue::InvocationId)),
            _ => None,
        };
        let Some(registers) = self.streams.get(stream) else {
            return;
        };
        write_outputs(
            builder,
            registers,
            self.output_cells,
            vertex,
            &mut |_, _, value| value,
        );
    }

    /// Copies each input of the invocation's control point to the output of the same semantic.
    fn hand_control_points_on(&self, builder: &mut Builder) {
        let vertex = Some(builder.system(SystemValue::InvocationId));
        for output in &self.outputs {
            let Some(input) = self
                .inputs
                .iter()
                .find(|input| input.name == output.name && input.numbers == output.numbers)
            else {
                continue;
            };
            for place in 0..4 * output.rows {
                let (row, column) = (place / 4, (place % 4) as u8);
                let Some(Cell::Slot { slot, component }) = input.cell(row, column) else {
                    continue;
                };
                let kind = Kind::ReadInput {
                    slot,
                    component,
                    index: None,
                    vertex,
                    place: InputPlace::Declared,
                };
                let value = builder.one(kind, Width::W32);
                let index = builder.integer(4 * output.first_row + place);
                builder.write_local(self.output_cells, index, value);
            }
        }
    }
}

impl Language for Dxil<'_> {
    type Object = Object;

    fn takes_memory(_: &str) -> bool {
        false
    }

    fn variable(lower: &mut Lower<'_, Self>, number: u32, _: &Variable) -> Option<Object> {
        let range = lower
            .language
            .ranges
            .iter()
            .position(|range| range.variable == Some(number))?;
        Some(Object::Variable { range, index: None })
    }

    fn element(
        lower: &mut Lower<'_, Self>,
        builder: &mut Builder,
        object: &Object,
        base: u32,
        indices: &[u32],
    ) -> Result<Object, LowerError> {
        let &Object::Variable { range, mut index } = object else {
            return Err(LowerError::Malformed);
        };
        let mut of = base;
        for &place in indices.get(1..).unwrap_or(&[]) {
            let Some(&Type::Array { element, .. }) = lower.module.of(of) else {
                return Err(LowerError::Malformed);
            };
            of = element;
            let place = lower.single(builder, place)?;
            let place = as_index(builder, place, Width::W32);
            let more = builder.imul_constant(place, resource_count(lower.module, of));
            index = Some(match index {
                Some(index) => builder.iadd(index, more),
                None => more,
            });
        }
        Ok(Object::Variable { range, index })
    }

    fn call(lower: &mut Lower<'_, Self>, builder: &mut Builder, call: &Call<'_>) -> Given<Object> {
        if call.name.starts_with("llvm.") {
            return Ok(None);
        }
        if !call.name.starts_with("dx.op.") {
            return Err(LowerError::Malformed);
        }
        let &operation = call.arguments.first().ok_or(LowerError::Malformed)?;
        let operation = lower.known(operation)? as u32;
        let was_exact = builder.set_exact(call.marks.kinds & PRECISE != 0);
        let given = lower.operation(builder, operation, call);
        builder.set_exact(was_exact);
        given
    }
}

/// How many resources an array of arrays has, or 1 for one.
fn resource_count(module: &Module, mut of: u32) -> u32 {
    const MOST_DEPTH: usize = 16;
    let mut whole = 1u32;
    for _ in 0..MOST_DEPTH {
        let Some(&Type::Array { element, count }) = module.of(of) else {
            break;
        };
        whole = whole.wrapping_mul(count as u32);
        of = element;
    }
    whole
}

impl Lower<'_, Dxil<'_>> {
    fn operation(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Given<Object> {
        let values = match operation {
            4 | 5 | 87..=89 | 103 | 104 | 106 | 137 | 171 | 172 => {
                self.varying(builder, operation, call)?
            }
            6..=56 | 101 | 102 | 124..=134 | 162..=164 | 219 | 220 | 309..=311 => {
                self.arithmetic(builder, operation, call)?
            }
            57 | 160 | 216..=218 => {
                let handle = self.handle_operation(builder, operation, call)?;
                return Ok(Some(Meaning::Object(Object::Handle(handle))));
            }
            60..=65 | 73 | 74 | 81 | 223 | 224 | 254 | 255 => {
                self.sampling(builder, operation, call)?
            }
            58 | 59 | 66..=72 | 75..=79 | 139 | 140 | 225 | 303 | 304 => {
                self.resource(builder, operation, call)?
            }
            110..=123 | 135 | 136 | 165..=167 | 222 => self.wave(builder, operation, call)?,
            141..=159 | 161 | 178..=215 | 258 => self.ray(builder, operation, call)?,
            170 => return Ok(Some(memory(builder, Space::TaskPayload))),
            _ => self.pipeline(builder, operation, call)?,
        };
        Ok(call.number.map(|_| Meaning::Values(values.into())))
    }

    /// The number of argument `index`, counted from the operation's own number.
    fn argument(call: &Call<'_>, index: usize) -> Result<u32, LowerError> {
        call.arguments
            .get(index)
            .copied()
            .ok_or(LowerError::Malformed)
    }

    /// The only number argument `index` is.
    fn scalar(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        index: usize,
    ) -> Result<Value, LowerError> {
        self.single(builder, Self::argument(call, index)?)
    }

    /// The same, or nothing when the shader leaves it open.
    fn said(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        index: usize,
    ) -> Result<Option<Value>, LowerError> {
        match self.is_undefined(Self::argument(call, index)?) {
            true => Ok(None),
            false => self.scalar(builder, call, index).map(Some),
        }
    }

    /// An integer argument as 32 bits.
    fn integer(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        index: usize,
    ) -> Result<Value, LowerError> {
        let value = self.scalar(builder, call, index)?;
        Ok(as_index(builder, value, Width::W32))
    }

    /// The bits of an argument that is a constant.
    fn fixed(&self, call: &Call<'_>, index: usize) -> Result<u32, LowerError> {
        Ok(self.known(Self::argument(call, index)?)? as u32)
    }

    /// Whether the numbers a type is made of are floats.
    fn is_float(&self, mut of: u32) -> bool {
        loop {
            of = match self.module.of(of) {
                Some(Type::Float(_)) => return true,
                Some(&(Type::Array { element, .. } | Type::Vector { element, .. })) => element,
                Some(Type::Struct { fields, .. }) => match fields.first() {
                    Some(&first) => first,
                    None => return false,
                },
                _ => return false,
            };
        }
    }
}

/// `value` with `width` bits, by what its bits are.
fn resized(
    builder: &mut Builder,
    value: Value,
    width: Width,
    is_float: bool,
    is_signed: bool,
) -> Value {
    if builder.width(value) == width {
        return value;
    }
    let alu = match (is_float, is_signed) {
        (true, _) => Alu::FToF,
        (false, true) => Alu::SToS,
        (false, false) => Alu::UToU,
    };
    builder.alu_to(alu, &[value], width)
}
