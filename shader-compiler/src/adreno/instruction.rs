//! The instructions of Adreno's GPUs, as far as shaders need them.

use crate::machine::{Instruction, Register, Role};
use alloc::vec::Vec;

/// Each lane's own words: 48 vectors of four.
pub(super) const VECTOR: u8 = 0;
/// Words all lanes share.
pub(super) const SHARED: u8 = 1;
/// The truths a branch reads.
pub(super) const PREDICATE: u8 = 2;
/// The numbers registers and constants are found by.
pub(super) const ADDRESS: u8 = 3;

/// How many of the first words have a half an instruction can name.
pub(super) const HALVED_WORDS: u16 = 96;

/// The truth a branch reads.
pub(super) const CONDITION: Register = Register::fixed(PREDICATE, 0, 1);
/// The number added to a place among the constants.
pub(super) const INDEX: Register = Register::fixed(ADDRESS, 0, 1);
/// The register nothing is kept in.
pub(super) const NOWHERE: Register = Register::fixed(VECTOR, 252, 1);

/// Where an operand comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum From {
    Register(Register),
    Bits(u32),
    /// A word of the constants.
    Word(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Operand {
    pub from: From,
    pub is_negated: bool,
    pub is_absolute: bool,
    /// Whether only the lower half of the word is read.
    pub is_half: bool,
}

impl Operand {
    pub(super) const ZERO: Self = Self::word(0);

    const fn new(from: From) -> Self {
        Self {
            from,
            is_negated: false,
            is_absolute: false,
            is_half: false,
        }
    }

    pub(super) const fn of(register: Register) -> Self {
        Self::new(From::Register(register))
    }

    pub(super) const fn word(bits: u32) -> Self {
        Self::new(From::Bits(bits))
    }

    pub(super) const fn constant(place: u16) -> Self {
        Self::new(From::Word(place))
    }

    pub(super) const fn half(self) -> Self {
        Self {
            is_half: true,
            ..self
        }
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
        !self.is_negated && !self.is_absolute && !self.is_half
    }
}

/// What the bits of a value mean, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Type {
    F16 = 0,
    F32 = 1,
    U16 = 2,
    U32 = 3,
    S16 = 4,
    S32 = 5,
    /// Eight bits, or sixty-four for an atomic operation.
    U8 = 6,
}

impl Type {
    pub(super) const fn is_half(self) -> bool {
        matches!(self, Self::F16 | Self::U16 | Self::S16 | Self::U8)
    }
}

/// How a number that lies between two others is rounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rounding {
    ToZero = 0,
    Nearest = 1,
}

/// Arithmetic on up to two operands, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Two {
    FAdd = 0,
    FMin = 1,
    FMax = 2,
    FMul = 3,
    FSign = 6,
    FFloor = 9,
    FCeil = 10,
    FRoundEven = 11,
    FTruncate = 13,
    Add = 16,
    Subtract = 18,
    UMin = 22,
    SMin = 23,
    UMax = 24,
    SMax = 25,
    Sign = 26,
    And = 28,
    Or = 29,
    Not = 30,
    Xor = 31,
    /// The product of the lower halves.
    MultiplyHalves = 50,
    ReverseBits = 51,
    /// How many zeros are above the highest one, all ones where there is no one.
    LeadingZeros = 53,
    ShiftLeft = 54,
    ShiftRight = 55,
    ShiftRightSigned = 56,
    /// How many ones a half has.
    CountBits = 61,
}

impl Two {
    pub(super) const fn is_float(self) -> bool {
        (self as u8) < 16
    }
}

/// What a comparison takes its operands for, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Compared {
    Float = 5,
    Unsigned = 20,
    Signed = 21,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Condition {
    Less = 0,
    LessEqual = 1,
    Greater = 2,
    GreaterEqual = 3,
    Equal = 4,
    NotEqual = 5,
}

/// Arithmetic on three operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Three {
    MultiplyAdd,
    HalfMultiplyAdd,
    /// The upper half of the first times the lower of the second, moved up, and the third.
    AddUpperProduct,
    /// The first where the second isn't zero, the third elsewhere.
    Select,
    /// The second moved down by the first, and its bits that the third has.
    ShiftRightAnd,
}

impl Three {
    /// The hardware's number, and whether it is one of those that take small numbers.
    pub(super) const fn number(self) -> (u8, bool) {
        match self {
            Self::AddUpperProduct => (3, false),
            Self::HalfMultiplyAdd => (6, false),
            Self::MultiplyAdd => (7, false),
            Self::Select => (9, false),
            Self::ShiftRightAnd => (8, true),
        }
    }
}

/// A function of one float, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Function {
    Reciprocal = 0,
    InverseSquareRoot = 1,
    Logarithm = 2,
    Exponential = 3,
    Sine = 4,
    Cosine = 5,
    SquareRoot = 6,
}

/// Which lanes decide whether all go to another place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Voters {
    Each = 0,
    Any = 4,
    All = 5,
}

/// The pixel of a quad each other one gets a word from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Partner {
    Named = 0,
    Across = 1,
    Down = 2,
    Diagonal = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Memory {
    Global,
    Shared,
    Scratch,
}

/// An atomic operation, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Atomic {
    Add = 16,
    Exchange = 18,
    ExchangeIf = 21,
    Least = 22,
    Most = 23,
    And = 24,
    Or = 25,
    Xor = 26,
}

/// What the texture unit does, by the hardware's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    Fetch,
    FetchLevel,
    FetchSample,
    Filter,
    Bias,
    Level,
    Changing,
    LevelQuery,
    SizeQuery,
    BufferSizeQuery,
    /// Levels in the third word, samples in the fourth.
    InfoQuery,
    Gather(u8),
}

impl Look {
    pub(super) const fn number(self) -> u8 {
        match self {
            Self::Fetch => 0,
            Self::FetchLevel => 1,
            Self::FetchSample => 2,
            Self::Filter => 3,
            Self::Bias => 4,
            Self::Level => 5,
            Self::Changing => 6,
            Self::LevelQuery => 7,
            Self::SizeQuery => 10,
            Self::BufferSizeQuery => 11,
            Self::InfoQuery => 13,
            Self::Gather(component) => 16 + component,
        }
    }
}

/// How the texture unit is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Texture {
    pub look: Look,
    /// What its answers are, or none to ask whether all texels are in memory.
    pub gives: Option<Type>,
    /// The components that are written, each at its own place.
    pub mask: u8,
    pub is_deep: bool,
    pub is_layered: bool,
    pub is_compared: bool,
    pub has_offset: bool,
    pub has_least_level: bool,
    /// Whether lanes may ask for different images.
    pub is_divergent: bool,
}

/// How a single texel is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Texel {
    pub kind: Type,
    /// How many numbers its place has.
    pub axes: u8,
    pub components: u8,
    pub is_divergent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opcode {
    /// Lets one cycle pass, and this many more.
    Nothing(u8),
    End,
    /// Gives up the fragments whose condition holds.
    GiveUp,
    Jump,
    /// Has lanes go to the goal where the condition holds, or where it doesn't.
    JumpWhere {
        voters: Voters,
        is_inverted: bool,
    },
    /// Has all lanes but one go to the goal.
    LeaveOne,
    /// Has all lanes but the first of the whole draw go to the goal.
    StartOnce,
    EndOnce,
    Move,
    Convert {
        from: Type,
        to: Type,
        rounding: Rounding,
    },
    /// Sets [`INDEX`] from the half of a word.
    SetIndex,
    /// The constant [`INDEX`] after the one at the offset.
    ReadConstant,
    /// A bit for each lane that runs, 32 in each word.
    RunningLanes,
    /// Exchanges its two operands.
    Swap,
    Two(Two),
    Compare(Compared, Condition),
    Three(Three),
    Math(Function),
    /// The input at the offset, at the weights in two words.
    Interpolate,
    /// The input at the offset as the first vertex has it.
    Flat,
    Sample(Texture),
    /// How a number changes across the quad, or down it.
    Change {
        is_vertical: bool,
        is_fine: bool,
    },
    Shuffle(Partner),
    /// Reads as many words as the result has, or one smaller number.
    Load(Memory, Type),
    Store(Memory, Type),
    /// Writes words to the constants from the offset on.
    StoreConstant,
    Atomic(Memory, Atomic, Type),
    ReadTexel(Texel),
    WriteTexel(Texel),
    /// Changes a texel; the last operand gets what was there.
    ChangeTexel(Atomic, Texel),
    ImageSize(Texel),
    LaneNumber,
    /// Has the memory accesses of the kinds in its bits seen in order.
    Fence(u8),
    DropCached,
    MeetWorkgroup,
}

/// The bits of [`Opcode::Fence`].
pub(super) mod fence {
    pub(in super::super) const WRITES: u8 = 1;
    pub(in super::super) const READS: u8 = 1 << 1;
    pub(in super::super) const SHARED: u8 = 1 << 2;
    pub(in super::super) const GLOBAL: u8 = 1 << 3;
}

impl Opcode {
    pub(super) const fn is_jump(self) -> bool {
        matches!(
            self,
            Self::End
                | Self::Jump
                | Self::JumpWhere { .. }
                | Self::LeaveOne
                | Self::StartOnce
                | Self::EndOnce
        )
    }

    /// Whether it runs on the unit that has results ready after a fixed time.
    pub(super) const fn is_quick(self) -> bool {
        matches!(
            self,
            Self::Move
                | Self::Convert { .. }
                | Self::SetIndex
                | Self::ReadConstant
                | Self::RunningLanes
                | Self::Swap
                | Self::Two(_)
                | Self::Compare(..)
                | Self::Three(_)
                | Self::Interpolate
                | Self::Flat
        )
    }

    /// Whether what it reads or writes far away takes longest.
    pub(super) const fn is_far(self) -> bool {
        matches!(
            self,
            Self::Sample(_)
                | Self::Change { .. }
                | Self::Shuffle(_)
                | Self::Load(Memory::Global | Memory::Scratch, _)
                | Self::Atomic(Memory::Global, ..)
                | Self::ReadTexel(_)
                | Self::ChangeTexel(..)
        )
    }

    /// Whether its word has no place to wait for the slower arithmetic.
    pub(super) const fn is_message(self) -> bool {
        matches!(
            self,
            Self::Sample(_)
                | Self::Change { .. }
                | Self::Shuffle(_)
                | Self::Load(..)
                | Self::Store(..)
                | Self::StoreConstant
                | Self::Atomic(..)
                | Self::ReadTexel(_)
                | Self::WriteTexel(_)
                | Self::ChangeTexel(..)
                | Self::ImageSize(_)
                | Self::LaneNumber
        )
    }
}

/// What an instruction waits for and what it leaves time for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Waits {
    /// For the slower arithmetic, shared memory and constants that are written.
    pub for_slow: bool,
    /// For textures and global memory.
    pub for_far: bool,
    /// Whether lanes that went another way may join here.
    pub is_met: bool,
    /// The cycles that pass after it.
    pub rest: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AdrenoInstruction {
    pub opcode: Opcode,
    pub result: Option<Register>,
    /// Whether only the lower half of the result is written.
    pub is_half_result: bool,
    /// Whether the result is kept between 0 and 1.
    pub is_clamped: bool,
    /// Whether no input is read after it.
    pub is_last_input: bool,
    pub operands: Vec<Operand>,
    pub offset: i32,
    /// The block a jump goes to.
    pub goal: Option<u32>,
    pub waits: Waits,
}

impl AdrenoInstruction {
    pub(super) fn new(opcode: Opcode, result: Option<Register>, operands: &[Operand]) -> Self {
        Self {
            opcode,
            result,
            is_half_result: false,
            is_clamped: false,
            is_last_input: false,
            operands: operands.to_vec(),
            offset: 0,
            goal: None,
            waits: Waits::default(),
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

    pub(super) fn at(self, offset: i32) -> Self {
        Self { offset, ..self }
    }

    /// Whether it does more than give a result.
    pub(super) const fn is_effect(&self) -> bool {
        self.opcode.is_jump()
            || matches!(
                self.opcode,
                Opcode::Nothing(_)
                    | Opcode::GiveUp
                    | Opcode::Store(..)
                    | Opcode::StoreConstant
                    | Opcode::Atomic(..)
                    | Opcode::WriteTexel(_)
                    | Opcode::ChangeTexel(..)
                    | Opcode::Fence(_)
                    | Opcode::DropCached
                    | Opcode::MeetWorkgroup
            )
    }

    const fn role_of(&self, place: usize) -> Role {
        match self.opcode {
            Opcode::Swap => Role::Update,
            Opcode::ChangeTexel(..) if place == 2 => Role::Update,
            _ => Role::Use,
        }
    }

    const fn result_role(&self) -> Role {
        match self.opcode {
            Opcode::Change { is_fine: true, .. } => Role::EarlyDefine,
            _ => Role::Define,
        }
    }
}

impl Instruction for AdrenoInstruction {
    fn registers(&self, visit: &mut dyn FnMut(Register, Role)) {
        for (place, operand) in self.operands.iter().enumerate() {
            if let From::Register(register) = operand.from {
                visit(register, self.role_of(place));
            }
        }
        match self.opcode {
            Opcode::GiveUp | Opcode::JumpWhere { .. } => visit(CONDITION, Role::Use),
            Opcode::ReadConstant => visit(INDEX, Role::Use),
            _ => {}
        }
        if let Some(result) = self.result {
            visit(result, self.result_role());
        }
    }

    fn registers_mut(&mut self, visit: &mut dyn FnMut(&mut Register, Role)) {
        let roles: Vec<Role> = (0..self.operands.len())
            .map(|place| self.role_of(place))
            .collect();
        let result_role = self.result_role();
        for (operand, role) in self.operands.iter_mut().zip(roles) {
            if let From::Register(register) = &mut operand.from {
                visit(register, role);
            }
        }
        if let Some(result) = &mut self.result {
            visit(result, result_role);
        }
    }

    fn is_repeatable(&self) -> bool {
        let reads_nothing = self
            .operands
            .iter()
            .all(|operand| operand.register().is_none());
        self.opcode == Opcode::Move && reads_nothing
    }
}
