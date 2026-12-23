//! The words of a tokenised program: instructions, their operands and what their bits mean.

use super::Error;
use alloc::boxed::Box;
use alloc::vec::Vec;

/// The numbers of the instructions the translator names in more than one place.
pub(super) mod op {
    pub const BREAK: u32 = 2;
    pub const BREAKC: u32 = 3;
    pub const CALL: u32 = 4;
    pub const CALLC: u32 = 5;
    pub const CASE: u32 = 6;
    pub const CONTINUE: u32 = 7;
    pub const CONTINUEC: u32 = 8;
    pub const CUT: u32 = 9;
    pub const DEFAULT: u32 = 10;
    pub const DISCARD: u32 = 13;
    pub const ELSE: u32 = 18;
    pub const EMIT: u32 = 19;
    pub const EMIT_THEN_CUT: u32 = 20;
    pub const ENDIF: u32 = 21;
    pub const ENDLOOP: u32 = 22;
    pub const ENDSWITCH: u32 = 23;
    pub const IF: u32 = 31;
    pub const LABEL: u32 = 44;
    pub const LOOP: u32 = 48;
    pub const CUSTOMDATA: u32 = 53;
    pub const RET: u32 = 62;
    pub const RETC: u32 = 63;
    pub const SWITCH: u32 = 76;
    pub const CONTROL_POINT_PHASE: u32 = 114;
    pub const FORK_PHASE: u32 = 115;
    pub const JOIN_PHASE: u32 = 116;
    pub const EMIT_STREAM: u32 = 117;
    pub const CUT_STREAM: u32 = 118;
    pub const EMIT_THEN_CUT_STREAM: u32 = 119;
    pub const INTERFACE_CALL: u32 = 120;
}

/// The kinds of register an operand can name.
pub(super) mod file {
    pub const TEMP: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const OUTPUT: u32 = 2;
    pub const INDEXABLE_TEMP: u32 = 3;
    pub const IMMEDIATE32: u32 = 4;
    pub const IMMEDIATE64: u32 = 5;
    pub const RESOURCE: u32 = 7;
    pub const CONSTANT_BUFFER: u32 = 8;
    pub const IMMEDIATE_CONSTANT_BUFFER: u32 = 9;
    pub const PRIMITIVE_ID: u32 = 11;
    pub const OUTPUT_DEPTH: u32 = 12;
    pub const NULL: u32 = 13;
    pub const RASTERISER: u32 = 14;
    pub const OUTPUT_COVERAGE: u32 = 15;
    pub const OUTPUT_CONTROL_POINT_ID: u32 = 22;
    pub const FORK_INSTANCE_ID: u32 = 23;
    pub const JOIN_INSTANCE_ID: u32 = 24;
    pub const INPUT_CONTROL_POINT: u32 = 25;
    pub const OUTPUT_CONTROL_POINT: u32 = 26;
    pub const PATCH_CONSTANT: u32 = 27;
    pub const DOMAIN_POINT: u32 = 28;
    pub const THIS_POINTER: u32 = 29;
    pub const UNORDERED_VIEW: u32 = 30;
    pub const SHARED_MEMORY: u32 = 31;
    pub const THREAD_ID: u32 = 32;
    pub const GROUP_ID: u32 = 33;
    pub const THREAD_IN_GROUP: u32 = 34;
    pub const INPUT_COVERAGE: u32 = 35;
    pub const THREAD_IN_GROUP_FLAT: u32 = 36;
    pub const GEOMETRY_INSTANCE_ID: u32 = 37;
    pub const OUTPUT_DEPTH_GREATER: u32 = 38;
    pub const OUTPUT_DEPTH_LESS: u32 = 39;
    pub const CYCLE_COUNTER: u32 = 40;
    pub const OUTPUT_STENCIL: u32 = 41;
}

const MOST_INSTRUCTIONS: usize = 1 << 20;
const DEEPEST_INDEX: u32 = 4;

/// Which components of a register an operand takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Selection {
    /// The operand has none.
    None,
    /// Written ones, a bit each.
    Mask(u8),
    /// The one read for each place.
    Swizzle([u8; 4]),
}

/// A register's number, or its place in an array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Index {
    pub base: u32,
    /// What is added while the shader runs.
    pub further: Option<Box<Operand>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Operand {
    pub file: u32,
    pub selection: Selection,
    pub indices: Vec<Index>,
    pub is_negated: bool,
    pub is_absolute: bool,
    pub is_divergent: bool,
    /// The bits of an immediate.
    pub bits: [u32; 4],
}

impl Operand {
    /// The component read for `place`.
    pub fn component(&self, place: u8) -> u8 {
        match self.selection {
            Selection::Swizzle(swizzle) => swizzle[usize::from(place & 3)],
            Selection::None | Selection::Mask(_) => place & 3,
        }
    }

    /// The components written, in order.
    pub fn written(&self) -> Vec<u8> {
        let mask = match self.selection {
            Selection::Mask(mask) => mask,
            Selection::None => 0,
            Selection::Swizzle(swizzle) => 1 << swizzle[0],
        };
        (0..4).filter(|place| mask & 1 << place != 0).collect()
    }

    /// The number of the register file's first dimension.
    pub fn number(&self) -> Result<u32, Error> {
        self.indices
            .first()
            .map(|index| index.base)
            .ok_or(Error::Malformed)
    }
}

/// What the words after an instruction's first add to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Extension {
    pub offsets: [i8; 3],
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Instruction<'a> {
    pub opcode: u32,
    /// Its first word, with controls only it has.
    pub controls: u32,
    pub extension: Extension,
    /// The words after those.
    pub words: &'a [u32],
}

/// Takes operands and plain words from an instruction.
#[derive(Debug, Clone, Copy)]
pub(super) struct Reader<'a> {
    words: &'a [u32],
}

impl<'a> Reader<'a> {
    pub fn word(&mut self) -> Result<u32, Error> {
        let (&first, rest) = self.words.split_first().ok_or(Error::Malformed)?;
        self.words = rest;
        Ok(first)
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub fn rest(&self) -> &'a [u32] {
        self.words
    }

    pub fn operand(&mut self) -> Result<Operand, Error> {
        self.nested_operand(0)
    }

    fn nested_operand(&mut self, depth: u32) -> Result<Operand, Error> {
        if depth > DEEPEST_INDEX {
            return Err(Error::Malformed);
        }
        let token = self.word()?;
        let file = token >> 12 & 0xff;
        let mut operand = Operand {
            file,
            selection: match token & 3 {
                0 => Selection::None,
                1 => Selection::Mask(1),
                2 => match token >> 2 & 3 {
                    0 => Selection::Mask((token >> 4) as u8 & 0xf),
                    1 => Selection::Swizzle([4, 6, 8, 10].map(|shift| (token >> shift) as u8 & 3)),
                    2 => Selection::Swizzle([(token >> 4) as u8 & 3; 4]),
                    _ => return Err(Error::Malformed),
                },
                _ => return Err(Error::Malformed),
            },
            indices: Vec::new(),
            is_negated: false,
            is_absolute: false,
            is_divergent: false,
            bits: [0; 4],
        };
        let mut is_extended = token >> 31 != 0;
        while is_extended {
            let extension = self.word()?;
            if extension & 0x3f == 1 {
                operand.is_negated = extension >> 6 & 1 != 0;
                operand.is_absolute = extension >> 7 & 1 != 0;
                operand.is_divergent = extension >> 17 & 1 != 0;
            }
            is_extended = extension >> 31 != 0;
        }
        if matches!(file, file::IMMEDIATE32 | file::IMMEDIATE64) {
            let per_component = 1 + usize::from(file == file::IMMEDIATE64);
            let is_whole = token & 3 == 2;
            let count = if is_whole { 4 } else { per_component };
            for place in 0..count {
                operand.bits[place] = self.word()?;
            }
            for place in count..4 {
                operand.bits[place] = operand.bits[place - count];
            }
            operand.selection = Selection::Swizzle([0, 1, 2, 3]);
            return Ok(operand);
        }
        for dimension in 0..token >> 20 & 3 {
            let representation = token >> (22 + 3 * dimension) & 7;
            let base = match representation {
                0 | 3 => self.word()?,
                1 | 4 => {
                    self.word()?;
                    self.word()?
                }
                2 => 0,
                _ => return Err(Error::Malformed),
            };
            let further = match representation {
                2..=4 => Some(Box::new(self.nested_operand(depth + 1)?)),
                _ => None,
            };
            operand.indices.push(Index { base, further });
        }
        Ok(operand)
    }
}

impl<'a> Instruction<'a> {
    pub fn reader(&self) -> Reader<'a> {
        Reader { words: self.words }
    }

    /// All its operands.
    pub fn operands(&self) -> Result<Vec<Operand>, Error> {
        let mut reader = self.reader();
        let mut operands = Vec::new();
        while !reader.is_empty() {
            operands.push(reader.operand()?);
        }
        Ok(operands)
    }

    /// `count` bits of its first word from bit `at` on.
    pub fn control(&self, at: u32, count: u32) -> u32 {
        self.controls >> at & ((1 << count) - 1)
    }

    /// Whether a condition is met by any bit set, and not by none.
    pub fn wants_nonzero(&self) -> bool {
        self.control(18, 1) != 0
    }

    pub fn saturates(&self) -> bool {
        self.control(13, 1) != 0
    }
}

/// A program's instructions, declarations among them.
#[derive(Debug)]
pub(super) struct Program<'a> {
    /// The kind of shader, as the version word numbers it.
    pub kind: u32,
    pub major: u32,
    pub minor: u32,
    pub instructions: Vec<Instruction<'a>>,
}

impl<'a> Program<'a> {
    pub fn read(words: &'a [u32]) -> Result<Self, Error> {
        let &[version, length, ..] = words else {
            return Err(Error::Malformed);
        };
        let mut rest = words.get(2..length as usize).ok_or(Error::Malformed)?;
        let mut instructions = Vec::new();
        while let Some(&controls) = rest.first() {
            let opcode = controls & 0x7ff;
            let is_extended = controls >> 31 != 0;
            let has_long_length =
                opcode == op::CUSTOMDATA || is_extended && matches!(opcode, 144..=146);
            let (length, mut first) = match has_long_length {
                true => (*rest.get(1).ok_or(Error::Malformed)? as usize, 2),
                false => ((controls >> 24 & 0x7f) as usize, 1),
            };
            if length < first || instructions.len() >= MOST_INSTRUCTIONS {
                return Err(Error::Malformed);
            }
            let whole = rest.get(..length).ok_or(Error::Malformed)?;
            let mut extension = Extension::default();
            let mut goes_on = is_extended && !has_long_length;
            while goes_on {
                let word = *whole.get(first).ok_or(Error::Malformed)?;
                first += 1;
                if word & 0x3f == 1 {
                    extension.offsets = [9, 13, 17].map(|at| ((word >> at & 0xf) as i8) << 4 >> 4);
                }
                goes_on = word >> 31 != 0;
            }
            instructions.push(Instruction {
                opcode,
                controls,
                extension,
                words: &whole[first..],
            });
            rest = &rest[length..];
        }
        Ok(Self {
            kind: version >> 16,
            major: version >> 4 & 0xf,
            minor: version & 0xf,
            instructions,
        })
    }
}
