//! The words of a Direct3D 9 program: instructions, where they write and what they read.

use crate::dxbc::Error;
use alloc::vec::Vec;

/// The register files, by the number the tokens give them.
pub(super) mod file {
    pub const TEMP: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const CONSTANT: u32 = 2;
    /// The address register of a vertex shader, a texture coordinate of a pixel shader.
    pub const ADDRESS: u32 = 3;
    pub const RASTER_OUTPUT: u32 = 4;
    pub const COLOUR_OUTPUT: u32 = 5;
    /// A texture coordinate, or any output of a vertex shader 3.0.
    pub const OUTPUT: u32 = 6;
    pub const INTEGER_CONSTANT: u32 = 7;
    pub const PIXEL_COLOUR: u32 = 8;
    pub const PIXEL_DEPTH: u32 = 9;
    pub const SAMPLER: u32 = 10;
    pub const CONSTANT_2: u32 = 11;
    pub const CONSTANT_4: u32 = 13;
    pub const TRUTH_CONSTANT: u32 = 14;
    pub const LOOP_COUNTER: u32 = 15;
    pub const SMALL_TEMP: u32 = 16;
    pub const MISCELLANEOUS: u32 = 17;
    pub const LABEL: u32 = 18;
    pub const PREDICATE: u32 = 19;
}

pub(super) mod op {
    pub const DCL: u32 = 31;
    pub const DEFB: u32 = 47;
    pub const DEFI: u32 = 48;
    pub const DEF: u32 = 81;
    pub const PHASE: u32 = 0xfffd;
    pub const COMMENT: u32 = 0xfffe;
    pub const END: u32 = 0xffff;
}

/// The most steps a program has.
const MOST_STEPS: usize = 1 << 16;
/// The constants of one register file number.
const CONSTANTS_PER_FILE: u32 = 2048;

/// What is added to a register's number while the shader runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Relative {
    pub file: u32,
    pub component: u8,
}

/// Where an instruction writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    pub file: u32,
    pub number: u32,
    pub mask: u8,
    pub saturates: bool,
    pub is_centroid: bool,
    /// The result is multiplied by two to this power.
    pub scale: i8,
    pub relative: Option<Relative>,
}

/// What a value goes through after it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    None,
    /// Moved by a half down.
    Bias,
    /// From 0 to 1 spread over -1 to 1.
    Spread,
    /// Taken from one.
    Complement,
    Double,
    /// The first two components divided by the third or the fourth.
    DivideByThird,
    DivideByFourth,
    Absolute,
    /// A truth value turned round.
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Source {
    pub file: u32,
    pub number: u32,
    pub swizzle: [u8; 4],
    pub change: Change,
    pub is_negated: bool,
    pub relative: Option<Relative>,
}

#[derive(Debug, Clone)]
pub(super) struct Step<'a> {
    pub opcode: u32,
    /// The bits only this instruction has.
    pub controls: u32,
    /// Whether it runs together with the one before.
    pub is_paired: bool,
    pub predicate: Option<Source>,
    pub target: Option<Target>,
    pub sources: Vec<Source>,
    /// The words of a declaration or a constant.
    pub words: &'a [u32],
}

#[derive(Debug)]
pub(super) struct Program<'a> {
    pub is_pixel: bool,
    pub major: u32,
    pub minor: u32,
    pub steps: Vec<Step<'a>>,
}

fn register(token: u32) -> (u32, u32) {
    let file = token >> 28 & 7 | (token >> 11 & 3) << 3;
    let number = token & 0x7ff;
    match file {
        file::CONSTANT_2..=file::CONSTANT_4 => {
            let further = CONSTANTS_PER_FILE * (file - file::CONSTANT_2 + 1);
            (file::CONSTANT, number + further)
        }
        file::SMALL_TEMP => (file::TEMP, number),
        _ => (file, number),
    }
}

fn swizzle(token: u32) -> [u8; 4] {
    [16, 18, 20, 22].map(|at| (token >> at) as u8 & 3)
}

/// The words of one instruction after its first.
struct Words<'a> {
    rest: &'a [u32],
    has_relative_word: bool,
}

impl Words<'_> {
    fn next(&mut self) -> Result<u32, Error> {
        let (&first, rest) = self.rest.split_first().ok_or(Error::Malformed)?;
        self.rest = rest;
        Ok(first)
    }

    fn relative(&mut self, token: u32) -> Result<Option<Relative>, Error> {
        if token >> 13 & 1 == 0 {
            return Ok(None);
        }
        if !self.has_relative_word {
            return Ok(Some(Relative {
                file: file::ADDRESS,
                component: 0,
            }));
        }
        let word = self.next()?;
        Ok(Some(Relative {
            file: register(word).0,
            component: swizzle(word)[0],
        }))
    }

    fn target(&mut self) -> Result<Target, Error> {
        let token = self.next()?;
        let (file, number) = register(token);
        Ok(Target {
            file,
            number,
            mask: (token >> 16) as u8 & 0xf,
            saturates: token >> 20 & 1 != 0,
            is_centroid: token >> 22 & 1 != 0,
            scale: ((token >> 24 & 0xf) as i8) << 4 >> 4,
            relative: self.relative(token)?,
        })
    }

    fn source(&mut self) -> Result<Source, Error> {
        let token = self.next()?;
        let (file, number) = register(token);
        let (change, is_negated) = match token >> 24 & 0xf {
            0 => (Change::None, false),
            1 => (Change::None, true),
            2 => (Change::Bias, false),
            3 => (Change::Bias, true),
            4 => (Change::Spread, false),
            5 => (Change::Spread, true),
            6 => (Change::Complement, false),
            7 => (Change::Double, false),
            8 => (Change::Double, true),
            9 => (Change::DivideByThird, false),
            10 => (Change::DivideByFourth, false),
            11 => (Change::Absolute, false),
            12 => (Change::Absolute, true),
            13 => (Change::Not, false),
            _ => return Err(Error::Malformed),
        };
        Ok(Source {
            file,
            number,
            swizzle: swizzle(token),
            change,
            is_negated,
            relative: self.relative(token)?,
        })
    }
}

/// Whether the instruction's first operand is where it writes.
fn has_target(opcode: u32) -> bool {
    !matches!(opcode, 0 | 25..=30 | 38..=45 | 96 | op::PHASE)
}

impl<'a> Program<'a> {
    pub fn read(words: &'a [u32]) -> Result<Self, Error> {
        let (&version, mut rest) = words.split_first().ok_or(Error::Malformed)?;
        let is_pixel = match version >> 16 {
            0xffff => true,
            0xfffe => false,
            _ => return Err(Error::NoProgram),
        };
        let (major, minor) = (version >> 8 & 0xff, version & 0xff);
        if !(1..=3).contains(&major) {
            return Err(Error::Unsupported(version));
        }
        let mut steps = Vec::new();
        loop {
            let (&token, after) = rest.split_first().ok_or(Error::Malformed)?;
            let opcode = token & 0xffff;
            if opcode == op::END {
                break;
            }
            let count = match opcode {
                op::COMMENT => (token >> 16 & 0x7fff) as usize,
                op::PHASE => 0,
                op::DEF if major == 1 => 5,
                _ if major == 1 => after.iter().take_while(|&&word| word >> 31 != 0).count(),
                _ => (token >> 24 & 0xf) as usize,
            };
            let own = after.get(..count).ok_or(Error::Malformed)?;
            rest = &after[count..];
            if opcode == op::COMMENT {
                continue;
            }
            if steps.len() >= MOST_STEPS {
                return Err(Error::TooLarge);
            }
            steps.push(step(token, own, major)?);
        }
        Ok(Self {
            is_pixel,
            major,
            minor,
            steps,
        })
    }
}

fn step(token: u32, own: &[u32], major: u32) -> Result<Step<'_>, Error> {
    let opcode = token & 0xffff;
    let mut words = Words {
        rest: own,
        has_relative_word: major >= 2,
    };
    let mut step = Step {
        opcode,
        controls: token >> 16 & 0xff,
        is_paired: token >> 30 & 1 != 0,
        predicate: None,
        target: None,
        sources: Vec::new(),
        words: own,
    };
    match opcode {
        op::DCL => {
            words.next()?;
            step.target = Some(words.target()?);
        }
        op::DEF | op::DEFB | op::DEFI => {
            step.target = Some(words.target()?);
            step.words = words.rest;
            let wanted = if opcode == op::DEFB { 1 } else { 4 };
            if step.words.len() < wanted {
                return Err(Error::Malformed);
            }
        }
        _ => {
            if has_target(opcode) {
                step.target = Some(words.target()?);
            }
            if token >> 28 & 1 != 0 {
                step.predicate = Some(words.source()?);
            }
            while !words.rest.is_empty() {
                step.sources.push(words.source()?);
            }
        }
    }
    Ok(step)
}
