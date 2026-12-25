//! What Mali's GPUs do by themselves, for the shared lowering.

use crate::ir::{Alu, AtomicOperation, SampleKind, Space, Width};
use crate::passes::{Ability, Machine, Offsets};

pub(super) struct MaliMachine;

const fn has_wide(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::IAdd
            | Alu::ISub
            | Alu::INeg
            | Alu::ULess
            | Alu::SLess
            | Alu::IEqual
            | Alu::INotEqual
            | Alu::ShiftLeft
            | Alu::ShiftRight
            | Alu::ShiftRightSigned
    )
}

const fn has_small(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::IAdd
            | Alu::ISub
            | Alu::INeg
            | Alu::IMul
            | Alu::ULess
            | Alu::SLess
            | Alu::IEqual
            | Alu::INotEqual
    )
}

const fn has_half_float(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::FAdd
            | Alu::FMul
            | Alu::Fma
            | Alu::FNeg
            | Alu::FAbs
            | Alu::FSaturate
            | Alu::FMin
            | Alu::FMax
            | Alu::FLess
            | Alu::FLessEqual
            | Alu::FEqual
            | Alu::FNotEqual
    )
}

const fn lacks(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::FDiv
            | Alu::FMulZero
            | Alu::FFraction
            | Alu::FLoadExponent
            | Alu::FSignificand
            | Alu::FExponent
            | Alu::UDiv
            | Alu::SDiv
            | Alu::URem
            | Alu::SRem
            | Alu::ExtractUnsigned
            | Alu::ExtractSigned
    )
}

impl Machine for MaliMachine {
    fn computes(&self, alu: Alu, from: Width, to: Width) -> Ability {
        let is = |has: bool| match has {
            true => Ability::Yes,
            false => Ability::No,
        };
        let is_float = |width: Width| matches!(width, Width::W16 | Width::W32);
        match alu {
            _ if lacks(alu) => Ability::No,
            Alu::Select | Alu::UToU | Alu::SToS | Alu::Join | Alu::Low | Alu::High => Ability::Yes,
            Alu::And | Alu::Or | Alu::Xor | Alu::Not => Ability::Yes,
            Alu::FToF => is(is_float(from) && is_float(to)),
            Alu::FToS | Alu::FToU => is(is_float(from) && to == Width::W32),
            Alu::SToF | Alu::UToF => is(from == Width::W32 && is_float(to)),
            Alu::IEqual | Alu::INotEqual if from == Width::Bool => Ability::Yes,
            _ => is(match from {
                Width::W64 => has_wide(alu),
                Width::W32 => true,
                Width::W16 => has_small(alu) || has_half_float(alu),
                Width::W8 => has_small(alu),
                Width::Bool => false,
            }),
        }
    }

    fn reaches(&self, _space: &Space, width: Width, alignment: u32) -> bool {
        alignment >= width.bytes().min(4)
    }

    fn combines(&self, space: &Space, operation: AtomicOperation, width: Width) -> bool {
        let is_float = matches!(
            operation,
            AtomicOperation::FAdd | AtomicOperation::FMin | AtomicOperation::FMax
        );
        let is_plain = matches!(operation, AtomicOperation::Load | AtomicOperation::Store);
        let is_own = matches!(space, Space::Scratch);
        matches!(width, Width::W32 | Width::W64) && !is_float && (is_plain || !is_own)
    }

    fn reads_any_of_a_quad(&self) -> bool {
        false
    }

    fn offsets(&self, kind: SampleKind) -> Offsets {
        let (least, greatest, computed) = match kind {
            SampleKind::QueryLevel => (0, 0, false),
            SampleKind::Gather(_) => (-32, 31, true),
            SampleKind::Fetch | SampleKind::Filter => (-8, 7, true),
        };
        Offsets {
            least,
            greatest,
            computed,
        }
    }
}
