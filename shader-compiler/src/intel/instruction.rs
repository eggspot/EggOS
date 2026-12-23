//! One instruction of an Intel GPU, with what it does to registers.

use super::Shape;
use super::opcodes::{Condition, Opcode, Unit, function};
use crate::machine::{Instruction, Register, Role};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// Registers all lanes share, counted in words of 32 bits.
pub(super) const SCALAR: u8 = 0;
/// Each lane's own, counted in whole registers: a word for each lane, one after another.
pub(super) const VECTOR: u8 = 1;
/// A bit for each lane, 16 to a unit.
pub(super) const FLAG: u8 = 2;
/// Address registers, by their 16-bit parts; written and read only within one step.
pub(super) const ADDRESS: u8 = 3;

/// The thread's own registers that aren't for values.
pub(super) mod named {
    pub(in super::super) const NULL: u8 = 0;
    pub(in super::super) const ACCUMULATOR: u8 = 0x20;
    pub(in super::super) const STATE: u8 = 0x70;
    pub(in super::super) const CONTROL: u8 = 0x80;
    pub(in super::super) const NOTIFICATION: u8 = 0x90;
    pub(in super::super) const TIMESTAMP: u8 = 0xC0;
}

/// How the bits of an operand are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Type {
    U8,
    U16,
    U32,
    U64,
    S8,
    S16,
    S32,
    S64,
    F16,
    F32,
    F64,
    /// Eight unsigned numbers of 4 bits.
    U4s,
    /// Eight signed numbers of 4 bits.
    S4s,
}

impl Type {
    pub(super) const fn bytes(self) -> u16 {
        match self {
            Self::U8 | Self::S8 => 1,
            Self::U16 | Self::S16 | Self::F16 | Self::U4s | Self::S4s => 2,
            Self::U32 | Self::S32 | Self::F32 => 4,
            Self::U64 | Self::S64 | Self::F64 => 8,
        }
    }

    pub(super) const fn is_float(self) -> bool {
        matches!(self, Self::F16 | Self::F32 | Self::F64)
    }

    pub(super) const fn is_signed(self) -> bool {
        matches!(
            self,
            Self::S8 | Self::S16 | Self::S32 | Self::S64 | Self::S4s
        )
    }
}

/// How far apart, in elements, the values of the lanes are: after `width` of them the next
/// start `vertical` after the first of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stride {
    pub vertical: u8,
    pub width: u8,
    pub across: u8,
}

impl Stride {
    /// The same element for every lane.
    pub(super) const ONE: Self = Self::of(0, 1, 0);

    pub(super) const fn of(vertical: u8, width: u8, across: u8) -> Self {
        Self {
            vertical,
            width,
            across,
        }
    }

    /// Every `count`th element.
    pub(super) const fn every(count: u8) -> Self {
        Self::of(8 * count, 8, count)
    }

    /// The same for an instruction of `lanes`, which must be at least the width.
    pub(super) const fn within(self, lanes: u8) -> Self {
        if lanes == 1 {
            return Self::ONE;
        }
        match self.width > lanes {
            true => Self::of(lanes * self.across, lanes, self.across),
            false => self,
        }
    }
}

/// Values in a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Region {
    pub register: Register,
    /// Where in the register the first one is.
    pub byte: u16,
    pub kind: Type,
    pub stride: Stride,
    /// Of whole numbers of a logic operation: every bit is turned round.
    pub is_negated: bool,
    pub is_absolute: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operand {
    None,
    Region(Region),
    /// One of [`named`].
    Named {
        number: u8,
        byte: u8,
        kind: Type,
        stride: Stride,
    },
    /// The value at the address a word of the address register holds, or each lane's own word
    /// from it on.
    Indirect {
        word: u8,
        kind: Type,
        is_by_lane: bool,
    },
    Bits(u32, Type),
}

impl Operand {
    pub(super) const NULL: Self = Self::null(Type::U32);
    pub(super) const ZERO: Self = Self::Bits(0, Type::U32);

    pub(super) const fn null(kind: Type) -> Self {
        Self::Named {
            number: named::NULL,
            byte: 0,
            kind,
            stride: Stride::every(1),
        }
    }

    /// Every lane's word of a register of its own, or the one word of a shared one.
    pub(super) const fn of(register: Register, kind: Type) -> Self {
        let every = (4 / kind.bytes()) as u8;
        Self::Region(Region {
            register,
            byte: 0,
            kind,
            stride: match register.file {
                VECTOR => Stride::every(every),
                _ => Stride::ONE,
            },
            is_negated: false,
            is_absolute: false,
        })
    }

    /// Values one after another from `byte` of the register on.
    pub(super) const fn at(register: Register, byte: u16, kind: Type, stride: Stride) -> Self {
        Self::Region(Region {
            register,
            byte,
            kind,
            stride,
            is_negated: false,
            is_absolute: false,
        })
    }

    pub(super) const fn word(value: u32) -> Self {
        Self::Bits(value, Type::U32)
    }

    pub(super) const fn half(value: u16) -> Self {
        Self::Bits(value as u32, Type::U16)
    }

    pub(super) const fn kind(self) -> Type {
        match self {
            Self::None => Type::U32,
            Self::Region(region) => region.kind,
            Self::Named { kind, .. } | Self::Indirect { kind, .. } | Self::Bits(_, kind) => kind,
        }
    }

    /// The same bits read as `kind`, of the same size.
    pub(super) const fn read_as(self, to: Type) -> Self {
        match self {
            Self::Region(region) => Self::Region(Region { kind: to, ..region }),
            Self::Named {
                number,
                byte,
                stride,
                ..
            } => Self::Named {
                number,
                byte,
                kind: to,
                stride,
            },
            Self::Indirect {
                word, is_by_lane, ..
            } => Self::Indirect {
                word,
                kind: to,
                is_by_lane,
            },
            Self::Bits(bits, _) => Self::Bits(bits, to),
            Self::None => Self::None,
        }
    }

    pub(super) const fn register(self) -> Option<Register> {
        match self {
            Self::Region(region) => Some(region.register),
            _ => None,
        }
    }

    pub(super) const fn negated(self) -> Self {
        match self {
            Self::Bits(bits, Type::F32) => Self::Bits(bits ^ 1 << 31, Type::F32),
            Self::Bits(bits, Type::F16) => Self::Bits(bits ^ 1 << 15, Type::F16),
            Self::Bits(bits, kind) => Self::Bits(bits.wrapping_neg(), kind),
            Self::Region(region) => Self::Region(Region {
                is_negated: !region.is_negated,
                ..region
            }),
            same => same,
        }
    }

    pub(super) const fn absolute(self) -> Self {
        match self {
            Self::Bits(bits, Type::F32) => Self::Bits(bits & !(1 << 31), Type::F32),
            Self::Bits(bits, Type::F16) => Self::Bits(bits & !(1 << 15), Type::F16),
            Self::Region(region) => Self::Region(Region {
                is_negated: false,
                is_absolute: true,
                ..region
            }),
            same => same,
        }
    }

    /// The same from `count` bytes further on.
    pub(super) const fn after(self, count: u16) -> Self {
        match self {
            Self::Region(region) => Self::Region(Region {
                byte: region.byte + count,
                ..region
            }),
            same => same,
        }
    }

    /// The part for the lanes from `lane` on.
    pub(super) const fn from_lane(self, lane: u8) -> Self {
        match self {
            Self::Region(region) => {
                let Stride {
                    vertical,
                    width,
                    across,
                } = region.stride;
                let elements = lane as u16 / width as u16 * vertical as u16
                    + (lane % width) as u16 * across as u16;
                self.after(elements * region.kind.bytes())
            }
            same => same,
        }
    }

    pub(super) const fn is_bits(self) -> bool {
        matches!(self, Self::Bits(..))
    }
}

/// Which bits of a flag let an instruction run for a lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Across {
    /// The lane's own.
    Each,
    /// Any of its quad's.
    AnyOfQuad,
    /// Any at all.
    Any,
    /// All of them.
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Predicate {
    pub flag: Register,
    pub is_inverted: bool,
    pub across: Across,
}

impl Predicate {
    pub(super) const fn on(flag: Register) -> Self {
        Self {
            flag,
            is_inverted: false,
            across: Across::Each,
        }
    }

    pub(super) const fn off(flag: Register) -> Self {
        Self {
            is_inverted: true,
            ..Self::on(flag)
        }
    }
}

/// Writes how the result compares into a flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Compared {
    pub condition: Condition,
    pub flag: Register,
    /// Whether the bits of lanes that don't run are still needed.
    pub is_kept: bool,
}

/// What a send asks for. The operands are the two parts of the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Message {
    pub unit: Unit,
    pub descriptor: u32,
    pub extended: u32,
    /// More of the descriptor, known only when the shader runs.
    pub descriptor_by: Option<Register>,
    pub extended_by: Option<Register>,
    /// Whether the extended descriptor is a surface alone, with the lengths elsewhere.
    pub is_surface_alone: bool,
    /// Added to the address, where the memory unit takes it beside a surface.
    pub offset: i32,
    /// Whether the thread ends with it.
    pub is_last: bool,
    pub has_header: bool,
}

impl Message {
    pub(super) const fn new(unit: Unit, descriptor: u32) -> Self {
        Self {
            unit,
            descriptor,
            extended: 0,
            descriptor_by: None,
            extended_by: None,
            is_surface_alone: false,
            offset: 0,
            is_last: false,
            has_header: false,
        }
    }
}

/// Where an operand of [`Opcode::PGather`] goes in the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Piece {
    pub byte: u16,
    pub kind: Type,
    /// Elements from one lane's value to the next's.
    pub every: u8,
    pub first: u8,
    pub lanes: u8,
}

/// The parts of the thread that instructions run in, each in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(super) enum Pipe {
    #[default]
    None,
    Float,
    Integer,
    Long,
    Math,
    All,
}

/// How a numbered message under way is waited for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Token {
    /// This instruction gets the number.
    Set,
    /// Until it wrote its result.
    Written,
    /// Until it read its operands.
    Read,
}

/// What an instruction waits for, from generation 12 on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Wait {
    /// How many instructions back in `pipe` the last one it needs is.
    pub distance: u8,
    pub pipe: Pipe,
    pub token: Option<(Token, u8)>,
}

/// The blocks a jump goes to: `near` when no lane is left here, `far` where its own lanes wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Jump {
    pub near: u32,
    pub far: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IntelInstruction {
    pub opcode: Opcode,
    pub lanes: u8,
    /// The lane its first value is for.
    pub first: u8,
    /// Whether it runs for lanes that aren't live too.
    pub is_whole: bool,
    pub predicate: Option<Predicate>,
    pub compared: Option<Compared>,
    /// Whether the result is kept between 0 and 1.
    pub is_clamped: bool,
    pub result: Operand,
    pub operands: Vec<Operand>,
    pub function: u8,
    pub message: Option<Box<Message>>,
    pub jump: Option<Jump>,
    /// Of [`Opcode::PGather`], one for each operand.
    pub pieces: Vec<Piece>,
    /// Of [`Opcode::PQuad`]: the lane of its quad each one reads.
    pub quad: [u8; 4],
    pub wait: Wait,
    /// Whether part of the result stays as it was.
    pub is_updated: bool,
    /// Whether the result is written while operands are still read.
    pub is_early: bool,
    /// Whether the thread gives way so that the next instruction sees the change.
    pub is_switched: bool,
}

impl IntelInstruction {
    pub(super) fn new(opcode: Opcode, lanes: u8, result: Operand, operands: &[Operand]) -> Self {
        Self {
            opcode,
            lanes,
            first: 0,
            is_whole: false,
            predicate: None,
            compared: None,
            is_clamped: false,
            result,
            operands: operands.to_vec(),
            function: 0,
            message: None,
            jump: None,
            pieces: Vec::new(),
            quad: [0; 4],
            wait: Wait::default(),
            is_updated: false,
            is_early: false,
            is_switched: false,
        }
    }

    /// One that runs whichever lanes are live.
    pub(super) fn whole(opcode: Opcode, lanes: u8, result: Operand, operands: &[Operand]) -> Self {
        Self {
            is_whole: true,
            ..Self::new(opcode, lanes, result, operands)
        }
    }

    pub(super) fn math(function: u8, lanes: u8, result: Operand, operand: Operand) -> Self {
        Self {
            function,
            ..Self::new(
                Opcode::Math,
                lanes,
                result,
                &[operand, Operand::null(operand.kind())],
            )
        }
    }

    pub(super) fn send(
        lanes: u8,
        message: Message,
        result: Option<Register>,
        first: Register,
        second: Option<Register>,
    ) -> Self {
        let plain = |register: Register| Operand::at(register, 0, Type::U32, Stride::every(1));
        Self {
            message: Some(Box::new(message)),
            is_early: true,
            ..Self::new(
                Opcode::Send,
                lanes,
                result.map_or(Operand::NULL, plain),
                &[plain(first), second.map_or(Operand::NULL, plain)],
            )
        }
    }

    pub(super) fn jump(opcode: Opcode, lanes: u8, near: u32, far: u32) -> Self {
        Self {
            jump: Some(Jump { near, far }),
            ..Self::new(opcode, lanes, Operand::null(Type::S32), &[])
        }
    }

    pub(super) fn sync(function: u8) -> Self {
        Self {
            function,
            ..Self::whole(Opcode::Sync, 1, Operand::NULL, &[Operand::NULL])
        }
    }

    pub(super) fn with(mut self, predicate: Predicate) -> Self {
        self.predicate = Some(predicate);
        self.is_updated |= !matches!(self.opcode, Opcode::Sel) && !self.opcode.is_jump();
        self
    }

    pub(super) fn comparing(mut self, condition: Condition, flag: Register) -> Self {
        self.compared = Some(Compared {
            condition,
            flag,
            is_kept: false,
        });
        self
    }

    /// Whether it does more than write its results.
    pub(super) fn is_effect(&self) -> bool {
        match &self.message {
            Some(message) => message.is_last || matches!(self.result, Operand::Named { .. }),
            None => {
                self.opcode.is_jump()
                    || matches!(self.opcode, Opcode::Sync | Opcode::Nop)
                    || matches!(
                        self.result,
                        Operand::Named { number, .. } if number != named::NULL
                    )
            }
        }
    }

    /// Whether what it reads can be different the next time.
    pub(super) fn reads_changing(&self) -> bool {
        self.operands.iter().any(|operand| {
            matches!(operand, Operand::Named { number, .. }
                if *number != named::NULL && *number != named::ACCUMULATOR)
        })
    }

    fn is_waiting_for_barrier(&self) -> bool {
        self.opcode == Opcode::Sync && self.function == function::BARRIER
    }

    /// Whether nothing may move across it.
    pub(super) fn is_fence(&self) -> bool {
        self.is_waiting_for_barrier()
            || matches!(self.opcode, Opcode::Sync)
            || matches!(self.result, Operand::Named { number, .. } if number != named::NULL)
    }

    /// The first byte an operand or the result covers for `lanes` of it, and the one after its
    /// last, with all registers laid out one after another.
    pub(super) fn bytes_of(operand: &Operand, lanes: u8, shape: Shape) -> Option<(u32, u32)> {
        let Operand::Region(region) = operand else {
            return None;
        };
        if region.register.file >= FLAG {
            return None;
        }
        let first = shape.byte_of(region.register) + u32::from(region.byte);
        let Stride {
            vertical,
            width,
            across,
        } = region.stride.within(lanes);
        let rows = u32::from(lanes.div_ceil(width)) - 1;
        let last = rows * u32::from(vertical) + u32::from(width - 1) * u32::from(across);
        let bytes = u32::from(region.kind.bytes());
        Some((first, first + (last + 1) * bytes))
    }
}

macro_rules! visit_registers {
    ($own:expr, $visit:expr, $iterate:ident, $($mutable:tt)*) => {{
        let own = $own;
        let result_role = match (own.is_updated, own.is_early) {
            (true, _) => Role::Update,
            (false, true) => Role::EarlyDefine,
            (false, false) => Role::Define,
        };
        for operand in own.operands.$iterate() {
            if let Operand::Region(region) = operand {
                $visit($($mutable)* region.register, Role::Use);
            }
        }
        if let Some(predicate) = $($mutable)* own.predicate {
            $visit($($mutable)* predicate.flag, Role::Use);
        }
        if let Some(message) = $($mutable)* own.message {
            if let Some(register) = $($mutable)* message.descriptor_by {
                $visit(register, Role::Use);
            }
            if let Some(register) = $($mutable)* message.extended_by {
                $visit(register, Role::Use);
            }
        }
        if let Operand::Region(region) = $($mutable)* own.result {
            $visit($($mutable)* region.register, result_role);
        }
        if own.opcode != Opcode::Sel
            && let Some(compared) = $($mutable)* own.compared
        {
            let role = match compared.is_kept {
                true => Role::Update,
                false => Role::Define,
            };
            $visit($($mutable)* compared.flag, role);
        }
    }};
}

impl Instruction for IntelInstruction {
    fn registers(&self, visit: &mut dyn FnMut(Register, Role)) {
        let mut take = |register: &Register, role: Role| visit(*register, role);
        visit_registers!(self, take, iter, &);
    }

    fn registers_mut(&mut self, visit: &mut dyn FnMut(&mut Register, Role)) {
        visit_registers!(self, visit, iter_mut, &mut);
    }

    fn is_repeatable(&self) -> bool {
        self.opcode == Opcode::Mov
            && self.predicate.is_none()
            && self.compared.is_none()
            && self.operands.iter().all(|operand| operand.is_bits())
    }
}
