//! One instruction of the GPU, before and after its registers are chosen.

use super::opcodes::{Format, Opcode};
use crate::machine::{Instruction, Register, Role};
use alloc::vec::Vec;

/// Registers all lanes share.
pub(super) const SCALAR: u8 = 0;
/// Registers with a word for each lane.
pub(super) const VECTOR: u8 = 1;
/// The same, used with every lane at once whether it is active or not.
pub(super) const WHOLE: u8 = 2;
/// The registers with a name of their own.
pub(super) const FLAGS: u8 = 3;

pub(super) const VCC: Register = Register::fixed(FLAGS, 0, 2);
pub(super) const VCC_LOW: Register = Register::fixed(FLAGS, 0, 1);
pub(super) const EXEC: Register = Register::fixed(FLAGS, 2, 2);
pub(super) const M0: Register = Register::fixed(FLAGS, 4, 1);
pub(super) const SCC: Register = Register::fixed(FLAGS, 5, 1);
/// Reads as zero, and what is written to it is dropped.
pub(super) const NULL: Register = Register::fixed(FLAGS, 6, 1);
/// The scratch memory's address, before generation 11.
pub(super) const FLAT_SCRATCH: Register = Register::fixed(FLAGS, 8, 2);

/// What an instruction reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operand {
    None,
    Register(Register),
    /// A small number the encoding has a code for.
    Code(u16),
    /// A word after the instruction.
    Literal(u32),
}

impl Operand {
    pub(super) const fn register(self) -> Option<Register> {
        match self {
            Operand::Register(register) => Some(register),
            _ => None,
        }
    }

    pub(super) fn is_in(self, file: u8) -> bool {
        self.register()
            .is_some_and(|register| register.file == file)
    }

    /// Whether every lane has its own word of it.
    pub(super) fn is_vector(self) -> bool {
        self.is_in(VECTOR) || self.is_in(WHOLE)
    }

    /// The code for an integer.
    ///
    /// # Panics
    /// For a number that has none.
    pub(super) const fn small(number: i16) -> Self {
        assert!(number >= -16 && number <= 64);
        match number {
            0..=64 => Operand::Code(128 + number as u16),
            _ => Operand::Code((192 - number) as u16),
        }
    }

    /// Unit `part` of it, for the numbers whose halves are the same as well.
    pub(super) fn part(self, part: u8) -> Self {
        match self {
            Operand::Register(register) => Operand::Register(register.part(part, 1)),
            other => other,
        }
    }
}

impl From<Register> for Operand {
    fn from(register: Register) -> Self {
        Operand::Register(register)
    }
}

/// How lanes read each other's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Across {
    /// The hardware's number for the pattern.
    pub control: u16,
    /// Whether a lane that isn't there gives zero; otherwise the reading lane keeps its result.
    pub gives_zero: bool,
}

impl Across {
    /// Each lane of a quad reads the one named for it.
    pub(super) const fn quad(lanes: [u16; 4]) -> Self {
        Self {
            control: lanes[0] | lanes[1] << 2 | lanes[2] << 4 | lanes[3] << 6,
            gives_zero: true,
        }
    }

    /// Each lane reads the one `count` before it in its row of 16.
    pub(super) const fn up(count: u16) -> Self {
        Self {
            control: 0x110 + count,
            gives_zero: false,
        }
    }

    /// Each lane of a row reads the one as far from the row's other end.
    pub(super) const ROW_MIRROR: Self = Self {
        control: 0x128,
        gives_zero: true,
    };
    /// The same in each half of a row.
    pub(super) const HALF_ROW_MIRROR: Self = Self {
        control: 0x129,
        gives_zero: true,
    };
}

/// How far a memory access is seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(super) enum Reach {
    /// The compute unit's own lanes.
    #[default]
    Near,
    /// The whole device.
    Device,
}

/// What else an instruction says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Details {
    /// The operands negated and made positive first, a bit each.
    pub negated: u8,
    pub absolute: u8,
    /// The result is kept between 0 and 1.
    pub is_clamped: bool,
    /// The operands taken from the upper half, a bit each, and the fourth for the result.
    pub upper: u8,
    pub across: Option<Across>,
    /// A number in the encoding: an offset, a wait's counts, a message.
    pub number: i32,
    /// Whether what the result held counts, because not all of it is written.
    pub is_updated: bool,
    /// The mark a jump goes to.
    pub target: Option<u32>,
    /// Whether the literal is the way from the instruction after `s_getpc_b64` to the
    /// constants.
    pub to_constants: bool,
    pub reach: Reach,
    /// Whether an atomic operation gives back what was there.
    pub gives_old: bool,
    /// How a buffer is addressed.
    pub has_index: bool,
    pub has_offset: bool,
    /// The components of an image or an export.
    pub components: u8,
    pub dimension: u8,
    pub is_layered: bool,
    /// Whether the word after an image's texel says that it was there.
    pub says_resident: bool,
    pub is_unnormalised: bool,
    /// The attribute and its component, or an export's target.
    pub attribute: u8,
    pub channel: u8,
    /// An export: the last of its kind, and packed as halves.
    pub is_last: bool,
    pub is_packed: bool,
    /// How many vector instructions back what `lds_param_load` overwrites was last used.
    pub distance: u8,
}

impl Details {
    pub(super) const NONE: Self = Self {
        negated: 0,
        absolute: 0,
        is_clamped: false,
        upper: 0,
        across: None,
        number: 0,
        is_updated: false,
        target: None,
        to_constants: false,
        reach: Reach::Near,
        gives_old: false,
        has_index: false,
        has_offset: false,
        components: 0,
        dimension: 0,
        is_layered: false,
        says_resident: false,
        is_unnormalised: false,
        attribute: 0,
        channel: 0,
        is_last: false,
        is_packed: false,
        distance: 15,
    };

    pub(super) const fn number(number: i32) -> Self {
        Self {
            number,
            ..Self::NONE
        }
    }

    pub(super) const fn has_modifiers(&self) -> bool {
        self.negated != 0 || self.absolute != 0 || self.is_clamped || self.upper != 0
    }
}

impl Default for Details {
    fn default() -> Self {
        Self::NONE
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AmdInstruction {
    pub opcode: Opcode,
    pub result: Option<Register>,
    /// The mask of lanes a carry or a comparison writes beside the result.
    pub mask: Option<Register>,
    /// In the order the encoding has them. A buffer: its descriptor, address, scalar offset and
    /// data. An image: its descriptor, sampler, data and addresses. Other memory: the address,
    /// the scalar address and the data.
    pub operands: Vec<Operand>,
    pub details: Details,
}

impl AmdInstruction {
    pub(super) fn new(opcode: Opcode, result: Option<Register>, operands: &[Operand]) -> Self {
        Self {
            opcode,
            result,
            mask: None,
            operands: operands.to_vec(),
            details: Details::NONE,
        }
    }

    pub(super) fn jump(opcode: Opcode, target: u32) -> Self {
        Self {
            details: Details {
                target: Some(target),
                ..Details::NONE
            },
            ..Self::new(opcode, None, &[])
        }
    }

    pub(super) const fn is_jump(&self) -> bool {
        self.details.target.is_some() || matches!(self.opcode, Opcode::SEndpgm)
    }

    /// Whether anything but its results matters.
    pub(super) fn is_effect(&self) -> bool {
        use Opcode as O;
        match self.opcode.format() {
            Format::Sopp | Format::Sopk | Format::Exp | Format::Pseudo => {
                self.opcode != O::SMovkI32 && self.opcode != O::SGetregB32
            }
            Format::Ds | Format::Mubuf | Format::Global | Format::Scratch | Format::Mimg => {
                self.is_store() || self.is_atomic() || self.result.is_none()
            }
            _ => {
                self.result.is_none() && self.mask.is_none() && self.opcode.format() != Format::Sopc
                    || self
                        .result
                        .into_iter()
                        .chain(self.mask)
                        .any(|register| register.file == FLAGS && register != SCC)
                    || self.opcode.changes_lanes()
                    || matches!(self.opcode, O::SSendmsgRtnB32 | O::SSendmsgRtnB64)
            }
        }
    }

    /// Whether it writes memory and reads none.
    pub(super) fn is_store(&self) -> bool {
        use Opcode as O;
        matches!(
            self.opcode,
            O::DsWriteB8
                | O::DsWriteB16
                | O::DsWriteB32
                | O::DsWrite2B32
                | O::DsWriteB64
                | O::DsWriteB128
                | O::BufferStoreFormatX
                | O::BufferStoreFormatXy
                | O::BufferStoreFormatXyz
                | O::BufferStoreFormatXyzw
                | O::BufferStoreByte
                | O::BufferStoreShort
                | O::BufferStoreDword
                | O::BufferStoreDwordx2
                | O::BufferStoreDwordx3
                | O::BufferStoreDwordx4
                | O::GlobalStoreByte
                | O::GlobalStoreShort
                | O::GlobalStoreDword
                | O::GlobalStoreDwordx2
                | O::GlobalStoreDwordx3
                | O::GlobalStoreDwordx4
                | O::ScratchStoreByte
                | O::ScratchStoreShort
                | O::ScratchStoreDword
                | O::ScratchStoreDwordx2
                | O::ScratchStoreDwordx3
                | O::ScratchStoreDwordx4
                | O::ImageStore
                | O::ImageStoreMip
        )
    }

    pub(super) fn is_atomic(&self) -> bool {
        use Opcode as O;
        let number = self.opcode as u16;
        let is_within =
            |first: Opcode, last: Opcode| number >= first as u16 && number <= last as u16;
        is_within(O::DsAddRtnU32, O::DsCmpstRtnB64)
            || is_within(O::BufferAtomicSwap, O::BufferAtomicFadd)
            || is_within(O::GlobalAtomicSwap, O::GlobalAtomicFadd)
            || is_within(O::ImageAtomicSwap, O::ImageAtomicFmax)
    }

    /// Whether each lane works on its own only while it is active.
    pub(super) const fn is_by_lane(&self) -> bool {
        match self.opcode.format() {
            Format::Sop1
            | Format::Sop2
            | Format::Sopc
            | Format::Sopk
            | Format::Sopp
            | Format::Smem
            | Format::Pseudo => false,
            _ => !matches!(self.opcode, Opcode::VReadlaneB32 | Opcode::VWritelaneB32),
        }
    }

    /// Whether it is one of the vector unit's arithmetic instructions.
    pub(super) const fn is_vector_arithmetic(&self) -> bool {
        matches!(
            self.opcode.format(),
            Format::Vop1
                | Format::Vop2
                | Format::Vop3
                | Format::Vopc
                | Format::Vintrp
                | Format::Vinterp
        )
    }

    pub(super) const fn is_memory(&self) -> bool {
        matches!(
            self.opcode.format(),
            Format::Mubuf | Format::Global | Format::Scratch | Format::Mimg
        )
    }

    /// Calls `visit` with each register its encoding names.
    fn named(&mut self, visit: &mut dyn FnMut(&mut Register, Role)) {
        for operand in &mut self.operands {
            if let Operand::Register(register) = operand {
                visit(register, Role::Use);
            }
        }
        if let Some(result) = &mut self.result {
            let role = match self.details.is_updated {
                true => Role::Update,
                false => Role::Define,
            };
            visit(result, role);
        }
        if let Some(mask) = &mut self.mask {
            visit(mask, Role::Define);
        }
    }
}

impl Opcode {
    /// Whether it reads the scalar condition.
    pub(super) const fn reads_condition(self) -> bool {
        matches!(
            self,
            Opcode::SAddcU32
                | Opcode::SSubbU32
                | Opcode::SCselectB32
                | Opcode::SCselectB64
                | Opcode::SCbranchScc0
                | Opcode::SCbranchScc1
        )
    }

    /// Whether it writes the scalar condition.
    pub(super) const fn writes_condition(self) -> bool {
        match self.format() {
            Format::Sopc => true,
            Format::Sop2 => !matches!(
                self,
                Opcode::SCselectB32
                    | Opcode::SCselectB64
                    | Opcode::SBfmB32
                    | Opcode::SMulI32
                    | Opcode::SMulHiU32
                    | Opcode::SMulHiI32
                    | Opcode::SPackLlB32B16
            ),
            Format::Sop1 => matches!(
                self,
                Opcode::SNotB32
                    | Opcode::SNotB64
                    | Opcode::SBcnt1I32B32
                    | Opcode::SBcnt1I32B64
                    | Opcode::SAndSaveexecB32
                    | Opcode::SAndSaveexecB64
                    | Opcode::SWqmB32
                    | Opcode::SWqmB64
                    | Opcode::SAbsI32
            ),
            _ => false,
        }
    }

    pub(super) const fn changes_lanes(self) -> bool {
        matches!(self, Opcode::SAndSaveexecB32 | Opcode::SAndSaveexecB64)
    }

    const fn reads_m0(self) -> bool {
        matches!(self.format(), Format::Vintrp | Format::LdsDir)
            || matches!(
                self,
                Opcode::SSendmsg
                    | Opcode::SSendmsgRtnB32
                    | Opcode::SSendmsgRtnB64
                    | Opcode::VInterpP1llF16
                    | Opcode::VInterpP2F16
            )
    }
}

impl Instruction for AmdInstruction {
    fn registers(&self, visit: &mut dyn FnMut(Register, Role)) {
        let opcode = self.opcode;
        if self.is_by_lane() || opcode.changes_lanes() {
            visit(EXEC, Role::Use);
        }
        if matches!(opcode, Opcode::SCbranchExecz | Opcode::SCbranchExecnz) {
            visit(EXEC, Role::Use);
        }
        if matches!(opcode, Opcode::SCbranchVccz | Opcode::SCbranchVccnz) {
            visit(VCC, Role::Use);
        }
        if opcode.reads_condition() {
            visit(SCC, Role::Use);
        }
        if opcode.reads_m0() {
            visit(M0, Role::Use);
        }
        if opcode.format() == Format::Scratch {
            visit(FLAT_SCRATCH, Role::Use);
        }
        self.clone()
            .named(&mut |register, role| visit(*register, role));
        if opcode.writes_condition() {
            visit(SCC, Role::Define);
        }
        if opcode.changes_lanes() {
            visit(EXEC, Role::Define);
        }
    }

    fn registers_mut(&mut self, visit: &mut dyn FnMut(&mut Register, Role)) {
        self.named(visit);
    }

    fn is_repeatable(&self) -> bool {
        matches!(
            self.opcode,
            Opcode::SMovB32 | Opcode::SMovB64 | Opcode::VMovB32
        ) && self.details == Details::NONE
            && self
                .operands
                .iter()
                .all(|operand| matches!(operand, Operand::Code(_) | Operand::Literal(_)))
    }
}
