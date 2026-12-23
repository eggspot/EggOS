//! What Intel's GPUs do by themselves, for the shared lowering.

use super::Generation;
use crate::ir::{Alu, AtomicOperation, SampleKind, Space, Width};
use crate::passes::{Ability, Machine, Offsets};

pub(super) struct IntelMachine {
    pub generation: Generation,
}

/// What is done to 64 bits as two words of 32 each.
const fn has_wide(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::IAdd | Alu::And | Alu::Or | Alu::Xor | Alu::Not | Alu::IEqual | Alu::INotEqual
    )
}

const fn has_small_float(alu: Alu, generation: Generation) -> bool {
    match alu {
        Alu::Fma => !generation.is_nine(),
        _ => matches!(
            alu,
            Alu::FAdd
                | Alu::FMul
                | Alu::FNeg
                | Alu::FAbs
                | Alu::FSaturate
                | Alu::FMin
                | Alu::FMax
                | Alu::FLess
                | Alu::FLessEqual
                | Alu::FEqual
                | Alu::FNotEqual
        ),
    }
}

impl Machine for IntelMachine {
    fn computes(&self, alu: Alu, from: Width, to: Width) -> Ability {
        let is = |has: bool| match has {
            true => Ability::Yes,
            false => Ability::No,
        };
        match alu {
            Alu::Select | Alu::UToU | Alu::SToS | Alu::Join | Alu::Low | Alu::High => Ability::Yes,
            Alu::FDiv | Alu::UDiv | Alu::SDiv | Alu::URem | Alu::SRem => Ability::No,
            Alu::FMulZero | Alu::FLoadExponent | Alu::FSignificand | Alu::FExponent => Ability::No,
            Alu::FToF => is(!matches!(from, Width::W64) && !matches!(to, Width::W64)),
            Alu::FToS | Alu::FToU | Alu::SToF | Alu::UToF => {
                is(from == Width::W32 && to == Width::W32)
            }
            Alu::ExtractUnsigned | Alu::ExtractSigned => match from {
                Width::W32 => Ability::InRange,
                _ => Ability::No,
            },
            Alu::And | Alu::Or | Alu::Xor | Alu::Not => Ability::Yes,
            Alu::IEqual | Alu::INotEqual if from == Width::Bool => Ability::Yes,
            _ if from == Width::W64 => is(has_wide(alu)),
            _ if from == Width::W32 => Ability::Yes,
            _ => is(from == Width::W16 && has_small_float(alu, self.generation)),
        }
    }

    fn reaches(&self, _space: &Space, width: Width, alignment: u32) -> bool {
        alignment >= width.bytes().min(4)
    }

    fn combines(&self, space: &Space, operation: AtomicOperation, width: Width) -> bool {
        if matches!(width, Width::W8 | Width::W16) {
            return false;
        }
        let is_shared = matches!(space, Space::Shared);
        match operation {
            AtomicOperation::FAdd => {
                width == Width::W32 && self.generation >= Generation::Gfx12Half && !is_shared
            }
            AtomicOperation::FMin | AtomicOperation::FMax => width == Width::W32,
            _ => width == Width::W32 || !is_shared,
        }
    }

    fn offsets(&self, kind: SampleKind) -> Offsets {
        let (least, greatest, computed) = match kind {
            SampleKind::Fetch | SampleKind::QueryLevel => (0, 0, false),
            SampleKind::Gather(_) => (-32, 31, true),
            SampleKind::Filter => (-8, 7, self.generation >= Generation::Xe2),
        };
        Offsets {
            least,
            greatest,
            computed,
        }
    }
}
