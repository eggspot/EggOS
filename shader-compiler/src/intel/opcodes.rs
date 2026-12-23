//! The instructions of Intel's GPUs that shaders are written in, and the ones put together from
//! several once registers have their places.

use super::Generation;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Opcode {
    Mov,
    /// Takes the first operand where the predicate, or the comparison, holds.
    Sel,
    Not,
    And,
    Or,
    Xor,
    Shr,
    Shl,
    Asr,
    Cmp,
    Bfrev,
    /// Takes `count, first bit, value`.
    Bfe,
    Sync,
    Add,
    Mul,
    Frc,
    Rndu,
    Rndd,
    Rnde,
    Rndz,
    Mach,
    Lzd,
    Fbl,
    Cbit,
    Math,
    /// Adds the first operand to the product of the others.
    Mad,
    Send,
    /// Waits for the threads that draw the same pixels before.
    SendInOrder,
    If,
    Else,
    Endif,
    While,
    Break,
    Continue,
    Halt,
    Nop,
    /// Waits for the other threads of the workgroup, before generation 12.
    Wait,
    /// Puts each operand at its place in the result.
    PGather,
    /// Reads the value of another lane, by the second operand.
    PShuffle,
    /// Reads the value of one lane, by the second operand.
    PPickLane,
    /// The upper half of a product.
    PMulHigh,
    /// Reads the values of the lanes of each quad.
    PQuad,
}

impl Opcode {
    /// Its number, or none for one written as several.
    pub(super) const fn number(self, generation: Generation) -> Option<u32> {
        let is_xe = generation.is_xe();
        Some(match self {
            Self::Mov if is_xe => 97,
            Self::Mov => 1,
            Self::Sel if is_xe => 98,
            Self::Sel => 2,
            Self::Not if is_xe => 100,
            Self::Not => 4,
            Self::And if is_xe => 101,
            Self::And => 5,
            Self::Or if is_xe => 102,
            Self::Or => 6,
            Self::Xor if is_xe => 103,
            Self::Xor => 7,
            Self::Shr if is_xe => 104,
            Self::Shr => 8,
            Self::Shl if is_xe => 105,
            Self::Shl => 9,
            Self::Asr if is_xe => 108,
            Self::Asr => 12,
            Self::Cmp if is_xe => 112,
            Self::Cmp => 16,
            Self::Bfrev if is_xe => 119,
            Self::Bfrev => 23,
            Self::Bfe if is_xe => 120,
            Self::Bfe => 24,
            Self::Sync => {
                if !is_xe {
                    return None;
                }
                1
            }
            Self::Add => 64,
            Self::Mul => 65,
            Self::Frc => 67,
            Self::Rndu => 68,
            Self::Rndd => 69,
            Self::Rnde => 70,
            Self::Rndz => 71,
            Self::Mach => 73,
            Self::Lzd => 74,
            Self::Fbl => 76,
            Self::Cbit => 77,
            Self::Math => 56,
            Self::Mad => 91,
            Self::Send if is_xe => 49,
            Self::Send => 51,
            Self::SendInOrder if is_xe => 50,
            Self::SendInOrder => 52,
            Self::If => 34,
            Self::Else => 36,
            Self::Endif => 37,
            Self::While => 39,
            Self::Break => 40,
            Self::Continue => 41,
            Self::Halt => 42,
            Self::Nop if is_xe => 96,
            Self::Nop => 126,
            Self::Wait => {
                if is_xe {
                    return None;
                }
                48
            }
            Self::PGather | Self::PShuffle | Self::PPickLane | Self::PMulHigh | Self::PQuad => {
                return None;
            }
        })
    }

    pub(super) const fn is_send(self) -> bool {
        matches!(self, Self::Send | Self::SendInOrder)
    }

    /// Whether it changes which lanes run, or where the thread goes on.
    pub(super) const fn is_jump(self) -> bool {
        matches!(
            self,
            Self::If
                | Self::Else
                | Self::Endif
                | Self::While
                | Self::Break
                | Self::Continue
                | Self::Halt
        )
    }

    /// Whether lanes that left may come back at it.
    pub(super) const fn is_meeting(self) -> bool {
        matches!(self, Self::Else | Self::Endif | Self::While)
    }

    pub(super) const fn has_three_operands(self) -> bool {
        matches!(self, Self::Mad | Self::Bfe)
    }

    /// Whether exchanging its operands leaves the result as it is.
    pub(super) const fn is_commutative(self) -> bool {
        matches!(
            self,
            Self::And | Self::Or | Self::Xor | Self::Add | Self::Mul
        )
    }

    /// Whether it changes nothing but its result.
    pub(super) const fn is_plain(self) -> bool {
        !self.is_send() && !self.is_jump() && !matches!(self, Self::Sync | Self::Nop | Self::Mach)
    }
}

/// What [`Opcode::Math`] computes.
pub(super) mod function {
    pub(in super::super) const RECIPROCAL: u8 = 1;
    pub(in super::super) const LOG2: u8 = 2;
    pub(in super::super) const EXP2: u8 = 3;
    pub(in super::super) const SQUARE_ROOT: u8 = 4;
    pub(in super::super) const INVERSE_SQUARE_ROOT: u8 = 5;
    pub(in super::super) const SINE: u8 = 6;
    pub(in super::super) const COSINE: u8 = 7;
    /// Of [`super::Opcode::Sync`]: only waits for what its own wait names.
    pub(in super::super) const NOTHING: u8 = 0;
    /// Of [`super::Opcode::Sync`]: waits for everything written.
    pub(in super::super) const ALL_WRITTEN: u8 = 3;
    /// Of [`super::Opcode::Sync`]: waits for the workgroup's other threads.
    pub(in super::super) const BARRIER: u8 = 14;
}

/// What compares two numbers, or a result with zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Condition {
    Equal,
    NotEqual,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
}

impl Condition {
    pub(super) const fn code(self) -> u32 {
        match self {
            Self::Equal => 1,
            Self::NotEqual => 2,
            Self::Greater => 3,
            Self::GreaterEqual => 4,
            Self::Less => 5,
            Self::LessEqual => 6,
        }
    }

    /// The same with the operands exchanged.
    pub(super) const fn exchanged(self) -> Self {
        match self {
            Self::Greater => Self::Less,
            Self::GreaterEqual => Self::LessEqual,
            Self::Less => Self::Greater,
            Self::LessEqual => Self::GreaterEqual,
            same => same,
        }
    }
}

/// The part of the GPU a message goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unit {
    Sampler,
    Gateway,
    RenderCache,
    Urb,
    ThreadSpawner,
    /// Memory by address, up to generation 12.
    Data0,
    Data1,
    /// Memory from generation 12.5 on: images, shared memory, and all the rest.
    Images,
    Shared,
    Memory,
}

impl Unit {
    pub(super) const fn number(self) -> u32 {
        match self {
            Self::Sampler => 2,
            Self::Gateway => 3,
            Self::RenderCache => 5,
            Self::Urb => 6,
            Self::ThreadSpawner => 7,
            Self::Data0 => 10,
            Self::Data1 => 12,
            Self::Images => 13,
            Self::Shared => 14,
            Self::Memory => 15,
        }
    }
}
