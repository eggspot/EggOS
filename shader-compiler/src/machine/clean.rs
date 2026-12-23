//! Drops the instructions and moves whose results nothing reads.

use super::{Instruction, Place, Program, Register, Role, Step};
use alloc::vec::Vec;

/// The number of the virtual register `register` is part of.
pub(crate) fn virtual_of(register: Register) -> Option<usize> {
    match register.place {
        Place::Virtual { number, .. } => Some(number as usize),
        Place::Fixed(_) => None,
    }
}

/// How often each virtual register is read.
pub(crate) fn count_reads<I: Instruction>(program: &Program<I>) -> Vec<u32> {
    let mut reads = alloc::vec![0; program.virtuals.len()];
    for step in program.blocks.iter().flat_map(|block| &block.steps) {
        step.registers(&mut |register, role| {
            if let Some(number) = virtual_of(register)
                && matches!(role, Role::Use | Role::LateUse | Role::Update)
            {
                reads[number] += 1;
            }
        });
    }
    reads
}

/// Whether a result is read by anything but the instruction itself.
pub(crate) fn is_read(register: Register, reads: &[u32], by_itself: u32) -> bool {
    virtual_of(register).is_none_or(|number| reads[number] > by_itself)
}

/// Drops the instructions and moves whose results nothing reads, except those that are an
/// effect by themselves.
pub(crate) fn drop_unused<I: Instruction>(
    program: &mut Program<I>,
    is_effect: &dyn Fn(&I) -> bool,
) {
    let mut reads = count_reads(program);
    let forget = |step: &Step<I>, reads: &mut [u32]| {
        step.registers(&mut |register, role| {
            if let Some(number) = virtual_of(register)
                && !matches!(role, Role::Define | Role::EarlyDefine)
            {
                reads[number] -= 1;
            }
        });
    };
    let mut is_changed = true;
    while core::mem::take(&mut is_changed) {
        for block in &mut program.blocks {
            let mut kept = Vec::with_capacity(block.steps.len());
            for mut step in core::mem::take(&mut block.steps).into_iter().rev() {
                if let Step::Moves(moves) = &mut step {
                    let (used, unused): (Vec<_>, Vec<_>) =
                        moves.iter().partition(|one| is_read(one.to, &reads, 0));
                    if !unused.is_empty() {
                        is_changed = true;
                        *moves = used;
                        forget(&Step::Moves(unused), &mut reads);
                    }
                    if moves.is_empty() {
                        continue;
                    }
                }
                if let Step::Own(own) = &step {
                    let mut is_used = is_effect(own);
                    own.registers(&mut |register, role| {
                        is_used |= match role {
                            Role::Use | Role::LateUse => false,
                            Role::Update => is_read(register, &reads, 1),
                            Role::Define | Role::EarlyDefine => is_read(register, &reads, 0),
                        };
                    });
                    if !is_used {
                        is_changed = true;
                        forget(&step, &mut reads);
                        continue;
                    }
                }
                kept.push(step);
            }
            kept.reverse();
            block.steps = kept;
        }
    }
}
