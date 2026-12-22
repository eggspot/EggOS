//! Runs both sides of a small branch and chooses between their results: cheaper than masking
//! lanes for a few operations.

use crate::ir::{Alu, Few, Kind, Operation, Region, Shader, Value};
use alloc::vec::Vec;

/// The most operations a side may have; a side costs its lanes at least two for its masks.
const MOST_OPERATIONS: usize = 6;
const MOST_RESULTS: u32 = 4;

/// Replaces branches whose sides only compute a little, and says whether there were any.
pub fn flatten_small_branches(shader: &mut Shader) -> bool {
    let mut body = core::mem::take(&mut shader.body);
    let is_changed = in_region(&mut body);
    shader.body = body;
    is_changed
}

fn is_cheap(region: &Region) -> bool {
    let Some((end, operations)) = region.operations.split_last() else {
        return false;
    };
    matches!(end.kind, Kind::Yield(_))
        && operations.len() <= MOST_OPERATIONS
        && operations.iter().all(|operation| match operation.kind {
            Kind::Constant(_) | Kind::Undefined => true,
            Kind::Alu { alu, .. } => !matches!(
                alu,
                Alu::UDiv | Alu::SDiv | Alu::URem | Alu::SRem | Alu::FSin | Alu::FCos
            ),
            _ => false,
        })
}

fn take_yielded(region: &mut Region, into: &mut Vec<Operation>) -> Vec<Value> {
    let end = region.operations.pop();
    into.append(&mut region.operations);
    match end {
        Some(Operation {
            kind: Kind::Yield(values),
            ..
        }) => values,
        _ => Vec::new(),
    }
}

fn in_region(region: &mut Region) -> bool {
    let mut is_changed = false;
    let operations = core::mem::take(&mut region.operations);
    let mut left = Vec::with_capacity(operations.len());
    for mut operation in operations {
        for inner in operation.kind.regions_mut() {
            is_changed |= in_region(inner);
        }
        let results = operation.results;
        match &mut operation.kind {
            Kind::If {
                condition,
                then,
                otherwise,
            } if results.count <= MOST_RESULTS && is_cheap(then) && is_cheap(otherwise) => {
                let yes = take_yielded(then, &mut left);
                let no = take_yielded(otherwise, &mut left);
                for ((result, yes), no) in results.iter().zip(yes).zip(no) {
                    left.push(Operation {
                        results: crate::ir::Results {
                            first: result,
                            count: 1,
                        },
                        kind: Kind::Alu {
                            alu: Alu::Select,
                            arguments: Few::new(&[*condition, yes, no]),
                            exact: false,
                        },
                    });
                }
                is_changed = true;
            }
            _ => left.push(operation),
        }
    }
    region.operations = left;
    is_changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::check::check;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::{Stage, Width};

    #[test]
    fn a_small_branch_becomes_a_choice() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let a = read_word(&mut builder, 0);
        let condition = builder.is_nonzero(a);
        builder.begin_if(condition);
        let more = builder.iadd_constant(a, 5);
        builder.effect(Kind::Yield(vec![more]));
        builder.begin_else();
        let other = builder.integer(1);
        builder.effect(Kind::Yield(vec![other]));
        let results = builder.end_with([Width::W32]);
        write_word(&mut builder, 0, results.first);
        let mut shader = builder.finish();
        assert!(flatten_small_branches(&mut shader));
        assert_eq!(check(&shader), Ok(()));
        assert!(
            shader.body.operations.iter().all(|operation| operation
                .kind
                .regions()
                .next()
                .is_none())
        );
        assert_eq!(compute_words(&shader, &[2], 1), [7]);
        assert_eq!(compute_words(&shader, &[0], 1), [1]);
    }
}
