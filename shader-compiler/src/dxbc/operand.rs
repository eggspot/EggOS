//! Reads and writes of registers: every operand becomes 32-bit values, floats and integers alike.

use super::declare::{Cell, Declared, Given, Registers};
use super::tokens::{Index, Operand, file};
use super::{Error, PhaseKind, Translator};
use crate::builder::Builder;
use crate::ir::{
    Access, Alu, BindingClass, Few, InputPlace, Kind, Local, Resource, Space, Stage, SystemValue,
    Value, Width, slot,
};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// A register's number: a constant and what is added to it while the shader runs.
#[derive(Debug, Clone, Copy)]
pub(super) struct Number {
    pub base: u32,
    pub further: Option<Value>,
}

/// All ones for true and zero for false, as Direct3D's comparisons give them.
pub(crate) fn as_mask(builder: &mut Builder, condition: Value) -> Value {
    let [all, none] = [u32::MAX, 0].map(|bits| builder.integer(bits));
    builder.select(condition, all, none)
}

/// The place `component` of register `number` in an array of registers has.
fn cell_index(builder: &mut Builder, number: Number, component: u8) -> Value {
    let place = number.base.wrapping_mul(4).wrapping_add(component.into());
    match number.further {
        Some(further) => {
            let first = builder.imul_constant(further, 4);
            builder.iadd_constant(first, place)
        }
        None => builder.integer(place),
    }
}

/// Reads four-byte components at `places` after `address`, in as few reads as they need.
pub(crate) fn read_words(
    builder: &mut Builder,
    space: Space,
    address: Value,
    places: &[u8],
    access: Access,
) -> Vec<Value> {
    let (Some(&low), Some(&high)) = (places.iter().min(), places.iter().max()) else {
        return Vec::new();
    };
    let address = builder.iadd_constant(address, 4 * u32::from(low));
    let words = builder.several(
        Kind::Read {
            space,
            address,
            alignment: 4,
            access,
        },
        Width::W32,
        usize::from(high - low) + 1,
    );
    places
        .iter()
        .map(|&place| words[usize::from(place - low)])
        .collect()
}

/// What a cell of an input signature holds.
pub(crate) fn given(builder: &mut Builder, given: Given) -> Value {
    let without = |builder: &mut Builder, whole: SystemValue, first: SystemValue| {
        let [whole, first] = [whole, first].map(|value| builder.system(value));
        builder.alu(Alu::ISub, &[whole, first])
    };
    match given {
        Given::Position(3) => {
            let inverse = builder.system(SystemValue::FragmentCoordinate(3));
            builder.alu(Alu::FReciprocal, &[inverse])
        }
        Given::Position(component) => builder.system(SystemValue::FragmentCoordinate(component)),
        Given::VertexId => without(builder, SystemValue::VertexIndex, SystemValue::BaseVertex),
        Given::InstanceId => without(
            builder,
            SystemValue::InstanceIndex,
            SystemValue::BaseInstance,
        ),
        Given::PrimitiveId => builder.system(SystemValue::PrimitiveId),
        Given::IsFrontFace => {
            let is_front = builder.system(SystemValue::FrontFacing);
            as_mask(builder, is_front)
        }
        Given::SampleIndex => builder.system(SystemValue::SampleId),
        Given::Barycentric(component) => builder.system(SystemValue::Barycentric(component)),
        Given::LinearBarycentric(component) => {
            builder.system(SystemValue::BarycentricLinear(component))
        }
        Given::ShadingRate => builder.system(SystemValue::ShadingRate),
    }
}

/// Writes the registers' components that have a slot from the local array `cells`.
pub(crate) fn write_outputs(
    builder: &mut Builder,
    registers: &Registers,
    cells: Local,
    vertex: Option<Value>,
    change: &mut dyn FnMut(&mut Builder, crate::ir::Slot, Value) -> Value,
) {
    let mut run: Option<(crate::ir::Slot, u8, Few)> = None;
    let write = |builder: &mut Builder, (slot, component, values): (_, _, Few)| {
        builder.effect(Kind::WriteOutput {
            slot,
            component,
            index: None,
            vertex,
            values,
        });
    };
    for (register, place, cell) in registers.iter() {
        let Cell::Slot { slot, component } = cell else {
            continue;
        };
        let index = builder.integer(4 * register + u32::from(place));
        let value = builder.read_local(cells, index);
        let value = change(builder, slot, value);
        match &mut run {
            Some((of, first, values))
                if *of == slot
                    && usize::from(*first) + values.as_slice().len() == usize::from(component) =>
            {
                values.push(value);
            }
            _ => {
                if let Some(run) = run.take() {
                    write(builder, run);
                }
                run = Some((slot, component, Few::new(&[value])));
            }
        }
    }
    if let Some(run) = run {
        write(builder, run);
    }
}

impl Translator<'_> {
    pub(super) fn has_spaces(&self) -> bool {
        (self.program.major, self.program.minor) >= (5, 1)
    }

    pub(super) fn number(
        &mut self,
        builder: &mut Builder,
        index: Option<&Index>,
    ) -> Result<Number, Error> {
        let index = index.ok_or(Error::Malformed)?;
        let further = match &index.further {
            Some(operand) => {
                let value = self.read(builder, operand, &[0])?[0];
                match builder.known(value) {
                    Some(known) => {
                        return Ok(Number {
                            base: index.base.wrapping_add(known as u32),
                            further: None,
                        });
                    }
                    None => Some(value),
                }
            }
            None => None,
        };
        Ok(Number {
            base: index.base,
            further,
        })
    }

    /// `number` as one value.
    pub(super) fn whole(builder: &mut Builder, number: Number) -> Value {
        match number.further {
            Some(further) => builder.iadd_constant(further, number.base),
            None => builder.integer(number.base),
        }
    }

    fn read_input(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        component: u8,
        place: InputPlace,
    ) -> Result<Value, Error> {
        let (vertex, index) = match &operand.indices[..] {
            [register] => (None, register),
            [vertex, register] => {
                let vertex = self.number(builder, Some(vertex))?;
                (Some(Self::whole(builder, vertex)), register)
            }
            _ => return Err(Error::Malformed),
        };
        let number = self.number(builder, Some(index))?;
        let registers = match operand.file {
            file::PATCH_CONSTANT => &self.patch,
            file::OUTPUT_CONTROL_POINT => &self.outputs[0],
            _ => &self.inputs,
        };
        Ok(match registers.get(number.base, component) {
            Some(Cell::Slot { slot, component }) => {
                let index = number.further;
                let kind = match operand.file {
                    file::OUTPUT_CONTROL_POINT => Kind::ReadOutput {
                        slot,
                        component,
                        index,
                        vertex,
                    },
                    _ => Kind::ReadInput {
                        slot,
                        component,
                        index,
                        vertex,
                        place,
                    },
                };
                builder.one(kind, Width::W32)
            }
            Some(Cell::Given(value)) => given(builder, value),
            None => builder.integer(0),
        })
    }

    /// An input taken somewhere else in the pixel than declared.
    pub(super) fn read_input_at(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        places: &[u8],
        at: InputPlace,
    ) -> Result<Vec<Value>, Error> {
        places
            .iter()
            .map(|&place| self.read_input(builder, operand, operand.component(place), at))
            .collect()
    }

    /// The resource a register stands for, and how it was declared.
    pub(super) fn resource(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        class: BindingClass,
    ) -> Result<(Resource, Declared), Error> {
        let file: &BTreeMap<u32, Declared> = match class {
            BindingClass::Uniform => &self.constants,
            BindingClass::Sampler => &self.samplers,
            BindingClass::Storage | BindingClass::Counter => &self.views,
            BindingClass::Sampled | BindingClass::AccelerationStructure => &self.textures,
        };
        let first = self.program_number(operand)?;
        let declared = *file.get(&first).ok_or(Error::Malformed)?;
        let index = match self.has_spaces() {
            true => {
                let number = self.number(builder, operand.indices.get(1))?;
                let whole = Self::whole(builder, number);
                let first = builder.integer(declared.binding);
                declared
                    .is_array
                    .then(|| builder.alu(Alu::ISub, &[whole, first]))
            }
            false => self.number(builder, operand.indices.first())?.further,
        };
        let resource = Resource::Binding {
            class,
            set: declared.set,
            binding: declared.binding,
            index,
            divergent: operand.is_divergent,
        };
        Ok((resource, declared))
    }

    /// The register an operand was declared as; one chosen through a class instance is the
    /// first of its file.
    fn program_number(&self, operand: &Operand) -> Result<u32, Error> {
        let index = operand.indices.first().ok_or(Error::Malformed)?;
        match (&index.further, self.has_spaces()) {
            (Some(_), false) => {
                let file = match operand.file {
                    file::CONSTANT_BUFFER => &self.constants,
                    file::RESOURCE => &self.textures,
                    file::UNORDERED_VIEW => &self.views,
                    _ => &self.samplers,
                };
                file.keys().next().copied().ok_or(Error::Malformed)
            }
            _ => Ok(index.base),
        }
    }

    fn read_constants(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        components: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let (resource, _) = self.resource(builder, operand, BindingClass::Uniform)?;
        let number = self.number(builder, operand.indices.last())?;
        let whole = Self::whole(builder, number);
        let address = builder.imul_constant(whole, 16);
        let access = Access {
            constant: true,
            ..Access::default()
        };
        let space = Space::Buffer(resource);
        Ok(read_words(builder, space, address, components, access))
    }

    /// The registers' bits the operand has for `places`.
    pub(super) fn read(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        places: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let components: Vec<u8> = places
            .iter()
            .map(|&place| operand.component(place))
            .collect();
        let from_cells = |builder: &mut Builder, cells: Local, number: Number| -> Vec<Value> {
            components
                .iter()
                .map(|&component| {
                    let index = cell_index(builder, number, component);
                    builder.read_local(cells, index)
                })
                .collect()
        };
        let system = |builder: &mut Builder, value: fn(u8) -> SystemValue| -> Vec<Value> {
            components
                .iter()
                .map(|&component| match component {
                    0..=2 => builder.system(value(component)),
                    _ => builder.integer(0),
                })
                .collect()
        };
        let all = |value: Value| alloc::vec![value; places.len()];
        Ok(match operand.file {
            file::TEMP => {
                let number = self.number(builder, operand.indices.first())?;
                from_cells(builder, self.temps, number)
            }
            file::INDEXABLE_TEMP => {
                let cells = self.indexable_temp(operand.number()?)?;
                let number = self.number(builder, operand.indices.get(1))?;
                from_cells(builder, cells, number)
            }
            file::OUTPUT => {
                let number = self.number(builder, operand.indices.last())?;
                let cells = match self.is_in_patch_phase() {
                    true => self.patch_cells,
                    false => self.output_cells,
                };
                from_cells(builder, cells, number)
            }
            file::PATCH_CONSTANT if self.stage == Stage::TessellationControl => {
                let number = self.number(builder, operand.indices.last())?;
                from_cells(builder, self.patch_cells, number)
            }
            file::INPUT
            | file::INPUT_CONTROL_POINT
            | file::OUTPUT_CONTROL_POINT
            | file::PATCH_CONSTANT => components
                .iter()
                .map(|&component| {
                    self.read_input(builder, operand, component, InputPlace::Declared)
                })
                .collect::<Result<_, _>>()?,
            file::IMMEDIATE32 | file::IMMEDIATE64 => components
                .iter()
                .map(|&component| builder.integer(operand.bits[usize::from(component)]))
                .collect(),
            file::CONSTANT_BUFFER => self.read_constants(builder, operand, &components)?,
            file::IMMEDIATE_CONSTANT_BUFFER => {
                let number = self.number(builder, operand.indices.first())?;
                let whole = Self::whole(builder, number);
                let bytes = builder.imul_constant(whole, 16);
                let address = builder.iadd_constant(bytes, self.immediate_constants);
                let access = Access::default();
                read_words(builder, Space::Constants, address, &components, access)
            }
            file::PRIMITIVE_ID => {
                let value = builder.system(SystemValue::PrimitiveId);
                all(value)
            }
            file::OUTPUT_CONTROL_POINT_ID | file::GEOMETRY_INSTANCE_ID => {
                let value = builder.system(SystemValue::InvocationId);
                all(value)
            }
            file::FORK_INSTANCE_ID | file::JOIN_INSTANCE_ID => {
                let value = builder.integer(self.instance);
                all(value)
            }
            file::DOMAIN_POINT => system(builder, SystemValue::TessCoordinate),
            file::THREAD_ID => components
                .iter()
                .map(|&component| {
                    let axis = component.min(2);
                    let size = builder.shader().execution.workgroup[usize::from(axis)];
                    let group = builder.system(SystemValue::WorkgroupId(axis));
                    let first = builder.imul_constant(group, size);
                    let own = builder.system(SystemValue::LocalInvocationId(axis));
                    builder.iadd(first, own)
                })
                .collect(),
            file::GROUP_ID => system(builder, SystemValue::WorkgroupId),
            file::THREAD_IN_GROUP => system(builder, SystemValue::LocalInvocationId),
            file::THREAD_IN_GROUP_FLAT => {
                let value = builder.system(SystemValue::LocalInvocationIndex);
                all(value)
            }
            file::INPUT_COVERAGE => {
                let value = builder.system(SystemValue::SampleMaskIn);
                all(value)
            }
            file::CYCLE_COUNTER => {
                let halves = builder.several(Kind::ShaderClock, Width::W32, 2);
                components
                    .iter()
                    .map(|&component| halves[usize::from(component & 1)])
                    .collect()
            }
            file::THIS_POINTER => {
                let number = self.number(builder, operand.indices.first())?;
                let class = self
                    .options
                    .classes
                    .get(number.base as usize)
                    .copied()
                    .unwrap_or_default();
                let words = [class.buffer, class.offset, class.texture, class.sampler];
                components
                    .iter()
                    .map(|&component| builder.integer(words[usize::from(component)]))
                    .collect()
            }
            other => return Err(Error::Unsupported(other)),
        })
    }

    /// The operand as floats, with its sign changes made.
    pub(super) fn floats(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        places: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let mut values = self.read(builder, operand, places)?;
        change_signs(builder, operand, &mut values);
        Ok(values)
    }

    /// The operand as integers, negated when it says so.
    pub(super) fn integers(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        places: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let mut values = self.read(builder, operand, places)?;
        for value in &mut values {
            if operand.is_absolute {
                *value = crate::formulas::iabs(builder, *value);
            }
            if operand.is_negated {
                *value = builder.alu(Alu::INeg, &[*value]);
            }
        }
        Ok(values)
    }

    /// The operand as doubles, each of a pair of components: 0 for the first pair, 1 for the
    /// second.
    pub(super) fn doubles(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        pairs: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let places: Vec<u8> = pairs
            .iter()
            .flat_map(|pair| [2 * pair, 2 * pair + 1])
            .collect();
        let halves = self.read(builder, operand, &places)?;
        let mut values: Vec<Value> = halves
            .chunks_exact(2)
            .map(|halves| builder.alu(Alu::Join, halves))
            .collect();
        change_signs(builder, operand, &mut values);
        Ok(values)
    }

    /// Writes one value for each written component of `operand`, in order.
    pub(super) fn write(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        values: &[Value],
    ) -> Result<(), Error> {
        let (cells, number) = match operand.file {
            file::NULL => return Ok(()),
            file::TEMP => {
                let number = self.number(builder, operand.indices.first())?;
                (self.temps, number)
            }
            file::INDEXABLE_TEMP => {
                let cells = self.indexable_temp(operand.number()?)?;
                (cells, self.number(builder, operand.indices.get(1))?)
            }
            file::OUTPUT => {
                let number = self.number(builder, operand.indices.last())?;
                match self.is_in_patch_phase() {
                    true => (self.patch_cells, number),
                    false => (self.output_cells, number),
                }
            }
            file::OUTPUT_DEPTH
            | file::OUTPUT_DEPTH_GREATER
            | file::OUTPUT_DEPTH_LESS
            | file::OUTPUT_COVERAGE
            | file::OUTPUT_STENCIL => {
                let place = match operand.file {
                    file::OUTPUT_COVERAGE => 1,
                    file::OUTPUT_STENCIL => 2,
                    _ => 0,
                };
                if let Some(&value) = values.first() {
                    let index = builder.integer(place);
                    builder.write_local(self.special_cells, index, value);
                }
                return Ok(());
            }
            other => return Err(Error::Unsupported(other)),
        };
        for (component, &value) in operand.written().into_iter().zip(values) {
            let index = cell_index(builder, number, component);
            builder.write_local(cells, index, value);
        }
        Ok(())
    }

    /// Writes doubles to pairs of components.
    pub(super) fn write_doubles(
        &mut self,
        builder: &mut Builder,
        operand: &Operand,
        values: &[Value],
    ) -> Result<(), Error> {
        let halves: Vec<Value> = values
            .iter()
            .flat_map(|&value| [Alu::Low, Alu::High].map(|half| (half, value)))
            .map(|(half, value)| builder.alu(half, &[value]))
            .collect();
        self.write(builder, operand, &halves)
    }

    fn is_in_patch_phase(&self) -> bool {
        matches!(self.phase, Some(PhaseKind::Fork | PhaseKind::Join))
    }

    /// Hands the outputs written so far to the pipeline.
    pub(super) fn write_all_outputs(&mut self, builder: &mut Builder, stream: usize) {
        let vertex = match self.stage {
            Stage::TessellationControl => Some(builder.system(SystemValue::InvocationId)),
            _ => None,
        };
        write_outputs(
            builder,
            &self.outputs[stream],
            self.output_cells,
            vertex,
            &mut |_, _, value| value,
        );
        let slots = [
            slot::FRAGMENT_DEPTH,
            slot::SAMPLE_MASK,
            slot::FRAGMENT_STENCIL,
        ];
        for ((place, slot), is_written) in (0..).zip(slots).zip(self.special) {
            if is_written {
                let index = builder.integer(place);
                let value = builder.read_local(self.special_cells, index);
                builder.effect(Kind::WriteOutput {
                    slot,
                    component: 0,
                    index: None,
                    vertex: None,
                    values: Few::new(&[value]),
                });
            }
        }
    }

    /// The same for what belongs to the whole patch, its factors kept in range.
    pub(super) fn write_patch_outputs(&mut self, builder: &mut Builder) {
        let (most, rounds) = (self.most_factor, self.rounds_factors);
        write_outputs(
            builder,
            &self.patch,
            self.patch_cells,
            None,
            &mut |builder, of, value| kept_factor(builder, of, value, most, rounds),
        );
    }
}

/// A value of the whole patch: a tessellation factor is kept below the bits of `most`, and made
/// a power of two when the domain is cut that way.
pub(crate) fn kept_factor(
    builder: &mut Builder,
    of: crate::ir::Slot,
    mut value: Value,
    most: Option<u32>,
    rounds: bool,
) -> Value {
    if !matches!(of, slot::TESS_LEVEL_OUTER | slot::TESS_LEVEL_INNER) {
        return value;
    }
    if let Some(most) = most {
        let most = builder.integer(most);
        value = builder.alu(Alu::FMin, &[value, most]);
    }
    if rounds {
        for alu in [Alu::FLog2, Alu::FCeil, Alu::FExp2] {
            value = builder.alu(alu, &[value]);
        }
    }
    value
}

fn change_signs(builder: &mut Builder, operand: &Operand, values: &mut [Value]) {
    for value in values {
        if operand.is_absolute {
            *value = builder.alu(Alu::FAbs, &[*value]);
        }
        if operand.is_negated {
            *value = builder.alu(Alu::FNeg, &[*value]);
        }
    }
}
