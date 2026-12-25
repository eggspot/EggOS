//! The instructions of Mali's GPUs since Valhall, as far as shaders need them.

use crate::ir::Number as Meaning;
use crate::machine::{Instruction, Register, Role};
use alloc::vec::Vec;

/// Each lane's own words.
pub(super) const VECTOR: u8 = 0;

/// The registers a blend shader may change besides the one it goes back by.
const BLEND_REGISTERS: Register = Register::fixed(VECTOR, 0, 16);
/// Where a second colour is for the blend shader of the first target.
pub(super) const SECOND_COLOUR: Register = Register::fixed(VECTOR, 4, 4);

/// The words every instruction can name without a register, by the hardware's number.
const SMALL_CONSTANTS: [u32; 32] = [
    0,
    0xFFFF_FFFF,
    0x7FFF_FFFF,
    0xFAFC_FDFE,
    0x0100_0000,
    0x8000_2000,
    0x7060_5030,
    0xC0B0_A090,
    0x0302_0100,
    0x0706_0504,
    0x0B0A_0908,
    0x0F0E_0D0C,
    0x1312_1110,
    0x1716_1514,
    0x1B1A_1918,
    0x1F1E_1D1C,
    0x3F80_0000,
    0x3DCC_CCCD,
    0x3EA2_F983,
    0x3F31_7218,
    0x4049_0FDB,
    0,
    0x477F_FF00,
    0x5C00_5BF8,
    0x2E66_0000,
    0x3400_0000,
    0x3800_0000,
    0x3C00_0000,
    0x4000_0000,
    0x4400_0000,
    0x4800_0000,
    0x4248_0000,
];

/// The number of the word `bits` among those every instruction can name.
pub(super) fn small_constant(bits: u32) -> Option<u8> {
    let place = SMALL_CONSTANTS.iter().position(|&word| word == bits);
    place.map(|place| place as u8)
}

/// A word every instruction can name that has the half `bits`, and where.
pub(super) fn small_half(bits: u16) -> Option<(u32, Part)> {
    SMALL_CONSTANTS.iter().find_map(|&word| {
        if word as u16 == bits {
            return Some((word, Part::Low));
        }
        ((word >> 16) as u16 == bits).then_some((word, Part::High))
    })
}

/// Something the hardware keeps for all lanes, or tells each of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Special {
    /// What a fragment's test of its coverage takes.
    CoverageTest,
    /// How a target's colour is blended.
    Blend(u8),
    /// Where a lane's own memory starts, 64 bits.
    Scratch,
    /// Where the workgroup's memory starts, 64 bits.
    Shared,
    Lane,
    /// Which parts of a vertex the shader is run for.
    Outputs,
}

impl Special {
    /// Whether it is 64 bits.
    pub(super) const fn is_wide(self) -> bool {
        matches!(self, Self::Scratch | Self::Shared)
    }

    /// The page it is on and its number there, by words.
    pub(super) const fn place(self) -> (u8, u8) {
        match self {
            Self::CoverageTest => (0, 10),
            Self::Blend(target) => (0, 16 + 2 * target),
            Self::Scratch => (1, 2),
            Self::Shared => (1, 6),
            Self::Lane => (3, 2),
            Self::Outputs => (3, 8),
        }
    }
}

/// Where an operand comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum From {
    Register(Register),
    Bits(u32),
    /// A word of the uniforms.
    Word(u16),
    /// Two words of the uniforms, the first at an even place.
    Pair(u16),
    Special(Special),
}

/// Which part of a word is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    Whole,
    Low,
    High,
    Byte(u8),
    /// The whole word, where 64 bits are asked for.
    Widened,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Operand {
    pub from: From,
    pub part: Part,
    pub is_negated: bool,
    pub is_absolute: bool,
}

impl Operand {
    pub(super) const ZERO: Self = Self::word(0);
    pub(super) const MINUS_ZERO: Self = Self::word(0).negated();

    const fn new(from: From) -> Self {
        Self {
            from,
            part: Part::Whole,
            is_negated: false,
            is_absolute: false,
        }
    }

    pub(super) const fn of(register: Register) -> Self {
        Self::new(From::Register(register))
    }

    pub(super) const fn word(bits: u32) -> Self {
        Self::new(From::Bits(bits))
    }

    pub(super) const fn float(number: f32) -> Self {
        Self::word(number.to_bits())
    }

    /// A number below 32 as the byte of a word every instruction can name.
    pub(super) const fn count(number: u8) -> Self {
        if number == 0 {
            return Self::ZERO.part(Part::Byte(0));
        }
        const FIRST: u32 = 0x0302_0100;
        const STEP: u32 = 0x0404_0404;
        let bits = FIRST + STEP * (number as u32 / 4);
        Self::word(bits).part(Part::Byte(number % 4))
    }

    pub(super) const fn uniform(place: u16) -> Self {
        Self::new(From::Word(place))
    }

    pub(super) const fn uniform_pair(place: u16) -> Self {
        Self::new(From::Pair(place))
    }

    pub(super) const fn special(special: Special) -> Self {
        Self::new(From::Special(special))
    }

    pub(super) const fn part(self, part: Part) -> Self {
        Self { part, ..self }
    }

    pub(super) const fn negated(self) -> Self {
        Self {
            is_negated: !self.is_negated,
            ..self
        }
    }

    pub(super) const fn absolute(self) -> Self {
        Self {
            is_negated: false,
            is_absolute: true,
            ..self
        }
    }

    pub(super) const fn register(self) -> Option<Register> {
        match self.from {
            From::Register(register) => Some(register),
            _ => None,
        }
    }

    /// The whole word as it is.
    pub(super) const fn is_plain(self) -> bool {
        !self.is_negated && !self.is_absolute && matches!(self.part, Part::Whole)
    }
}

/// What the bits of arithmetic's numbers mean, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Number {
    Unsigned = 0,
    Float = 4,
    /// Two floats of 16 bits.
    Halves = 5,
    Signed = 8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rounding {
    Nearest = 0,
    Up = 1,
    Down = 2,
    ToZero = 3,
}

/// What a float is kept between, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Clamp {
    None = 0,
    BetweenMinusOneAndOne = 2,
    BetweenZeroAndOne = 3,
}

/// For which function a float is taken apart, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Root = 1,
    Logarithm = 2,
}

/// What is done to one operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum One {
    LeadingZeros,
    CountBits,
    ReverseBits,
    /// The operand's byte or half as a whole number of 32 bits.
    Widen {
        is_signed: bool,
    },
    FromSigned,
    FromUnsigned,
    ToSigned(Rounding),
    ToUnsigned(Rounding),
    Round(Rounding),
    Fraction(Purpose),
    Exponent(Purpose),
    Reciprocal,
    InverseRoot,
    /// The sine, and the cosine, of the lowest six bits in 32nds of half a turn.
    SineEntry,
    CosineEntry,
    /// The part of a logarithm that a table gives.
    LogarithmEntry,
}

/// Arithmetic on two operands, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Two {
    Add = 0,
    Subtract = 1,
    Least = 2,
    Most = 3,
    /// The lower halves of both in one word.
    JoinHalves = 5,
    /// Two to the power of the first, a number in parts of 2^24; the second is that as a float.
    Exponential = 8,
    /// The sum that a logarithm's table goes with.
    AddScaled = 9,
    Multiply = 10,
}

/// Arithmetic on two numbers of 64 bits, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wide {
    Add = 0,
    Subtract = 1,
    Multiply = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Condition {
    Equal = 0,
    Greater = 1,
    NotEqual = 3,
    Less = 4,
    LessEqual = 5,
}

/// What a comparison gives where it holds, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Truth {
    One = 0,
    AllOnes = 2,
    /// Something only the comparison of the words above can take.
    Carried = 3,
}

/// How a comparison takes in what its third operand says, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Joined {
    Or = 0,
    And = 1,
    /// The third is what comparing the words below gave.
    Below = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Logic {
    And = 0,
    Or = 1,
    Xor = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shift {
    Right = 0,
    Left = 1,
    RightSigned = 4,
}

/// Which lane each one gets a word from, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Partner {
    /// The one with this number, the same for all.
    Named = 0,
    /// The one whose number differs from its own by these bits.
    Apart = 1,
}

/// What a lane gets from one that doesn't run, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Missing {
    Zero = 0,
    AllOnes = 1,
    One = 2,
    LeastSigned = 4,
    MostSigned = 5,
    FloatOne = 10,
    MinusInfinity = 12,
    Infinity = 13,
}

/// What a memory access moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Data {
    Byte,
    Half,
    Words,
}

/// Which memory an access is to, as far as the order of accesses goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Memory {
    Global,
    Shared,
    Scratch,
    /// What a vertex shader hands on that places primitives.
    Placing,
    /// What a vertex shader hands on to fragments.
    Varying,
}

/// An atomic operation, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Atomic {
    Add = 2,
    LeastSigned = 8,
    MostSigned = 9,
    Least = 10,
    Most = 11,
    And = 12,
    Or = 13,
    Xor = 14,
    Exchange = 15,
}

/// Where in a pixel an input is taken, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spot {
    Centre = 0,
    Centroid = 1,
    Sample = 2,
    /// At the place in the operand.
    Given = 3,
}

/// What the hardware makes for each fragment by itself, by its number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Made {
    PlaceInPoint = 0,
    OverW = 2,
    Depth = 3,
}

/// Which level of a texture is looked at, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    First = 0,
    Computed = 1,
    Given = 4,
    Biased = 5,
    ByChanges = 6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    Fetch,
    Filter(Level),
    Gather(u8),
    /// The level that places in a quad ask for.
    LevelOfPlaces,
    /// What [`Level::ByChanges`] takes, out of how a place changes.
    LevelOfChanges,
}

/// How the texture unit is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Texture {
    pub look: Look,
    pub gives: Meaning,
    /// The axes of the image: 1 to 3, or 0 for a cube.
    pub axes: u8,
    pub is_layered: bool,
    pub is_compared: bool,
    pub has_offset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opcode {
    Nothing,
    Jump,
    /// Has lanes go to the goal whose word isn't zero, or is.
    JumpWhere {
        is_inverted: bool,
    },
    /// Gives up the fragments whose floats compare so.
    GiveUp(Condition),
    MeetWorkgroup,
    Move,
    /// Adds the immediate number.
    AddImmediate,
    One(One),
    Two(Two, Number),
    Wide {
        wide: Wide,
        is_signed: bool,
    },
    /// A product and a sum, rounded once, of [`Number::Float`] or [`Number::Halves`].
    MultiplyAdd(Number),
    /// The same, times two to the power of the fourth operand, or half that for a root's result.
    MultiplyAddScaled {
        is_root: bool,
    },
    /// The first operand moved by the second, and what the third makes of it.
    Logic {
        logic: Logic,
        shift: Shift,
        is_wide: bool,
        /// Whether the third operand's bits, or the result's, are turned.
        turns_last: bool,
        turns_result: bool,
    },
    Compare {
        number: Number,
        condition: Condition,
        gives: Truth,
        joined: Joined,
    },
    /// The third operand where the first two compare so, the fourth elsewhere.
    Choose(Number, Condition),
    /// The bits of the first where the third's are set, of the second elsewhere.
    ChooseBits,
    /// A bit for each running lane whose word isn't zero.
    Ballot,
    Shuffle {
        partner: Partner,
        missing: Missing,
        /// Lanes with the same number without this many lower bits exchange words.
        order: u8,
    },
    /// The greatest of three numbers without their signs.
    FaceSize,
    /// Which face of a cube a place is on, in the three highest bits.
    Face,
    /// Where on the face it is, across or down.
    FacePlace {
        is_down: bool,
    },
    Load(Memory, Data),
    Store(Memory, Data),
    Atomic {
        memory: Memory,
        atomic: Atomic,
        /// Whether it is made only where the second number handed over is there.
        is_compared: bool,
    },
    Clock,
    /// A vertex attribute: the one with this number, or that of the third operand.
    Attribute(Option<u8>),
    /// Where the vertex with this place writes what it hands on, in the buffer with this number.
    OutputAddress(u8),
    Input {
        is_flat: bool,
        spot: Spot,
    },
    MadeInput(Made, Spot),
    Sample(Texture),
    ReadTexel(Meaning),
    /// The address of a texel and how it is converted.
    TexelAddress,
    /// The address of an element of a buffer and how it is converted.
    ElementAddress,
    LoadConverted(Meaning),
    StoreConverted(Meaning),
    TestCoverage,
    WriteDepth {
        has_depth: bool,
        has_stencil: bool,
    },
    /// Blends a colour, by a call of the driver's code where the hardware can't: three words.
    Blend {
        target: u8,
        number: Meaning,
        is_last: bool,
    },
}

impl Opcode {
    pub(super) const fn is_jump(self) -> bool {
        matches!(self, Self::Jump | Self::JumpWhere { .. })
    }

    /// Whether another unit does it in its own time.
    pub(super) const fn is_message(self) -> bool {
        matches!(
            self,
            Self::MeetWorkgroup
                | Self::Load(..)
                | Self::Store(..)
                | Self::Atomic { .. }
                | Self::Clock
                | Self::Attribute(_)
                | Self::OutputAddress(_)
                | Self::Input { .. }
                | Self::MadeInput(..)
                | Self::Sample(_)
                | Self::ReadTexel(_)
                | Self::TexelAddress
                | Self::ElementAddress
                | Self::LoadConverted(_)
                | Self::StoreConverted(_)
                | Self::TestCoverage
                | Self::WriteDepth { .. }
                | Self::Blend { .. }
        )
    }

    /// Whether it takes an input of a fragment.
    pub(super) const fn is_input(self) -> bool {
        matches!(self, Self::Input { .. } | Self::MadeInput(..))
    }

    /// Whether it must have the slot fragments' tests are made in.
    pub(super) const fn is_test(self) -> bool {
        matches!(
            self,
            Self::TestCoverage | Self::WriteDepth { .. } | Self::Blend { .. }
        )
    }

    /// How many instructions it is written as.
    pub(super) const fn length(self) -> usize {
        match self {
            Self::Blend { .. } => 3,
            _ => 1,
        }
    }
}

/// What happens once an instruction has started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum After {
    Nothing,
    /// Waits for the messages of the slots in these bits.
    Wait(u8),
    /// Waits for all messages, and for the tests of the fragments before.
    WaitForTests,
    WaitForAll,
    /// Lets lanes that went another way join.
    Meet,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MaliInstruction {
    pub opcode: Opcode,
    pub result: Option<Register>,
    /// Whether only the lower half of the result is written.
    pub is_half_result: bool,
    pub clamp: Clamp,
    pub operands: Vec<Operand>,
    /// The registers a message hands over.
    pub handed: Option<Register>,
    pub offset: i32,
    pub immediate: u32,
    /// The block a jump goes to.
    pub goal: Option<u32>,
    /// Which of the messages under way this one is counted among.
    pub slot: u8,
    pub after: After,
}

impl MaliInstruction {
    pub(super) fn new(opcode: Opcode, result: Option<Register>, operands: &[Operand]) -> Self {
        Self {
            opcode,
            result,
            is_half_result: false,
            clamp: Clamp::None,
            operands: operands.to_vec(),
            handed: None,
            offset: 0,
            immediate: 0,
            goal: None,
            slot: 0,
            after: After::Nothing,
        }
    }

    pub(super) fn jump(opcode: Opcode, goal: u32, operands: &[Operand]) -> Self {
        Self {
            goal: Some(goal),
            ..Self::new(opcode, None, operands)
        }
    }

    /// Something that only waits, meets or ends.
    pub(super) fn pause(after: After) -> Self {
        Self {
            after,
            ..Self::new(Opcode::Nothing, None, &[])
        }
    }

    pub(super) fn halved(self) -> Self {
        Self {
            is_half_result: true,
            ..self
        }
    }

    pub(super) fn clamped(self, clamp: Clamp) -> Self {
        Self { clamp, ..self }
    }

    pub(super) fn at(self, offset: i32) -> Self {
        Self { offset, ..self }
    }

    pub(super) fn with(self, immediate: u32) -> Self {
        Self { immediate, ..self }
    }

    pub(super) fn handing(self, handed: Register) -> Self {
        Self {
            handed: Some(handed),
            ..self
        }
    }

    /// Whether it does more than give a result.
    pub(super) const fn is_effect(&self) -> bool {
        self.opcode.is_jump()
            || matches!(
                self.opcode,
                Opcode::Nothing
                    | Opcode::GiveUp(_)
                    | Opcode::MeetWorkgroup
                    | Opcode::Store(..)
                    | Opcode::Atomic { .. }
                    | Opcode::StoreConverted(_)
                    | Opcode::TestCoverage
                    | Opcode::WriteDepth { .. }
                    | Opcode::Blend { .. }
            )
    }
}

impl Instruction for MaliInstruction {
    fn registers(&self, visit: &mut dyn FnMut(Register, Role)) {
        for operand in &self.operands {
            if let From::Register(register) = operand.from {
                visit(register, Role::Use);
            }
        }
        if let Some(handed) = self.handed {
            visit(handed, Role::Use);
        }
        if let Opcode::Blend { .. } = self.opcode {
            visit(BLEND_REGISTERS, Role::Define);
        }
        if let Some(result) = self.result {
            visit(result, Role::Define);
        }
    }

    fn registers_mut(&mut self, visit: &mut dyn FnMut(&mut Register, Role)) {
        for operand in &mut self.operands {
            if let From::Register(register) = &mut operand.from {
                visit(register, Role::Use);
            }
        }
        if let Some(handed) = &mut self.handed {
            visit(handed, Role::Use);
        }
        if let Some(result) = &mut self.result {
            visit(result, Role::Define);
        }
    }

    fn is_repeatable(&self) -> bool {
        let reads_nothing = self
            .operands
            .iter()
            .all(|operand| operand.register().is_none());
        matches!(self.opcode, Opcode::Move | Opcode::AddImmediate) && reads_nothing
    }
}
