//! The instructions of Apple's GPUs from the M1 to the M2, as far as shaders need them.

use crate::machine::{Instruction, Register, Role};
use alloc::vec::Vec;

/// Each lane's own words.
pub(super) const VECTOR: u8 = 0;
/// The halves of the first two registers, which are not for values.
pub(super) const NAMED: u8 = 1;
/// How many levels of flow a lane waits for, or zero where it runs.
pub(super) const NESTING: Register = Register::fixed(NAMED, 0, 1);
/// Which lane a shuffle takes from; zero in between, so that lanes that wait add nothing.
pub(super) const SHUFFLED_LANE: Register = Register::fixed(NAMED, 1, 1);
/// The bit of the sample a fragment runs for.
pub(super) const SAMPLE_BIT: Register = Register::fixed(NAMED, 2, 1);

/// Where an operand comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum From {
    Register(Register),
    /// A whole number.
    Bits(u32),
    /// A float, by its bits.
    Float(u32),
    /// A word of the uniforms.
    Word(u16),
    /// Two words of the uniforms, the first at an even place.
    Pair(u16),
}

/// Which part of a word is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    Whole,
    Low,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Operand {
    pub from: From,
    pub part: Part,
    pub is_negated: bool,
    pub is_absolute: bool,
    /// Whether a whole number narrower than the result has its sign above it.
    pub is_signed: bool,
}

impl Operand {
    pub(super) const ZERO: Self = Self::word(0);
    pub(super) const MINUS_ZERO: Self = Self::float(-0.0);

    const fn new(from: From) -> Self {
        Self {
            from,
            part: Part::Whole,
            is_negated: false,
            is_absolute: false,
            is_signed: false,
        }
    }

    pub(super) const fn of(register: Register) -> Self {
        let part = match register.file {
            NAMED => Part::Low,
            _ => Part::Whole,
        };
        Self::new(From::Register(register)).part(part)
    }

    pub(super) const fn word(bits: u32) -> Self {
        Self::new(From::Bits(bits))
    }

    pub(super) const fn float(number: f32) -> Self {
        Self::new(From::Float(number.to_bits()))
    }

    pub(super) const fn uniform(place: u16) -> Self {
        Self::new(From::Word(place))
    }

    pub(super) const fn uniform_pair(place: u16) -> Self {
        Self::new(From::Pair(place))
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

    pub(super) const fn signed(self, is_signed: bool) -> Self {
        Self { is_signed, ..self }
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

/// The eight bits that stand for a float, where they can.
pub(super) fn small_float(bits: u32) -> Option<u8> {
    const SIGN: u32 = 1 << 31;
    const SIGN_BIT: u8 = 1 << 7;
    const LEAST: f32 = 1.0 / 64.0;
    const PARTS: u32 = 16;
    const LAST_EXPONENT: u8 = 7;
    let sign = if bits & SIGN != 0 { SIGN_BIT } else { 0 };
    let size = f32::from_bits(bits & !SIGN);
    for exponent in 0..=LAST_EXPONENT {
        let (first, step) = match exponent {
            0 => (0, LEAST),
            _ => (PARTS, LEAST * (1u32 << (exponent - 1)) as f32),
        };
        let parts = size / step;
        let whole = parts as u32;
        if whole as f32 == parts && (first..first + PARTS).contains(&whole) {
            return Some(sign | exponent << 4 | (whole - first) as u8);
        }
    }
    None
}

/// What a comparison asks, floats' and whole numbers' apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Relation {
    Equal,
    Below,
    Above,
    Less,
    Greater,
    FloatEqual,
    FloatLess,
    /// Less, or the other isn't a number.
    FloatLeast,
    FloatLessEqual,
    /// Greater, or the other isn't a number.
    FloatMost,
}

impl Relation {
    pub(super) const fn is_float(self) -> bool {
        matches!(
            self,
            Self::FloatEqual
                | Self::FloatLess
                | Self::FloatLeast
                | Self::FloatLessEqual
                | Self::FloatMost
        )
    }

    pub(super) const fn is_signed(self) -> bool {
        matches!(self, Self::Less | Self::Greater)
    }

    pub(super) const fn number(self) -> u8 {
        match self {
            Self::Equal | Self::FloatEqual => 0,
            Self::Below | Self::FloatLess => 1,
            Self::Above => 2,
            Self::FloatLeast => 3,
            Self::Less => 5,
            Self::Greater | Self::FloatLessEqual => 6,
            Self::FloatMost => 7,
        }
    }
}

/// A question about two operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Question {
    pub relation: Relation,
    pub is_inverted: bool,
}

impl Question {
    pub(super) const fn is(relation: Relation) -> Self {
        Self {
            relation,
            is_inverted: false,
        }
    }

    pub(super) const fn inverted(self) -> Self {
        Self {
            is_inverted: !self.is_inverted,
            ..self
        }
    }
}

/// Which bits of two operands together give one, a bit for each of the four.
pub(super) mod table {
    pub(in super::super) const FIRST: u8 = 0b1010;
    pub(in super::super) const NOT_FIRST: u8 = 0b0101;
    pub(in super::super) const FIRST_ONLY: u8 = 0b0010;
    pub(in super::super) const AND: u8 = 0b1000;
    pub(in super::super) const OR: u8 = 0b1110;
    pub(in super::super) const XOR: u8 = 0b0110;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sum {
    Add,
    Multiply,
    /// A product and a sum, rounded once.
    MultiplyAdd,
}

/// A function of one float, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Function {
    Floor = 0b00_0000,
    /// What a number is multiplied by for its root.
    RootFactor = 0b00_0001,
    ChangeAcross = 0b00_0100,
    ChangeDown = 0b00_0110,
    Reciprocal = 0b00_1000,
    InverseRoot = 0b00_1001,
    /// The quarter turns from 0 to 4 as the place between -1 and 1 that has the same sine.
    SinePlace = 0b00_1010,
    Logarithm = 0b00_1100,
    Exponential = 0b00_1101,
    /// The sine of a place over the place.
    SineOverPlace = 0b00_1110,
    Ceiling = 0b01_0000,
    Truncate = 0b10_0000,
    RoundEven = 0b11_0000,
}

/// A function of the bits of one word, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BitFunction {
    Reverse = 1,
    Count = 2,
    /// The place of the highest one, or all ones.
    Highest = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    /// The second operand moved up by the third, over the first.
    Insert,
    /// The second operand moved down by the third, this many of its lowest bits or all for 0.
    Extract(u8),
    /// The first operand moved down by the second, its sign above it.
    ShiftSigned,
}

/// What is made of what, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Conversion {
    ToUnsigned = 8,
    ToSigned = 9,
    FromUnsigned = 10,
    FromSigned = 11,
}

/// How lanes' words are combined, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Combination {
    And = 0b0_0000,
    FloatAdd = 0b0_0001,
    Or = 0b0_0010,
    FloatMultiply = 0b0_0011,
    Xor = 0b0_0100,
    Add = 0b1_0000,
    LeastSigned = 0b1_0100,
    MostSigned = 0b1_0110,
    Least = 0b1_1100,
    Most = 0b1_1110,
}

/// Something the hardware knows, by its number.
pub(super) mod special {
    pub(in super::super) const WORKGROUP: u8 = 0;
    /// The layer that is drawn to.
    pub(in super::super) const LAYER: u8 = 2;
    pub(in super::super) const LOCAL_PLACE: u8 = 48;
    pub(in super::super) const LOCAL_INDEX: u8 = 51;
    pub(in super::super) const LANE: u8 = 52;
    pub(in super::super) const SUBGROUP: u8 = 53;
    /// How many lanes with lower numbers run.
    pub(in super::super) const LANES_BEFORE: u8 = 58;
    pub(in super::super) const BACK_FACING: u8 = 62;
    /// Zero for a lane that only helps others.
    pub(in super::super) const IS_ACTIVE: u8 = 63;
    pub(in super::super) const PIXEL: u8 = 80;
    /// The samples a fragment's primitive covers.
    pub(in super::super) const COVERAGE: u8 = 124;
}

/// How numbers are kept in memory, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryFormat {
    Whole8 = 0,
    Whole16 = 1,
    Whole32 = 2,
    Float16 = 3,
    Unorm8 = 4,
    Snorm8 = 5,
    Unorm16 = 6,
    Snorm16 = 7,
    /// Three times ten bits and two, from zero to one.
    Rgb10A2 = 8,
    /// Eight bits each, the colours as screens take them.
    Srgba8 = 10,
    /// Floats of eleven, eleven and ten bits.
    Rg11B10Float = 12,
    /// Three floats with one exponent.
    Rgb9E5 = 13,
}

/// An atomic operation, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Atomic {
    Add = 0,
    Exchange = 2,
    ExchangeIf = 3,
    Least = 4,
    LeastSigned = 5,
    Most = 6,
    MostSigned = 7,
    And = 8,
    Or = 9,
    Xor = 10,
}

/// Where in a pixel an input is taken, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spot {
    Centre = 0,
    /// At the sample whose number is in the operand.
    Sample = 1,
    Centroid = 2,
}

/// The shape of an image as the texture unit is told it, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    Two = 2,
    TwoLayered = 3,
    TwoSampled = 4,
    Three = 5,
    Cube = 6,
    CubeLayered = 7,
    TwoSampledLayered = 8,
}

/// Which level of a texture is looked at, by the hardware's number for registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    /// The one the changes ask for, or the first for single texels.
    Computed = 0,
    ByChanges = 4,
    Biased = 5,
    Given = 6,
    ByChangesFromLeast = 12,
    BiasedFromLeast = 13,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    Filter,
    /// Four texels' component with this number.
    Gather(u8),
    /// The level that is looked at, and the one the changes ask for.
    LevelQuery,
    /// A single texel; of an image the shader may have written before.
    Fetch {
        is_image: bool,
    },
}

/// How the texture unit is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Texture {
    pub look: Look,
    pub shape: Shape,
    pub level: Level,
    pub is_compared: bool,
    pub has_offset: bool,
}

/// Which accesses a fence keeps apart, by the hardware's three numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fence(pub u8, pub u8, pub u8);

/// The fences in their usual order.
pub(super) mod fence {
    use super::Fence;

    pub(in super::super) const MEMORY: Fence = Fence(1, 2, 9);
    pub(in super::super) const IMAGES: [Fence; 4] = [
        Fence(2, 2, 10),
        Fence(3, 2, 10),
        Fence(2, 1, 10),
        Fence(3, 1, 10),
    ];
    pub(in super::super) const TO_TEXTURES: Fence = Fence(0, 0, 4);
    pub(in super::super) const SECOND_MEMORY: Fence = Fence(2, 2, 9);
    /// What makes memory the same for other queues and devices, after [`MEMORY`].
    pub(in super::super) const DEVICE: [Fence; 6] = [
        Fence(0, 3, 3),
        SECOND_MEMORY,
        Fence(3, 2, 9),
        Fence(0, 3, 0),
        Fence(2, 1, 9),
        Fence(3, 1, 9),
    ];
}

/// What of a fragment's place in depth is written, a bit each.
pub(super) mod written {
    pub(in super::super) const DEPTH: u8 = 1;
    pub(in super::super) const STENCIL: u8 = 2;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opcode {
    /// Waits for the messages of a slot.
    Wait(u8),
    Stop,
    /// Has the lanes for which the answer is no wait, a level further in.
    If(Question),
    /// Has the lanes that wait for this level run, and those that ran wait.
    Else,
    /// Has the lanes for which the answer is no wait for this level.
    While(Question),
    /// Has running lanes wait for this many levels.
    SetNesting(u8),
    /// Goes this many levels out.
    Pop(u8),
    JumpWhenNone,
    JumpWhenAny,
    /// The immediate number.
    MoveImmediate,
    Logic(u8),
    Sum(Sum),
    Function(Function),
    /// The first operand and the second moved up by so many bits.
    Add(u8),
    /// A product and the third operand moved up by so many bits.
    MultiplyAdd(u8),
    Field(Field),
    /// The third operand where the answer is yes, the fourth elsewhere.
    Choose(Relation),
    Bits(BitFunction),
    /// The bits of the lower halves of two words in turn.
    Interleave,
    Convert(Conversion),
    /// A bit for each running lane for which the answer is yes.
    Ballot(Question),
    Combine {
        combination: Combination,
        is_quad: bool,
        /// Whether each lane gets the words of those before it only.
        is_before: bool,
    },
    Shuffle {
        is_quad: bool,
        /// Whether the lane is named by the bits in which it differs.
        is_apart: bool,
    },
    /// What the hardware knows by this number.
    Special(u8),
    /// From a base, and an index in elements moved up by so many bits.
    Load(MemoryFormat, u8),
    Store(MemoryFormat, u8),
    Atomic(Atomic),
    LoadShared(MemoryFormat),
    StoreShared(MemoryFormat),
    AtomicShared(Atomic),
    LoadStack(MemoryFormat),
    StoreStack(MemoryFormat),
    /// Takes the immediate number of words for the stack.
    TakeStack,
    Sample(Texture),
    WriteTexel(Shape),
    Fence(Fence),
    MeetWorkgroup,
    /// The input at a coefficient register, and over w from another where it is in perspective.
    Interpolate {
        spot: Spot,
        is_perspective: bool,
    },
    /// The changes of an input across and down, and what it is at the tile's corner.
    Coefficients,
    /// Hands the word on to the fragments, or to what places primitives.
    HandOn {
        is_last: bool,
    },
    /// Waits for the same pixel's fragments before this one to be done with this.
    WaitForPixels(u8),
    /// Tests the samples of the first operand that are in the second, and gives up the others.
    TestSamples,
    /// Tests the samples of the first operand with a new depth or stencil.
    WriteDepth(u8),
    LoadTile {
        format: MemoryFormat,
        mask: u8,
    },
    StoreTile {
        format: MemoryFormat,
        mask: u8,
    },
}

impl Opcode {
    /// Whether it says which lanes run on, at a block's end.
    pub(super) const fn is_jump(self) -> bool {
        matches!(
            self,
            Self::If(_)
                | Self::While(_)
                | Self::SetNesting(_)
                | Self::Pop(0)
                | Self::JumpWhenNone
                | Self::JumpWhenAny
                | Self::Stop
        )
    }

    /// Whether another unit does it in its own time.
    pub(super) const fn is_message(self) -> bool {
        matches!(
            self,
            Self::Load(..)
                | Self::Store(..)
                | Self::Atomic(_)
                | Self::LoadStack(_)
                | Self::StoreStack(_)
                | Self::Sample(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppleInstruction {
    pub opcode: Opcode,
    pub result: Option<Register>,
    /// Whether only the lower half of the result is written.
    pub is_half_result: bool,
    /// Whether the result is kept between 0 and 1.
    pub is_clamped: bool,
    pub operands: Vec<Operand>,
    /// A coefficient register, a place in the tile or a number of an output.
    pub place: u16,
    pub immediate: u32,
    /// The block a jump goes to.
    pub goal: Option<u32>,
    /// Which of the messages under way this one is counted among.
    pub slot: u8,
}

impl AppleInstruction {
    pub(super) fn new(opcode: Opcode, result: Option<Register>, operands: &[Operand]) -> Self {
        Self {
            opcode,
            result,
            is_half_result: false,
            is_clamped: false,
            operands: operands.to_vec(),
            place: 0,
            immediate: 0,
            goal: None,
            slot: 0,
        }
    }

    pub(super) fn jump(opcode: Opcode, goal: u32) -> Self {
        Self {
            goal: Some(goal),
            ..Self::new(opcode, None, &[])
        }
    }

    pub(super) fn halved(self) -> Self {
        Self {
            is_half_result: true,
            ..self
        }
    }

    pub(super) fn clamped(self) -> Self {
        Self {
            is_clamped: true,
            ..self
        }
    }

    pub(super) fn at(self, place: u16) -> Self {
        Self { place, ..self }
    }

    pub(super) fn with(self, immediate: u32) -> Self {
        Self { immediate, ..self }
    }

    /// Whether it does more than give a result.
    pub(super) const fn is_effect(&self) -> bool {
        self.opcode.is_jump()
            || matches!(
                self.opcode,
                Opcode::Wait(_)
                    | Opcode::Else
                    | Opcode::Pop(_)
                    | Opcode::Store(..)
                    | Opcode::Atomic(_)
                    | Opcode::StoreShared(_)
                    | Opcode::AtomicShared(_)
                    | Opcode::StoreStack(_)
                    | Opcode::TakeStack
                    | Opcode::WriteTexel(_)
                    | Opcode::Fence(_)
                    | Opcode::MeetWorkgroup
                    | Opcode::HandOn { .. }
                    | Opcode::WaitForPixels(_)
                    | Opcode::TestSamples
                    | Opcode::WriteDepth(_)
                    | Opcode::StoreTile { .. }
            )
            || matches!(self.result, Some(result) if result.file == NAMED)
    }

    /// Whether every operand and the result are halves, or numbers without a size.
    pub(super) fn is_of_halves(&self) -> bool {
        self.is_half_result
            && self.operands.iter().all(|operand| {
                operand.part != Part::Whole || matches!(operand.from, From::Float(_))
            })
    }
}

impl Instruction for AppleInstruction {
    fn registers(&self, visit: &mut dyn FnMut(Register, Role)) {
        for operand in &self.operands {
            if let From::Register(register) = operand.from {
                visit(register, Role::Use);
            }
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
        if let Some(result) = &mut self.result {
            visit(result, Role::Define);
        }
    }

    fn is_repeatable(&self) -> bool {
        self.opcode == Opcode::MoveImmediate
    }
}
