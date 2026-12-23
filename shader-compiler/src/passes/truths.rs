//! Carries the truth values that meet after a branch, or go round a loop, as words: a GPU that
//! keeps a truth value as a mask with a bit for each invocation couldn't copy one invocation's
//! part of it.

use crate::ir::{Alu, Kind, Operation, Region, Results, Shader, Value, Width};
use alloc::vec::Vec;

/// Writes every truth value that a region hands on as 0 or 1 in 32 bits.
pub fn carry_truths_as_words(shader: &mut Shader) {
    let mut body = core::mem::take(&mut shader.body);
    region(shader, &mut body);
    shader.body = body;
}

/// Words in place of the truth values among `results`, and the operations that make truth values
/// of them again.
fn replaced(shader: &mut Shader, results: &mut Results) -> Vec<Operation> {
    let old = *results;
    if old.iter().all(|value| shader.width(value) != Width::Bool) {
        return Vec::new();
    }
    let widths: Vec<Width> = old
        .iter()
        .map(|value| match shader.width(value) {
            Width::Bool => Width::W32,
            width => width,
        })
        .collect();
    let new = shader.define(widths);
    *results = new;
    let zero = shader.define([Width::W32]);
    let mut after = alloc::vec![Operation {
        results: zero,
        kind: Kind::Constant(0),
    }];
    for (old, new) in old.iter().zip(new.iter()) {
        let kind = match shader.width(old) {
            Width::Bool => Kind::alu(Alu::INotEqual, &[new, zero.first]),
            _ => Kind::alu(Alu::UToU, &[new]),
        };
        after.push(Operation {
            results: Results {
                first: old,
                count: 1,
            },
            kind,
        });
    }
    after
}

/// Words in place of the truth values among `values`, computed by operations added to `before`.
fn as_words(shader: &mut Shader, values: &mut [Value], before: &mut Vec<Operation>) {
    for value in values {
        if shader.width(*value) != Width::Bool {
            continue;
        }
        let results = shader.define([Width::W32]);
        before.push(Operation {
            results,
            kind: Kind::alu(Alu::UToU, &[*value]),
        });
        *value = results.first;
    }
}

fn region(shader: &mut Shader, inside: &mut Region) {
    let operations = core::mem::take(&mut inside.operations);
    let mut written = Vec::with_capacity(operations.len());
    for mut operation in operations {
        let mut after = Vec::new();
        match &mut operation.kind {
            Kind::If {
                then, otherwise, ..
            } => {
                region(shader, then);
                region(shader, otherwise);
                after = replaced(shader, &mut operation.results);
            }
            Kind::Block { body, .. } => {
                region(shader, body);
                after = replaced(shader, &mut operation.results);
            }
            Kind::Loop {
                initial,
                parameters,
                body,
                ..
            } => {
                as_words(shader, initial, &mut written);
                region(shader, body);
                let mut start = replaced(shader, parameters);
                start.append(&mut body.operations);
                body.operations = start;
                after = replaced(shader, &mut operation.results);
            }
            Kind::Yield(values) | Kind::Branch { values, .. } => {
                as_words(shader, values, &mut written);
            }
            _ => {}
        }
        written.push(operation);
        written.append(&mut after);
    }
    inside.operations = written;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::Stage;

    fn hands_on_truths(region: &Region, shader: &Shader) -> bool {
        let mut found = false;
        region.for_each(&mut |operation| {
            if let Kind::Yield(values) | Kind::Branch { values, .. } = &operation.kind {
                found |= values
                    .iter()
                    .any(|&value| shader.width(value) == Width::Bool);
            }
        });
        found
    }

    #[test]
    fn truths_that_meet_keep_their_value_as_words() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let count = read_word(&mut builder, 0);
        let (zero, yes) = (builder.integer(0), builder.truth(true));
        let (label, carried) = builder.begin_loop(alloc::vec![zero, yes]);
        let (index, is_even) = (carried.first, carried.get(1).unwrap());
        let is_inside = builder.alu(Alu::ULess, &[index, count]);
        builder.begin_if(is_inside);
        let next = builder.iadd_constant(index, 1);
        let is_odd = builder.not(is_even);
        builder.branch(label, alloc::vec![next, is_odd]);
        builder.end();
        builder.effect(Kind::Yield(alloc::vec![is_even, index]));
        let left = builder.end_with([Width::Bool, Width::W32]);
        let three = builder.integer(3);
        builder.begin_if(left.first);
        let is_three = builder.alu(Alu::IEqual, &[count, three]);
        builder.effect(Kind::Yield(alloc::vec![is_three]));
        builder.begin_else();
        let is_large = builder.alu(Alu::ULess, &[three, count]);
        builder.effect(Kind::Yield(alloc::vec![is_large]));
        let met = builder.end_with([Width::Bool]).first;
        for (place, value) in [(0, left.first), (1, met)] {
            let word = builder.alu_to(Alu::UToU, &[value], Width::W32);
            write_word(&mut builder, place, word);
        }
        write_word(&mut builder, 2, left.get(1).unwrap());
        let shader = builder.finish();
        let mut carried = shader.clone();
        carry_truths_as_words(&mut carried);
        crate::check::check(&carried).unwrap();
        assert!(hands_on_truths(&shader.body, &shader));
        assert!(!hands_on_truths(&carried.body, &carried));
        for count in 0..6 {
            let expected = compute_words(&shader, &[count], 3);
            assert_eq!(compute_words(&carried, &[count], 3), expected);
            assert_eq!(expected[0], u32::from(count % 2 == 0));
        }
    }
}
