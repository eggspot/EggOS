//! Reads the shaders of Direct3D 8 and 9: vertex and pixel shaders 1.0 to 3.0. Their constants
//! are the uniform buffers [`state`] names, samplers and textures bindings numbered as the
//! sampler registers are, and values between the stages go by their usage.

mod arithmetic;
pub mod state;
mod texture;
mod tokens;

#[cfg(test)]
mod tests;

pub use crate::dxbc::Error;

use crate::builder::Builder;
use crate::dxbc::declare::{Cell, Registers, add_varying};
use crate::dxbc::operand::{read_words, write_outputs};
use crate::ir::{
    Access, Alu, Dimension, InputPlace, Interpolation, Kind, Label, Local, Sampling, Shader, Stage,
    SystemValue, Value, Varying, Width, slot,
};
use crate::passes::{optimise, repair_scopes};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use state::{FLOAT_CONSTANTS, FOG_SLOT, INTEGER_CONSTANTS, State, semantic_slot, uniform, usage};
use tokens::{Change, Program, Relative, Source, Step, Target, file, op};

/// A vertex shader's input: what the vertex declaration names it by, and its slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attribute {
    pub usage: u32,
    pub index: u32,
    pub register: u32,
}

/// A constant the shader defines itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Defined {
    pub register: u32,
    /// Four floats' bits.
    pub bits: [u32; 4],
}

/// A shader, and what the program that runs it must know.
#[derive(Debug, Clone)]
pub struct Compiled {
    pub shader: Shader,
    pub attributes: Vec<Attribute>,
    /// The samplers used, a bit each.
    pub samplers: u16,
    /// The float constants the shader defines: when one is read by a number only known while it
    /// runs, they belong in the buffer in place of the program's own.
    pub defined: Vec<Defined>,
    pub has_indexed_constants: bool,
    /// One more than the highest float constant read by its number.
    pub float_constants: u32,
}

const MOST_CALLS: u32 = 32;
const MOST_WRITTEN: u32 = 1 << 18;
const TEMPS: u32 = 32;
const REGISTERS: u32 = 32;

/// The registers of a vertex shader's outputs before 3.0, after its eight texture coordinates.
const POSITION_REGISTER: u32 = 12;
const FOG_REGISTER: u32 = 13;
const POINT_SIZE_REGISTER: u32 = 14;
const FIRST_COLOUR_REGISTER: u32 = 15;
/// The registers of a pixel shader's inputs: its colours, then its texture coordinates.
const FIRST_COORDINATE: u32 = 16;

/// How many words the program that starts at `words` has, its end included.
///
/// # Errors
/// When it doesn't end within `words`.
pub fn length(words: &[u32]) -> Result<usize, Error> {
    let mut at = 1;
    loop {
        let token = *words.get(at).ok_or(Error::Malformed)?;
        at += 1;
        match token & 0xffff {
            op::END => return Ok(at),
            op::COMMENT => at += (token >> 16 & 0x7fff) as usize,
            op::DEF if words[0] >> 8 & 0xff == 1 => at += 5,
            _ if words[0] >> 8 & 0xff == 1 => {
                while words.get(at).is_some_and(|word| word >> 31 != 0) {
                    at += 1;
                }
            }
            op::PHASE => {}
            _ => at += (token >> 24 & 0xf) as usize,
        }
    }
}

/// The shader in `words`, written for `state` and already optimised.
///
/// # Errors
/// When the program can't be used.
pub fn compile(words: &[u32], state: &State) -> Result<Compiled, Error> {
    let program = Program::read(words)?;
    let stage = match program.is_pixel {
        true => Stage::Fragment,
        false => Stage::Vertex,
    };
    let mut builder = Builder::new(Shader::new(stage));
    builder.shader_mut().floats.flush_small_32 = true;
    let mut translator = Translator {
        temps: builder.local(Width::W32, 4 * TEMPS),
        inputs: builder.local(Width::W32, 4 * REGISTERS),
        outputs: builder.local(Width::W32, 4 * REGISTERS),
        address: builder.local(Width::W32, 4),
        predicate: builder.local(Width::Bool, 4),
        depth: builder.local(Width::W32, 1),
        output_cells: Registers::default(),
        program: &program,
        state,
        labels: BTreeMap::new(),
        floats: BTreeMap::new(),
        integers: BTreeMap::new(),
        truths: BTreeMap::new(),
        dimensions: BTreeMap::new(),
        attributes: Vec::new(),
        samplers: 0,
        has_indexed_constants: false,
        float_constants: 0,
        writes_depth: false,
        counters: Vec::new(),
        rows: Vec::new(),
        calls: 0,
        written: 0,
    };
    translator.declare_all(&mut builder)?;
    translator.body(&mut builder, 0)?;
    translator.finish(&mut builder);
    let mut shader = builder.finish();
    repair_scopes(&mut shader);
    optimise(&mut shader);
    Ok(Compiled {
        shader,
        attributes: translator.attributes,
        samplers: translator.samplers,
        defined: translator
            .floats
            .into_iter()
            .map(|(register, bits)| Defined { register, bits })
            .collect(),
        has_indexed_constants: translator.has_indexed_constants,
        float_constants: translator.float_constants,
    })
}

/// A construct that is open where a step is.
enum Open {
    If {
        has_else: bool,
    },
    Loop {
        again: Label,
        out: Label,
        /// How often it still runs.
        left: Local,
        /// The loop counter and what is added to it each time.
        counter: Option<(Local, Value)>,
    },
}

/// Where a step's result goes, once the step beside it has read its operands.
struct Pending {
    target: Target,
    condition: Option<[Value; 4]>,
    values: Vec<Value>,
}

struct Translator<'a> {
    program: &'a Program<'a>,
    state: &'a State,
    temps: Local,
    inputs: Local,
    outputs: Local,
    address: Local,
    predicate: Local,
    depth: Local,
    output_cells: Registers,
    labels: BTreeMap<u32, usize>,
    floats: BTreeMap<u32, [u32; 4]>,
    integers: BTreeMap<u32, [u32; 4]>,
    truths: BTreeMap<u32, bool>,
    /// The dimension each sampler was declared with.
    dimensions: BTreeMap<u32, Dimension>,
    attributes: Vec<Attribute>,
    samplers: u16,
    has_indexed_constants: bool,
    float_constants: u32,
    writes_depth: bool,
    /// The counters of the loops around, the innermost last.
    counters: Vec<Local>,
    /// The products of a texture matrix computed so far.
    rows: Vec<Value>,
    calls: u32,
    written: u32,
}

fn places_of(mask: u8) -> impl Iterator<Item = u8> + Clone {
    (0..4).filter(move |place| mask & 1 << place != 0)
}

impl Translator<'_> {
    fn is_before(&self, major: u32) -> bool {
        self.program.major < major
    }

    fn declare_all(&mut self, builder: &mut Builder) -> Result<(), Error> {
        let program = self.program;
        for (at, step) in program.steps.iter().enumerate() {
            let target = step.target;
            match (step.opcode, target) {
                (30, _) => {
                    let label = step.sources.first().ok_or(Error::Malformed)?;
                    self.labels.insert(label.number, at + 1);
                }
                (op::DEF | op::DEFI, Some(target)) => {
                    let bits =
                        <[u32; 4]>::try_from(&step.words[..4]).map_err(|_| Error::Malformed)?;
                    match step.opcode {
                        op::DEF => self.floats.insert(target.number, bits),
                        _ => self.integers.insert(target.number, bits),
                    };
                }
                (op::DEFB, Some(target)) => {
                    self.truths.insert(target.number, step.words[0] != 0);
                }
                (op::DCL, Some(target)) => self.declare(builder, step.words[0], target)?,
                (87 | 84, _) => self.writes_depth = true,
                (_, Some(target)) if target.file == file::PIXEL_DEPTH => {
                    self.writes_depth = true;
                }
                _ => {}
            }
        }
        match (program.is_pixel, self.is_before(3)) {
            (true, true) => self.fixed_pixel_inputs(builder),
            (false, true) => self.fixed_vertex_outputs(builder),
            _ => {}
        }
        if program.is_pixel {
            self.pixel_outputs(builder);
        }
        Ok(())
    }

    /// Reads an input's components into its register.
    fn take_input(
        &mut self,
        builder: &mut Builder,
        register: u32,
        varying: Varying,
        from: impl Fn(&mut Builder, u8) -> Value,
    ) {
        for place in places_of(varying.components) {
            let value = from(builder, place);
            let index = builder.integer(4 * register + u32::from(place));
            builder.write_local(self.inputs, index, value);
        }
        add_varying(&mut builder.shader_mut().inputs, varying);
    }

    fn declare(&mut self, builder: &mut Builder, word: u32, target: Target) -> Result<(), Error> {
        let (usage, index) = (word & 0x1f, word >> 16 & 0xf);
        if target.file == file::SAMPLER {
            let dimension = match word >> 27 & 0xf {
                3 => Dimension::Cube,
                4 => Dimension::Three,
                _ => Dimension::Two,
            };
            self.dimensions.insert(target.number, dimension);
            return Ok(());
        }
        if target.number >= FIRST_COORDINATE && target.file != file::MISCELLANEOUS {
            return Err(Error::Malformed);
        }
        match (self.program.is_pixel, target.file) {
            (false, file::INPUT) => {
                self.attributes.push(Attribute {
                    usage,
                    index,
                    register: target.number,
                });
                let slot = target.number as crate::ir::Slot;
                self.take_input(
                    builder,
                    target.number,
                    Varying::float(slot, 0xf),
                    |builder, place| read_slot(builder, slot, place),
                );
            }
            (false, file::OUTPUT) if !self.is_before(3) => {
                for (place, component) in (0..).zip(places_of(target.mask)) {
                    let (slot, component) = match (usage, index) {
                        (usage::POSITION, 0) => (slot::POSITION, component),
                        (usage::POINT_SIZE, 0) if place == 0 => (slot::POINT_SIZE, 0),
                        (usage::POINT_SIZE, 0) => continue,
                        _ => match semantic_slot(usage, index) {
                            Some(slot) => (slot, component),
                            None => return Err(Error::Unsupported(usage)),
                        },
                    };
                    self.put_output(builder, target.number, component, slot, 0);
                }
            }
            (true, file::INPUT) if !self.is_before(3) => {
                let Some(slot) = semantic_slot(usage, index) else {
                    return Err(Error::Unsupported(usage));
                };
                let is_coordinate = usage == usage::TEXTURE_COORDINATE;
                self.take_pixel_input(
                    builder,
                    target.number,
                    Varying {
                        sampling: match target.is_centroid {
                            true => Sampling::Centroid,
                            false => Sampling::Centre,
                        },
                        ..Varying::float(slot, target.mask)
                    },
                    is_coordinate,
                    usage == usage::COLOUR,
                );
            }
            _ => {}
        }
        Ok(())
    }

    /// Declares one component of an output, which starts as the bits `first`.
    fn put_output(
        &mut self,
        builder: &mut Builder,
        register: u32,
        place: u8,
        slot: crate::ir::Slot,
        first: u32,
    ) {
        let component = match slot {
            slot::POINT_SIZE => 0,
            _ => place,
        };
        self.output_cells
            .set(register, place, Cell::Slot { slot, component });
        let index = builder.integer(4 * register + u32::from(place));
        let first = builder.integer(first);
        builder.write_local(self.outputs, index, first);
        add_varying(
            &mut builder.shader_mut().outputs,
            Varying::float(slot, 1 << component),
        );
    }

    fn take_pixel_input(
        &mut self,
        builder: &mut Builder,
        register: u32,
        mut varying: Varying,
        is_coordinate: bool,
        is_colour: bool,
    ) {
        if is_colour && self.state.is_flat {
            varying.interpolation = Interpolation::Flat;
        }
        let slot = varying.slot;
        let uses_point = is_coordinate && self.state.point_coordinates;
        self.take_input(builder, register, varying, |builder, place| match place {
            0 | 1 if uses_point => builder.system(SystemValue::PointCoordinate(place)),
            2 | 3 if uses_point => builder.float(f64::from(place - 2), Width::W32),
            _ => read_slot(builder, slot, place),
        });
    }

    fn fixed_pixel_inputs(&mut self, builder: &mut Builder) {
        let mut used = [[false; 16]; 2];
        for step in &self.program.steps {
            let from = step
                .sources
                .iter()
                .map(|source| (source.file, source.number));
            let to = step
                .target
                .iter()
                .map(|target| (target.file, target.number));
            for (of, number) in from.chain(to) {
                let table = match of {
                    file::INPUT => 0,
                    file::ADDRESS => 1,
                    _ => continue,
                };
                if let Some(used) = used[table].get_mut(number as usize) {
                    *used = true;
                }
            }
        }
        for number in 0..FIRST_COORDINATE {
            if used[0][number as usize] && number < 2 {
                let slot = semantic_slot(usage::COLOUR, number).unwrap_or_default();
                self.take_pixel_input(builder, number, Varying::float(slot, 0xf), false, true);
            }
            if used[1][number as usize] {
                let register = FIRST_COORDINATE + number;
                let slot = number as crate::ir::Slot;
                self.take_pixel_input(builder, register, Varying::float(slot, 0xf), true, false);
            }
        }
    }

    fn fixed_vertex_outputs(&mut self, builder: &mut Builder) {
        let one = 1f32.to_bits();
        let mut declared = [false; REGISTERS as usize];
        for step in &self.program.steps {
            let Some(target) = step.target else {
                continue;
            };
            let Some(register) = self.output_register(&target) else {
                continue;
            };
            if core::mem::replace(&mut declared[register as usize], true) {
                continue;
            }
            for place in 0..4 {
                let (slot, first) = match register {
                    POSITION_REGISTER => (slot::POSITION, 0),
                    FOG_REGISTER if place == 0 => (FOG_SLOT, one),
                    POINT_SIZE_REGISTER if place == 0 => (slot::POINT_SIZE, one),
                    FOG_REGISTER | POINT_SIZE_REGISTER => continue,
                    FIRST_COLOUR_REGISTER.. => {
                        let index = register - FIRST_COLOUR_REGISTER;
                        let slot = semantic_slot(usage::COLOUR, index).unwrap_or_default();
                        (slot, if index == 0 { one } else { 0 })
                    }
                    _ => (register as crate::ir::Slot, 0),
                };
                self.put_output(builder, register, place, slot, first);
            }
        }
    }

    fn pixel_outputs(&mut self, builder: &mut Builder) {
        let program = self.program;
        for step in &program.steps {
            let Some(target) = step.target else {
                continue;
            };
            if target.file == file::PIXEL_COLOUR && target.number < 4 {
                for place in 0..4 {
                    if self.output_cells.get(target.number, place).is_none() {
                        let slot = target.number as crate::ir::Slot;
                        self.put_output(builder, target.number, place, slot, 0);
                    }
                }
            }
        }
        if self.is_before(2) {
            for place in 0..4 {
                self.put_output(builder, 0, place, 0, 0);
            }
        }
        if self.writes_depth {
            builder
                .shader_mut()
                .outputs
                .push(Varying::float(slot::FRAGMENT_DEPTH, 1));
        }
    }

    /// The register of `outputs` a target is.
    fn output_register(&self, target: &Target) -> Option<u32> {
        let register = match (self.program.is_pixel, target.file) {
            (true, file::PIXEL_COLOUR) | (false, file::OUTPUT) => target.number,
            (false, file::RASTER_OUTPUT) => POSITION_REGISTER + target.number.min(2),
            (false, file::COLOUR_OUTPUT) => FIRST_COLOUR_REGISTER + target.number.min(1),
            _ => return None,
        };
        (register < REGISTERS).then_some(register)
    }

    fn body(&mut self, builder: &mut Builder, first: usize) -> Result<(), Error> {
        let program = self.program;
        let exit = builder.begin_block();
        let mut open: Vec<Open> = Vec::new();
        let mut at = first;
        while let Some(step) = program.steps.get(at) {
            self.written += 1;
            if self.written > MOST_WRITTEN {
                return Err(Error::TooLarge);
            }
            at += 1;
            match step.opcode {
                28 if open.is_empty() => break,
                28 => builder.branch(exit, Vec::new()),
                30 => break,
                0 | op::DCL | op::DEF | op::DEFB | op::DEFI | op::PHASE => {}
                25 | 26 => self.call(builder, step)?,
                27 | 29 | 38..=45 | 96 => self.flow(builder, &mut open, step)?,
                _ => {
                    let mut results = Vec::new();
                    results.extend(self.step(builder, step)?);
                    while let Some(beside) = program.steps.get(at).filter(|step| step.is_paired) {
                        results.extend(self.step(builder, beside)?);
                        at += 1;
                    }
                    for result in results {
                        self.commit(builder, &result)?;
                    }
                }
            }
        }
        if !open.is_empty() {
            return Err(Error::Malformed);
        }
        builder.end();
        Ok(())
    }

    fn call(&mut self, builder: &mut Builder, step: &Step<'_>) -> Result<(), Error> {
        let label = step.sources.first().ok_or(Error::Malformed)?.number;
        let first = *self.labels.get(&label).ok_or(Error::Malformed)?;
        if self.calls >= MOST_CALLS {
            return Err(Error::Malformed);
        }
        if step.opcode == 26 {
            let condition = self.truth(builder, step.sources.get(1))?;
            builder.begin_if(condition);
        }
        self.calls += 1;
        self.body(builder, first)?;
        self.calls -= 1;
        if step.opcode == 26 {
            builder.end();
        }
        Ok(())
    }

    /// A truth constant or a component of the predicate.
    fn truth(&mut self, builder: &mut Builder, source: Option<&Source>) -> Result<Value, Error> {
        let source = source.ok_or(Error::Malformed)?;
        let value = match source.file {
            file::PREDICATE => {
                let index = builder.integer(source.swizzle[0].into());
                builder.read_local(self.predicate, index)
            }
            file::TRUTH_CONSTANT => match self.truths.get(&source.number) {
                Some(&known) => builder.truth(known),
                None => {
                    let word = state::truth_constants(builder);
                    let place = builder.integer(source.number & 31);
                    let one = builder.integer(1);
                    let bit = builder.alu(Alu::ExtractUnsigned, &[word, place, one]);
                    builder.is_nonzero(bit)
                }
            },
            other => return Err(Error::Unsupported(other)),
        };
        Ok(match source.change {
            Change::Not => builder.not(value),
            _ => value,
        })
    }

    fn compared(&mut self, builder: &mut Builder, step: &Step<'_>) -> Result<Value, Error> {
        let [a, b, ..] = &step.sources[..] else {
            return Err(Error::Malformed);
        };
        let a = self.read(builder, a, &[0])?[0];
        let b = self.read(builder, b, &[0])?[0];
        arithmetic::compare(builder, step.controls & 7, a, b)
    }

    fn integer_constant(
        &mut self,
        builder: &mut Builder,
        source: Option<&Source>,
    ) -> Result<Vec<Value>, Error> {
        let source = source
            .filter(|source| source.file == file::INTEGER_CONSTANT)
            .ok_or(Error::Malformed)?;
        if let Some(bits) = self.integers.get(&source.number) {
            return Ok(bits.iter().map(|&bits| builder.integer(bits)).collect());
        }
        let address = builder.integer(16 * source.number);
        let access = Access {
            constant: true,
            ..Access::default()
        };
        let space = uniform(INTEGER_CONSTANTS);
        Ok(read_words(builder, space, address, &[0, 1, 2], access))
    }

    fn flow(
        &mut self,
        builder: &mut Builder,
        open: &mut Vec<Open>,
        step: &Step<'_>,
    ) -> Result<(), Error> {
        let first = builder.integer(0);
        match step.opcode {
            27 | 38 => {
                let is_counted = step.opcode == 27;
                let constant = step.sources.get(usize::from(is_counted));
                let numbers = self.integer_constant(builder, constant)?;
                let left = builder.local(Width::W32, 1);
                builder.write_local(left, first, numbers[0]);
                let counter = is_counted.then(|| {
                    let counter = builder.local(Width::W32, 1);
                    builder.write_local(counter, first, numbers[1]);
                    self.counters.push(counter);
                    (counter, numbers[2])
                });
                let out = builder.begin_block();
                let (again, _) = builder.begin_loop(Vec::new());
                let now = builder.read_local(left, first);
                let is_done = builder.alu(Alu::SLess, &[first, now]);
                let is_done = builder.not(is_done);
                builder.begin_if(is_done);
                builder.branch(out, Vec::new());
                builder.end();
                open.push(Open::Loop {
                    again,
                    out,
                    left,
                    counter,
                });
            }
            29 | 39 => {
                let Some(Open::Loop {
                    again,
                    left,
                    counter,
                    ..
                }) = open.pop()
                else {
                    return Err(Error::Malformed);
                };
                if let Some((counter, step)) = counter {
                    let now = builder.read_local(counter, first);
                    let next = builder.iadd(now, step);
                    builder.write_local(counter, first, next);
                    self.counters.pop();
                }
                let now = builder.read_local(left, first);
                let next = builder.iadd_constant(now, u32::MAX);
                builder.write_local(left, first, next);
                builder.branch(again, Vec::new());
                builder.end();
                builder.effect(Kind::Unreachable);
                builder.end();
            }
            40 | 41 => {
                let condition = match step.opcode {
                    40 => self.truth(builder, step.sources.first())?,
                    _ => self.compared(builder, step)?,
                };
                builder.begin_if(condition);
                open.push(Open::If { has_else: false });
            }
            42 => {
                let Some(Open::If {
                    has_else: has_else @ false,
                }) = open.last_mut()
                else {
                    return Err(Error::Malformed);
                };
                *has_else = true;
                builder.begin_else();
            }
            43 => match open.pop() {
                Some(Open::If { .. }) => builder.end(),
                _ => return Err(Error::Malformed),
            },
            _ => {
                let out = open
                    .iter()
                    .rev()
                    .find_map(|open| match open {
                        Open::Loop { out, .. } => Some(*out),
                        Open::If { .. } => None,
                    })
                    .ok_or(Error::Malformed)?;
                let condition = match step.opcode {
                    44 => None,
                    45 => Some(self.compared(builder, step)?),
                    _ => Some(self.truth(builder, step.sources.first())?),
                };
                if let Some(condition) = condition {
                    builder.begin_if(condition);
                }
                builder.branch(out, Vec::new());
                if condition.is_some() {
                    builder.end();
                }
            }
        }
        Ok(())
    }

    /// What a relative register's number adds, as an integer.
    fn further(&mut self, builder: &mut Builder, relative: Relative) -> Result<Value, Error> {
        match relative.file {
            file::LOOP_COUNTER => {
                let counter = *self.counters.last().ok_or(Error::Malformed)?;
                let first = builder.integer(0);
                Ok(builder.read_local(counter, first))
            }
            file::ADDRESS => {
                let index = builder.integer(relative.component.into());
                Ok(builder.read_local(self.address, index))
            }
            other => Err(Error::Unsupported(other)),
        }
    }

    /// The place of a component in an array of registers.
    fn place(
        &mut self,
        builder: &mut Builder,
        number: u32,
        component: u8,
        relative: Option<Relative>,
    ) -> Result<Value, Error> {
        let place = 4 * number + u32::from(component);
        Ok(match relative {
            Some(relative) => {
                let further = self.further(builder, relative)?;
                let further = builder.imul_constant(further, 4);
                builder.iadd_constant(further, place)
            }
            None => builder.integer(place),
        })
    }

    /// The bits of a register's components, without what the operand does to them.
    fn raw(
        &mut self,
        builder: &mut Builder,
        source: &Source,
        components: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let (cells, number) = match source.file {
            file::TEMP => (self.temps, source.number),
            file::INPUT => (self.inputs, source.number),
            file::ADDRESS if self.program.is_pixel => {
                (self.inputs, FIRST_COORDINATE + source.number)
            }
            file::ADDRESS => (self.address, 0),
            file::CONSTANT => return self.constant(builder, source, components),
            file::LOOP_COUNTER => {
                let further = self.further(
                    builder,
                    Relative {
                        file: file::LOOP_COUNTER,
                        component: 0,
                    },
                )?;
                return Ok(alloc::vec![further; components.len()]);
            }
            file::MISCELLANEOUS => {
                return Ok(components
                    .iter()
                    .map(|&component| miscellaneous(builder, source.number, component))
                    .collect());
            }
            other => return Err(Error::Unsupported(other)),
        };
        components
            .iter()
            .map(|&component| {
                let index = self.place(builder, number, component, source.relative)?;
                Ok(builder.read_local(cells, index))
            })
            .collect()
    }

    fn constant(
        &mut self,
        builder: &mut Builder,
        source: &Source,
        components: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let address = match source.relative {
            None => {
                if let Some(bits) = self.floats.get(&source.number) {
                    return Ok(components
                        .iter()
                        .map(|&component| builder.integer(bits[usize::from(component)]))
                        .collect());
                }
                self.float_constants = self.float_constants.max(source.number + 1);
                builder.integer(16 * source.number)
            }
            Some(relative) => {
                self.has_indexed_constants = true;
                let further = self.further(builder, relative)?;
                let bytes = builder.imul_constant(further, 16);
                builder.iadd_constant(bytes, 16 * source.number)
            }
        };
        let access = Access {
            constant: true,
            ..Access::default()
        };
        let space = uniform(FLOAT_CONSTANTS);
        Ok(read_words(builder, space, address, components, access))
    }

    /// The operand's floats for `places`, with all that it does to them.
    fn read(
        &mut self,
        builder: &mut Builder,
        source: &Source,
        places: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let component = |place: u8| source.swizzle[usize::from(place & 3)];
        let components: Vec<u8> = places.iter().map(|&place| component(place)).collect();
        let mut values = self.raw(builder, source, &components)?;
        let divisor = match source.change {
            Change::DivideByThird => Some(component(2)),
            Change::DivideByFourth => Some(component(3)),
            _ => None,
        };
        if let Some(divisor) = divisor {
            let divisor = self.raw(builder, source, &[divisor])?[0];
            for value in &mut values {
                *value = builder.alu(Alu::FDiv, &[*value, divisor]);
            }
        }
        for value in &mut values {
            *value = changed(builder, source, *value);
        }
        Ok(values)
    }

    /// Writes a step's result, scaled and kept in range as its target says.
    fn commit(&mut self, builder: &mut Builder, pending: &Pending) -> Result<(), Error> {
        let target = &pending.target;
        let (cells, number) = match target.file {
            file::TEMP => (self.temps, target.number),
            file::ADDRESS if self.program.is_pixel => {
                (self.inputs, FIRST_COORDINATE + target.number)
            }
            file::ADDRESS => (self.address, 0),
            file::PREDICATE => (self.predicate, 0),
            file::PIXEL_DEPTH => (self.depth, 0),
            other => match self.output_register(target) {
                Some(register) => (self.outputs, register),
                None => return Err(Error::Unsupported(other)),
            },
        };
        let is_float = !matches!(target.file, file::PREDICATE)
            && (target.file != file::ADDRESS || self.program.is_pixel);
        for (component, &value) in places_of(target.mask).zip(&pending.values) {
            let mut value = value;
            if is_float && target.scale != 0 {
                let factor = power_of_two(target.scale);
                let factor = builder.float(factor, Width::W32);
                value = builder.fmul(value, factor);
            }
            if is_float && target.saturates {
                value = builder.alu(Alu::FSaturate, &[value]);
            }
            let index = match target.file {
                file::PIXEL_DEPTH => builder.integer(0),
                _ => self.place(builder, number, component, target.relative)?,
            };
            if let Some(condition) = pending.condition {
                let before = builder.read_local(cells, index);
                value = builder.select(condition[usize::from(component)], value, before);
            }
            builder.write_local(cells, index, value);
        }
        Ok(())
    }

    /// The condition of each component a predicate sets.
    fn condition(&mut self, builder: &mut Builder, predicate: &Source) -> [Value; 4] {
        predicate.swizzle.map(|component| {
            let index = builder.integer(component.into());
            let value = builder.read_local(self.predicate, index);
            match predicate.change {
                Change::Not => builder.not(value),
                _ => value,
            }
        })
    }

    /// Hands the outputs to the pipeline, with what the state adds.
    fn finish(&mut self, builder: &mut Builder) {
        let read = |builder: &mut Builder, cells: Local, place: u32| {
            let index = builder.integer(place);
            builder.read_local(cells, index)
        };
        if self.program.is_pixel {
            if self.is_before(2) {
                for place in 0..4 {
                    let value = read(builder, self.temps, place);
                    let index = builder.integer(place);
                    builder.write_local(self.outputs, index, value);
                }
            }
            self.finish_colour(builder);
            if self.writes_depth {
                let depth = read(builder, self.depth, 0);
                builder.effect(Kind::WriteOutput {
                    slot: slot::FRAGMENT_DEPTH,
                    component: 0,
                    index: None,
                    vertex: None,
                    values: crate::ir::Few::new(&[depth]),
                });
            }
        } else if self.state.clip_planes != 0 {
            let position = self
                .output_cells
                .iter()
                .find(|(_, _, cell)| {
                    matches!(
                        cell,
                        Cell::Slot {
                            slot: slot::POSITION,
                            ..
                        }
                    )
                })
                .map(|(register, ..)| register);
            if let Some(register) = position {
                let position =
                    [0, 1, 2, 3].map(|place| read(builder, self.outputs, 4 * register + place));
                state::write_clip_distances(builder, self.state, &position);
            }
        }
        let clamps = !self.program.is_pixel && self.is_before(3);
        let first_colour = semantic_slot(usage::COLOUR, 0).unwrap_or_default();
        write_outputs(
            builder,
            &self.output_cells,
            self.outputs,
            None,
            &mut |builder, slot, value| match clamps && (first_colour..=FOG_SLOT).contains(&slot) {
                true => builder.alu(Alu::FSaturate, &[value]),
                false => value,
            },
        );
    }

    fn finish_colour(&mut self, builder: &mut Builder) {
        if self.output_cells.get(0, 0).is_none() {
            return;
        }
        let places = [0, 1, 2, 3].map(|place| builder.integer(place));
        let mut colour = places.map(|place| builder.read_local(self.outputs, place));
        state::test_alpha(builder, self.state, colour[3]);
        if self.is_before(3) && self.state.fog != state::Fog::Off {
            if self.state.fog == state::Fog::Vertex {
                add_varying(
                    &mut builder.shader_mut().inputs,
                    Varying::float(FOG_SLOT, 1),
                );
            }
            state::mix_fog(builder, self.state, &mut colour, |builder| {
                read_slot(builder, FOG_SLOT, 0)
            });
        }
        for (place, value) in places.into_iter().zip(colour) {
            builder.write_local(self.outputs, place, value);
        }
    }
}

fn read_slot(builder: &mut Builder, slot: crate::ir::Slot, component: u8) -> Value {
    builder.one(
        Kind::ReadInput {
            slot,
            component,
            index: None,
            vertex: None,
            place: InputPlace::Declared,
        },
        Width::W32,
    )
}

/// The pixel's place, whole at its centre as Direct3D 9 counts, or which way it faces.
fn miscellaneous(builder: &mut Builder, number: u32, component: u8) -> Value {
    if number != 0 {
        let is_front = builder.system(SystemValue::FrontFacing);
        let [front, back] = [1.0, -1.0].map(|sign| builder.float(sign, Width::W32));
        return builder.select(is_front, front, back);
    }
    let at = builder.system(SystemValue::FragmentCoordinate(component));
    match component {
        0 | 1 => {
            let half = builder.float(0.5, Width::W32);
            builder.fsub(at, half)
        }
        _ => at,
    }
}

fn changed(builder: &mut Builder, source: &Source, value: Value) -> Value {
    let value = match source.change {
        Change::Bias => {
            let half = builder.float(0.5, Width::W32);
            builder.fsub(value, half)
        }
        Change::Spread => {
            let one = builder.float(1.0, Width::W32);
            let twice = builder.fadd(value, value);
            builder.fsub(twice, one)
        }
        Change::Complement => {
            let one = builder.float(1.0, Width::W32);
            builder.fsub(one, value)
        }
        Change::Double => builder.fadd(value, value),
        Change::Absolute => builder.alu(Alu::FAbs, &[value]),
        Change::None | Change::DivideByThird | Change::DivideByFourth | Change::Not => value,
    };
    match source.is_negated {
        true => builder.alu(Alu::FNeg, &[value]),
        false => value,
    }
}

/// Two to the power `scale`.
fn power_of_two(scale: i8) -> f64 {
    let whole = f64::from(1u32 << scale.unsigned_abs().min(8));
    match scale < 0 {
        true => 1.0 / whole,
        false => whole,
    }
}
