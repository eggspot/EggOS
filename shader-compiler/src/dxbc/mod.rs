//! Reads what Microsoft's compilers make of HLSL for Direct3D 10 to 12: the tokenised programs
//! of shader models 4.0 to 5.1 in a `DXBC` file. Constant buffers, resources, unordered views and
//! samplers are bindings of their own class, numbered as their registers are; the set is the
//! register space.

pub(crate) mod arithmetic;
pub mod container;
pub(crate) mod declare;
pub(crate) mod operand;
pub(crate) mod resource;
mod tokens;

#[cfg(test)]
mod tests;

use crate::builder::Builder;
use crate::ir::{
    Alu, Few, InputPlace, Kind, Label, Local, Ordered, Scope, Shader, Stage, SystemValue, Value,
    Width,
};
use crate::passes::{optimise, repair_scopes};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use container::{Container, Element, words};
use declare::{Declared, Registers, SharedBlock};
use tokens::{Instruction, Program, file, op};

/// Why a shader can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// It breaks a rule of its format.
    Malformed,
    /// It holds no program this front end reads.
    NoProgram,
    /// It uses the instruction, register or other thing of this number, which isn't known here.
    Unsupported(u32),
    /// It is larger than any sensible shader.
    TooLarge,
}

/// An output register's components that also go to a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamOutput {
    pub stream: u8,
    pub register: u32,
    pub component: u8,
    pub components: u8,
    pub buffer: u8,
    pub offset: u32,
}

/// The class instance bound to an interface: its functions, and where its members are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Class {
    /// The number of its function table.
    pub table: u32,
    /// The constant buffer of its members, and the place there in elements of 16 bytes.
    pub buffer: u32,
    pub offset: u32,
    pub texture: u32,
    pub sampler: u32,
}

/// What a pipeline adds to a shader.
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    pub captures: &'a [StreamOutput],
    /// The bytes of a vertex in each capture buffer.
    pub capture_strides: [u32; 4],
    /// What each interface slot is bound to.
    pub classes: &'a [Class],
    /// Whether the second output is blended with the first.
    pub is_dual_source: bool,
    /// The samples of the targets drawn to.
    pub target_samples: u32,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            captures: &[],
            capture_strides: [0; 4],
            classes: &[],
            is_dual_source: false,
            target_samples: 1,
        }
    }
}

const MOST_CALLS: u32 = 32;
const MOST_WRITTEN: u32 = 1 << 21;
const MOST_VALUES: usize = 1 << 25;

/// The shader in the file `bytes`, already optimised.
///
/// # Errors
/// When the file can't be used.
pub fn compile(bytes: &[u8], options: &Options<'_>) -> Result<Shader, Error> {
    let container = Container::read(bytes)?;
    let code = container
        .part(b"SHEX")
        .or_else(|| container.part(b"SHDR"))
        .ok_or(Error::NoProgram)?;
    let signatures = Signatures {
        inputs: container.inputs()?,
        outputs: container.outputs()?,
        patch: container.patch()?,
    };
    compile_tokens(&words(code), signatures, options)
}

/// What goes in and out of a shader, by semantic.
#[derive(Debug, Clone, Default)]
pub(crate) struct Signatures {
    pub inputs: Vec<Element>,
    pub outputs: Vec<Element>,
    pub patch: Vec<Element>,
}

/// The sixteenths of a pixel `place` as a float's bits.
pub(crate) fn sixteenths(place: i8) -> u32 {
    (f32::from(place) / 16.0).to_bits()
}

fn compile_tokens(
    words: &[u32],
    signatures: Signatures,
    options: &Options<'_>,
) -> Result<Shader, Error> {
    let program = Program::read(words)?;
    let stage = match program.kind {
        0 => Stage::Fragment,
        1 => Stage::Vertex,
        2 => Stage::Geometry,
        3 => Stage::TessellationControl,
        4 => Stage::TessellationEvaluation,
        5 => Stage::Compute,
        other => return Err(Error::Unsupported(other)),
    };
    let mut builder = Builder::new(Shader::new(stage));
    let floats = &mut builder.shader_mut().floats;
    floats.flush_small_32 = true;
    floats.keep_small_others = true;
    floats.keep_special = true;
    let mut translator = Translator {
        program: &program,
        signatures: &signatures,
        options,
        stage,
        phases: Vec::new(),
        phase: None,
        instance: 0,
        labels: BTreeMap::new(),
        function_tables: BTreeMap::new(),
        temp_count: 0,
        temps: Local(0),
        indexable: BTreeMap::new(),
        inputs: Registers::default(),
        outputs: Default::default(),
        patch: Registers::default(),
        output_cells: Local(0),
        patch_cells: Local(0),
        special_cells: Local(0),
        special: [false; 3],
        stream: 0,
        constants: BTreeMap::new(),
        samplers: BTreeMap::new(),
        textures: BTreeMap::new(),
        views: BTreeMap::new(),
        shared: BTreeMap::new(),
        immediate_constants: 0,
        sample_places: None,
        may_refactor: false,
        most_factor: None,
        rounds_factors: false,
        calls: 0,
        written: 0,
    };
    translator.declare_all(&mut builder)?;
    translator.main(&mut builder)?;
    let mut shader = builder.finish();
    repair_scopes(&mut shader);
    optimise(&mut shader);
    Ok(shader)
}

/// The parts a hull shader is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhaseKind {
    ControlPoint,
    Fork,
    Join,
}

#[derive(Debug, Clone, Copy)]
struct Phase {
    kind: PhaseKind,
    first: usize,
    instances: u32,
}

struct Translator<'a> {
    program: &'a Program<'a>,
    signatures: &'a Signatures,
    options: &'a Options<'a>,
    stage: Stage,
    phases: Vec<Phase>,
    /// The phase being written, and which of its instances.
    phase: Option<PhaseKind>,
    instance: u32,
    /// Where the function of a register file and a number starts.
    labels: BTreeMap<(u32, u32), usize>,
    function_tables: BTreeMap<u32, Vec<u32>>,
    temp_count: u32,
    temps: Local,
    indexable: BTreeMap<u32, Local>,
    inputs: Registers,
    /// The outputs of each stream.
    outputs: [Registers; 4],
    patch: Registers,
    output_cells: Local,
    patch_cells: Local,
    /// The depth, the coverage and the stencil value, and which of them are written.
    special_cells: Local,
    special: [bool; 3],
    stream: usize,
    constants: BTreeMap<u32, Declared>,
    samplers: BTreeMap<u32, Declared>,
    textures: BTreeMap<u32, Declared>,
    views: BTreeMap<u32, Declared>,
    shared: BTreeMap<u32, SharedBlock>,
    /// Where the program's own constants start in the shader's data.
    immediate_constants: u32,
    sample_places: Option<u32>,
    may_refactor: bool,
    most_factor: Option<u32>,
    rounds_factors: bool,
    calls: u32,
    written: u32,
}

/// A construct that is open where an instruction is.
enum Open {
    If {
        has_else: bool,
    },
    Loop {
        again: Label,
        out: Label,
    },
    Switch {
        out: Label,
        value: Value,
        /// Whether a case that matched is running, also into the ones after it.
        is_running: Local,
        numbers: Vec<u32>,
        is_in_case: bool,
    },
}

impl Translator<'_> {
    fn main(&mut self, builder: &mut Builder) -> Result<(), Error> {
        match self.stage {
            Stage::TessellationControl => self.hull(builder),
            Stage::Geometry => self.body(builder, 0),
            _ => {
                let is_ordered = self.has_ordered_views();
                builder.shader_mut().execution.ordered_fragments = is_ordered;
                if is_ordered {
                    builder.effect(Kind::OrderedPart { is_start: true });
                }
                self.body(builder, 0)?;
                if is_ordered {
                    builder.effect(Kind::OrderedPart { is_start: false });
                }
                self.write_all_outputs(builder, 0);
                Ok(())
            }
        }
    }

    /// Whether a view is used in the order of the primitives.
    fn has_ordered_views(&self) -> bool {
        self.stage == Stage::Fragment && self.views.values().any(|view| view.is_ordered)
    }

    fn hull(&mut self, builder: &mut Builder) -> Result<(), Error> {
        let phases = self.phases.clone();
        let (points, patch): (Vec<Phase>, Vec<Phase>) = phases
            .into_iter()
            .partition(|phase| phase.kind == PhaseKind::ControlPoint);
        match points.first() {
            Some(phase) => {
                self.phase = Some(phase.kind);
                self.body(builder, phase.first)?;
            }
            None => {
                self.declare_as_signed(builder)?;
                self.output_cells = builder.local(Width::W32, 4 * self.outputs[0].count().max(1));
                self.hand_control_point_on(builder);
            }
        }
        self.write_all_outputs(builder, 0);
        if patch.is_empty() {
            return Ok(());
        }
        if self.reads_control_points() {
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
        for phase in patch {
            self.phase = Some(phase.kind);
            for instance in 0..phase.instances {
                self.instance = instance;
                self.body(builder, phase.first)?;
            }
        }
        self.write_patch_outputs(builder);
        builder.end();
        Ok(())
    }

    fn hand_control_point_on(&mut self, builder: &mut Builder) {
        let vertex = Some(builder.system(SystemValue::InvocationId));
        for (register, place, cell) in self.inputs.iter() {
            let declare::Cell::Slot { slot, component } = cell else {
                continue;
            };
            let value = builder.one(
                Kind::ReadInput {
                    slot,
                    component,
                    index: None,
                    vertex,
                    place: InputPlace::Declared,
                },
                Width::W32,
            );
            let index = builder.integer(4 * register + u32::from(place));
            builder.write_local(self.output_cells, index, value);
        }
    }

    /// Whether what belongs to the patch is computed from the control points handed on.
    fn reads_control_points(&self) -> bool {
        self.program
            .instructions
            .iter()
            .filter(|instruction| !matches!(instruction.opcode, 88..=106 | 143..=162 | 53))
            .filter_map(|instruction| instruction.operands().ok())
            .flatten()
            .any(|operand| operand.file == file::OUTPUT_CONTROL_POINT)
    }

    /// Writes the instructions from `first` on, up to the return that ends them.
    fn body(&mut self, builder: &mut Builder, first: usize) -> Result<(), Error> {
        let program = self.program;
        let exit = builder.begin_block();
        let mut open: Vec<Open> = Vec::new();
        let mut at = first;
        while let Some(instruction) = program.instructions.get(at) {
            self.written += 1;
            if self.written > MOST_WRITTEN || builder.shader().widths.len() > MOST_VALUES {
                return Err(Error::TooLarge);
            }
            at += 1;
            match instruction.opcode {
                op::CONTROL_POINT_PHASE | op::FORK_PHASE | op::JOIN_PHASE | op::LABEL => break,
                op::RET if open.is_empty() => break,
                op::RET => builder.branch(exit, Vec::new()),
                op::RETC => {
                    let condition = self.condition(builder, instruction)?;
                    builder.begin_if(condition);
                    builder.branch(exit, Vec::new());
                    builder.end();
                }
                op::CASE | op::DEFAULT => at = self.case(builder, &mut open, at - 1)?,
                op::SWITCH => {
                    let numbers = case_numbers(&program.instructions[at..])?;
                    self.open_switch(builder, &mut open, instruction, numbers)?;
                }
                op::IF
                | op::ELSE
                | op::ENDIF
                | op::LOOP
                | op::ENDLOOP
                | op::ENDSWITCH
                | op::BREAK
                | op::BREAKC
                | op::CONTINUE
                | op::CONTINUEC => self.flow(builder, &mut open, instruction)?,
                op::CALL | op::CALLC => self.call(builder, instruction)?,
                op::INTERFACE_CALL => self.call_interface(builder, instruction)?,
                op::EMIT
                | op::CUT
                | op::EMIT_THEN_CUT
                | op::EMIT_STREAM
                | op::CUT_STREAM
                | op::EMIT_THEN_CUT_STREAM => self.emit(builder, instruction)?,
                88..=106 | 143..=162 | 206 | op::CUSTOMDATA | 58 | 113 | 207 | 208 => {}
                _ => self.instruction(builder, instruction)?,
            }
        }
        if !open.is_empty() {
            return Err(Error::Malformed);
        }
        builder.end();
        Ok(())
    }

    /// Whether the first operand's bits are what the instruction waits for.
    fn condition(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<Value, Error> {
        let operand = instruction.reader().operand()?;
        let value = self.read(builder, &operand, &[0])?[0];
        let is_nonzero = builder.is_nonzero(value);
        Ok(match instruction.wants_nonzero() {
            true => is_nonzero,
            false => builder.not(is_nonzero),
        })
    }

    fn open_switch(
        &mut self,
        builder: &mut Builder,
        open: &mut Vec<Open>,
        instruction: &Instruction<'_>,
        numbers: Vec<u32>,
    ) -> Result<(), Error> {
        let operand = instruction.reader().operand()?;
        let value = self.read(builder, &operand, &[0])?[0];
        let is_running = builder.local(Width::Bool, 1);
        let first = builder.integer(0);
        let no = builder.truth(false);
        builder.write_local(is_running, first, no);
        open.push(Open::Switch {
            out: builder.begin_block(),
            value,
            is_running,
            numbers,
            is_in_case: false,
        });
        Ok(())
    }

    /// Starts the code of the cases named from instruction `at` on; where it starts.
    fn case(
        &mut self,
        builder: &mut Builder,
        open: &mut [Open],
        mut at: usize,
    ) -> Result<usize, Error> {
        let Some(Open::Switch {
            value,
            is_running,
            numbers,
            is_in_case,
            ..
        }) = open.last_mut()
        else {
            return Err(Error::Malformed);
        };
        if core::mem::replace(is_in_case, true) {
            builder.end();
        }
        let first = builder.integer(0);
        let mut runs = builder.read_local(*is_running, first);
        let is_one_of = |builder: &mut Builder, mut any: Value, numbers: &[u32]| {
            for &number in numbers {
                let number = builder.integer(number);
                let is_equal = builder.alu(Alu::IEqual, &[*value, number]);
                any = builder.alu(Alu::Or, &[any, is_equal]);
            }
            any
        };
        while let Some(instruction) = self.program.instructions.get(at) {
            match instruction.opcode {
                op::CASE => {
                    let number = instruction.reader().operand()?.bits[0];
                    runs = is_one_of(builder, runs, &[number]);
                }
                op::DEFAULT => {
                    let no = builder.truth(false);
                    let is_named = is_one_of(builder, no, numbers);
                    let is_unnamed = builder.not(is_named);
                    runs = builder.alu(Alu::Or, &[runs, is_unnamed]);
                }
                _ => break,
            }
            at += 1;
        }
        builder.begin_if(runs);
        let yes = builder.truth(true);
        builder.write_local(*is_running, first, yes);
        Ok(at)
    }

    fn flow(
        &mut self,
        builder: &mut Builder,
        open: &mut Vec<Open>,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        match instruction.opcode {
            op::IF => {
                let condition = self.condition(builder, instruction)?;
                builder.begin_if(condition);
                open.push(Open::If { has_else: false });
            }
            op::ELSE => {
                let Some(Open::If { has_else }) = open.last_mut() else {
                    return Err(Error::Malformed);
                };
                if core::mem::replace(has_else, true) {
                    return Err(Error::Malformed);
                }
                builder.begin_else();
            }
            op::ENDIF => match open.pop() {
                Some(Open::If { .. }) => builder.end(),
                _ => return Err(Error::Malformed),
            },
            op::LOOP => {
                let out = builder.begin_block();
                let (again, _) = builder.begin_loop(Vec::new());
                open.push(Open::Loop { again, out });
            }
            op::ENDLOOP => {
                let Some(Open::Loop { again, .. }) = open.pop() else {
                    return Err(Error::Malformed);
                };
                builder.branch(again, Vec::new());
                builder.end();
                builder.effect(Kind::Unreachable);
                builder.end();
            }
            op::ENDSWITCH => {
                let Some(Open::Switch { is_in_case, .. }) = open.pop() else {
                    return Err(Error::Malformed);
                };
                if is_in_case {
                    builder.end();
                }
                builder.end();
            }
            opcode => {
                let leaves = matches!(opcode, op::BREAK | op::BREAKC);
                let target = open
                    .iter()
                    .rev()
                    .find_map(|open| match open {
                        Open::Loop { again, out } => Some(if leaves { *out } else { *again }),
                        Open::Switch { out, .. } if leaves => Some(*out),
                        _ => None,
                    })
                    .ok_or(Error::Malformed)?;
                if matches!(opcode, op::BREAK | op::CONTINUE) {
                    builder.branch(target, Vec::new());
                } else {
                    let condition = self.condition(builder, instruction)?;
                    builder.begin_if(condition);
                    builder.branch(target, Vec::new());
                    builder.end();
                }
            }
        }
        Ok(())
    }

    fn call(&mut self, builder: &mut Builder, instruction: &Instruction<'_>) -> Result<(), Error> {
        let mut reader = instruction.reader();
        let is_conditional = instruction.opcode == op::CALLC;
        if is_conditional {
            let condition = self.condition(builder, instruction)?;
            reader.operand()?;
            builder.begin_if(condition);
        }
        let label = reader.operand()?;
        self.call_label(builder, (label.file, label.number()?))?;
        if is_conditional {
            builder.end();
        }
        Ok(())
    }

    fn call_label(&mut self, builder: &mut Builder, label: (u32, u32)) -> Result<(), Error> {
        let first = *self.labels.get(&label).ok_or(Error::Malformed)?;
        if self.calls >= MOST_CALLS {
            return Err(Error::Malformed);
        }
        self.calls += 1;
        self.body(builder, first)?;
        self.calls -= 1;
        Ok(())
    }

    /// Calls a function of the class instance bound to an interface; one chosen while the
    /// shader runs is found among all that are bound.
    fn call_interface(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        const FUNCTION_BODY: u32 = 17;
        let mut reader = instruction.reader();
        let site = reader.word()? as usize;
        let interface = reader.operand()?;
        let first = interface.number()?;
        let number = match interface.indices.get(1) {
            Some(index) => self.number(builder, Some(index))?,
            None => self.number(builder, interface.indices.first())?,
        };
        let body_of = |translator: &Self, slot: usize| {
            let class = translator.options.classes.get(slot)?;
            let table = translator.function_tables.get(&class.table)?;
            table.get(site).copied()
        };
        let base = match interface.indices.len() {
            1 => 0,
            _ => first,
        };
        let Some(further) = number.further else {
            let slot = (base + number.base) as usize;
            let body = body_of(self, slot).ok_or(Error::Malformed)?;
            return self.call_label(builder, (FUNCTION_BODY, body));
        };
        for slot in 0..self.options.classes.len() {
            let Some(body) = body_of(self, slot) else {
                continue;
            };
            let place = builder.integer((slot as u32).wrapping_sub(base + number.base));
            let is_here = builder.alu(Alu::IEqual, &[further, place]);
            builder.begin_if(is_here);
            self.call_label(builder, (FUNCTION_BODY, body))?;
            builder.end();
        }
        Ok(())
    }

    fn emit(&mut self, builder: &mut Builder, instruction: &Instruction<'_>) -> Result<(), Error> {
        let opcode = instruction.opcode;
        let stream = match opcode {
            op::EMIT_STREAM | op::CUT_STREAM | op::EMIT_THEN_CUT_STREAM => {
                instruction.reader().operand()?.number()? & 3
            }
            _ => 0,
        };
        if !matches!(opcode, op::CUT | op::CUT_STREAM) {
            self.write_all_outputs(builder, stream as usize);
            builder.effect(Kind::EmitVertex {
                stream: stream as u8,
            });
        }
        if !matches!(opcode, op::EMIT | op::EMIT_STREAM) {
            builder.effect(Kind::EndPrimitive {
                stream: stream as u8,
            });
        }
        Ok(())
    }

    fn instruction(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let was_exact = builder.set_exact(!self.may_refactor || instruction.control(19, 4) != 0);
        let done = match instruction.opcode {
            op::DISCARD => {
                let condition = self.condition(builder, instruction)?;
                builder.effect(Kind::Demote(Some(condition)));
                Ok(())
            }
            45 | 46 | 61 | 69..=74 | 108..=111 | 121 | 126..=128 | 163..=190 | 219..=234 => {
                self.resource_instruction(builder, instruction)
            }
            _ => self.arithmetic(builder, instruction),
        };
        builder.set_exact(was_exact);
        done
    }
}

/// The numbers the cases of the switch these instructions follow have.
fn case_numbers(instructions: &[Instruction<'_>]) -> Result<Vec<u32>, Error> {
    let mut depth = 0;
    let mut numbers = Vec::new();
    for instruction in instructions {
        match instruction.opcode {
            op::SWITCH => depth += 1,
            op::ENDSWITCH if depth == 0 => return Ok(numbers),
            op::ENDSWITCH => depth -= 1,
            op::CASE if depth == 0 => numbers.push(instruction.reader().operand()?.bits[0]),
            _ => {}
        }
    }
    Err(Error::Malformed)
}

/// `values`, or the first of them for each of `count` places when there is one only.
fn spread(values: &[Value], count: usize) -> Vec<Value> {
    match values {
        &[only] => alloc::vec![only; count],
        _ => values.to_vec(),
    }
}

/// Up to four of `values`.
fn few(values: &[Value]) -> Few {
    Few::new(values)
}
