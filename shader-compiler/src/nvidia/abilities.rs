//! What NVIDIA's GPUs do by themselves, for the shared lowering.

use super::Generation;
use crate::ir::{Alu, AtomicOperation, SampleKind, Space, Width};
use crate::passes::{Ability, Machine, Offsets};

pub(super) struct NvidiaMachine {
    pub generation: Generation,
}

const fn has_wide(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::FAdd
            | Alu::FMul
            | Alu::Fma
            | Alu::FNeg
            | Alu::FAbs
            | Alu::FMin
            | Alu::FMax
            | Alu::FFloor
            | Alu::FCeil
            | Alu::FTruncate
            | Alu::FRoundEven
            | Alu::FFraction
            | Alu::FLess
            | Alu::FLessEqual
            | Alu::FEqual
            | Alu::FNotEqual
            | Alu::IAdd
            | Alu::ISub
            | Alu::IMul
            | Alu::INeg
            | Alu::ShiftLeft
            | Alu::ShiftRight
            | Alu::ShiftRightSigned
            | Alu::ULess
            | Alu::SLess
            | Alu::IEqual
            | Alu::INotEqual
    )
}

fn has_half(alu: Alu, generation: Generation) -> bool {
    match alu {
        Alu::FMin | Alu::FMax => generation >= Generation::Ampere,
        _ => matches!(
            alu,
            Alu::FAdd
                | Alu::FMul
                | Alu::Fma
                | Alu::FNeg
                | Alu::FAbs
                | Alu::FSaturate
                | Alu::FLess
                | Alu::FLessEqual
                | Alu::FEqual
                | Alu::FNotEqual
        ),
    }
}

impl Machine for NvidiaMachine {
    fn computes(&self, alu: Alu, from: Width, to: Width) -> Ability {
        let is = |has: bool| match has {
            true => Ability::Yes,
            false => Ability::No,
        };
        let is_whole = |width: Width| matches!(width, Width::W32 | Width::W64);
        match alu {
            Alu::Select | Alu::UToU | Alu::SToS | Alu::Join | Alu::Low | Alu::High => Ability::Yes,
            Alu::FDiv | Alu::UDiv | Alu::SDiv | Alu::URem | Alu::SRem => Ability::No,
            Alu::FLoadExponent | Alu::FSignificand | Alu::FExponent => Ability::No,
            Alu::FToF => is(!matches!(
                (from, to),
                (Width::W16, Width::W64) | (Width::W64, Width::W16)
            )),
            Alu::FToS | Alu::FToU => is(is_whole(to) && (from != Width::W16 || to == Width::W32)),
            Alu::SToF | Alu::UToF => is(is_whole(from) && (to != Width::W16 || from == Width::W32)),
            Alu::ExtractUnsigned | Alu::ExtractSigned => match from {
                Width::W32 => Ability::InRange,
                _ => Ability::No,
            },
            Alu::And | Alu::Or | Alu::Xor | Alu::Not => Ability::Yes,
            Alu::IEqual | Alu::INotEqual if from == Width::Bool => Ability::Yes,
            _ if from == Width::W64 => is(has_wide(alu)),
            _ if from == Width::W32 => Ability::Yes,
            _ => is(from == Width::W16 && has_half(alu, self.generation)),
        }
    }

    fn reaches(&self, _space: &Space, width: Width, alignment: u32) -> bool {
        alignment >= width.bytes().min(4)
    }

    fn combines(&self, space: &Space, operation: AtomicOperation, width: Width) -> bool {
        let is_shared = matches!(space, Space::Shared);
        let is_wide = width == Width::W64;
        match (operation, width) {
            (_, Width::Bool | Width::W8 | Width::W16) => false,
            (AtomicOperation::FMin | AtomicOperation::FMax, _) => false,
            (AtomicOperation::FAdd, _) => !is_shared,
            (AtomicOperation::Exchange | AtomicOperation::CompareExchange, _) => true,
            (AtomicOperation::Load | AtomicOperation::Store, _) => true,
            _ => !(is_wide && is_shared),
        }
    }

    fn reads_any_of_a_quad(&self) -> bool {
        true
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
