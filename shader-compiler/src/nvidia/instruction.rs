//! The instructions of NVIDIA's GPUs, as the selector writes them and the encoder reads them.

use super::flow::Mark;
use crate::ir::Width;
use crate::machine::{Instruction, Register, Role};
use alloc::vec::Vec;

/// The registers all lanes that run together share.
pub(super) const SCALAR: u8 = 0;
/// Each lane's own registers.
pub(super) const VECTOR: u8 = 1;
/// A truth of each lane's own.
pub(super) const TRUTH: u8 = 2;
/// A truth all lanes share.
pub(super) const SHARED_TRUTH: u8 = 3;

/// Where an operand comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum From {
    Zero,
    Register(Register),
    Bits(u32),
    /// The word at this byte of constant buffer 0.
    Constant(u16),
}

/// What an instruction reads: for whole numbers a negated operand is one that is subtracted, and
/// where a carry comes in one whose bits are all turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Operand {
    pub from: From,
    pub is_negated: bool,
    pub is_absolute: bool,
}

impl Operand {
    pub(super) const ZERO: Self = Self::plain(From::Zero);

    const fn plain(from: From) -> Self {
        Self {
            from,
            is_negated: false,
            is_absolute: false,
        }
    }

    pub(super) const fn word(bits: u32) -> Self {
        match bits {
            0 => Self::ZERO,
            _ => Self::plain(From::Bits(bits)),
        }
    }

    pub(super) const fn of(register: Register) -> Self {
        Self::plain(From::Register(register))
    }

    pub(super) const fn constant(byte: u16) -> Self {
        Self::plain(From::Constant(byte))
    }

    pub(super) const fn register(self) -> Option<Register> {
        match self.from {
            From::Register(register) => Some(register),
            _ => None,
        }
    }

    /// The number, where it is one.
    pub(super) const fn known(self) -> Option<u32> {
        match self.from {
            From::Zero => Some(0),
            From::Bits(bits) => Some(bits),
            _ => None,
        }
    }

    pub(super) const fn is_plain(self) -> bool {
        !self.is_negated && !self.is_absolute
    }

    /// A float of `width`, or the high word of one, with the other sign.
    pub(super) const fn negated_float(self, width: Width) -> Self {
        match self.from {
            From::Bits(bits) => Self::word(bits ^ sign_of(width)),
            _ => Self {
                is_negated: !self.is_negated,
                ..self
            },
        }
    }

    pub(super) const fn absolute_float(self, width: Width) -> Self {
        match self.from {
            From::Bits(bits) => Self::word(bits & !sign_of(width)),
            _ => Self {
                is_negated: false,
                is_absolute: true,
                ..self
            },
        }
    }

    /// A whole number to subtract.
    pub(super) const fn subtracted(self) -> Self {
        match self.from {
            From::Bits(bits) => Self::word(bits.wrapping_neg()),
            _ => Self {
                is_negated: !self.is_negated,
                ..self
            },
        }
    }

    /// The high half of a number to subtract, for an instruction that takes a carry.
    pub(super) const fn turned(self) -> Self {
        match self.from {
            From::Bits(bits) => Self::word(!bits),
            _ => Self {
                is_negated: !self.is_negated,
                ..self
            },
        }
    }
}

/// The sign bits of a word with floats of `width`.
pub(super) const fn sign_of(width: Width) -> u32 {
    match width {
        Width::W16 => 0x8000_8000,
        _ => 0x8000_0000,
    }
}

/// A truth an instruction reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Truth {
    /// None for one that always holds.
    pub register: Option<Register>,
    pub is_inverted: bool,
}

impl Truth {
    pub(super) const ALWAYS: Self = Self {
        register: None,
        is_inverted: false,
    };
    pub(super) const NEVER: Self = Self {
        register: None,
        is_inverted: true,
    };

    pub(super) const fn of(register: Register) -> Self {
        Self {
            register: Some(register),
            is_inverted: false,
        }
    }

    pub(super) const fn not(self) -> Self {
        Self {
            is_inverted: !self.is_inverted,
            ..self
        }
    }
}

/// What a comparison asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Condition {
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    /// Different, or not a number.
    NotEqualOrUnordered,
    /// Whether either is not a number.
    Unordered,
}

impl Condition {
    pub(super) const fn code(self) -> u64 {
        match self {
            Self::Less => 1,
            Self::Equal => 2,
            Self::LessEqual => 3,
            Self::Greater => 4,
            Self::NotEqual => 5,
            Self::GreaterEqual => 6,
            Self::NotEqualOrUnordered => 13,
            Self::Unordered => 8,
        }
    }

    /// The same question with the operands exchanged.
    pub(super) const fn exchanged(self) -> Self {
        match self {
            Self::Less => Self::Greater,
            Self::Greater => Self::Less,
            Self::LessEqual => Self::GreaterEqual,
            Self::GreaterEqual => Self::LessEqual,
            other => other,
        }
    }
}

/// How a comparison's answer meets the truth it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Meeting {
    And,
    Or,
}

/// The functions of the unit for hard ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Function {
    Cosine,
    Sine,
    Exponential,
    Logarithm,
    Reciprocal,
    InverseSquareRoot,
    SquareRoot,
}

impl Function {
    pub(super) const fn code(self) -> u64 {
        match self {
            Self::Cosine => 0,
            Self::Sine => 1,
            Self::Exponential => 2,
            Self::Logarithm => 3,
            Self::Reciprocal => 4,
            Self::InverseSquareRoot => 5,
            Self::SquareRoot => 8,
        }
    }
}

/// How a float is rounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Rounding {
    #[default]
    Nearest,
    Down,
    Up,
    ToZero,
}

impl Rounding {
    pub(super) const fn code(self) -> u64 {
        match self {
            Self::Nearest => 0,
            Self::Down => 1,
            Self::Up => 2,
            Self::ToZero => 3,
        }
    }
}

/// Which bits of two words a shift gives: it moves the low word and the high word as one number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Shift {
    pub is_wide: bool,
    pub is_signed: bool,
    pub is_right: bool,
    pub gives_high: bool,
}

/// Which lane each lane reads from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Partner {
    /// The one with the number given.
    Named,
    /// The one whose number differs in the bits given.
    Across,
}

/// What lanes vote about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Vote {
    All,
    Any,
}

/// What the unit that combines whole numbers of all lanes does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reduction {
    And,
    Or,
    Xor,
    Sum,
    Least,
    Most,
}

/// A memory of a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Memory {
    Global,
    Shared,
    Scratch,
}

/// How much is read or written at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Size {
    Byte,
    Half,
    One,
    Two,
    Four,
}

impl Size {
    pub(super) const fn words(self) -> u8 {
        match self {
            Self::Byte | Self::Half | Self::One => 1,
            Self::Two => 2,
            Self::Four => 4,
        }
    }

    pub(super) const fn code(self) -> u64 {
        match self {
            Self::Byte => 0,
            Self::Half => 2,
            Self::One => 4,
            Self::Two => 5,
            Self::Four => 6,
        }
    }
}

/// Who sees an access, and in which order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Reach {
    /// Nobody writes it.
    Constant,
    /// The lanes near by, until a fence.
    Near,
    /// Every shader on the GPU.
    Far,
    /// Everyone.
    Everywhere,
}

/// The numbers an atomic operation works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Atom {
    Unsigned,
    Signed,
    WideUnsigned,
    WideSigned,
    Float,
    WideFloat,
}

impl Atom {
    pub(super) const fn code(self) -> u64 {
        match self {
            Self::Unsigned => 0,
            Self::Signed => 1,
            Self::WideUnsigned => 2,
            Self::Float => 3,
            Self::WideSigned => 5,
            Self::WideFloat => 6,
        }
    }

    pub(super) const fn words(self) -> u8 {
        match self {
            Self::Unsigned | Self::Signed | Self::Float => 1,
            _ => 2,
        }
    }
}

/// What an atomic operation does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Atomic {
    Add,
    Least,
    Most,
    And,
    Or,
    Xor,
    Exchange,
}

impl Atomic {
    pub(super) const fn code(self) -> u64 {
        match self {
            Self::Add => 0,
            Self::Least => 1,
            Self::Most => 2,
            Self::And => 5,
            Self::Or => 6,
            Self::Xor => 7,
            Self::Exchange => 8,
        }
    }
}

/// How a texture or an image is addressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    One,
    Two,
    Three,
    Cube,
    OneLayered,
    TwoLayered,
    CubeLayered,
    /// Texels in memory one after another; images only.
    Buffer,
}

/// How a texture's level is found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LevelMode {
    Implicit,
    First,
    Bias,
    Explicit,
    /// Implicit, and no finer than the least one given.
    ImplicitFrom,
    BiasFrom,
}

impl LevelMode {
    pub(super) const fn code(self) -> u64 {
        match self {
            Self::Implicit => 0,
            Self::First => 1,
            Self::Bias => 2,
            Self::Explicit => 3,
            Self::ImplicitFrom => 4,
            Self::BiasFrom => 5,
        }
    }
}

/// What the texture unit does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    Filter,
    Fetch,
    /// Four texels' component of this number.
    Gather(u8),
    /// By how the place changes across and down.
    Changing,
    LevelQuery,
    SizeQuery,
    SampleCountQuery,
    SamplePlaceQuery,
}

/// Everything about a question to the texture unit but its operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Texture {
    pub look: Look,
    pub layout: Layout,
    pub level: LevelMode,
    /// The components wanted, a bit each.
    pub mask: u8,
    pub has_offset: bool,
    pub is_compared: bool,
    pub is_multisampled: bool,
}

/// Where in a pixel an input is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spot {
    Centre = 0,
    Centroid = 1,
    /// Where the operand says.
    Offset = 2,
}

/// The numbers of what the hardware knows of a pixel.
pub(super) mod pixel {
    pub(in super::super) const COVERAGE: u8 = 1;
    pub(in super::super) const SAMPLE: u8 = 3;
}

/// What an instruction does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opcode {
    FAdd,
    FMul,
    /// A product that is zero where a factor is.
    FMulZero,
    FMultiplyAdd,
    /// The smaller where its condition holds, the greater otherwise.
    FExtreme,
    FCompare(Condition, Meeting),
    /// By each lane of a quad the difference of its two operands, one way or the other.
    FQuadDifference(bool),
    Math(Function),
    DAdd,
    DMul,
    DMultiplyAdd,
    DCompare(Condition, Meeting),
    HAdd,
    HMul,
    HMultiplyAdd,
    HExtreme,
    HCompare(Condition, Meeting),
    /// The sum of three, whose first condition is a carry where it takes one.
    Add3 {
        has_carry: bool,
    },
    MultiplyAdd,
    /// A product of 64 bits and a sum with such a number.
    MultiplyAddWide {
        is_signed: bool,
    },
    Extreme {
        is_signed: bool,
    },
    /// Its second condition is what the lower halves gave where these are higher ones.
    Compare {
        condition: Condition,
        meeting: Meeting,
        is_signed: bool,
        has_lower: bool,
    },
    /// Any function of three bits, by the table of its answers.
    Logic(u8),
    CountBits,
    ReverseBits,
    /// The highest bit that is set, or that differs from the sign; or how many are above it.
    FindHighest {
        is_signed: bool,
        gives_distance: bool,
    },
    Shift(Shift),
    /// As many bits set as the second operand says, from the first on.
    FieldMask,
    SignExtend,
    Select,
    Move,
    /// Two functions of three truths.
    Truths(u8, u8),
    FloatToFloat {
        from: Width,
        to: Width,
    },
    FloatToWhole {
        from: Width,
        to: Width,
        is_signed: bool,
    },
    WholeToFloat {
        from: Width,
        to: Width,
        is_signed: bool,
    },
    Round(Width),
    ReadSystem(u8),
    ReadClock,
    /// Gives all lanes a word they all have.
    ToShared,
    Shuffle(Partner),
    Vote(Vote),
    MatchAll {
        is_wide: bool,
    },
    ReduceShared {
        reduction: Reduction,
        is_signed: bool,
    },
    Load(Memory, Size, Reach),
    Store(Memory, Size, Reach),
    /// Global memory nobody writes, once for all lanes.
    LoadShared(Size),
    /// Constant buffer 0 at a place a register says.
    LoadConstant(Size),
    AtomicChange(Memory, Atomic, Atom),
    AtomicExchangeIf(Memory, Atom),
    Fence(Reach),
    /// Writes back, or drops, what the nearest cache holds.
    WriteBack,
    DropCached,
    MeetWorkgroup,
    Sample(Texture),
    ReadTexel(Layout, u8, Reach),
    WriteTexel(Layout, u8, Reach),
    TexelChange(Layout, Atomic, Atom),
    TexelExchangeIf(Layout, Atom),
    ReadAttribute,
    WriteAttribute,
    Interpolate(Spot, bool),
    /// An input at the first two vertices, or at the third.
    ReadVertices(bool),
    ReadPixel(u8),
    /// The lane goes on only to help its quad.
    GiveUp,
    End,
    Nothing,
    Jump,
    /// Notes the lanes that meet again at the jump's goal.
    Open(u8),
    Meet(u8),
    /// The lane no longer comes to the meeting point.
    Leave(u8),
}

impl Opcode {
    pub(super) const fn is_jump(self) -> bool {
        matches!(
            self,
            Self::Jump | Self::End | Self::Open(_) | Self::Meet(_) | Self::Leave(_)
        )
    }
}

/// How floats are treated on the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Modes {
    pub is_clamped: bool,
    /// Whether numbers too small for a normal float become zero.
    pub flushes: bool,
    pub rounding: Rounding,
}

/// What an instruction tells the hardware about those around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Waits {
    /// Cycles until the next one starts.
    pub delay: u8,
    /// The counter it holds until its results are written.
    pub on_written: Option<u8>,
    /// The counter it holds until its operands are read.
    pub on_read: Option<u8>,
    /// The counters it waits for, a bit each.
    pub needs: u8,
}

impl Waits {
    pub(super) const NONE: Self = Self {
        delay: 1,
        on_written: None,
        on_read: None,
        needs: 0,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NvidiaInstruction {
    pub opcode: Opcode,
    pub guard: Truth,
    pub results: [Option<Register>; 2],
    /// The truths it gives.
    pub truths: [Option<Register>; 2],
    pub operands: Vec<Operand>,
    /// The truths it takes.
    pub conditions: Vec<Truth>,
    pub modes: Modes,
    /// Added to an address, or an attribute's address.
    pub offset: i32,
    pub goal: Option<Mark>,
    pub waits: Waits,
}

impl NvidiaInstruction {
    pub(super) fn new(opcode: Opcode, result: Option<Register>, operands: &[Operand]) -> Self {
        Self {
            opcode,
            guard: Truth::ALWAYS,
            results: [result, None],
            truths: [None; 2],
            operands: operands.to_vec(),
            conditions: Vec::new(),
            modes: Modes::default(),
            offset: 0,
            goal: None,
            waits: Waits::NONE,
        }
    }

    /// One that gives a truth.
    pub(super) fn asking(opcode: Opcode, truth: Register, operands: &[Operand]) -> Self {
        Self {
            truths: [Some(truth), None],
            ..Self::new(opcode, None, operands)
        }
    }

    pub(super) fn jump(opcode: Opcode, goal: Mark, guard: Truth) -> Self {
        Self {
            goal: Some(goal),
            guard,
            ..Self::new(opcode, None, &[])
        }
    }

    /// Does nothing for `delay` cycles.
    pub(super) fn pause(delay: u8) -> Self {
        Self {
            waits: Waits {
                delay,
                ..Waits::NONE
            },
            ..Self::new(Opcode::Nothing, None, &[])
        }
    }

    pub(super) fn with(mut self, conditions: &[Truth]) -> Self {
        self.conditions = conditions.to_vec();
        self
    }

    /// Whether the unit that works once for all lanes runs it.
    pub(super) fn is_shared(&self) -> bool {
        let has = |register: Option<Register>, file: u8| {
            register.is_some_and(|register| register.file == file)
        };
        has(self.results[0], SCALAR) || has(self.truths[0], SHARED_TRUTH)
    }

    /// Whether it does more than give its results.
    pub(super) fn is_effect(&self) -> bool {
        matches!(
            self.opcode,
            Opcode::Store(..)
                | Opcode::AtomicChange(..)
                | Opcode::AtomicExchangeIf(..)
                | Opcode::Fence(_)
                | Opcode::WriteBack
                | Opcode::DropCached
                | Opcode::MeetWorkgroup
                | Opcode::WriteTexel(..)
                | Opcode::TexelChange(..)
                | Opcode::TexelExchangeIf(..)
                | Opcode::WriteAttribute
                | Opcode::GiveUp
        ) || self.opcode.is_jump()
    }
}

/// Calls `visit` with each register of an instruction, taken with `iter` and its kin.
macro_rules! visit_registers {
    ($own:ident, $visit:ident, $iter:ident, $($reference:tt)+) => {
        let written = match $own.guard {
            Truth::ALWAYS => Role::Define,
            _ => Role::Update,
        };
        if let Some(register) = $($reference)+ $own.guard.register {
            $visit(register, Role::Use);
        }
        for operand in $own.operands.$iter() {
            if let From::Register(register) = $($reference)+ operand.from {
                $visit(register, Role::Use);
            }
        }
        for truth in $own.conditions.$iter() {
            if let Some(register) = $($reference)+ truth.register {
                $visit(register, Role::Use);
            }
        }
        for register in $own.results.$iter().chain($own.truths.$iter()).flatten() {
            $visit(register, written);
        }
    };
}

impl Instruction for NvidiaInstruction {
    fn registers(&self, visit: &mut dyn FnMut(Register, Role)) {
        let mut visit = |register: &Register, role| visit(*register, role);
        visit_registers!(self, visit, iter, &);
    }

    fn registers_mut(&mut self, visit: &mut dyn FnMut(&mut Register, Role)) {
        visit_registers!(self, visit, iter_mut, &mut);
    }

    fn is_repeatable(&self) -> bool {
        self.opcode == Opcode::Move
            && self.guard == Truth::ALWAYS
            && self
                .operands
                .iter()
                .all(|operand| operand.register().is_none())
    }
}
