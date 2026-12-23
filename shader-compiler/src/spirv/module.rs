//! A SPIR-V module taken apart: its instructions, decorations, entry point and functions. The
//! bytes come from a program, so every word is looked up with a check.

use super::Error;
use crate::ir::Stage;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

const MAGIC: u32 = 0x0723_0203;
const HEADER_WORDS: usize = 5;
/// The most ids a module may have: Vulkan's own limit.
const MOST_IDS: u32 = 0x3f_ffff;

/// A name for what an instruction defines.
pub(super) type Id = u32;

/// One instruction: its number and the words after it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Instruction<'a> {
    pub opcode: u16,
    pub operands: &'a [u32],
}

impl<'a> Instruction<'a> {
    pub fn word(&self, index: usize) -> Result<u32, Error> {
        self.operands.get(index).copied().ok_or(Error::Malformed)
    }

    pub fn rest(&self, from: usize) -> &'a [u32] {
        self.operands.get(from..).unwrap_or(&[])
    }

    /// The text at `index`, and the word after it.
    fn text(&self, index: usize) -> (Vec<u8>, usize) {
        let mut bytes = Vec::new();
        let mut next = index;
        for word in self.rest(index) {
            next += 1;
            let part = word.to_le_bytes();
            let length = part.iter().position(|&byte| byte == 0);
            bytes.extend_from_slice(&part[..length.unwrap_or(4)]);
            if length.is_some() {
                break;
            }
        }
        (bytes, next)
    }
}

/// The numbers of the instructions the reader itself looks at.
pub(crate) mod op {
    pub const EXTENDED_IMPORT: u16 = 11;
    pub const ENTRY_POINT: u16 = 15;
    pub const EXECUTION_MODE: u16 = 16;
    pub const FUNCTION: u16 = 54;
    pub const FUNCTION_PARAMETER: u16 = 55;
    pub const FUNCTION_END: u16 = 56;
    pub const VARIABLE: u16 = 59;
    pub const DECORATE: u16 = 71;
    pub const MEMBER_DECORATE: u16 = 72;
    pub const GROUP_DECORATE: u16 = 74;
    pub const GROUP_MEMBER_DECORATE: u16 = 75;
    pub const PHI: u16 = 245;
    pub const LABEL: u16 = 248;
    pub const BRANCH: u16 = 249;
    pub const BRANCH_CONDITIONAL: u16 = 250;
    pub const SWITCH: u16 = 251;
    pub const EXECUTION_MODE_ID: u16 = 331;
    pub const DECORATE_ID: u16 = 332;
}

/// The decorations the front end reads.
pub(crate) mod decoration {
    pub const SPEC_ID: u32 = 1;
    pub const BLOCK: u32 = 2;
    pub const BUFFER_BLOCK: u32 = 3;
    pub const ROW_MAJOR: u32 = 4;
    pub const ARRAY_STRIDE: u32 = 6;
    pub const MATRIX_STRIDE: u32 = 7;
    pub const BUILT_IN: u32 = 11;
    pub const NO_PERSPECTIVE: u32 = 13;
    pub const FLAT: u32 = 14;
    pub const PATCH: u32 = 15;
    pub const CENTROID: u32 = 16;
    pub const SAMPLE: u32 = 17;
    pub const INVARIANT: u32 = 18;
    pub const ALIASED: u32 = 20;
    pub const VOLATILE: u32 = 21;
    pub const COHERENT: u32 = 23;
    pub const STREAM: u32 = 29;
    pub const LOCATION: u32 = 30;
    pub const COMPONENT: u32 = 31;
    pub const INDEX: u32 = 32;
    pub const BINDING: u32 = 33;
    pub const DESCRIPTOR_SET: u32 = 34;
    pub const OFFSET: u32 = 35;
    pub const CAPTURE_BUFFER: u32 = 36;
    pub const CAPTURE_STRIDE: u32 = 37;
    pub const NO_CONTRACTION: u32 = 42;
    pub const PER_PRIMITIVE: u32 = 5271;
    pub const PER_VERTEX: u32 = 5285;
    pub const NON_UNIFORM: u32 = 5300;
}

#[derive(Debug, Clone, Copy)]
struct Decoration<'a> {
    kind: u32,
    operands: &'a [u32],
}

/// A basic block: its label and its instructions, the last one its terminator.
#[derive(Debug, Clone)]
pub(super) struct Block<'a> {
    pub label: Id,
    pub instructions: Vec<Instruction<'a>>,
}

/// A function as the module has it.
#[derive(Debug, Clone, Default)]
pub(super) struct Function<'a> {
    pub result_type: Id,
    pub parameters: Vec<Id>,
    pub blocks: Vec<Block<'a>>,
    /// The place of each block's label in `blocks`.
    pub places: BTreeMap<Id, usize>,
}

impl Function<'_> {
    pub fn block_of(&self, label: Id) -> Result<usize, Error> {
        self.places.get(&label).copied().ok_or(Error::Malformed)
    }

    /// The blocks each block jumps to; `case_words` says how many words a switch on a value has
    /// for each case's number.
    pub fn successors(
        &self,
        case_words: impl Fn(Id) -> Result<usize, Error>,
    ) -> Result<Vec<Vec<usize>>, Error> {
        self.blocks
            .iter()
            .map(|block| {
                let end = block.instructions.last().ok_or(Error::Malformed)?;
                match end.opcode {
                    op::BRANCH => Ok(alloc::vec![self.block_of(end.word(0)?)?]),
                    op::BRANCH_CONDITIONAL => Ok(alloc::vec![
                        self.block_of(end.word(1)?)?,
                        self.block_of(end.word(2)?)?,
                    ]),
                    op::SWITCH => {
                        let words = case_words(end.word(0)?)?;
                        let mut targets = alloc::vec![self.block_of(end.word(1)?)?];
                        for case in end.rest(2).chunks_exact(words + 1) {
                            targets.push(self.block_of(case[words])?);
                        }
                        Ok(targets)
                    }
                    _ => Ok(Vec::new()),
                }
            })
            .collect()
    }
}

/// A module, ready to be translated from one of its entry points.
#[derive(Debug)]
pub(super) struct Module<'a> {
    pub bound: u32,
    /// Types, constants and global variables, in order.
    pub globals: Vec<Instruction<'a>>,
    pub functions: BTreeMap<Id, Function<'a>>,
    pub entry: Id,
    /// The global variables the entry point names.
    pub interface: &'a [u32],
    /// The entry point's execution modes; `true` when the operands are ids.
    pub modes: Vec<(u32, &'a [u32], bool)>,
    /// The extended instruction sets, true for GLSL's.
    pub extended_sets: BTreeMap<Id, bool>,
    decorations: BTreeMap<(Id, Option<u32>), Vec<Decoration<'a>>>,
}

fn stage_of(model: u32) -> Option<Stage> {
    Some(match model {
        0 => Stage::Vertex,
        1 => Stage::TessellationControl,
        2 => Stage::TessellationEvaluation,
        3 => Stage::Geometry,
        4 => Stage::Fragment,
        5 => Stage::Compute,
        5313 => Stage::RayGeneration,
        5314 => Stage::Intersection,
        5315 => Stage::AnyHit,
        5316 => Stage::ClosestHit,
        5317 => Stage::Miss,
        5318 => Stage::Callable,
        5364 => Stage::Task,
        5365 => Stage::Mesh,
        _ => return None,
    })
}

/// The execution model of a stage.
pub(crate) fn model_of(stage: Stage) -> u32 {
    match stage {
        Stage::Vertex => 0,
        Stage::TessellationControl => 1,
        Stage::TessellationEvaluation => 2,
        Stage::Geometry => 3,
        Stage::Fragment => 4,
        Stage::Compute => 5,
        Stage::RayGeneration => 5313,
        Stage::Intersection => 5314,
        Stage::AnyHit => 5315,
        Stage::ClosestHit => 5316,
        Stage::Miss => 5317,
        Stage::Callable => 5318,
        Stage::Task => 5364,
        Stage::Mesh => 5365,
    }
}

impl<'a> Module<'a> {
    pub fn read(words: &'a [u32], stage: Stage, name: &str) -> Result<Self, Error> {
        let &[magic, _version, _generator, bound, _schema] =
            words.get(..HEADER_WORDS).ok_or(Error::Malformed)?
        else {
            return Err(Error::Malformed);
        };
        if magic != MAGIC || bound == 0 || bound > MOST_IDS {
            return Err(Error::Malformed);
        }
        let mut module = Self {
            bound,
            globals: Vec::new(),
            functions: BTreeMap::new(),
            entry: 0,
            interface: &[],
            modes: Vec::new(),
            extended_sets: BTreeMap::new(),
            decorations: BTreeMap::new(),
        };
        let mut all_modes = Vec::new();
        let mut open: Option<(Id, Function<'a>)> = None;
        let mut rest = &words[HEADER_WORDS..];
        while let Some(&first) = rest.first() {
            let count = (first >> 16) as usize;
            if count == 0 || count > rest.len() {
                return Err(Error::Malformed);
            }
            let instruction = Instruction {
                opcode: first as u16,
                operands: &rest[1..count],
            };
            rest = &rest[count..];
            if let Some((id, function)) = &mut open {
                if instruction.opcode == op::FUNCTION_END {
                    let id = *id;
                    if let Some((_, function)) = open.take() {
                        module.functions.insert(id, function);
                    }
                } else {
                    in_function(function, instruction)?;
                }
                continue;
            }
            match instruction.opcode {
                op::EXTENDED_IMPORT => {
                    let (name, _) = instruction.text(1);
                    module
                        .extended_sets
                        .insert(instruction.word(0)?, name == b"GLSL.std.450");
                }
                op::ENTRY_POINT => {
                    let (called, next) = instruction.text(2);
                    let is_stage = stage_of(instruction.word(0)?) == Some(stage);
                    if is_stage && called == name.as_bytes() {
                        module.entry = instruction.word(1)?;
                        module.interface = instruction.rest(next);
                    }
                }
                op::EXECUTION_MODE | op::EXECUTION_MODE_ID => all_modes.push((
                    instruction.word(0)?,
                    instruction.word(1)?,
                    instruction.rest(2),
                    instruction.opcode == op::EXECUTION_MODE_ID,
                )),
                op::DECORATE | op::DECORATE_ID => {
                    let (id, kind) = (instruction.word(0)?, instruction.word(1)?);
                    module.decorate((id, None), kind, instruction.rest(2));
                }
                op::MEMBER_DECORATE => {
                    let target = (instruction.word(0)?, Some(instruction.word(1)?));
                    module.decorate(target, instruction.word(2)?, instruction.rest(3));
                }
                op::GROUP_DECORATE | op::GROUP_MEMBER_DECORATE => {
                    module.decorate_group(&instruction)?;
                }
                op::FUNCTION => {
                    let function = Function {
                        result_type: instruction.word(0)?,
                        ..Function::default()
                    };
                    open = Some((instruction.word(1)?, function));
                }
                1 | 19..=52 | op::VARIABLE | 4461 | 4462 | 4472 | 5341 => {
                    module.globals.push(instruction);
                }
                _ => {}
            }
        }
        if module.entry == 0 {
            return Err(Error::NoEntryPoint);
        }
        module.modes = all_modes
            .into_iter()
            .filter(|&(entry, ..)| entry == module.entry)
            .map(|(_, mode, operands, are_ids)| (mode, operands, are_ids))
            .collect();
        Ok(module)
    }

    fn decorate(&mut self, target: (Id, Option<u32>), kind: u32, operands: &'a [u32]) {
        self.decorations
            .entry(target)
            .or_default()
            .push(Decoration { kind, operands });
    }

    fn decorate_group(&mut self, instruction: &Instruction<'a>) -> Result<(), Error> {
        let group = self
            .decorations
            .get(&(instruction.word(0)?, None))
            .cloned()
            .unwrap_or_default();
        let targets: Vec<(Id, Option<u32>)> = match instruction.opcode {
            op::GROUP_DECORATE => instruction.rest(1).iter().map(|&id| (id, None)).collect(),
            _ => instruction
                .rest(1)
                .chunks_exact(2)
                .map(|pair| (pair[0], Some(pair[1])))
                .collect(),
        };
        for target in targets {
            self.decorations
                .entry(target)
                .or_default()
                .extend_from_slice(&group);
        }
        Ok(())
    }

    fn find(&self, id: Id, member: Option<u32>, kind: u32) -> Option<&Decoration<'a>> {
        self.decorations
            .get(&(id, member))?
            .iter()
            .find(|decoration| decoration.kind == kind)
    }

    /// Whether `id`, or its member, is decorated so.
    pub fn has(&self, id: Id, member: Option<u32>, kind: u32) -> bool {
        self.find(id, member, kind).is_some()
    }

    /// The number beside a decoration.
    pub fn number(&self, id: Id, member: Option<u32>, kind: u32) -> Option<u32> {
        self.find(id, member, kind)?.operands.first().copied()
    }
}

fn in_function<'a>(function: &mut Function<'a>, instruction: Instruction<'a>) -> Result<(), Error> {
    match instruction.opcode {
        op::FUNCTION_PARAMETER => function.parameters.push(instruction.word(1)?),
        op::LABEL => {
            let label = instruction.word(0)?;
            if function
                .places
                .insert(label, function.blocks.len())
                .is_some()
            {
                return Err(Error::Malformed);
            }
            function.blocks.push(Block {
                label,
                instructions: Vec::new(),
            });
        }
        3..=8 | 317 | 330 => {}
        _ => function
            .blocks
            .last_mut()
            .ok_or(Error::Malformed)?
            .instructions
            .push(instruction),
    }
    Ok(())
}
