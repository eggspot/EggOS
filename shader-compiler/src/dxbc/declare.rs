//! What a program declares before its code: registers, resources, memory and how it is run.

use super::container::{ComponentKind, Element};
use super::tokens::{Instruction, Operand, file, op};
use super::{Error, Phase, PhaseKind, Translator, sixteenths};
use crate::builder::Builder;
use crate::ir::{
    Access, Capture, DepthPromise, Dimension, ImageShape, Interpolation, Local, Number, Sampling,
    Slot, Spacing, Stage, Topology, Varying, Width, slot,
};
use alloc::vec::Vec;

/// The most registers a signature has, and slots a program has of its own.
const MOST_REGISTERS: u32 = 64;
const MOST_TEMPS: u32 = 4096;
const MOST_SHARED_BYTES: u32 = 1 << 20;
const MOST_INSTANCES: u32 = 32;

/// The meanings `D3D_NAME` and the tokens number alike.
pub(crate) mod name {
    pub const POSITION: u32 = 1;
    pub const CLIP_DISTANCE: u32 = 2;
    pub const CULL_DISTANCE: u32 = 3;
}

/// A value the pipeline gives where a program reads a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Given {
    /// A component of the fragment's place; the last is `w` itself.
    Position(u8),
    VertexId,
    InstanceId,
    PrimitiveId,
    IsFrontFace,
    SampleIndex,
    Barycentric(u8),
    /// The same, straight across the screen.
    LinearBarycentric(u8),
    ShadingRate,
}

/// Where one component of an input or output register is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cell {
    Slot { slot: Slot, component: u8 },
    Given(Given),
}

/// The registers of one signature.
#[derive(Debug, Clone, Default)]
pub(crate) struct Registers {
    cells: Vec<[Option<Cell>; 4]>,
}

impl Registers {
    pub fn get(&self, register: u32, component: u8) -> Option<Cell> {
        self.cells.get(register as usize)?[usize::from(component & 3)]
    }

    pub fn set(&mut self, register: u32, component: u8, cell: Cell) {
        let register = register as usize;
        if self.cells.len() <= register {
            self.cells.resize(register + 1, [None; 4]);
        }
        self.cells[register][usize::from(component & 3)] = Some(cell);
    }

    pub fn count(&self) -> u32 {
        crate::ir::number(self.cells.len())
    }

    /// Every component that is somewhere, in order: its register, its place there and its cell.
    pub fn iter(&self) -> impl Iterator<Item = (u32, u8, Cell)> + '_ {
        (0..).zip(&self.cells).flat_map(|(register, cells)| {
            (0..)
                .zip(cells)
                .filter_map(move |(component, &cell)| cell.map(|cell| (register, component, cell)))
        })
    }
}

/// What a resource register is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResourceKind {
    Image(ImageShape, Number),
    Raw,
    /// The bytes from one element to the next.
    Structured(u32),
    /// Constants or a sampler.
    Plain,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Declared {
    pub set: u32,
    pub binding: u32,
    /// Whether the register is an array of more than one.
    pub is_array: bool,
    pub kind: ResourceKind,
    pub access: Access,
    pub is_ordered: bool,
}

/// A block of the thread group's memory.
#[derive(Debug, Clone, Copy)]
pub(super) struct SharedBlock {
    pub base: u32,
    /// The bytes from one element to the next; `None` for plain bytes.
    pub stride: Option<u32>,
}

/// The slot and component of a tessellation factor, numbered as the tokens do from 11 on.
pub(crate) fn tessellation_factor(name: u32) -> Option<(Slot, u8)> {
    Some(match name {
        11..=14 => (slot::TESS_LEVEL_OUTER, (name - 11) as u8),
        15 | 16 => (slot::TESS_LEVEL_INNER, (name - 15) as u8),
        17..=19 => (slot::TESS_LEVEL_OUTER, (name - 17) as u8),
        20 => (slot::TESS_LEVEL_INNER, 0),
        21 => (slot::TESS_LEVEL_OUTER, 1),
        22 => (slot::TESS_LEVEL_OUTER, 0),
        _ => return None,
    })
}

/// How many clip or cull distances come before `component` of `register` in a signature.
pub(crate) fn distance_number(
    signature: &[Element],
    name: u32,
    stream: u32,
    register: u32,
    component: u8,
) -> u8 {
    let mut number = 0;
    for element in signature
        .iter()
        .filter(|element| element.system == name && element.stream == stream)
    {
        if element.register == register && element.mask & 1 << component != 0 {
            let below = element.mask & ((1 << component) - 1);
            return (number + below.count_ones() as u8) & 7;
        }
        number += element.mask.count_ones() as u8;
    }
    component
}

/// Adds the run of components `mask` of a slot to a list of varyings.
pub(crate) fn add_varying(varyings: &mut Vec<Varying>, new: Varying) {
    match varyings.iter_mut().find(|before| {
        Varying {
            components: new.components,
            ..**before
        } == new
    }) {
        Some(before) => before.components |= new.components,
        None => varyings.push(new),
    }
}

/// How an interpolation mode of the tokens takes a value.
pub(crate) fn interpolation(mode: u32) -> (Interpolation, Sampling) {
    match mode {
        1 => (Interpolation::Flat, Sampling::Centre),
        3 => (Interpolation::Smooth, Sampling::Centroid),
        4 => (Interpolation::Linear, Sampling::Centre),
        5 => (Interpolation::Linear, Sampling::Centroid),
        6 => (Interpolation::Smooth, Sampling::Sample),
        7 => (Interpolation::Linear, Sampling::Sample),
        _ => (Interpolation::Smooth, Sampling::Centre),
    }
}

/// The shape of an image, by the number the tokens and DXIL's oldest tables give it.
fn image_shape(dimension: u32) -> Option<ImageShape> {
    let (dimension, arrayed, multisampled) = match dimension {
        1 => (Dimension::Buffer, false, false),
        2 => (Dimension::One, false, false),
        3 => (Dimension::Two, false, false),
        4 => (Dimension::Two, false, true),
        5 => (Dimension::Three, false, false),
        6 => (Dimension::Cube, false, false),
        7 => (Dimension::One, true, false),
        8 => (Dimension::Two, true, false),
        9 => (Dimension::Two, true, true),
        10 => (Dimension::Cube, true, false),
        _ => return None,
    };
    Some(ImageShape {
        dimension,
        arrayed,
        multisampled,
    })
}

/// Which signature a declaration belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Input,
    Output,
    Patch,
}

impl Translator<'_> {
    pub(super) fn declare_all(&mut self, builder: &mut Builder) -> Result<(), Error> {
        let program = self.program;
        for (at, instruction) in program.instructions.iter().enumerate() {
            match instruction.opcode {
                op::CONTROL_POINT_PHASE | op::FORK_PHASE | op::JOIN_PHASE => {
                    self.phases.push(Phase {
                        kind: match instruction.opcode {
                            op::CONTROL_POINT_PHASE => PhaseKind::ControlPoint,
                            op::FORK_PHASE => PhaseKind::Fork,
                            _ => PhaseKind::Join,
                        },
                        first: at + 1,
                        instances: 1,
                    });
                }
                op::LABEL => {
                    let label = instruction.reader().operand()?;
                    self.labels.insert((label.file, label.number()?), at + 1);
                }
                op::CUSTOMDATA if instruction.controls >> 11 == 3 => {
                    let bytes: Vec<u8> = instruction
                        .words
                        .iter()
                        .flat_map(|word| word.to_le_bytes())
                        .collect();
                    self.immediate_constants = self.constant_data(builder, &bytes);
                }
                88..=106 | 143 | 145..=162 | 206 => self.declare(builder, instruction)?,
                _ => {}
            }
        }
        self.allocate(builder);
        self.capture(builder);
        Ok(())
    }

    /// Gives the registers that are written before they leave a place of their own.
    fn allocate(&mut self, builder: &mut Builder) {
        let outputs = self.outputs.iter().map(Registers::count).max().unwrap_or(0);
        let mut cells = |count: u32| builder.local(Width::W32, 4 * count.max(1));
        self.temps = cells(self.temp_count);
        self.output_cells = cells(outputs);
        self.patch_cells = cells(self.patch.count());
        self.special_cells = cells(1);
    }

    /// Appends `bytes` to the shader's own data; where they start.
    pub(super) fn constant_data(&mut self, builder: &mut Builder, bytes: &[u8]) -> u32 {
        let data = &mut builder.shader_mut().constant_data;
        let first = crate::ir::number(data.len());
        data.extend_from_slice(bytes);
        first
    }

    fn capture(&mut self, builder: &mut Builder) {
        for wanted in self.options.captures {
            let Some(registers) = self.outputs.get(usize::from(wanted.stream)) else {
                continue;
            };
            for place in 0..wanted.components {
                let cell = registers.get(wanted.register, wanted.component + place);
                if let Some(Cell::Slot { slot, component }) = cell {
                    builder.shader_mut().captures.push(Capture {
                        slot,
                        component,
                        components: 1,
                        buffer: wanted.buffer,
                        offset: wanted.offset + 4 * u32::from(place),
                        stream: wanted.stream,
                    });
                }
            }
        }
        if !self.options.captures.is_empty() {
            builder.shader_mut().capture_strides = self.options.capture_strides;
        }
    }

    fn is_patch_phase(&self) -> bool {
        self.phases
            .last()
            .is_some_and(|phase| phase.kind != PhaseKind::ControlPoint)
    }

    fn declare(&mut self, builder: &mut Builder, given: &Instruction<'_>) -> Result<(), Error> {
        let mut reader = given.reader();
        match given.opcode {
            88 | 161 | 162 | 156..=158 => self.declare_resource(given)?,
            89 | 90 => {
                let operand = reader.operand()?;
                let (id, declared) = self.place_of(
                    &operand,
                    || reader.rest().last().copied(),
                    ResourceKind::Plain,
                )?;
                match given.opcode {
                    89 => self.constants.insert(id, declared),
                    _ => self.samplers.insert(id, declared),
                };
            }
            91 => {
                let operand = reader.operand()?;
                let count = reader.word()?;
                self.declare_range(builder, &operand, count);
            }
            92 => {
                builder.shader_mut().execution.output = match given.control(11, 7) {
                    1 => Topology::Points,
                    3 => Topology::LineStrip,
                    5 => Topology::TriangleStrip,
                    other => return Err(Error::Unsupported(other)),
                };
            }
            93 => {
                builder.shader_mut().execution.input = match given.control(11, 6) {
                    1 => Topology::Points,
                    2 => Topology::Lines,
                    3 => Topology::Triangles,
                    6 => Topology::LinesAdjacency,
                    7 => Topology::TrianglesAdjacency,
                    other => return Err(Error::Unsupported(other)),
                };
            }
            94 => builder.shader_mut().execution.vertices = reader.word()?,
            95..=100 => {
                let operand = reader.operand()?;
                let meaning = match given.opcode {
                    95 | 98 => 0,
                    _ => reader.word()? & 0xffff,
                };
                let mode = match given.opcode {
                    98..=100 => given.control(11, 4),
                    _ => 0,
                };
                self.declare_input(builder, &operand, meaning, mode)?;
            }
            101..=103 => {
                let operand = reader.operand()?;
                let meaning = match given.opcode {
                    101 => 0,
                    _ => reader.word()? & 0xffff,
                };
                self.declare_output(builder, &operand, meaning)?;
            }
            104 => {
                let count = reader.word()?;
                if count > MOST_TEMPS {
                    return Err(Error::TooLarge);
                }
                self.temp_count = self.temp_count.max(count);
            }
            105 => {
                let (number, count) = (reader.word()?, reader.word()?);
                if count > MOST_TEMPS {
                    return Err(Error::TooLarge);
                }
                let length = 4 * count.max(1);
                let local = *self
                    .indexable
                    .entry(number)
                    .or_insert_with(|| builder.local(Width::W32, length));
                let array = &mut builder.shader_mut().locals[local.0 as usize];
                array.length = array.length.max(length);
            }
            106 => {
                self.may_refactor = given.control(11, 1) != 0;
                if given.control(13, 1) != 0 {
                    builder.shader_mut().execution.early_tests = true;
                }
            }
            143 => self.stream = (reader.operand()?.number()? & 3) as usize,
            145 => {
                let table = reader.word()?;
                reader.word()?;
                self.function_tables.insert(table, reader.rest().to_vec());
            }
            147 | 146 => {}
            148 => builder.shader_mut().execution.vertices = given.control(11, 6),
            149 => {
                builder.shader_mut().execution.input = match given.control(11, 2) {
                    1 => Topology::Isolines,
                    3 => Topology::Quads,
                    _ => Topology::Triangles,
                };
            }
            150 => {
                let partitioning = given.control(11, 3);
                self.rounds_factors = partitioning == 2;
                builder.shader_mut().execution.spacing = match partitioning {
                    3 => Spacing::FractionalOdd,
                    4 => Spacing::FractionalEven,
                    _ => Spacing::Equal,
                };
            }
            151 => {
                let execution = &mut builder.shader_mut().execution;
                execution.point_mode = given.control(11, 3) == 1;
                execution.clockwise = given.control(11, 3) == 3;
            }
            152 => self.most_factor = Some(reader.word()?),
            153 | 154 => {
                let instances = reader.word()?;
                if instances > MOST_INSTANCES {
                    return Err(Error::TooLarge);
                }
                if let Some(phase) = self.phases.last_mut() {
                    phase.instances = instances;
                }
            }
            155 => {
                let size = [reader.word()?, reader.word()?, reader.word()?];
                builder.shader_mut().execution.workgroup = size;
            }
            159 | 160 => {
                let number = reader.operand()?.number()?;
                let first = reader.word()?;
                let (stride, bytes) = match given.opcode {
                    159 => (None, first),
                    _ => (Some(first), first.saturating_mul(reader.word()?)),
                };
                let shared = &mut builder.shader_mut().shared_bytes;
                let base = *shared;
                *shared = base.saturating_add(bytes).next_multiple_of(4);
                if *shared > MOST_SHARED_BYTES {
                    return Err(Error::TooLarge);
                }
                self.shared.insert(number, SharedBlock { base, stride });
            }
            206 => builder.shader_mut().execution.invocations = reader.word()?,
            _ => {}
        }
        Ok(())
    }

    /// The register a resource declaration names, and where it is bound.
    fn place_of(
        &self,
        operand: &Operand,
        space: impl FnOnce() -> Option<u32>,
        kind: ResourceKind,
    ) -> Result<(u32, Declared), Error> {
        let id = operand.number()?;
        let mut declared = Declared {
            set: 0,
            binding: id,
            is_array: false,
            kind,
            access: Access::default(),
            is_ordered: false,
        };
        if self.has_spaces() {
            let [_, low, high] = &operand.indices[..] else {
                return Err(Error::Malformed);
            };
            declared.set = space().ok_or(Error::Malformed)?;
            declared.binding = low.base;
            declared.is_array = high.base > low.base;
        }
        Ok((id, declared))
    }

    fn declare_resource(&mut self, given: &Instruction<'_>) -> Result<(), Error> {
        let mut reader = given.reader();
        let operand = reader.operand()?;
        let kind = match given.opcode {
            88 | 156 => {
                let number = match reader.word()? & 15 {
                    3 => Number::Signed,
                    4 => Number::Unsigned,
                    _ => Number::Float,
                };
                let shape = image_shape(given.control(11, 5)).ok_or(Error::Malformed)?;
                ResourceKind::Image(shape, number)
            }
            157 | 161 => ResourceKind::Raw,
            _ => ResourceKind::Structured(reader.word()?),
        };
        let (id, mut declared) = self.place_of(&operand, || reader.word().ok(), kind)?;
        if matches!(given.opcode, 156..=158) {
            declared.access.coherent = given.control(16, 1) != 0;
            declared.is_ordered = given.control(17, 1) != 0;
            self.views.insert(id, declared);
        } else {
            self.textures.insert(id, declared);
        }
        Ok(())
    }

    fn declare_input(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        meaning: u32,
        mode: u32,
    ) -> Result<(), Error> {
        let is_patch = operand.file == file::PATCH_CONSTANT;
        if !matches!(
            operand.file,
            file::INPUT | file::INPUT_CONTROL_POINT | file::PATCH_CONSTANT
        ) || is_patch && self.stage == Stage::TessellationControl
        {
            return Ok(());
        }
        let register = operand.indices.last().ok_or(Error::Malformed)?.base;
        let side = match is_patch {
            true => Side::Patch,
            false => Side::Input,
        };
        self.declare_cells(builder, side, register, &operand.written(), meaning, mode)
    }

    fn declare_output(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        meaning: u32,
    ) -> Result<(), Error> {
        let shader = builder.shader_mut();
        let single = |slot: Slot, float: bool| Varying {
            float,
            interpolation: Interpolation::Flat,
            ..Varying::float(slot, 1)
        };
        match operand.file {
            file::OUTPUT => {
                let side = match self.is_patch_phase() {
                    true => Side::Patch,
                    false => Side::Output,
                };
                let register = operand.indices.last().ok_or(Error::Malformed)?.base;
                return self.declare_cells(builder, side, register, &operand.written(), meaning, 0);
            }
            file::OUTPUT_DEPTH | file::OUTPUT_DEPTH_GREATER | file::OUTPUT_DEPTH_LESS => {
                shader.execution.depth = match operand.file {
                    file::OUTPUT_DEPTH_GREATER => DepthPromise::Greater,
                    file::OUTPUT_DEPTH_LESS => DepthPromise::Less,
                    _ => DepthPromise::Any,
                };
                shader.outputs.push(single(slot::FRAGMENT_DEPTH, true));
                self.special[0] = true;
            }
            file::OUTPUT_COVERAGE => {
                shader.outputs.push(single(slot::SAMPLE_MASK, false));
                self.special[1] = true;
            }
            file::OUTPUT_STENCIL => {
                shader.outputs.push(single(slot::FRAGMENT_STENCIL, false));
                self.special[2] = true;
            }
            _ => {}
        }
        Ok(())
    }

    /// Where a component with a meaning to the pipeline is.
    fn cell(&self, side: Side, register: u32, component: u8, meaning: u32) -> Result<Cell, Error> {
        let is_input = side == Side::Input;
        let is_fragment_input = is_input && self.stage == Stage::Fragment;
        let slot = |slot: Slot, component: u8| Ok(Cell::Slot { slot, component });
        match meaning {
            0 => match (side, self.stage) {
                (Side::Patch, _) => slot(slot::FIRST_PATCH + register as Slot, component),
                (Side::Output, Stage::Fragment) if register == 1 && self.options.is_dual_source => {
                    slot(slot::SECOND_COLOUR, component)
                }
                _ => slot(register as Slot, component),
            },
            name::POSITION if is_fragment_input => Ok(Cell::Given(Given::Position(component))),
            name::POSITION => slot(slot::POSITION, component),
            name::CLIP_DISTANCE | name::CULL_DISTANCE => {
                let (signature, stream) = match is_input {
                    true => (&self.signatures.inputs, 0),
                    false => (&self.signatures.outputs, self.stream as u32),
                };
                let number = distance_number(signature, meaning, stream, register, component);
                let first = match meaning {
                    name::CLIP_DISTANCE => slot::CLIP_DISTANCE,
                    _ => slot::CULL_DISTANCE,
                };
                slot(first + Slot::from(number / 4), number % 4)
            }
            4 => slot(slot::LAYER, 0),
            5 => slot(slot::VIEWPORT, 0),
            6 if is_input => Ok(Cell::Given(Given::VertexId)),
            7 if is_input => Ok(Cell::Given(Given::PrimitiveId)),
            7 => slot(slot::PRIMITIVE_ID, 0),
            8 if is_input => Ok(Cell::Given(Given::InstanceId)),
            9 if is_input => Ok(Cell::Given(Given::IsFrontFace)),
            10 if is_input => Ok(Cell::Given(Given::SampleIndex)),
            23 if is_input => Ok(Cell::Given(Given::Barycentric(component))),
            24 if is_input => Ok(Cell::Given(Given::ShadingRate)),
            24 => slot(slot::SHADING_RATE, 0),
            _ => match tessellation_factor(meaning) {
                Some((slot, component)) => Ok(Cell::Slot { slot, component }),
                None => Err(Error::Unsupported(meaning)),
            },
        }
    }

    fn declare_cells(
        &mut self,
        builder: &mut Builder,
        side: Side,
        register: u32,
        components: &[u8],
        meaning: u32,
        mode: u32,
    ) -> Result<(), Error> {
        if register >= MOST_REGISTERS {
            return Err(Error::Malformed);
        }
        let is_written = match side {
            Side::Input => false,
            Side::Output => true,
            Side::Patch => self.stage == Stage::TessellationControl,
        };
        for &component in components {
            let cell = self.cell(side, register, component, meaning)?;
            let (registers, signature) = match side {
                Side::Input => (&mut self.inputs, &self.signatures.inputs),
                Side::Output => (&mut self.outputs[self.stream], &self.signatures.outputs),
                Side::Patch => (&mut self.patch, &self.signatures.patch),
            };
            registers.set(register, component, cell);
            let Cell::Slot {
                slot,
                component: place,
            } = cell
            else {
                if cell == Cell::Given(Given::SampleIndex) {
                    builder.shader_mut().execution.per_sample = true;
                }
                continue;
            };
            let kind = signature
                .iter()
                .find(|element| {
                    element.register == register
                        && element.mask & 1 << component != 0
                        && (side != Side::Output || element.stream == self.stream as u32)
                })
                .map_or(ComponentKind::Float, |element| element.kind);
            let is_float = kind == ComponentKind::Float;
            let (interpolation, sampling) = interpolation(mode);
            let varying = Varying {
                interpolation: match is_float {
                    true => interpolation,
                    false => Interpolation::Flat,
                },
                sampling,
                signed: kind == ComponentKind::Signed,
                float: is_float,
                ..Varying::float(slot, 1 << place)
            };
            let shader = builder.shader_mut();
            add_varying(
                match is_written {
                    true => &mut shader.outputs,
                    false => &mut shader.inputs,
                },
                varying,
            );
        }
        Ok(())
    }

    /// Notes that an index reaches `count` registers from the one `operand` names on.
    fn declare_range(&mut self, builder: &mut Builder, operand: &Operand, count: u32) {
        let registers = match operand.file {
            file::INPUT | file::INPUT_CONTROL_POINT => &self.inputs,
            file::PATCH_CONSTANT => &self.patch,
            _ => return,
        };
        let Some(first) = operand.indices.last() else {
            return;
        };
        let end = first.base.saturating_add(count).min(registers.count());
        let slots: Vec<Slot> = (first.base..end)
            .flat_map(|register| (0..4).filter_map(move |place| registers.get(register, place)))
            .filter_map(|cell| match cell {
                Cell::Slot { slot, .. } => Some(slot),
                Cell::Given(_) => None,
            })
            .collect();
        let Some(&last) = slots.iter().max() else {
            return;
        };
        for varying in &mut builder.shader_mut().inputs {
            if slots.contains(&varying.slot) {
                varying.slots = varying.slots.max(last - varying.slot + 1);
            }
        }
    }

    /// Declares every element of the input signature on both sides, for a hull shader that
    /// hands its control points on as they are.
    pub(super) fn declare_as_signed(&mut self, builder: &mut Builder) -> Result<(), Error> {
        let elements = self.signatures.inputs.clone();
        for element in elements {
            if element.register >= MOST_REGISTERS {
                continue;
            }
            let components: Vec<u8> = (0..4)
                .filter(|place| element.mask & 1 << place != 0)
                .collect();
            for side in [Side::Input, Side::Output] {
                let (register, meaning) = (element.register, element.system);
                self.declare_cells(builder, side, register, &components, meaning, 0)?;
            }
        }
        Ok(())
    }

    /// The offset of the standard sample places in the shader's own data: those of one sample,
    /// then of 2, 4, 8 and 16.
    pub(super) fn sample_places(&mut self, builder: &mut Builder) -> u32 {
        if let Some(first) = self.sample_places {
            return first;
        }
        let first = add_sample_places(builder);
        self.sample_places = Some(first);
        first
    }

    pub(super) fn indexable_temp(&self, number: u32) -> Result<Local, Error> {
        self.indexable.get(&number).copied().ok_or(Error::Malformed)
    }
}

/// Appends [`SAMPLE_PLACES`] as floats to the shader's own data; where they start.
pub(crate) fn add_sample_places(builder: &mut Builder) -> u32 {
    let data = &mut builder.shader_mut().constant_data;
    data.resize(data.len().next_multiple_of(8), 0);
    let first = crate::ir::number(data.len());
    data.extend(
        SAMPLE_PLACES
            .iter()
            .flatten()
            .flat_map(|&place| sixteenths(place).to_le_bytes()),
    );
    first
}

/// Direct3D's standard sample places, in sixteenths of a pixel from its centre.
pub(crate) const SAMPLE_PLACES: [[i8; 2]; 31] = [
    [0, 0],
    [4, 4],
    [-4, -4],
    [-2, -6],
    [6, -2],
    [-6, 2],
    [2, 6],
    [1, -3],
    [-1, 3],
    [5, 1],
    [-3, -5],
    [-5, 5],
    [-7, -1],
    [3, 7],
    [7, -7],
    [1, 1],
    [-1, -3],
    [-3, 2],
    [4, -1],
    [-5, -2],
    [2, 5],
    [5, 3],
    [3, -5],
    [-2, 6],
    [0, -7],
    [-4, -6],
    [-6, 4],
    [-8, 0],
    [7, -4],
    [6, 7],
    [-7, -8],
];
