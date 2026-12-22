//! Pointers: what each points to, the steps into it, and the loads, stores and atomic
//! operations through it.

use super::module::{Id, Instruction, decoration};
use super::types::{MatrixLayout, Type, class};
use super::{Error, Meaning, Translator, image::Image, stage};
use crate::builder::Builder;
use crate::ir::{
    Access, Alu, AtomicOperation, BindingClass, Few, InputPlace, Kind, Local, Ordered, Resource,
    Scope, Slot, Space, Stage, SystemValue, Value, Width,
};
use alloc::vec::Vec;

/// Memory reached by an address.
#[derive(Debug, Clone)]
pub(super) struct Memory {
    pub space: Space,
    pub address: Value,
    /// The address is a multiple of this.
    pub alignment: u32,
    pub access: Access,
    /// How the matrices from here on in are laid out.
    pub matrix: Option<MatrixLayout>,
    /// The bytes from one element of the vector here to the next, when they aren't together.
    pub spread: Option<u32>,
}

/// Components of slots between stages.
#[derive(Debug, Clone, Copy)]
pub(super) struct Slots {
    pub is_output: bool,
    pub slot: Slot,
    /// Counted from the slot's first, four to a slot.
    pub component: u32,
    pub index: Option<Value>,
    pub vertex: Option<Value>,
    /// The next index is the vertex or the primitive.
    pub is_arrayed: bool,
    /// An array's elements are components and not slots.
    pub is_packed: bool,
    /// One of this many elements from `component` on, chosen while the shader runs.
    pub pick: Option<(Value, u32)>,
}

#[derive(Debug, Clone)]
pub(super) enum Place {
    /// The variable's scalars from this one on.
    Local {
        variable: usize,
        leaf: Value,
    },
    Memory(Memory),
    /// A resource, or an array of them.
    Resource {
        class: BindingClass,
        set: u32,
        binding: u32,
        index: Option<Value>,
        divergent: bool,
        access: Access,
    },
    Slots(Slots),
    /// The scalars of the built-in `number` from this one on.
    System {
        number: u32,
        leaf: Value,
    },
    Query(Value),
}

#[derive(Debug, Clone)]
pub(super) struct Pointer {
    /// The pointer's own type.
    pub of: Id,
    /// The type of what it points to.
    pub to: Id,
    pub place: Place,
}

/// Which part of a composite is meant.
#[derive(Debug, Clone, Copy)]
pub(super) enum Step {
    Known(u32),
    Computed(Value),
}

/// What an instruction says about its access to memory.
#[derive(Debug, Clone, Copy, Default)]
struct Terms {
    access: Access,
    alignment: u32,
}

impl Terms {
    fn read(words: &[u32]) -> Self {
        let mask = words.first().copied().unwrap_or(0);
        let alignment = match mask & 2 {
            0 => 0,
            _ => words.get(1).copied().unwrap_or(0),
        };
        Self {
            access: Access {
                coherent: mask & 0x18 != 0,
                volatile: mask & 1 != 0,
                constant: false,
            },
            alignment: match alignment.is_power_of_two() {
                true => alignment,
                false => 0,
            },
        }
    }
}

fn lowest_bit(number: u32) -> u32 {
    match number {
        0 => 1 << 31,
        _ => 1 << number.trailing_zeros(),
    }
}

/// `index`, a signed integer of any width, as `width` bits.
fn as_index(builder: &mut Builder, index: Value, width: Width) -> Value {
    match builder.width(index) == width {
        true => index,
        false => builder.alu_to(Alu::SToS, &[index], width),
    }
}

/// The one of `values` at `index`; the last when it is past them.
pub(super) fn choose(builder: &mut Builder, values: &[Value], index: Value) -> Value {
    if let Some(known) = builder.known(index) {
        let last = values.len() as u64 - 1;
        return values[known.min(last) as usize];
    }
    let index = as_index(builder, index, Width::W32);
    let mut chosen = values[values.len() - 1];
    for (place, &value) in (0..).zip(&values[..values.len() - 1]).rev() {
        let place = builder.integer(place);
        let is_this = builder.alu(Alu::IEqual, &[index, place]);
        chosen = builder.select(is_this, value, chosen);
    }
    chosen
}

pub(super) fn scope_of(number: u32) -> Scope {
    match number {
        2 => Scope::Workgroup,
        3 => Scope::Subgroup,
        4 => Scope::Invocation,
        5 => Scope::QueueFamily,
        _ => Scope::Device,
    }
}

pub(super) fn ordered_by(semantics: u32) -> Ordered {
    match semantics & 0x1e {
        0 => Ordered::default(),
        _ => Ordered {
            buffers: semantics & 0x40 != 0,
            images: semantics & 0x800 != 0,
            shared: semantics & 0x100 != 0,
            outputs: semantics & 0x1000 != 0,
        },
    }
}

impl Memory {
    pub fn new(space: Space, address: Value, access: Access) -> Self {
        Self {
            space,
            address,
            alignment: 16,
            access,
            matrix: None,
            spread: None,
        }
    }

    fn advance(&mut self, builder: &mut Builder, step: Step, stride: u32) -> Result<(), Error> {
        match step {
            Step::Known(index) => {
                let bytes = index.checked_mul(stride).ok_or(Error::Malformed)?;
                self.address = builder.iadd_constant(self.address, bytes);
                self.alignment = self.alignment.min(lowest_bit(bytes));
            }
            Step::Computed(index) => {
                let width = builder.width(self.address);
                let index = as_index(builder, index, width);
                let bytes = builder.imul_constant(index, stride);
                self.address = builder.iadd(self.address, bytes);
                self.alignment = self.alignment.min(lowest_bit(stride));
            }
        }
        Ok(())
    }
}

impl Pointer {
    pub fn memory(&self) -> Option<&Memory> {
        match &self.place {
            Place::Memory(memory) => Some(memory),
            _ => None,
        }
    }
}

impl Slots {
    /// The slot and the component in it that component `further` from here is.
    fn at(&self, further: u32) -> Result<(Slot, u8), Error> {
        let component = self.component + further;
        let slot = Slot::try_from(component / 4)
            .ok()
            .and_then(|slot| self.slot.checked_add(slot))
            .ok_or(Error::Malformed)?;
        Ok((slot, (component % 4) as u8))
    }

    /// The 32-bit or narrower components from `first` on.
    fn read(
        &self,
        builder: &mut Builder,
        first: u32,
        count: u32,
        width: Width,
        place: InputPlace,
    ) -> Result<Vec<Value>, Error> {
        let mut values = Vec::with_capacity(count as usize);
        let mut next = first;
        while next < first + count {
            let (slot, component) = self.at(next)?;
            let run = (first + count - next).min(4 - u32::from(component));
            let (index, vertex) = (self.index, self.vertex);
            let kind = match self.is_output {
                true => Kind::ReadOutput {
                    slot,
                    component,
                    index,
                    vertex,
                },
                false => Kind::ReadInput {
                    slot,
                    component,
                    index,
                    vertex,
                    place,
                },
            };
            values.extend(builder.several(kind, width, run as usize));
            next += run;
        }
        Ok(values)
    }

    fn write(&self, builder: &mut Builder, first: u32, values: &[Value]) -> Result<(), Error> {
        let mut next = first;
        let mut left = values;
        while !left.is_empty() {
            let (slot, component) = self.at(next)?;
            let (run, others) = left.split_at(left.len().min(4 - usize::from(component)));
            builder.effect(Kind::WriteOutput {
                slot,
                component,
                index: self.index,
                vertex: self.vertex,
                values: Few::new(run),
            });
            next += run.len() as u32;
            left = others;
        }
        Ok(())
    }

    /// The scalars of `width` from element `first` on; a truth value and half of a 64-bit one
    /// take 32 bits.
    fn load(
        &self,
        builder: &mut Builder,
        width: Width,
        count: u32,
        place: InputPlace,
    ) -> Result<Vec<Value>, Error> {
        if let Some((index, count)) = self.pick {
            let whole = Self {
                pick: None,
                ..*self
            };
            let all = whole.load(builder, width, count, place)?;
            return Ok(alloc::vec![choose(builder, &all, index)]);
        }
        Ok(match width {
            Width::W64 => self
                .read(builder, 0, 2 * count, Width::W32, place)?
                .chunks_exact(2)
                .map(|halves| builder.alu(Alu::Join, halves))
                .collect(),
            Width::Bool => self
                .read(builder, 0, count, Width::W32, place)?
                .into_iter()
                .map(|value| builder.is_nonzero(value))
                .collect(),
            _ => self.read(builder, 0, count, width, place)?,
        })
    }

    fn store(&self, builder: &mut Builder, values: &[Value]) -> Result<(), Error> {
        let mut parts = Vec::with_capacity(values.len());
        for &value in values {
            match builder.width(value) {
                Width::W64 => {
                    parts.push(builder.alu(Alu::Low, &[value]));
                    parts.push(builder.alu(Alu::High, &[value]));
                }
                Width::Bool => parts.push(builder.alu_to(Alu::UToU, &[value], Width::W32)),
                _ => parts.push(value),
            }
        }
        let Some((index, count)) = self.pick else {
            return self.write(builder, 0, &parts);
        };
        let index = as_index(builder, index, Width::W32);
        for element in 0..count {
            let place = builder.integer(element);
            let is_this = builder.alu(Alu::IEqual, &[index, place]);
            builder.begin_if(is_this);
            self.write(builder, element * parts.len() as u32, &parts)?;
            builder.end();
        }
        Ok(())
    }
}

impl Translator<'_> {
    pub(super) fn pointer(&self, builder: &Builder, id: Id) -> Result<Pointer, Error> {
        match self.meaning(id)? {
            Meaning::Pointer(pointer) => Ok(pointer.clone()),
            Meaning::Values { of, values } => {
                let (&Type::Pointer { to, .. }, &[address]) = (self.types.get(*of)?, &values[..])
                else {
                    return Err(Error::Malformed);
                };
                debug_assert_eq!(builder.width(address), Width::W64);
                Ok(Pointer {
                    of: *of,
                    to,
                    place: Place::Memory(Memory {
                        alignment: 1,
                        ..Memory::new(Space::Global, address, Access::default())
                    }),
                })
            }
            _ => Err(Error::Malformed),
        }
    }

    /// Index `id` of a composite, as a number when it is a constant.
    fn step_at(&self, builder: &Builder, id: Id) -> Result<Step, Error> {
        let index = self.single(id)?;
        Ok(match builder.known(index) {
            Some(bits) => Step::Known(bits as u32),
            None => Step::Computed(index),
        })
    }

    /// A pointer to a whole buffer resource as one to its first byte.
    pub(super) fn into_buffer(
        &self,
        builder: &mut Builder,
        pointer: Pointer,
    ) -> Result<Pointer, Error> {
        let is_buffer = matches!(self.types.get(pointer.to)?, Type::Struct(_));
        match pointer.place {
            Place::Resource {
                class,
                set,
                binding,
                index,
                divergent,
                access,
            } if is_buffer => {
                let resource = Resource::Binding {
                    class,
                    set,
                    binding,
                    index,
                    divergent,
                };
                let access = Access {
                    constant: class == BindingClass::Uniform,
                    ..access
                };
                let start = builder.integer(0);
                Ok(Pointer {
                    place: Place::Memory(Memory::new(Space::Buffer(resource), start, access)),
                    ..pointer
                })
            }
            _ => Ok(pointer),
        }
    }

    /// The pointer to part `step` of what `pointer` points to.
    pub(super) fn step(
        &self,
        builder: &mut Builder,
        pointer: Pointer,
        step: Step,
    ) -> Result<Pointer, Error> {
        let Pointer {
            of,
            to: from,
            place,
        } = self.into_buffer(builder, pointer)?;
        let whole = self.types.get(from)?;
        let step = match (step, whole) {
            (Step::Known(index), Type::Array { length: None, .. }) => Step::Known(index),
            (Step::Known(index), Type::Struct(_)) => Step::Known(index),
            (Step::Known(index), _) => {
                let last = self.types.parts(from)?.saturating_sub(1);
                Step::Known(index.min(last))
            }
            (Step::Computed(_), Type::Struct(_)) => return Err(Error::Malformed),
            _ => step,
        };
        let part = match step {
            Step::Known(index) => index,
            Step::Computed(_) => 0,
        };
        let to = self.types.part(from, part)?;
        let leaf_after = |builder: &mut Builder, leaf: Value| -> Result<Value, Error> {
            Ok(match step {
                Step::Known(index) => {
                    let scalars = self.types.first_scalar(from, index)?;
                    builder.iadd_constant(leaf, scalars)
                }
                Step::Computed(index) => {
                    let index = as_index(builder, index, Width::W32);
                    let scalars = builder.imul_constant(index, self.types.count(to)?);
                    builder.iadd(leaf, scalars)
                }
            })
        };
        let place = match place {
            Place::Local { variable, leaf } => Place::Local {
                variable,
                leaf: leaf_after(builder, leaf)?,
            },
            Place::System { number, leaf } => Place::System {
                number,
                leaf: leaf_after(builder, leaf)?,
            },
            Place::Query(query) => Place::Query(leaf_after(builder, query)?),
            Place::Memory(memory) => {
                Place::Memory(self.memory_step(builder, memory, from, to, step)?)
            }
            Place::Resource {
                class,
                set,
                binding,
                index,
                divergent,
                access,
            } => {
                let Type::Array { length, .. } = *whole else {
                    return Err(Error::Malformed);
                };
                let further = match step {
                    Step::Known(index) => builder.integer(index),
                    Step::Computed(index) => as_index(builder, index, Width::W32),
                };
                let index = match (index, length) {
                    (Some(outer), Some(length)) => {
                        let before = builder.imul_constant(outer, length);
                        builder.iadd(before, further)
                    }
                    _ => further,
                };
                Place::Resource {
                    class,
                    set,
                    binding,
                    index: Some(index),
                    divergent,
                    access,
                }
            }
            Place::Slots(slots) => self.slots_step(builder, slots, from, to, step)?,
        };
        Ok(Pointer { of, to, place })
    }

    fn memory_step(
        &self,
        builder: &mut Builder,
        mut memory: Memory,
        from: Id,
        to: Id,
        step: Step,
    ) -> Result<Memory, Error> {
        let stride = match (self.types.get(from)?, step) {
            (Type::Struct(members), Step::Known(index)) => {
                let member = members.get(index as usize).ok_or(Error::Malformed)?;
                memory.matrix = member.matrix;
                memory.access.coherent |= self.module.has(from, Some(index), decoration::COHERENT);
                memory.access.volatile |= self.module.has(from, Some(index), decoration::VOLATILE);
                memory.advance(builder, Step::Known(member.offset), 1)?;
                return Ok(memory);
            }
            (Type::Array { stride, .. }, _) => *stride,
            (Type::Matrix { .. }, _) => match memory.matrix.take() {
                Some(MatrixLayout {
                    stride,
                    is_row_major: true,
                }) => {
                    memory.spread = Some(stride);
                    self.types.width(to)?.bytes()
                }
                Some(MatrixLayout { stride, .. }) => stride,
                None => self.types.bytes(to, None)?,
            },
            (Type::Vector { .. }, _) => match memory.spread.take() {
                Some(spread) => spread,
                None => self.types.width(to)?.bytes(),
            },
            _ => return Err(Error::Malformed),
        };
        memory.advance(builder, step, stride)?;
        Ok(memory)
    }

    /// How many components of 32 bits a scalar of `of` takes in a slot.
    fn components(&self, of: Id) -> Result<u32, Error> {
        Ok(match self.types.width(of)? {
            Width::W64 => 2,
            _ => 1,
        })
    }

    /// How many slots a value of this type takes.
    pub(super) fn slots(&self, of: Id) -> Result<u32, Error> {
        let count = match self.types.get(of)? {
            Type::Struct(members) => members.iter().try_fold(0u32, |sum, member| {
                Ok(sum.saturating_add(self.slots(member.of)?))
            })?,
            Type::Matrix { .. } | Type::Array { .. } => self
                .slots(self.types.part(of, 0)?)?
                .saturating_mul(self.types.parts(of)?),
            _ => {
                let (_, count) = self.types.leaf(of)?.ok_or(Error::Malformed)?;
                (count * self.components(of)?).div_ceil(4)
            }
        };
        match count <= stage::MOST_SLOTS {
            true => Ok(count),
            false => Err(Error::Malformed),
        }
    }

    fn slots_step(
        &self,
        builder: &mut Builder,
        mut slots: Slots,
        from: Id,
        to: Id,
        step: Step,
    ) -> Result<Place, Error> {
        match (self.types.get(from)?, step) {
            (Type::Array { .. }, _) if slots.is_arrayed => {
                slots.is_arrayed = false;
                slots.vertex = Some(match step {
                    Step::Known(index) => builder.integer(index),
                    Step::Computed(index) => as_index(builder, index, Width::W32),
                });
            }
            (Type::Struct(_), Step::Known(index)) => {
                let module = self.module;
                if let Some(number) = module.number(from, Some(index), decoration::BUILT_IN) {
                    return self.built_in(builder, number, slots.is_output, slots.vertex);
                }
                slots.slot = self.member_slot(slots.slot, from, index)?;
                slots.component = module
                    .number(from, Some(index), decoration::COMPONENT)
                    .unwrap_or(0)
                    .min(3);
            }
            (Type::Array { .. } | Type::Matrix { .. }, _) if !slots.is_packed => {
                let each = self.slots(to)?;
                match step {
                    Step::Known(index) => {
                        let further = index.checked_mul(each).ok_or(Error::Malformed)?;
                        slots.slot = Slot::try_from(further)
                            .ok()
                            .and_then(|further| slots.slot.checked_add(further))
                            .ok_or(Error::Malformed)?;
                    }
                    Step::Computed(index) => {
                        let index = as_index(builder, index, Width::W32);
                        let further = builder.imul_constant(index, each);
                        slots.index = Some(match slots.index {
                            Some(outer) => builder.iadd(outer, further),
                            None => further,
                        });
                    }
                }
            }
            (Type::Array { .. } | Type::Vector { .. }, _) => match step {
                Step::Known(index) => slots.component += index * self.components(to)?,
                Step::Computed(index) => slots.pick = Some((index, self.types.parts(from)?)),
            },
            _ => return Err(Error::Malformed),
        }
        Ok(Place::Slots(slots))
    }

    /// The first slot of a block's member.
    pub(super) fn member_slot(&self, first: Slot, block: Id, index: u32) -> Result<Slot, Error> {
        let Type::Struct(members) = self.types.get(block)? else {
            return Err(Error::Malformed);
        };
        let is_patch = self.module.has(block, Some(index), decoration::PATCH);
        if let Some(location) = self.module.number(block, Some(index), decoration::LOCATION) {
            return stage::program_slot(location, is_patch);
        }
        let mut slot = u32::from(first);
        for (before, member) in (0..index).zip(members) {
            slot = match self
                .module
                .number(block, Some(before), decoration::LOCATION)
            {
                Some(location) => u32::from(stage::program_slot(location, is_patch)?),
                None => slot,
            } + self.slots(member.of)?;
        }
        Slot::try_from(slot).map_err(|_| Error::Malformed)
    }

    fn load(
        &self,
        builder: &mut Builder,
        pointer: Pointer,
        terms: Terms,
        input: InputPlace,
    ) -> Result<Vec<Value>, Error> {
        let pointer = self.into_buffer(builder, pointer)?;
        match &pointer.place {
            Place::Local { variable, leaf } => {
                let widths = self.types.scalars(pointer.to)?;
                let mut values = Vec::with_capacity(widths.len());
                for (further, width) in (0..).zip(widths) {
                    let local = self.local_of(*variable, width)?;
                    let index = builder.iadd_constant(*leaf, further);
                    values.push(builder.read_local(local, index));
                }
                return Ok(values);
            }
            Place::System { number, leaf } => {
                let all = self.system_values(builder, *number)?;
                let count = self.types.count(pointer.to)? as usize;
                if count == 0 || count > all.len() {
                    return Err(Error::Malformed);
                }
                if let Some(first) = builder.known(*leaf) {
                    let first = (first as usize).min(all.len() - count);
                    return Ok(all[first..first + count].to_vec());
                }
                let mut values = Vec::with_capacity(count);
                for further in 0..count {
                    let index = builder.iadd_constant(*leaf, further as u32);
                    values.push(choose(builder, &all, index));
                }
                return Ok(values);
            }
            Place::Resource { .. } | Place::Query(_) => return Err(Error::Malformed),
            Place::Memory(_) | Place::Slots(_) => {}
        }
        let Some((width, count)) = self.types.leaf(pointer.to)? else {
            let mut values = Vec::new();
            for index in 0..self.types.parts(pointer.to)? {
                let part = self.step(builder, pointer.clone(), Step::Known(index))?;
                values.extend(self.load(builder, part, terms, input)?);
            }
            return Ok(values);
        };
        match pointer.place {
            Place::Slots(slots) => slots.load(builder, width, count, input),
            Place::Memory(memory) => Ok(memory.load(builder, width, count, terms)),
            _ => Err(Error::Malformed),
        }
    }

    fn local_of(&self, variable: usize, width: Width) -> Result<Local, Error> {
        self.variables[variable]
            .iter()
            .find(|&&(held, _)| held == width)
            .map(|&(_, local)| local)
            .ok_or(Error::Malformed)
    }

    fn store(
        &self,
        builder: &mut Builder,
        pointer: Pointer,
        values: &[Value],
        terms: Terms,
    ) -> Result<(), Error> {
        if values.len() != self.types.count(pointer.to)? as usize {
            return Err(Error::Malformed);
        }
        let pointer = self.into_buffer(builder, pointer)?;
        if let Place::Local { variable, leaf } = pointer.place {
            for (further, &value) in (0..).zip(values) {
                let local = self.local_of(variable, builder.width(value))?;
                let index = builder.iadd_constant(leaf, further);
                builder.write_local(local, index, value);
            }
            return Ok(());
        }
        if self.types.leaf(pointer.to)?.is_none() {
            let mut left = values;
            for index in 0..self.types.parts(pointer.to)? {
                let part = self.step(builder, pointer.clone(), Step::Known(index))?;
                let (own, others) = left.split_at(self.types.count(part.to)? as usize);
                self.store(builder, part, own, terms)?;
                left = others;
            }
            return Ok(());
        }
        match pointer.place {
            Place::Slots(slots) if slots.is_output => slots.store(builder, values),
            Place::Memory(memory) => {
                memory.store(builder, values, terms);
                Ok(())
            }
            _ => Err(Error::Malformed),
        }
    }

    /// Writes `values` to what `pointer` points to, on no special terms.
    pub(super) fn assign(
        &self,
        builder: &mut Builder,
        pointer: Pointer,
        values: &[Value],
    ) -> Result<(), Error> {
        self.store(builder, pointer, values, Terms::default())
    }

    /// Reads an input at another place in the pixel than it is declared for.
    pub(super) fn interpolate(
        &self,
        builder: &mut Builder,
        pointer: Id,
        input: InputPlace,
    ) -> Result<Vec<Value>, Error> {
        let pointer = self.pointer(builder, pointer)?;
        self.load(builder, pointer, Terms::default(), input)
    }

    pub(super) fn variable(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let (of, id) = (instruction.word(0)?, instruction.word(1)?);
        let class = instruction.word(2)?;
        let Type::Pointer { to, .. } = *self.types.get(of)? else {
            return Err(Error::Malformed);
        };
        let module = self.module;
        let access = Access {
            coherent: module.has(id, None, decoration::COHERENT),
            volatile: module.has(id, None, decoration::VOLATILE),
            constant: false,
        };
        let constant = Access {
            constant: true,
            ..access
        };
        let start = builder.integer(0);
        let at_start =
            |space: Space, access: Access| Place::Memory(Memory::new(space, start, access));
        let place = match class {
            class::UNIFORM_CONSTANT | class::UNIFORM | class::STORAGE_BUFFER => Place::Resource {
                class: self.binding_class(class, to)?,
                set: module
                    .number(id, None, decoration::DESCRIPTOR_SET)
                    .unwrap_or(0),
                binding: module.number(id, None, decoration::BINDING).unwrap_or(0),
                index: None,
                divergent: false,
                access,
            },
            class::INPUT | class::OUTPUT => {
                self.interface(builder, id, to, class == class::OUTPUT)?
            }
            class::PRIVATE | class::FUNCTION => {
                let inner = self.types.without_arrays(to)?;
                match self.types.get(inner)? {
                    Type::RayQuery => {
                        let queries = &mut builder.shader_mut().ray_queries;
                        let first = *queries;
                        *queries = first
                            .checked_add(self.types.count(to)?)
                            .ok_or(Error::TooLarge)?;
                        Place::Query(builder.integer(first))
                    }
                    _ => Place::Local {
                        variable: self.new_variable(builder, to)?,
                        leaf: start,
                    },
                }
            }
            class::PUSH_CONSTANT => at_start(Space::PushConstant, constant),
            class::WORKGROUP | class::RAY_PAYLOAD | class::CALLABLE_DATA => {
                let bytes = self.types.bytes(to, None)?;
                let shader = builder.shader_mut();
                let (space, used) = match class {
                    class::WORKGROUP => (Space::Shared, &mut shader.shared_bytes),
                    _ => (Space::Scratch, &mut shader.scratch_bytes),
                };
                let is_overlaid =
                    class == class::WORKGROUP && module.has(to, None, decoration::BLOCK);
                let first = match is_overlaid {
                    true => 0,
                    false => used.checked_next_multiple_of(16).ok_or(Error::TooLarge)?,
                };
                let end = first.checked_add(bytes).ok_or(Error::TooLarge)?;
                *used = end.max(*used);
                let address = builder.integer(first);
                Place::Memory(Memory::new(space, address, access))
            }
            class::TASK_PAYLOAD
            | class::INCOMING_RAY_PAYLOAD
            | class::INCOMING_CALLABLE_DATA
            | class::HIT_ATTRIBUTE => {
                let bytes = self.types.bytes(to, None)?;
                let space = match class {
                    class::TASK_PAYLOAD => Space::TaskPayload,
                    class::HIT_ATTRIBUTE => Space::HitAttribute,
                    _ => Space::RayPayload,
                };
                if space != Space::HitAttribute && module.interface.contains(&id) {
                    let shader = builder.shader_mut();
                    shader.payload_bytes = shader.payload_bytes.max(bytes);
                }
                at_start(space, access)
            }
            class::SHADER_RECORD => {
                let halves = [0, 1].map(|half| builder.system(SystemValue::ShaderRecord(half)));
                let address = builder.alu(Alu::Join, &halves);
                Place::Memory(Memory::new(Space::Global, address, constant))
            }
            _ => return Err(Error::Unsupported(class)),
        };
        let pointer = Pointer { of, to, place };
        self.mean(id, Meaning::Pointer(pointer.clone()))?;
        match instruction.operands.get(3) {
            None => Ok(()),
            Some(_) if class == class::WORKGROUP => self.clear_shared(builder, pointer),
            Some(&initial) => {
                let values = self.values(initial)?;
                self.assign(builder, pointer, &values)
            }
        }
    }

    fn binding_class(&self, class: u32, to: Id) -> Result<BindingClass, Error> {
        let inner = self.types.without_arrays(to)?;
        Ok(match self.types.get(inner)? {
            Type::Struct(_) => {
                let is_storage = class == class::STORAGE_BUFFER
                    || self.module.has(inner, None, decoration::BUFFER_BLOCK);
                match is_storage {
                    true => BindingClass::Storage,
                    false => BindingClass::Uniform,
                }
            }
            Type::Image(image) if image.is_storage => BindingClass::Storage,
            Type::Image(_) | Type::SampledImage(_) => BindingClass::Sampled,
            Type::Sampler => BindingClass::Sampler,
            Type::AccelerationStructure => BindingClass::AccelerationStructure,
            _ => return Err(Error::Malformed),
        })
    }

    fn new_variable(&mut self, builder: &mut Builder, to: Id) -> Result<usize, Error> {
        let mut widths = self.types.scalars(to)?;
        let length = self.types.count(to)?;
        widths.sort_unstable();
        widths.dedup();
        let locals = widths
            .into_iter()
            .map(|width| (width, builder.local(width, length)))
            .collect();
        self.variables.push(locals);
        Ok(self.variables.len() - 1)
    }

    /// Has the workgroup's first invocation write zeros over a variable the module wants
    /// cleared, and the others wait for it.
    fn clear_shared(&self, builder: &mut Builder, pointer: Pointer) -> Result<(), Error> {
        let bytes = self.types.bytes(pointer.to, None)?;
        let memory = pointer.memory().ok_or(Error::Malformed)?.clone();
        let invocation = builder.system(SystemValue::LocalInvocationIndex);
        let zero = builder.integer(0);
        let is_first = builder.alu(Alu::IEqual, &[invocation, zero]);
        builder.begin_if(is_first);
        let (again, offsets) = builder.begin_loop(alloc::vec![zero]);
        let offset = offsets.first;
        let end = builder.integer(bytes.next_multiple_of(4));
        let is_inside = builder.alu(Alu::ULess, &[offset, end]);
        builder.begin_if(is_inside);
        let address = builder.iadd(memory.address, offset);
        builder.effect(Kind::Write {
            space: Space::Shared,
            address,
            values: Few::new(&[zero]),
            alignment: 4,
            access: Access::default(),
        });
        let next = builder.iadd_constant(offset, 4);
        builder.branch(again, alloc::vec![next]);
        builder.end();
        builder.end();
        builder.end();
        builder.effect(Kind::Barrier {
            execution: Some(Scope::Workgroup),
            memory: Scope::Workgroup,
            ordered: Ordered {
                shared: true,
                ..Ordered::default()
            },
        });
        let shared = &mut builder.shader_mut().shared_bytes;
        *shared = shared.next_multiple_of(4);
        Ok(())
    }

    /// What loading a resource gives.
    fn resource(&self, pointer: &Pointer, is_divergent: bool) -> Result<Meaning, Error> {
        let Place::Resource {
            class,
            set,
            binding,
            index,
            divergent,
            access,
        } = pointer.place
        else {
            return Err(Error::Malformed);
        };
        let resource = |class: BindingClass| Resource::Binding {
            class,
            set,
            binding,
            index,
            divergent: divergent || is_divergent,
        };
        let image = |of| Image {
            resource: resource(class),
            of,
            access,
        };
        Ok(match self.types.get(pointer.to)? {
            Type::Image(of) => Meaning::Image(image(*of)),
            Type::SampledImage(of) => Meaning::Sampled {
                image: image(*of),
                sampler: resource(BindingClass::Sampler),
            },
            Type::Sampler => Meaning::Sampler(resource(class)),
            Type::AccelerationStructure => Meaning::Structure(resource(class)),
            _ => return Err(Error::Malformed),
        })
    }

    /// The image `pointer` points to.
    pub(super) fn image_behind(&self, builder: &Builder, pointer: Id) -> Result<Image, Error> {
        let pointer = self.pointer(builder, pointer)?;
        match self.resource(&pointer, false)? {
            Meaning::Image(image) => Ok(image),
            _ => Err(Error::Malformed),
        }
    }

    fn chain(&mut self, builder: &mut Builder, chain: &Instruction<'_>) -> Result<(), Error> {
        let (of, id) = (chain.word(0)?, chain.word(1)?);
        let mut pointer = self.pointer(builder, chain.word(2)?)?;
        let has_element = matches!(chain.opcode, 67 | 70);
        if has_element {
            let step = self.step_at(builder, chain.word(3)?)?;
            let stride = match self
                .module
                .number(pointer.of, None, decoration::ARRAY_STRIDE)
            {
                Some(stride) => stride,
                None => self.types.natural_stride(pointer.to)?,
            };
            pointer = self.into_buffer(builder, pointer)?;
            let Place::Memory(memory) = &mut pointer.place else {
                return Err(Error::Unsupported(u32::from(chain.opcode)));
            };
            memory.advance(builder, step, stride)?;
        }
        for &index in chain.rest(3 + usize::from(has_element)) {
            let step = self.step_at(builder, index)?;
            pointer = self.step(builder, pointer, step)?;
        }
        if let Place::Resource { divergent, .. } = &mut pointer.place {
            *divergent |= self.module.has(id, None, decoration::NON_UNIFORM);
        }
        if let Place::Memory(Memory {
            space: Space::Buffer(Resource::Binding { divergent, .. }),
            ..
        }) = &mut pointer.place
        {
            *divergent |= self.module.has(id, None, decoration::NON_UNIFORM);
        }
        pointer.of = of;
        self.mean(id, Meaning::Pointer(pointer))
    }

    pub(super) fn memory(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        match instruction.opcode {
            61 => {
                let id = instruction.word(1)?;
                let pointer = self.pointer(builder, instruction.word(2)?)?;
                let is_resource = matches!(pointer.place, Place::Resource { .. })
                    && !matches!(self.types.get(pointer.to)?, Type::Struct(_));
                if is_resource {
                    let is_divergent = self.module.has(id, None, decoration::NON_UNIFORM);
                    let meaning = self.resource(&pointer, is_divergent)?;
                    return self.mean(id, meaning);
                }
                let terms = Terms::read(instruction.rest(3));
                let values = self.load(builder, pointer, terms, InputPlace::Declared)?;
                self.result(builder, instruction, values)
            }
            62 => {
                let pointer = self.pointer(builder, instruction.word(0)?)?;
                let values = self.values(instruction.word(1)?)?;
                self.store(builder, pointer, &values, Terms::read(instruction.rest(2)))
            }
            63 => {
                let to = self.pointer(builder, instruction.word(0)?)?;
                let from = self.pointer(builder, instruction.word(1)?)?;
                let terms = Terms::read(instruction.rest(2));
                let values = self.load(builder, from, terms, InputPlace::Declared)?;
                self.store(builder, to, &values, terms)
            }
            65..=67 | 70 => self.chain(builder, instruction),
            68 => {
                let pointer = self.pointer(builder, instruction.word(2)?)?;
                let size = self.array_length(builder, pointer, instruction.word(3)?)?;
                let width = self.types.width(instruction.word(0)?)?;
                let size = as_index(builder, size, width);
                self.result(builder, instruction, [size])
            }
            401..=403 => {
                let [a, b] = [
                    self.single(instruction.word(2)?)?,
                    self.single(instruction.word(3)?)?,
                ];
                if builder.width(a) != builder.width(b) {
                    return Err(Error::Malformed);
                }
                let value = match instruction.opcode {
                    401 => builder.alu(Alu::IEqual, &[a, b]),
                    402 => builder.alu(Alu::INotEqual, &[a, b]),
                    _ => {
                        let pointer = self.pointer(builder, instruction.word(2)?)?;
                        let stride = self.types.natural_stride(pointer.to)?.max(1);
                        let bytes = builder.alu(Alu::ISub, &[a, b]);
                        let stride = builder.constant(u64::from(stride), builder.width(a));
                        let count = builder.alu(Alu::SDiv, &[bytes, stride]);
                        as_index(builder, count, self.types.width(instruction.word(0)?)?)
                    }
                };
                self.result(builder, instruction, [value])
            }
            227..=242 | 5614 | 5615 | 6035 => self.atomic(builder, instruction),
            opcode => Err(Error::Unsupported(u32::from(opcode))),
        }
    }

    /// How many elements the array at the end of a buffer has.
    fn array_length(
        &self,
        builder: &mut Builder,
        pointer: Pointer,
        member: u32,
    ) -> Result<Value, Error> {
        let block = pointer.to;
        let pointer = self.into_buffer(builder, pointer)?;
        let Some(Memory {
            space: Space::Buffer(resource),
            ..
        }) = pointer.memory()
        else {
            return Err(Error::Malformed);
        };
        let resource = *resource;
        let Type::Struct(members) = self.types.get(block)? else {
            return Err(Error::Malformed);
        };
        let member = members.get(member as usize).ok_or(Error::Malformed)?;
        let Type::Array { stride, .. } = *self.types.get(member.of)? else {
            return Err(Error::Malformed);
        };
        let size = builder.one(Kind::BufferSize(resource), Width::W32);
        let first = builder.integer(member.offset);
        let end = builder.alu(Alu::UMax, &[size, first]);
        let bytes = builder.alu(Alu::ISub, &[end, first]);
        let stride = builder.integer(stride.max(1));
        Ok(builder.alu(Alu::UDiv, &[bytes, stride]))
    }

    fn atomic(&mut self, builder: &mut Builder, atomic: &Instruction<'_>) -> Result<(), Error> {
        let has_result = atomic.opcode != 228;
        let first = if has_result { 2 } else { 0 };
        let (at, scope) = (atomic.word(first)?, atomic.word(first + 1)?);
        let semantics = self.known(builder, atomic.word(first + 2)?)?;
        let argument = |index: usize| self.single(atomic.word(first + index)?);
        let width = match has_result {
            true => self.types.width(atomic.word(0)?)?,
            false => builder.width(argument(3)?),
        };
        let mut compare = None;
        let (operation, value) = match atomic.opcode {
            227 => (AtomicOperation::Load, builder.constant(0, width)),
            228 => (AtomicOperation::Store, argument(3)?),
            229 => (AtomicOperation::Exchange, argument(3)?),
            230 | 231 => {
                compare = Some(argument(5)?);
                (AtomicOperation::CompareExchange, argument(4)?)
            }
            232 => (AtomicOperation::IAdd, builder.constant(1, width)),
            233 => (AtomicOperation::IAdd, builder.constant(u64::MAX, width)),
            234 => (AtomicOperation::IAdd, argument(3)?),
            235 => {
                let value = argument(3)?;
                (AtomicOperation::IAdd, builder.alu(Alu::INeg, &[value]))
            }
            236 => (AtomicOperation::SMin, argument(3)?),
            237 => (AtomicOperation::UMin, argument(3)?),
            238 => (AtomicOperation::SMax, argument(3)?),
            239 => (AtomicOperation::UMax, argument(3)?),
            240 => (AtomicOperation::And, argument(3)?),
            241 => (AtomicOperation::Or, argument(3)?),
            242 => (AtomicOperation::Xor, argument(3)?),
            5614 => (AtomicOperation::FMin, argument(3)?),
            5615 => (AtomicOperation::FMax, argument(3)?),
            _ => (AtomicOperation::FAdd, argument(3)?),
        };
        let fits = |value: Value| builder.width(value) == width;
        if !fits(value) || !compare.is_none_or(fits) {
            return Err(Error::Malformed);
        }
        let kind = match self.meaning(at)? {
            Meaning::Texel(access) => Kind::AtomicImage {
                image: access.clone().into(),
                operation,
                value,
                compare,
            },
            _ => {
                let pointer = self.pointer(builder, at)?;
                let Place::Memory(memory) = pointer.place else {
                    return Err(Error::Unsupported(u32::from(atomic.opcode)));
                };
                Kind::Atomic {
                    space: memory.space,
                    operation,
                    address: memory.address,
                    value,
                    compare,
                }
            }
        };
        let barrier = Kind::Barrier {
            execution: None,
            memory: scope_of(self.known(builder, scope)?),
            ordered: ordered_by(semantics),
        };
        let has_order = ordered_by(semantics) != Ordered::default();
        if has_order && semantics & 0x1c != 0 {
            builder.effect(barrier.clone());
        }
        if has_result {
            let old = builder.one(kind, width);
            self.result(builder, atomic, [old])?;
        } else {
            builder.effect(kind);
        }
        if has_order && semantics & 0x1a != 0 {
            builder.effect(barrier);
        }
        Ok(())
    }

    /// The scratch address of a payload and its size.
    pub(super) fn payload(&self, builder: &Builder, id: Id) -> Result<(Value, u32), Error> {
        let pointer = self.pointer(builder, id)?;
        let bytes = self.types.bytes(pointer.to, None)?;
        match pointer.memory() {
            Some(memory) if memory.space == Space::Scratch => Ok((memory.address, bytes)),
            _ => Err(Error::Malformed),
        }
    }

    pub(super) fn query(&self, builder: &Builder, id: Id) -> Result<Value, Error> {
        match self.pointer(builder, id)?.place {
            Place::Query(query) => Ok(query),
            _ => Err(Error::Malformed),
        }
    }

    /// Whether this stage's inputs or outputs come once for each vertex or primitive.
    pub(super) fn is_arrayed(&self, is_output: bool) -> bool {
        match is_output {
            true => matches!(self.stage, Stage::TessellationControl | Stage::Mesh),
            false => matches!(
                self.stage,
                Stage::TessellationControl | Stage::TessellationEvaluation | Stage::Geometry
            ),
        }
    }
}

impl Memory {
    fn terms(&self, width: Width, terms: Terms) -> (u32, Access) {
        let access = Access {
            coherent: self.access.coherent || terms.access.coherent,
            volatile: self.access.volatile || terms.access.volatile,
            constant: self.access.constant,
        };
        let alignment = self.alignment.max(terms.alignment).max(width.bytes());
        (alignment, access)
    }

    /// The addresses of `count` scalars that aren't next to each other.
    fn apart(&self, builder: &mut Builder, count: u32, spread: u32) -> Vec<Value> {
        (0..count)
            .map(|index| builder.iadd_constant(self.address, index * spread))
            .collect()
    }

    fn load(&self, builder: &mut Builder, width: Width, count: u32, terms: Terms) -> Vec<Value> {
        let (alignment, access) = self.terms(width, terms);
        let read = |address: Value, alignment: u32| Kind::Read {
            space: self.space,
            address,
            alignment,
            access,
        };
        match self.spread {
            Some(spread) if count > 1 => self
                .apart(builder, count, spread)
                .into_iter()
                .map(|address| builder.one(read(address, width.bytes()), width))
                .collect(),
            _ => builder.several(read(self.address, alignment), width, count as usize),
        }
    }

    fn store(&self, builder: &mut Builder, values: &[Value], terms: Terms) {
        let (alignment, access) = self.terms(builder.width(values[0]), terms);
        let write = |address: Value, values: &[Value], alignment: u32| Kind::Write {
            space: self.space,
            address,
            values: Few::new(values),
            alignment,
            access: Access {
                constant: false,
                ..access
            },
        };
        match self.spread {
            Some(spread) if values.len() > 1 => {
                let addresses = self.apart(builder, values.len() as u32, spread);
                for (address, &value) in addresses.into_iter().zip(values) {
                    let bytes = builder.width(value).bytes();
                    builder.effect(write(address, &[value], bytes));
                }
            }
            _ => builder.effect(write(self.address, values, alignment)),
        }
    }
}
