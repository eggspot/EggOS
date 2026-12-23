//! Follows what is still under way through the blocks of a program whose registers are allocated,
//! and puts in the waits a GPU leaves to the compiler.

use super::{Instruction, Program, Step};
use alloc::vec::Vec;

/// Something followed through the blocks of a program.
pub(crate) trait Follower<I>: Clone {
    /// Takes in what is so when another block comes before as well; whether that changed it.
    fn meet(&mut self, other: &Self) -> bool;

    /// Goes past `own`, and puts what must come before it into `before`; whether it stays.
    fn pass(&mut self, own: &mut I, before: &mut Vec<I>) -> bool;
}

/// Follows `start` from the first block on until nothing changes, then has it change each step.
pub(crate) fn follow<I: Instruction, F: Follower<I>>(program: &mut Program<I>, start: F) {
    let mut entering: Vec<Option<F>> = alloc::vec![None; program.blocks.len()];
    entering[0] = Some(start);
    let mut is_changed = true;
    let mut ignored = Vec::new();
    while core::mem::take(&mut is_changed) {
        for index in 0..program.blocks.len() {
            let Some(mut state) = entering[index].clone() else {
                continue;
            };
            let block = &program.blocks[index];
            for step in &block.steps {
                if let Step::Own(own) = step {
                    state.pass(&mut own.clone(), &mut ignored);
                }
            }
            ignored.clear();
            for &next in block.next.iter().chain(&block.beside) {
                match &mut entering[next as usize] {
                    Some(known) => is_changed |= known.meet(&state),
                    unknown => {
                        *unknown = Some(state.clone());
                        is_changed = true;
                    }
                }
            }
        }
    }
    for (block, state) in program.blocks.iter_mut().zip(entering) {
        let Some(mut state) = state else {
            continue;
        };
        let mut steps = Vec::with_capacity(block.steps.len());
        let mut before = Vec::new();
        for step in core::mem::take(&mut block.steps) {
            let Step::Own(mut own) = step else {
                continue;
            };
            let stays = state.pass(&mut own, &mut before);
            steps.extend(before.drain(..).map(Step::Own));
            if stays {
                steps.push(Step::Own(own));
            }
        }
        block.steps = steps;
    }
}
