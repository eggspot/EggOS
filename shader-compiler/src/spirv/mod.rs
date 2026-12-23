//! Reads SPIR-V, what Vulkan programs bring and what the translators for other languages can
//! hand over: one entry point of a module becomes a [`Shader`] of its own, with the functions
//! it calls written where they are called.

pub(crate) mod arithmetic;
mod groups;
mod image;
mod memory;
mod module;
mod stage;
mod types;
mod write;

#[cfg(test)]
mod tests;

use crate::builder::Builder;
use crate::ir::{
    BindingClass, DepthPromise, Few, Kind, Label, Local, Number, Quads, Shader, Spacing, Stage,
    Topology, Value, Width,
};
use crate::passes::{optimise, repair_scopes};
use crate::structure::{Blocks, Exit, structure};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use image::Image;
use memory::{Memory, Place, Pointer};
use module::{Function, Id, Instruction, Module, decoration, op};
use types::{Type, Types, class};

/// The numbers our own front ends write modules with.
pub(crate) mod numbers {
    pub(crate) use super::module::{decoration, op};
    pub(crate) use super::types::class;
    pub(crate) use super::write::{put, text_words};
}

pub(crate) use module::model_of;
pub use write::{HEAP_SET, HeapBinding, Host, Root, Unwritable, write};

/// Why a module can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// It breaks a rule of SPIR-V.
    Malformed,
    /// It has no entry point of this name for this stage.
    NoEntryPoint,
    /// It uses the instruction, built-in or other thing of this number, which isn't known here.
    Unsupported(u32),
    /// It is larger than any sensible shader.
    TooLarge,
}

/// The value a program gives a specialisation constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Specialisation {
    /// The constant's `SpecId`.
    pub id: u32,
    pub bits: u64,
}

const MOST_CALLS: usize = 64;
const MOST_WRITTEN_FUNCTIONS: u32 = 1 << 16;
const MOST_VALUES: usize = 1 << 25;

/// The shader the entry point `name` of the module in `words` is, already optimised.
///
/// # Errors
/// When the module can't be used.
pub fn compile(
    words: &[u32],
    stage: Stage,
    name: &str,
    specialisations: &[Specialisation],
) -> Result<Shader, Error> {
    translate(words, stage, name, specialisations, &BTreeMap::new(), None)
}

/// Writes what comes after an entry point's own code.
pub(crate) type Epilogue<'a> = dyn FnMut(&mut Builder) + 'a;

/// The shader of a module one of our own front ends wrote. `classes` says what the binding of a
/// variable is where its type alone doesn't, and `epilogue` runs when the program is done.
pub(crate) fn compile_own(
    words: &[u32],
    stage: Stage,
    classes: &BTreeMap<Id, BindingClass>,
    epilogue: Option<&mut Epilogue<'_>>,
) -> Result<Shader, Error> {
    translate(words, stage, "main", &[], classes, epilogue)
}

fn translate(
    words: &[u32],
    stage: Stage,
    name: &str,
    specialisations: &[Specialisation],
    classes: &BTreeMap<Id, BindingClass>,
    epilogue: Option<&mut Epilogue<'_>>,
) -> Result<Shader, Error> {
    let module = Module::read(words, stage, name)?;
    let mut builder = Builder::new(Shader::new(stage));
    let mut translator = Translator {
        types: Types::new(module.bound),
        meanings: alloc::vec![None; module.bound as usize],
        module: &module,
        specialisations,
        classes,
        has_epilogue: epilogue.is_some(),
        stage,
        variables: Vec::new(),
        workgroup_size: None,
        has_derivatives: stage == Stage::Fragment,
        frame: Frame::default(),
        calls: Vec::new(),
        written_functions: 0,
        error: None,
    };
    translator.globals(&mut builder)?;
    translator.modes(&mut builder)?;
    translator.call(&mut builder, module.entry, Vec::new())?;
    if let Some(epilogue) = epilogue {
        epilogue(&mut builder);
    }
    let mut shader = builder.finish();
    repair_scopes(&mut shader);
    optimise(&mut shader);
    Ok(shader)
}

/// What an id stands for.
#[derive(Debug, Clone)]
enum Meaning {
    /// A value of a type, as its scalars in order.
    Values {
        of: Id,
        values: Rc<[Value]>,
    },
    Pointer(Pointer),
    Image(Image),
    Sampler(crate::ir::Resource),
    Sampled {
        image: Image,
        sampler: crate::ir::Resource,
    },
    Structure(crate::ir::Resource),
    /// A texel an atomic operation is about to change.
    Texel(crate::ir::ImageAccess),
}

/// The function being written.
#[derive(Debug, Default)]
struct Frame<'a> {
    function: Option<&'a Function<'a>>,
    /// The block around it; `None` for an entry point nothing comes after.
    around: Option<Label>,
    returned: Vec<Local>,
    phis: BTreeMap<Id, Vec<Local>>,
}

struct Translator<'a> {
    module: &'a Module<'a>,
    specialisations: &'a [Specialisation],
    classes: &'a BTreeMap<Id, BindingClass>,
    /// Something still runs after the entry point's own code.
    has_epilogue: bool,
    stage: Stage,
    types: Types,
    meanings: Vec<Option<Meaning>>,
    /// The local arrays of each variable, one for each width it has scalars of, all indexed by
    /// a scalar's place in the whole.
    variables: Vec<Vec<(Width, Local)>>,
    workgroup_size: Option<[Value; 3]>,
    /// Whether neighbouring invocations are pixels next to each other.
    has_derivatives: bool,
    frame: Frame<'a>,
    calls: Vec<Id>,
    written_functions: u32,
    error: Option<Error>,
}

/// The scalars of a phi or a returned value go through local arrays of one element.
fn write_locals(builder: &mut Builder, locals: &[Local], values: &[Value]) -> Result<(), Error> {
    if locals.len() != values.len() {
        return Err(Error::Malformed);
    }
    let first = builder.integer(0);
    for (&local, &value) in locals.iter().zip(values) {
        if builder.shader().locals[local.0 as usize].width != builder.width(value) {
            return Err(Error::Malformed);
        }
        builder.write_local(local, first, value);
    }
    Ok(())
}

fn read_locals(builder: &mut Builder, locals: &[Local]) -> Vec<Value> {
    let first = builder.integer(0);
    locals
        .iter()
        .map(|&local| builder.read_local(local, first))
        .collect()
}

impl<'a> Translator<'a> {
    fn meaning(&self, id: Id) -> Result<&Meaning, Error> {
        self.meanings
            .get(id as usize)
            .and_then(Option::as_ref)
            .ok_or(Error::Malformed)
    }

    fn mean(&mut self, id: Id, meaning: Meaning) -> Result<(), Error> {
        *self.meanings.get_mut(id as usize).ok_or(Error::Malformed)? = Some(meaning);
        Ok(())
    }

    /// The scalars `id` stands for; an address for a pointer into the whole address space.
    fn values(&self, id: Id) -> Result<Rc<[Value]>, Error> {
        match self.meaning(id)? {
            Meaning::Values { values, .. } => Ok(values.clone()),
            Meaning::Pointer(Pointer {
                place: Place::Memory(memory),
                ..
            }) => Ok(Rc::from([memory.address])),
            _ => Err(Error::Malformed),
        }
    }

    /// The type of the value `id` stands for.
    fn type_of(&self, id: Id) -> Result<Id, Error> {
        match self.meaning(id)? {
            Meaning::Values { of, .. } => Ok(*of),
            _ => Err(Error::Malformed),
        }
    }

    /// The only scalar of `id`, or its first.
    fn single(&self, id: Id) -> Result<Value, Error> {
        self.values(id)?.first().copied().ok_or(Error::Malformed)
    }

    /// The bits of a constant.
    fn known(&self, builder: &Builder, id: Id) -> Result<u32, Error> {
        builder
            .known(self.single(id)?)
            .map(|bits| bits as u32)
            .ok_or(Error::Malformed)
    }

    /// `id` is `values` of type `of` from here on.
    fn put(
        &mut self,
        builder: &Builder,
        id: Id,
        of: Id,
        values: impl Into<Rc<[Value]>>,
    ) -> Result<(), Error> {
        let values = values.into();
        let fits = match self.types.leaf(of)? {
            Some((width, count)) => {
                values.len() == count as usize
                    && values.iter().all(|&value| builder.width(value) == width)
            }
            None => {
                let widths = self.types.scalars(of)?;
                values.len() == widths.len()
                    && values
                        .iter()
                        .zip(widths)
                        .all(|(&value, width)| builder.width(value) == width)
            }
        };
        match fits {
            true => self.mean(id, Meaning::Values { of, values }),
            false => Err(Error::Malformed),
        }
    }

    /// Gives an instruction's result, whose type and id are its first two words.
    fn result(
        &mut self,
        builder: &Builder,
        instruction: &Instruction<'_>,
        values: impl Into<Rc<[Value]>>,
    ) -> Result<(), Error> {
        self.put(builder, instruction.word(1)?, instruction.word(0)?, values)
    }

    fn globals(&mut self, builder: &mut Builder) -> Result<(), Error> {
        for instruction in &self.module.globals {
            match instruction.opcode {
                19..=39 | 4472 | 5341 => self.declare_type(builder, instruction)?,
                op::VARIABLE => self.variable(builder, instruction)?,
                1 => self.undefined(builder, instruction)?,
                _ => self.constant(builder, instruction)?,
            }
        }
        Ok(())
    }

    fn declare_type(
        &mut self,
        builder: &Builder,
        instruction: &Instruction<'a>,
    ) -> Result<(), Error> {
        let id = instruction.word(0)?;
        let unsupported = Error::Unsupported(u32::from(instruction.opcode));
        let of = match instruction.opcode {
            19 => Type::Void,
            20 => Type::Scalar {
                width: Width::Bool,
                is_float: false,
                is_signed: false,
            },
            21 | 22 => Type::Scalar {
                width: Width::from_bits(instruction.word(1)?)
                    .filter(|&width| width != Width::Bool)
                    .ok_or(unsupported)?,
                is_float: instruction.opcode == 22,
                is_signed: instruction.opcode == 21 && instruction.word(2)? != 0,
            },
            23 | 24 => {
                let (element, count) = (instruction.word(1)?, instruction.word(2)?);
                let is_right = match self.types.get(element)? {
                    Type::Scalar { .. } => instruction.opcode == 23,
                    Type::Vector { .. } => instruction.opcode == 24,
                    _ => false,
                };
                if !is_right || !(2..=4).contains(&count) {
                    return Err(unsupported);
                }
                match instruction.opcode {
                    23 => Type::Vector { element, count },
                    _ => Type::Matrix {
                        column: element,
                        count,
                    },
                }
            }
            25 => {
                let (is_float, is_signed) = self.types.number(instruction.word(1)?)?;
                let number = Number::new(is_float, is_signed);
                Type::Image(types::image_type(instruction.rest(2), number)?)
            }
            26 => Type::Sampler,
            27 => match self.types.get(instruction.word(1)?)? {
                Type::Image(image) => Type::SampledImage(*image),
                _ => return Err(Error::Malformed),
            },
            28 | 29 => {
                let element = instruction.word(1)?;
                let length = match instruction.opcode {
                    28 => Some(self.known(builder, instruction.word(2)?)?.max(1)),
                    _ => None,
                };
                let stride = match self.module.number(id, None, decoration::ARRAY_STRIDE) {
                    Some(stride) => stride,
                    None => self.types.natural_stride(element)?,
                };
                Type::Array {
                    element,
                    length,
                    stride,
                }
            }
            30 => {
                let members = self.types.members(self.module, id, instruction.rest(1))?;
                Type::Struct(members)
            }
            32 => Type::Pointer {
                class: instruction.word(1)?,
                to: instruction.word(2)?,
            },
            33 => Type::Function,
            39 => Type::Pointer {
                class: instruction.word(1)?,
                to: 0,
            },
            4472 => Type::RayQuery,
            5341 => Type::AccelerationStructure,
            _ => return Err(unsupported),
        };
        self.types.insert(id, of)
    }

    fn undefined(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let values: Vec<Value> = self
            .types
            .scalars(instruction.word(0)?)?
            .into_iter()
            .map(|width| builder.undefined(width))
            .collect();
        self.result(builder, instruction, values)
    }

    fn constant(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let (of, id) = (instruction.word(0)?, instruction.word(1)?);
        let given = self
            .module
            .number(id, None, decoration::SPEC_ID)
            .and_then(|wanted| self.specialisations.iter().find(|given| given.id == wanted))
            .map(|given| given.bits);
        match instruction.opcode {
            41 | 42 | 48 | 49 => {
                let is_true = matches!(instruction.opcode, 41 | 48);
                let value = builder.truth(given.map_or(is_true, |bits| bits as u32 != 0));
                self.put(builder, id, of, [value])?;
            }
            43 | 50 => {
                let width = self.types.width(of)?;
                let high = instruction.operands.get(3).copied().unwrap_or(0);
                let bits = u64::from(high) << 32 | u64::from(instruction.word(2)?);
                let value = builder.constant(given.unwrap_or(bits), width);
                self.put(builder, id, of, [value])?;
            }
            44 | 51 => self.construct(builder, instruction)?,
            4461 | 4462 => self.replicate(builder, instruction)?,
            46 => {
                let zeros = self.zeros(builder, of)?;
                self.put(builder, id, of, zeros)?;
            }
            52 => {
                let opcode = u16::try_from(instruction.word(2)?).map_err(|_| Error::Malformed)?;
                let mut operands = alloc::vec![of, id];
                operands.extend_from_slice(instruction.rest(3));
                let inner = Instruction {
                    opcode,
                    operands: &operands,
                };
                self.instruction(builder, &inner)?;
            }
            opcode => return Err(Error::Unsupported(u32::from(opcode))),
        }
        if self.module.number(id, None, decoration::BUILT_IN) == Some(stage::WORKGROUP_SIZE) {
            let size = self.values(id)?;
            self.workgroup_size = <[Value; 3]>::try_from(&*size).ok();
        }
        Ok(())
    }

    fn zeros(&self, builder: &mut Builder, of: Id) -> Result<Vec<Value>, Error> {
        Ok(self
            .types
            .scalars(of)?
            .into_iter()
            .map(|width| builder.constant(0, width))
            .collect())
    }

    fn modes(&mut self, builder: &mut Builder) -> Result<(), Error> {
        let mut size = None;
        for &(mode, operands, are_ids) in &self.module.modes {
            let number = |index: usize| -> Result<u32, Error> {
                let word = *operands.get(index).ok_or(Error::Malformed)?;
                match are_ids {
                    true => self.known(builder, word),
                    false => Ok(word),
                }
            };
            let mut execution = builder.shader().execution;
            let mut floats = builder.shader().floats;
            match mode {
                0 => execution.invocations = number(0)?,
                1 => execution.spacing = Spacing::Equal,
                2 => execution.spacing = Spacing::FractionalEven,
                3 => execution.spacing = Spacing::FractionalOdd,
                4 => execution.clockwise = true,
                9 => execution.early_tests = true,
                10 => execution.point_mode = true,
                14 => execution.depth = DepthPromise::Greater,
                15 => execution.depth = DepthPromise::Less,
                16 => execution.depth = DepthPromise::Unchanged,
                17 | 38 => size = Some([number(0)?, number(1)?, number(2)?]),
                19 => execution.input = Topology::Points,
                20 => execution.input = Topology::Lines,
                21 => execution.input = Topology::LinesAdjacency,
                22 => execution.input = Topology::Triangles,
                23 => execution.input = Topology::TrianglesAdjacency,
                24 => execution.input = Topology::Quads,
                25 => execution.input = Topology::Isolines,
                26 => execution.vertices = number(0)?,
                27 => execution.output = Topology::Points,
                28 => execution.output = Topology::LineStrip,
                29 => execution.output = Topology::TriangleStrip,
                35 => execution.subgroup_size = number(0)?,
                4459 | 4460 => match (mode, number(0)?) {
                    (4459, 32) => floats.keep_small_32 = true,
                    (4459, _) => floats.keep_small_others = true,
                    (_, 32) => floats.flush_small_32 = true,
                    _ => {}
                },
                4461 => floats.keep_special = true,
                5269 => execution.output = Topology::Lines,
                5270 => execution.primitives = number(0)?,
                5298 => execution.output = Topology::Triangles,
                5289 | 5290 => {
                    self.has_derivatives = true;
                    execution.quads = match mode {
                        5289 => Quads::Square,
                        _ => Quads::Row,
                    };
                }
                5366..=5371 => execution.ordered_fragments = true,
                _ => {}
            }
            let shader = builder.shader_mut();
            shader.execution = execution;
            shader.floats = floats;
        }
        if let Some(known) = self.workgroup_size {
            let known = known.map(|value| builder.known(value).map(|bits| bits as u32));
            if let [Some(x), Some(y), Some(z)] = known {
                size = Some([x, y, z]);
            }
        }
        builder.shader_mut().execution.workgroup = size.unwrap_or([1; 3]);
        Ok(())
    }

    /// Writes the function `id` here; its result's scalars.
    fn call(
        &mut self,
        builder: &mut Builder,
        id: Id,
        arguments: Vec<Meaning>,
    ) -> Result<Vec<Value>, Error> {
        let module = self.module;
        let function = module.functions.get(&id).ok_or(Error::Malformed)?;
        self.written_functions += 1;
        if self.calls.len() >= MOST_CALLS || self.written_functions > MOST_WRITTEN_FUNCTIONS {
            return Err(Error::TooLarge);
        }
        if self.calls.contains(&id)
            || function.blocks.is_empty()
            || function.parameters.len() != arguments.len()
        {
            return Err(Error::Malformed);
        }
        for (&parameter, argument) in function.parameters.iter().zip(arguments) {
            self.mean(parameter, argument)?;
        }
        let successors = function.successors(|value| self.case_words(function, value))?;
        let around = match self.calls.is_empty() && !self.has_epilogue {
            true => None,
            false => Some(builder.begin_block()),
        };
        let returned = self
            .types
            .scalars(function.result_type)?
            .into_iter()
            .map(|width| builder.local(width, 1))
            .collect();
        let frame = Frame {
            function: Some(function),
            around,
            returned,
            phis: self.phis(builder, function)?,
        };
        let outer = core::mem::replace(&mut self.frame, frame);
        self.calls.push(id);
        let is_structured = structure(&successors, builder, self).is_ok();
        self.calls.pop();
        let frame = core::mem::replace(&mut self.frame, outer);
        if around.is_some() {
            builder.end();
        }
        match self.error {
            Some(error) => Err(error),
            None if is_structured => Ok(read_locals(builder, &frame.returned)),
            None => Err(Error::Malformed),
        }
    }

    /// The words a switch on `value` has for each case's number.
    fn case_words(&self, function: &Function<'_>, value: Id) -> Result<usize, Error> {
        let of = function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .find(|instruction| {
                instruction.operands.get(1) == Some(&value)
                    && instruction
                        .operands
                        .first()
                        .is_some_and(|&of| self.types.get(of).is_ok())
            })
            .map(|instruction| instruction.word(0))
            .unwrap_or_else(|| self.type_of(value))?;
        Ok(match self.types.width(of)? {
            Width::W64 => 2,
            _ => 1,
        })
    }

    fn phis(
        &self,
        builder: &mut Builder,
        function: &Function<'_>,
    ) -> Result<BTreeMap<Id, Vec<Local>>, Error> {
        let mut phis = BTreeMap::new();
        for block in &function.blocks {
            for phi in block
                .instructions
                .iter()
                .filter(|phi| phi.opcode == op::PHI)
            {
                let of = phi.word(0)?;
                let widths = match self.types.get(of)? {
                    Type::Pointer { class, .. } if *class != class::PHYSICAL_STORAGE_BUFFER => {
                        alloc::vec![Width::W32]
                    }
                    _ => self.types.scalars(of)?,
                };
                let locals = widths
                    .into_iter()
                    .map(|width| builder.local(width, 1))
                    .collect();
                phis.insert(phi.word(1)?, locals);
            }
        }
        Ok(phis)
    }

    /// What a phi's value is at the start of its block.
    fn phi(&mut self, builder: &mut Builder, phi: &Instruction<'_>) -> Result<(), Error> {
        let (of, id) = (phi.word(0)?, phi.word(1)?);
        let locals = self.frame.phis.get(&id).ok_or(Error::Malformed)?;
        let values = read_locals(builder, locals);
        match *self.types.get(of)? {
            Type::Pointer { class, to } if class != class::PHYSICAL_STORAGE_BUFFER => {
                let function = self.frame.function.ok_or(Error::Malformed)?;
                let memory = self
                    .memory_behind(builder, function, id, &mut Vec::new())
                    .ok_or(Error::Unsupported(u32::from(op::PHI)))?;
                let pointer = Pointer {
                    of,
                    to,
                    place: Place::Memory(Memory {
                        address: values[0],
                        alignment: 1,
                        matrix: None,
                        spread: None,
                        ..memory
                    }),
                };
                self.mean(id, Meaning::Pointer(pointer))
            }
            _ => self.put(builder, id, of, values),
        }
    }

    /// The memory a pointer a phi chose is in, found through what it was made from: a phi may
    /// come before its last source is written.
    fn memory_behind(
        &self,
        builder: &mut Builder,
        function: &Function<'_>,
        id: Id,
        seen: &mut Vec<Id>,
    ) -> Option<Memory> {
        if seen.contains(&id) || seen.len() > MOST_CALLS {
            return None;
        }
        seen.push(id);
        let made = function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .find(|made| {
                matches!(made.opcode, 65..=67 | 70 | 83 | 169 | op::PHI)
                    && made.operands.get(1) == Some(&id)
            });
        match made {
            Some(phi) if phi.opcode == op::PHI => phi
                .rest(2)
                .iter()
                .step_by(2)
                .find_map(|&source| self.memory_behind(builder, function, source, seen)),
            Some(made) => {
                let source = 2 + usize::from(made.opcode == 169);
                self.memory_behind(builder, function, *made.operands.get(source)?, seen)
            }
            None => {
                let pointer = self.pointer(builder, id).ok()?;
                self.into_buffer(builder, pointer).ok()?.memory().cloned()
            }
        }
    }

    fn hand_to_phis(&mut self, builder: &mut Builder, from: usize, to: usize) -> Result<(), Error> {
        let function = self.frame.function.ok_or(Error::Malformed)?;
        let label = function.blocks[from].label;
        for phi in &function.blocks[to].instructions {
            if phi.opcode != op::PHI {
                continue;
            }
            let source = phi
                .rest(2)
                .chunks_exact(2)
                .find(|pair| pair[1] == label)
                .ok_or(Error::Malformed)?[0];
            let values = self.values(source)?;
            let locals = self.frame.phis.get(&phi.word(1)?).ok_or(Error::Malformed)?;
            write_locals(builder, locals, &values)?;
        }
        Ok(())
    }

    fn block(&mut self, builder: &mut Builder, block: usize) -> Result<Exit, Error> {
        let function = self.frame.function.ok_or(Error::Malformed)?;
        let (end, instructions) = function.blocks[block]
            .instructions
            .split_last()
            .ok_or(Error::Malformed)?;
        for instruction in instructions {
            self.instruction(builder, instruction)?;
        }
        self.exit(builder, function, end)
    }

    fn exit(
        &mut self,
        builder: &mut Builder,
        function: &Function<'_>,
        end: &Instruction<'_>,
    ) -> Result<Exit, Error> {
        Ok(match end.opcode {
            op::BRANCH => Exit::Goto(function.block_of(end.word(0)?)?),
            op::BRANCH_CONDITIONAL => {
                let condition = self.single(end.word(0)?)?;
                if builder.width(condition) != Width::Bool {
                    return Err(Error::Malformed);
                }
                Exit::Branch {
                    condition,
                    yes: function.block_of(end.word(1)?)?,
                    no: function.block_of(end.word(2)?)?,
                }
            }
            op::SWITCH => {
                let value = self.single(end.word(0)?)?;
                let width = builder.width(value);
                let words = match width {
                    Width::W64 => 2,
                    _ => 1,
                };
                let mut cases = Vec::new();
                for case in end.rest(2).chunks_exact(words + 1) {
                    let high = if words == 2 { case[1] } else { 0 };
                    let number = (u64::from(high) << 32 | u64::from(case[0])) & width.mask();
                    cases.push((number, function.block_of(case[words])?));
                }
                Exit::Switch {
                    value,
                    cases,
                    default: function.block_of(end.word(1)?)?,
                }
            }
            252 | 4416 => {
                builder.effect(Kind::Demote(None));
                Exit::Return
            }
            253 => self.leave(),
            254 => {
                let values = self.values(end.word(0)?)?;
                write_locals(builder, &self.frame.returned, &values)?;
                self.leave()
            }
            255 => Exit::Unreachable,
            4448 | 4449 => {
                builder.effect(Kind::EndAnyHit {
                    is_hit: end.opcode == 4449,
                });
                Exit::Return
            }
            5294 => {
                let counts = [
                    self.single(end.word(0)?)?,
                    self.single(end.word(1)?)?,
                    self.single(end.word(2)?)?,
                ];
                builder.effect(Kind::EmitMeshTasks(Few::new(&counts)));
                Exit::Return
            }
            opcode => return Err(Error::Unsupported(u32::from(opcode))),
        })
    }

    fn leave(&self) -> Exit {
        self.frame.around.map_or(Exit::Return, Exit::Leave)
    }

    fn instruction(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        if builder.shader().widths.len() > MOST_VALUES {
            return Err(Error::TooLarge);
        }
        match instruction.opcode {
            0 | 246 | 247 | 256 | 257 | 5630 => Ok(()),
            1 => self.undefined(builder, instruction),
            12 | 109..=205 | 4427 | 4450..=4455 => {
                let is_exact = instruction
                    .operands
                    .get(1)
                    .is_some_and(|&id| self.module.has(id, None, decoration::NO_CONTRACTION));
                let was_exact = builder.set_exact(is_exact);
                let done = match instruction.opcode {
                    12 => self.extended(builder, instruction),
                    _ => self.arithmetic(builder, instruction),
                };
                builder.set_exact(was_exact);
                done
            }
            57 => {
                let arguments = instruction
                    .rest(3)
                    .iter()
                    .map(|&id| self.meaning(id).cloned())
                    .collect::<Result<_, _>>()?;
                let values = self.call(builder, instruction.word(2)?, arguments)?;
                match self.types.get(instruction.word(0)?)? {
                    Type::Void => Ok(()),
                    _ => self.result(builder, instruction, values),
                }
            }
            op::VARIABLE => self.variable(builder, instruction),
            60 | 86..=107 | 305..=316 | 320 => self.image(builder, instruction),
            61..=68 | 70 | 227..=242 | 401..=403 | 5614 | 5615 | 6035 => {
                self.memory(builder, instruction)
            }
            77..=84 | 400 | 4463 => self.composite(builder, instruction),
            op::PHI => self.phi(builder, instruction),
            5631 => {
                let meaning = self.meaning(instruction.word(2)?)?.clone();
                self.mean(instruction.word(1)?, meaning)
            }
            224 | 225 | 333..=366 | 4421 | 4422 | 4428..=4432 | 5110 | 5111 => {
                self.group(builder, instruction)
            }
            _ => self.event(builder, instruction),
        }
    }
}

impl Blocks for Translator<'_> {
    fn write(&mut self, builder: &mut Builder, block: usize) -> Exit {
        if self.error.is_some() {
            return Exit::Unreachable;
        }
        self.block(builder, block).unwrap_or_else(|error| {
            self.error = Some(error);
            Exit::Unreachable
        })
    }

    fn jump(&mut self, builder: &mut Builder, from: usize, to: usize) {
        if self.error.is_none() {
            self.error = self.hand_to_phis(builder, from, to).err();
        }
    }
}
