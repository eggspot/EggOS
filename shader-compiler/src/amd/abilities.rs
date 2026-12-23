//! What AMD's GPUs do by themselves, for the shared lowering.

use super::Generation;
use crate::ir::{Alu, AtomicOperation, SampleKind, Space, Width};
use crate::passes::{Ability, Machine, Offsets};

pub(super) struct AmdMachine {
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
            | Alu::FSaturate
            | Alu::FMin
            | Alu::FMax
            | Alu::FFloor
            | Alu::FCeil
            | Alu::FTruncate
            | Alu::FRoundEven
            | Alu::FFraction
            | Alu::FLoadExponent
            | Alu::FSignificand
            | Alu::FExponent
            | Alu::FLess
            | Alu::FLessEqual
            | Alu::FEqual
            | Alu::FNotEqual
            | Alu::IAdd
            | Alu::ISub
            | Alu::INeg
            | Alu::And
            | Alu::Or
            | Alu::Xor
            | Alu::Not
            | Alu::ShiftLeft
            | Alu::ShiftRight
            | Alu::ShiftRightSigned
            | Alu::ULess
            | Alu::SLess
            | Alu::IEqual
            | Alu::INotEqual
    )
}

impl Machine for AmdMachine {
    fn computes(&self, alu: Alu, from: Width, to: Width) -> Ability {
        let is = |has: bool| match has {
            true => Ability::Yes,
            false => Ability::No,
        };
        match alu {
            Alu::Select | Alu::UToU | Alu::SToS => Ability::Yes,
            Alu::FDiv | Alu::UDiv | Alu::SDiv | Alu::URem | Alu::SRem => Ability::No,
            Alu::FToF => is(!matches!(
                (from, to),
                (Width::W16, Width::W64) | (Width::W64, Width::W16)
            )),
            Alu::FToS | Alu::FToU => is(matches!(
                (from, to),
                (Width::W32 | Width::W64, Width::W32) | (Width::W16, Width::W16)
            )),
            Alu::SToF | Alu::UToF => is(matches!(
                (from, to),
                (Width::W32, Width::W32 | Width::W64) | (Width::W16, Width::W16)
            )),
            Alu::ExtractUnsigned | Alu::ExtractSigned => match from {
                Width::W32 => Ability::InRange,
                _ => Ability::No,
            },
            Alu::And | Alu::Or | Alu::Xor | Alu::Not => Ability::Yes,
            Alu::IEqual | Alu::INotEqual if from == Width::Bool => Ability::Yes,
            _ if from == Width::W64 => is(has_wide(alu)),
            _ if from == Width::W32 => Ability::Yes,
            Alu::FLoadExponent | Alu::FSignificand | Alu::FExponent | Alu::FMulZero => Ability::No,
            Alu::FLess | Alu::FLessEqual | Alu::FEqual | Alu::FNotEqual => is(from == Width::W16),
            _ => is(from == Width::W16 && alu.is_float()),
        }
    }

    fn reaches(&self, _space: &Space, width: Width, alignment: u32) -> bool {
        alignment >= width.bytes().min(4)
    }

    fn combines(&self, space: &Space, operation: AtomicOperation, width: Width) -> bool {
        let is_shared = matches!(space, Space::Shared);
        if matches!(width, Width::W8 | Width::W16) {
            return false;
        }
        match operation {
            AtomicOperation::FAdd | AtomicOperation::FMin | AtomicOperation::FMax
                if width == Width::W64 =>
            {
                false
            }
            AtomicOperation::FAdd => is_shared || self.generation >= Generation::Gfx11,
            AtomicOperation::FMin | AtomicOperation::FMax => {
                is_shared || self.generation >= Generation::Gfx10
            }
            _ => true,
        }
    }

    fn offsets(&self, kind: SampleKind) -> Offsets {
        match kind {
            SampleKind::Fetch | SampleKind::QueryLevel => Offsets {
                least: 0,
                greatest: 0,
                computed: false,
            },
            _ => Offsets {
                least: -32,
                greatest: 31,
                computed: true,
            },
        }
    }
}
